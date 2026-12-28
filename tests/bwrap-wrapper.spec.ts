import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";
import { afterEach, describe, expect, it } from "vitest";

const WRAPPER = resolve(__dirname, "../docker/bwrap");
const cleanups: string[] = [];

afterEach(() => {
  for (const dir of cleanups.splice(0))
    rmSync(dir, { recursive: true, force: true });
});

function setup() {
  const dir = mkdtempSync(join(tmpdir(), "bwrap-wrapper-test-"));
  cleanups.push(dir);
  const mock = join(dir, "mock-bwrap.sh");
  const outFile = join(dir, "argv.txt");
  writeFileSync(
    mock,
    `#!/usr/bin/env bash\nprintf '%s\\n' "$@" > "${outFile}"\n`,
  );
  chmodSync(mock, 0o755);
  const base = join(dir, "cargo-homes");
  mkdirSync(base, { recursive: true });
  const run = (argv: string[], extraEnv: Record<string, string> = {}) => {
    const res = spawnSync("bash", [WRAPPER, ...argv], {
      env: {
        ...process.env,
        ALIOTH_REAL_BWRAP: mock,
        ALIOTH_CARGO_HOME_BASE: base,
        ...extraEnv,
      },
      encoding: "utf8",
    });
    if (res.status !== 0) throw new Error(`wrapper failed: ${res.stderr}`);
    return readFileSync(outFile, "utf8").trimEnd().split("\n");
  };
  return { base, run };
}

const WW_PROFILE = [
  "--ro-bind",
  "/",
  "/",
  "--dev",
  "/dev",
  "--unshare-pid",
  "--proc",
  "/proc",
  "--die-with-parent",
  "--tmpfs",
  "/tmp",
  "--bind",
  "/data/Pre-Proc/nsA",
  "/data/Pre-Proc/nsA",
];

describe("docker/bwrap wrapper", () => {
  it("grants a persistent writable CARGO_HOME outside workspace and keeps ro /usr/local/cargo unmounted rw", () => {
    const { base, run } = setup();
    const out = run([...WW_PROFILE, "--", "bash", "-c", "cargo check"]);
    expect(out).not.toContain("--unshare-pid");
    const sepIdx = out.indexOf("--");
    expect(sepIdx).toBeGreaterThan(0);
    // --setenv CARGO_HOME must be parsed by bwrap (before `--`), never reach inner command
    const setenvIdx = out.indexOf("--setenv");
    expect(setenvIdx).toBeGreaterThan(0);
    expect(setenvIdx).toBeLessThan(sepIdx);
    expect(out[setenvIdx + 1]).toBe("CARGO_HOME");
    const ch = out[setenvIdx + 2]!;
    expect(ch.startsWith(base + "/nsA-")).toBe(true);
    expect(existsSync(ch)).toBe(true);
    // Explicit rw bind for that dir is before `--`
    const bindIdx = out.indexOf(ch);
    expect(bindIdx).toBeGreaterThan(0);
    expect(bindIdx).toBeLessThan(sepIdx);
    // Cargo home stays outside the tenant Pre-Proc source tree (no git pollution)
    expect(ch.startsWith("/data/Pre-Proc/")).toBe(false);
  });

  it("separates CARGO_HOME per namespace workspace root and is deterministic across calls", () => {
    const { run } = setup();
    const profileB = WW_PROFILE.map((s) => s.replaceAll("nsA", "nsB"));
    const a1 = run([...WW_PROFILE, "--", "true"]).find(
      (v, i, arr) => arr[i - 1] === "CARGO_HOME",
    );
    const a2 = run([...WW_PROFILE, "--", "true"]).find(
      (v, i, arr) => arr[i - 1] === "CARGO_HOME",
    );
    const b1 = run([...profileB, "--", "true"]).find(
      (v, i, arr) => arr[i - 1] === "CARGO_HOME",
    );
    expect(a1).toBe(a2);
    expect(a1).not.toBe(b1);
  });

  it("leaves read-only policies without a writable CARGO_HOME override", () => {
    const { run } = setup();
    const out = run([
      "--ro-bind",
      "/",
      "/",
      "--dev",
      "/dev",
      "--unshare-pid",
      "--proc",
      "/proc",
      "--die-with-parent",
      "--",
      "true",
    ]);
    expect(out).not.toContain("--setenv");
    expect(out).not.toContain("--unshare-pid");
    expect(out).toContain("--unshare-user");
  });

  it("ro-binds shared content-root trees disjoint from workspace without masking tenant namespaces", () => {
    const { run } = setup();
    const dir = mkdtempSync(join(tmpdir(), "bwrap-content-test-"));
    cleanups.push(dir);
    const content = join(dir, "content");
    mkdirSync(join(content, "scripts", "schema"), { recursive: true });
    mkdirSync(join(content, "Framework", "backend"), { recursive: true });
    mkdirSync(join(content, "Pre-Proc", "Alioth"), { recursive: true });
    mkdirSync(join(content, "Pre-Proc", "nsB"), { recursive: true });
    writeFileSync(join(content, "scripts", "schema", "index.ts"), "export {}\n");
    writeFileSync(join(content, "Cargo.toml"), "[workspace]\n");
    const ws = join(content, "Pre-Proc", "nsA");
    mkdirSync(ws, { recursive: true });
    const out = run(
      [...WW_PROFILE, "--bind", ws, ws, "--", "true"],
      { ALIOTH_CONTENT_ROOT: content },
    );
    expect(out).toContain("--ro-bind");
    const flat = out.join(" ");
    expect(flat).toContain(`--ro-bind ${join(content, "scripts")} ${join(content, "scripts")}`);
    expect(flat).toContain(`--ro-bind ${join(content, "Framework")} ${join(content, "Framework")}`);
    expect(flat).toContain(`--ro-bind ${join(content, "Pre-Proc/Alioth")} ${join(content, "Pre-Proc/Alioth")}`);
    // Writable workspace itself or the whole Pre-Proc tree must never be ro-bound.
    expect(flat).not.toContain(`--ro-bind ${ws} ${ws}`);
    expect(flat).not.toContain(`--ro-bind ${join(content, "Pre-Proc")} ${join(content, "Pre-Proc")}`);
  });

  it("keeps CARGO_HOME bind visible when cargo base lives under /tmp (never remounts /tmp after cargo bind)", () => {
    // Mirrors docker-check.sh's probe where PROBE_BASE=mktemp -d /tmp/bwrap-cargo-base-*.
    // Regression: mounting a scratch dir over /tmp AFTER the CARGO_HOME bind masked it.
    const { base, run } = setup();
    const probeBase = join(base, "..", "tmp-cargo-probe");
    const ws = "/tmp/bwrap-ws-unit";
    const out = run(
      [...WW_PROFILE.map((s) => s.replaceAll("/data/Pre-Proc/nsA", ws)), "--", "true"],
      { ALIOTH_CARGO_HOME_BASE: probeBase },
    );
    const cargoBindIdx = out.findIndex((v, i, arr) => v === "--bind" && arr[i + 1]?.startsWith(probeBase + "/"));
    expect(cargoBindIdx).toBeGreaterThan(0);
    const laterTmpBind = out.findIndex((v, i, arr) => i > cargoBindIdx && v === "--bind" && arr[i + 2] === "/tmp");
    expect(laterTmpBind).toBe(-1);
  });
});
