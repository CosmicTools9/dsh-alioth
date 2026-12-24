/**
 * Meta deployment orchestration for `alioth_publish` mode=`meta-deploy` (internal profile only).
 *
 * Mirrors Meta `publish` (Meta/backend/app-agent/src/dialog_tools/publish.rs):
 * `.prev` backup before build → `build-ns.sh {ns} release` (600s) →
 * `release-to-namespace.sh {ns}` (300s) → `gateway/restart.sh {ns}` (120s, whose
 * start.sh carries the 30s `/health` gate) → on restart failure restore `.prev`
 * and restart once more. Never runs under the online `artifact` policy.
 */

import { execFile } from "node:child_process";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  renameSync,
  rmSync,
} from "node:fs";
import path from "node:path";

const NAMESPACE_RE = /^[A-Z][a-zA-Z0-9-]*$/;

interface CommandStepResult {
  readonly ok: boolean;
  readonly code: number;
  readonly outputTail: string;
}

export type MetaCommandRunner = (
  scriptRelative: string,
  args: readonly string[],
  cwd: string,
  timeoutMs: number,
) => Promise<CommandStepResult>;

function defaultRunner(
  scriptRelative: string,
  args: readonly string[],
  cwd: string,
  timeoutMs: number,
): Promise<CommandStepResult> {
  const scriptPath = path.join(cwd, scriptRelative);
  const { promise, resolve } = Promise.withResolvers<CommandStepResult>();
  execFile(
    "bash",
    [scriptPath, ...args],
    {
      cwd,
      timeout: timeoutMs,
      killSignal: "SIGKILL",
      shell: false,
      maxBuffer: 16 * 1024 * 1024,
    },
    (error, stdout, stderr) => {
      const text = `${String(stdout ?? "")}\n${String(stderr ?? "")}`.trim();
      const tail =
        text.length <= 4000 ? text : text.slice(text.length - 4000);
      if (error === null) {
        resolve({ ok: true, code: 0, outputTail: tail });
      } else {
        const code = typeof error.code === "number" ? error.code : 1;
        resolve({ ok: false, code, outputTail: tail });
      }
    },
  );
  return promise;
}

/** Snapshot the currently published binary to `<bin>.prev` atomically (pre-build refresh). */
function snapshotPrevBinary(deployDir: string, namespace: string): void {
  const cur = path.join(deployDir, namespace, "bin", `${namespace}-server`);
  if (!existsSync(cur)) return;
  const prev = path.join(
    deployDir,
    namespace,
    "bin",
    `${namespace}-server.prev`,
  );
  const tmp = `${prev}.tmp-${process.pid}`;
  mkdirSync(path.dirname(prev), { recursive: true });
  copyFileSync(cur, tmp);
  renameSync(tmp, prev);
}

/** Restore `.prev` back onto the live binary via atomic rename. Returns whether a backup existed. */
function restorePrevBinary(deployDir: string, namespace: string): boolean {
  const prev = path.join(
    deployDir,
    namespace,
    "bin",
    `${namespace}-server.prev`,
  );
  if (!existsSync(prev)) return false;
  const cur = path.join(deployDir, namespace, "bin", `${namespace}-server`);
  const tmp = `${cur}.tmp-${process.pid}`;
  copyFileSync(prev, tmp);
  renameSync(tmp, cur);
  rmSync(tmp, { force: true });
  return true;
}

export async function runMetaDeploy(
  options: {
    readonly metaRoot: string;
    readonly preProcRoot: string;
    readonly namespace: string;
  },
  runner: MetaCommandRunner = defaultRunner,
): Promise<{ readonly steps: readonly string[] }> {
  const { metaRoot, preProcRoot, namespace } = options;
  if (!NAMESPACE_RE.test(namespace)) {
    throw new Error(`meta-deploy: invalid namespace ${namespace}`);
  }
  const resolvedMeta = path.resolve(metaRoot);
  const expectedPreProc = path.resolve(resolvedMeta, "Pre-Proc");
  const resolvedPreProc = path.resolve(preProcRoot);
  if (
    resolvedPreProc !== expectedPreProc &&
    !resolvedPreProc.startsWith(`${expectedPreProc}${path.sep}`)
  ) {
    throw new Error(
      `meta-deploy: preProcRoot (${resolvedPreProc}) must be the Meta checkout Pre-Proc tree (${expectedPreProc}) so build/release read the artifacts just verified`,
    );
  }
  for (const rel of [
    "scripts/build-ns.sh",
    "scripts/deploy/release-to-namespace.sh",
    "scripts/gateway/restart.sh",
  ]) {
    if (!existsSync(path.join(resolvedMeta, rel))) {
      throw new Error(
        `meta-deploy: required Meta script missing: ${path.join(resolvedMeta, rel)}`,
      );
    }
  }

  const deployDir = path.join(resolvedMeta, "Deploy");
  snapshotPrevBinary(deployDir, namespace);
  const steps: string[] = [];

  const build = await runner(
    "scripts/build-ns.sh",
    [namespace, "release"],
    resolvedMeta,
    600_000,
  );
  if (!build.ok)
    throw new Error(
      `meta-deploy: build-ns.sh release failed (exit ${build.code}): ${build.outputTail}`,
    );
  steps.push("build-ns.sh release");

  const release = await runner(
    "scripts/deploy/release-to-namespace.sh",
    [namespace],
    resolvedMeta,
    300_000,
  );
  if (!release.ok)
    throw new Error(
      `meta-deploy: release-to-namespace.sh failed (exit ${release.code}): ${release.outputTail}`,
    );
  steps.push("release-to-namespace.sh");

  const restart = await runner(
    "scripts/gateway/restart.sh",
    [namespace],
    resolvedMeta,
    120_000,
  );
  if (!restart.ok) {
    const restored = restorePrevBinary(deployDir, namespace);
    let rollbackNote = "no .prev backup available to restore";
    if (restored) {
      const retry = await runner(
        "scripts/gateway/restart.sh",
        [namespace],
        resolvedMeta,
        120_000,
      );
      rollbackNote = retry.ok
        ? "restored .prev binary and restarted cleanly"
        : `restored .prev but restart still failed (exit ${retry.code})`;
    }
    throw new Error(
      `meta-deploy: restart.sh (script health gate) failed (exit ${restart.code}); rollback: ${rollbackNote}\n${restart.outputTail}`,
    );
  }
  steps.push("restart.sh (+ script /health gate)");

  return { steps };
}
