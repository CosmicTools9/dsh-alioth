import { realpathSync } from "node:fs";
import { chmod, mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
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
    const noAutoRunner = createProgramRunner({
      cwd: contentRoot,
      preProcRoot,
      variables: { ns: "Demo", app: "app", module: "crm" },
      allowedPrograms: ["npx"],
      env: { ALIOTH_FRONTEND_AUTO_INSTALL: "0" },
    });
    const noDeps = await noAutoRunner("npx", ["tsc", "--noEmit"], gate);
    expect(noDeps.ok).toBe(false);
    expect(noDeps.detail).toContain("拒绝 npx 联网拉包");
  });

  it("auto-installs missing frontend deps via pnpm at install root before spawning npx", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "bun-auto-"));
    const contentRoot = path.join(root, "content");
    const preProcRoot = path.join(contentRoot, "Pre-Proc");
    const feDir = path.join(preProcRoot, "Demo", "Sources", "Apps", "Modules", "crm", "frontend");
    await mkdir(feDir, { recursive: true });
    await writeFile(path.join(contentRoot, "package.json"), '{"name":"root"}');

    const fakeBin = path.join(root, "bin");
    await mkdir(fakeBin, { recursive: true });
    const logFile = path.join(root, "calls.log");
    const fakePnpm = path.join(fakeBin, "pnpm");
    await writeFile(
      fakePnpm,
      `#!/bin/sh\nprintf 'pnpm cwd=%s args=%s\\n' "$(pwd)" "$*" >> "${logFile}"\nmkdir -p node_modules/.bin\ntouch node_modules/.bin/tsc\n`,
    );
    const fakeNpx = path.join(fakeBin, "npx");
    await writeFile(fakeNpx, '#!/bin/sh\nprintf "npx-ran cwd=%s\\n" "$(pwd)"\n');
    await chmod(fakePnpm, 0o755);
    await chmod(fakeNpx, 0o755);

    const runner = createProgramRunner({
      cwd: contentRoot,
      preProcRoot,
      variables: { ns: "Demo", app: "app", module: "crm" },
      allowedPrograms: ["npx"],
      env: { PATH: `${fakeBin}:${process.env.PATH ?? ""}` },
    });
    const result = await runner("npx", ["tsc", "--noEmit"], gate);
    expect(result.ok).toBe(true);
    expect(result.detail).toContain("npx-ran");
    const log = await readFile(logFile, "utf8");
    expect(log).toContain("args=install --no-frozen-lockfile");
    expect(log).toContain(`cwd=${realpathSync(contentRoot)}`);
  });

  it("runs ns workspace sync/link for mounted ns repos and installs at ns repo root", async () => {
    const nsRepo = await mkdtemp(path.join(tmpdir(), "bun-nsrepo-"));
    await mkdir(path.join(nsRepo, ".alioth"), { recursive: true });
    await writeFile(path.join(nsRepo, ".alioth", "platform.conf"), "repo=Demo\n");
    await writeFile(path.join(nsRepo, "pnpm-workspace.yaml"), "packages: []\n");
    const preProcRoot = path.join(nsRepo, "Pre-Proc");
    const feDir = path.join(preProcRoot, "Demo", "Sources", "Apps", "Modules", "crm", "frontend");
    await mkdir(feDir, { recursive: true });

    const fakeBin = path.join(nsRepo, "fake-bin");
    await mkdir(fakeBin, { recursive: true });
    const logFile = path.join(nsRepo, "calls.log");
    const fakeBun = path.join(fakeBin, "bun");
    await writeFile(
      fakeBun,
      `#!/bin/sh\nprintf 'bun cwd=%s args=%s\\n' "$(pwd)" "$*" >> "${logFile}"\nif [ "$1" = "scripts/ns/ns-frontend-workspace.ts" ]; then printf 'packages:\\n' > "${nsRepo}/pnpm-workspace.yaml"; fi\n`,
    );
    const fakePnpm = path.join(fakeBin, "pnpm");
    await writeFile(
      fakePnpm,
      `#!/bin/sh\nprintf 'pnpm cwd=%s args=%s\\n' "$(pwd)" "$*" >> "${logFile}"\nmkdir -p node_modules/.bin\ntouch node_modules/.bin/tsc\n`,
    );
    const fakeNpx = path.join(fakeBin, "npx");
    await writeFile(fakeNpx, "#!/bin/sh\nexit 0\n");
    for (const f of [fakeBun, fakePnpm, fakeNpx]) await chmod(f, 0o755);

    const runner = createProgramRunner({
      cwd: nsRepo,
      preProcRoot,
      variables: { ns: "Demo", app: "app", module: "crm" },
      allowedPrograms: ["npx"],
      env: { PATH: `${fakeBin}:${process.env.PATH ?? ""}` },
    });
    const result = await runner("npx", ["tsc", "--noEmit"], gate);
    expect(result.ok).toBe(true);
    const log = await readFile(logFile, "utf8");
    expect(log).toContain("ns-frontend-workspace.ts sync --ns Demo --write");
    expect(log).toContain("ns-frontend-workspace.ts link --ns Demo --write");
    expect(log).toContain(`pnpm cwd=${realpathSync(nsRepo)} args=install --no-frozen-lockfile`);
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
