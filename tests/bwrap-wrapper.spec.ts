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
  const run = (argv: string[]) => {
    const res = spawnSync("bash", [WRAPPER, ...argv], {
      env: {
        ...process.env,
        ALIOTH_REAL_BWRAP: mock,
        ALIOTH_CARGO_HOME_BASE: base,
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
});
