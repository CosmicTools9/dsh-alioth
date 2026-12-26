import { realpathSync } from "node:fs";
import { chmod, mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  createProgramRunner,
  frontendGateDirectory,
  isFrontendNpxGate,
} from "../src/bun.ts";

const gate = {
  kind: "program" as const,
  program: "npx",
  args: ["tsc", "--noEmit"],
  expectedExitCode: 0,
  timeoutSec: 15,
};

describe("gate program runner execution parity", () => {
  it("matches npx tsc/vite by exact token (never vitest) and computes frontend cwd", () => {
    expect(isFrontendNpxGate("npx", ["tsc", "--noEmit"])).toBe(true);
    expect(isFrontendNpxGate("npx", ["vite", "build"])).toBe(true);
    expect(isFrontendNpxGate("npx", ["vitest", "run"])).toBe(false);
    expect(isFrontendNpxGate("bun", ["vite", "build"])).toBe(false);
    const dir = frontendGateDirectory(["tsc", "--noEmit"], {
      cwd: "/tmp/content",
      preProcRoot: "/tmp/pp",
      variables: { ns: "Demo", app: "app", module: "crm" },
    });
    expect(dir).toBe("/tmp/pp/Demo/Sources/Apps/Modules/crm/frontend");
  });

  it("runs npx tsc with cwd in the module frontend dir via PATH-resolved local binary", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "bun-fe-"));
    const preProcRoot = path.join(root, "Pre-Proc");
    const contentRoot = path.join(root, "content");
    const feDir = path.join(
      preProcRoot,
      "Demo",
      "Sources",
      "Apps",
      "Modules",
      "crm",
      "frontend",
    );
    await mkdir(path.join(feDir, "node_modules", ".bin"), { recursive: true });
    await writeFile(path.join(feDir, "node_modules", ".bin", "tsc"), "stub");
    const fakeBin = path.join(root, "bin");
    await mkdir(fakeBin, { recursive: true });
    const fakeNpx = path.join(fakeBin, "npx");
    await writeFile(
      fakeNpx,
      '#!/bin/sh\nprintf "cwd=%s args=%s" "$(pwd)" "$*"\n',
    );
    await chmod(fakeNpx, 0o755);

    const runner = createProgramRunner({
      cwd: contentRoot,
      preProcRoot,
      variables: { ns: "Demo", app: "app", module: "crm" },
      env: { PATH: `${fakeBin}:${process.env.PATH ?? ""}` },
      allowedPrograms: ["npx"],
    });
    const result = await runner("npx", ["tsc", "--noEmit"], gate);
    expect(result.ok).toBe(true);
    expect(result.detail).toContain(`cwd=${realpathSync(feDir)}`);
  });

  it("fails closed without spawning npx when frontend dir or local binary is missing", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "bun-fe-miss-"));
    const preProcRoot = path.join(root, "Pre-Proc");
    const contentRoot = path.join(root, "content");
    const runner = createProgramRunner({
      cwd: contentRoot,
      preProcRoot,
      variables: { ns: "Demo", app: "app", module: "crm" },
      allowedPrograms: ["npx"],
    });
    const missingDir = await runner("npx", ["tsc", "--noEmit"], gate);
    expect(missingDir.ok).toBe(false);
    expect(missingDir.exitCode).toBe(1);
    expect(missingDir.detail).toContain("frontend directory not found");

    const feDir = path.join(
      preProcRoot,
      "Demo",
      "Sources",
      "Apps",
      "Modules",
      "crm",
      "frontend",
    );
    await mkdir(feDir, { recursive: true });
    const noDeps = await runner("npx", ["tsc", "--noEmit"], gate);
    expect(noDeps.ok).toBe(false);
    expect(noDeps.detail).toContain("拒绝 npx 联网拉包");
  });

  it("resolves ontology-mapping via ALIOTH_ONTOLOGY_MAPPING_BIN and spawns the real binary", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "bun-om-"));
    const stubBin = path.join(root, "ontology-mapping");
    await writeFile(stubBin, '#!/bin/sh\nprintf "om-ran %s" "$1"\n');
    await chmod(stubBin, 0o755);
    const runner = createProgramRunner({
      cwd: root,
      allowedPrograms: ["target/debug/ontology-mapping"],
      env: { ALIOTH_ONTOLOGY_MAPPING_BIN: stubBin },
    });
    const gateOm = {
      kind: "program" as const,
      program: "target/debug/ontology-mapping",
      args: ["prototype-check"],
      expectedExitCode: 0,
      timeoutSec: 15,
    };
    const ok = await runner(
      "target/debug/ontology-mapping",
      ["prototype-check"],
      gateOm,
    );
    expect(ok.ok).toBe(true);
    expect(ok.detail).toContain("om-ran prototype-check");

    const noBinRunner = createProgramRunner({
      cwd: root,
      allowedPrograms: ["target/debug/ontology-mapping"],
      env: {},
    });
    const missing = await noBinRunner(
      "target/debug/ontology-mapping",
      ["prototype-check"],
      gateOm,
    );
    expect(missing.ok).toBe(false);
    expect(missing.exitCode).toBeNull();
    expect(missing.detail).toContain("not found");
  });
});
