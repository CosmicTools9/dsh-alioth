/**
 * External-program gate runner. The adapter gates declare `program` checks
 * (e.g. `bun scripts/prototype-tool.js build ...`) that the distribution
 * executes with bun; porting that toolchain to TS is out of scope, so the
 * deployment must provide the binary. This module offers the runner contract
 * (`gates.checkGate`'s `runProgram` hook) plus bun availability probing —
 * a missing binary fails the gate with a clear message, never silently.
 *
 * Upstream parity (`run_skill.rs` / `tool_registry/mod.rs`):
 * - `npx tsc` / `npx vite` gates run with cwd = the module/service `frontend/`
 *   dir (NOT the repo root); missing dir or missing local binary fails closed
 *   rather than letting `npx` fetch an arbitrary package from the registry.
 * - `target/debug/ontology-mapping` resolves to a provisioned/prebuilt binary
 *   (contract path, `ALIOTH_ONTOLOGY_MAPPING_BIN`, `/opt/alioth-tools/...`,
 *   or `Meta/backend/target/{release,debug}/ontology-mapping`).
 *
 * @module @dsh-alioth/skill-alioth/bun
 */

import { existsSync } from "node:fs";
import { spawn } from "node:child_process";
import path from "node:path";
import type { ProgramResult, ProgramRunner } from "./gates.ts";
import { isAllowedGateProgram } from "./gate-programs.ts";

export const ONTOLOGY_MAPPING_GATE_PROGRAM = "target/debug/ontology-mapping";

export interface ProgramRunnerOptions {
  /** Working directory for spawned programs (adapter scripts resolve relative to it). */
  readonly cwd?: string;
  /** Pre-Proc root used to locate module/service frontend dirs for npx gates. */
  readonly preProcRoot?: string;
  /** Resolved template variables of the current run (`{ns}`, `{module}`, `{service}`…). */
  readonly variables?: Readonly<Record<string, string>>;
  /** Kill the program after this many ms (overridden by the gate's `timeout_sec`). */
  readonly timeoutMs?: number;
  /** Extra environment for spawned programs (merged over process.env). */
  readonly env?: Readonly<Record<string, string>>;
  /**
   * Permitted gate programs (upstream `_runtime.yaml` allowed_programs). When
   * set, anything else is refused before spawn — the upstream runtime rejects
   * calls outside the whitelist instead of relying on the adapter's honesty.
   * The refusal text carries "not allowed", which classifies as
   * `tool-whitelist` (fast-fail, never LLM-fixable). Omitted = no enforcement.
   */
  readonly allowedPrograms?: readonly string[];
}

const DEFAULT_TIMEOUT_MS = 300_000;

/** Upstream `is_frontend_npx_gate`: exact token `tsc` or `vite` under `npx` (never `vitest`). */
export function isFrontendNpxGate(
  program: string,
  args: readonly string[],
): boolean {
  return (
    program === "npx" && args.some((arg) => arg === "tsc" || arg === "vite")
  );
}

/** Module/service frontend dir for a frontend npx gate, or `undefined` when subject is unknown. */
export function frontendGateDirectory(
  args: readonly string[],
  options: ProgramRunnerOptions,
): string | undefined {
  const variables = options.variables ?? {};
  const ns = variables.ns;
  if (ns === undefined || ns === "") return undefined;
  const module = variables.module;
  const service = variables.service;
  let subjectRel: string | undefined;
  if (module !== undefined && module !== "") {
    subjectRel = path.join("Modules", module);
  } else if (service !== undefined && service !== "") {
    subjectRel = path.join("Services", service);
  }
  if (subjectRel === undefined) {
    // Fallback: an arg pointing inside Pre-Proc/.../Sources/Apps/{Modules|Services}/<name>/…
    for (const arg of args) {
      const segments = arg.split(/[\\/]+/);
      const appsIdx = segments.findIndex(
        (seg, i) =>
          seg === "Apps" &&
          (segments[i + 1] === "Modules" || segments[i + 1] === "Services") &&
          segments[i + 2] !== undefined,
      );
      if (appsIdx >= 0) {
        subjectRel = path.join(
          segments[appsIdx + 1] as string,
          segments[appsIdx + 2] as string,
        );
        break;
      }
    }
  }
  if (subjectRel === undefined) return undefined;
  const preProcRoot =
    options.preProcRoot ?? path.join(options.cwd ?? process.cwd(), "Pre-Proc");
  return path.join(preProcRoot, ns, "Sources", "Apps", subjectRel, "frontend");
}

/** Walk upward from `startDir` to `stopDir` (inclusive) for `node_modules/.bin/<bin>`. */
function localBinAvailable(
  startDir: string,
  stopDir: string,
  bin: string,
): boolean {
  let cur = path.resolve(startDir);
  const stop = path.resolve(stopDir);
  for (;;) {
    if (existsSync(path.join(cur, "node_modules", ".bin", bin))) return true;
    if (cur === stop || path.dirname(cur) === cur) return false;
    cur = path.dirname(cur);
  }
}

/**
 * Locate the `ontology-mapping` executable without spawning or building.
 * Returns an absolute path so spawning works with any gate cwd.
 */
export function resolveOntologyMappingBinary(
  contentRoot: string,
  env: Readonly<Record<string, string | undefined>> = process.env,
): string | undefined {
  const candidates: Array<string | undefined> = [
    path.join(contentRoot, "target", "debug", "ontology-mapping"),
    env.ALIOTH_ONTOLOGY_MAPPING_BIN,
    "/opt/alioth-tools/ontology-mapping",
    path.join(
      contentRoot,
      "Meta",
      "backend",
      "target",
      "release",
      "ontology-mapping",
    ),
    path.join(
      contentRoot,
      "Meta",
      "backend",
      "target",
      "debug",
      "ontology-mapping",
    ),
  ];
  if (
    env.ALIOTH_META_ROOT !== undefined &&
    env.ALIOTH_META_ROOT.trim() !== ""
  ) {
    const metaBackend = path.join(
      env.ALIOTH_META_ROOT.trim(),
      "Meta",
      "backend",
      "target",
    );
    candidates.push(
      path.join(metaBackend, "release", "ontology-mapping"),
      path.join(metaBackend, "debug", "ontology-mapping"),
    );
  }
  return candidates.find(
    (candidate) =>
      candidate !== undefined &&
      candidate.trim() !== "" &&
      existsSync(candidate),
  );
}

/**
 * Create a `runProgram` hook: spawn, capture output tails, resolve on close.
 * ENOENT and non-zero exits become `ok: false` with evidence; the gate's
 * `timeout_sec` (× 1000 ms) wins over the default when set.
 */
export function createProgramRunner(
  options: ProgramRunnerOptions = {},
): ProgramRunner {
  return (program, args, gate) => {
    const allowed = options.allowedPrograms;
    if (
      allowed !== undefined &&
      allowed.length > 0 &&
      !isAllowedGateProgram(program, allowed)
    ) {
      return Promise.resolve({
        ok: false,
        exitCode: null,
        detail: `gate program not allowed by the gate-program whitelist: ${program} (allowed: ${allowed.join(", ")})`,
      });
    }
    const timeoutMs =
      gate.kind === "program" && gate.timeoutSec > 0
        ? gate.timeoutSec * 1000
        : (options.timeoutMs ?? DEFAULT_TIMEOUT_MS);
    const baseCwd = options.cwd ?? process.cwd();

    let spawnProgram = program;
    let cwd = baseCwd;
    if (program === ONTOLOGY_MAPPING_GATE_PROGRAM) {
      const resolved = resolveOntologyMappingBinary(baseCwd, {
        ...process.env,
        ...options.env,
      });
      if (resolved === undefined) {
        return Promise.resolve({
          ok: false,
          exitCode: null,
          detail:
            "spawn target/debug/ontology-mapping failed: binary not found (set ALIOTH_ONTOLOGY_MAPPING_BIN, place at target/debug/ontology-mapping or /opt/alioth-tools/ontology-mapping)",
        });
      }
      spawnProgram = resolved;
    } else if (isFrontendNpxGate(program, args)) {
      const gateCwd = frontendGateDirectory(args, { ...options, cwd: baseCwd });
      if (gateCwd === undefined) {
        return Promise.resolve({
          ok: false,
          exitCode: 1,
          detail:
            "frontend npx gate 缺少可解析的 module/service 主体（请经 context 传 module 或 service，勿在 contentRoot 根目录跑 npx）",
        });
      }
      if (!existsSync(gateCwd)) {
        return Promise.resolve({
          ok: false,
          exitCode: 1,
          detail: `frontend build gate: frontend directory not found / missing: ${gateCwd}（前端未生成，类型/构建门禁不可跳过）`,
        });
      }
      const bin = args.includes("vite") ? "vite" : "tsc";
      if (!localBinAvailable(gateCwd, baseCwd, bin)) {
        return Promise.resolve({
          ok: false,
          exitCode: 1,
          detail: `frontend dependency not found: ${bin} 不在 ${gateCwd}（及其至 ${baseCwd} 父链）的 node_modules/.bin 中——拒绝 npx 联网拉包；请先完成该 ns 前端工作区依赖安装`,
        });
      }
      cwd = gateCwd;
    }

    const { promise, resolve } = Promise.withResolvers<ProgramResult>();
    const child = spawn(spawnProgram, [...args], {
      cwd,
      timeout: timeoutMs,
      env:
        options.env === undefined
          ? process.env
          : { ...process.env, ...options.env },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout?.on("data", (chunk) => {
      stdout += String(chunk);
    });
    child.stderr?.on("data", (chunk) => {
      stderr += String(chunk);
    });
    child.on("error", (error) =>
      resolve({
        ok: false,
        exitCode: null,
        detail: `spawn ${spawnProgram} failed: ${error.message}`,
      }),
    );
    child.on("close", (code) => {
      if (code === 0) {
        resolve({
          ok: true,
          exitCode: 0,
          detail: `${program} exited 0${stdout.length > 0 ? `: ${stdout.trim().slice(-300)}` : ""}`,
        });
        return;
      }
      if (code === null) {
        resolve({
          ok: false,
          exitCode: null,
          detail: `${program} timed out after ${Math.round(timeoutMs / 1000)}s${stderr.length > 0 ? `: ${stderr.trim().slice(-300)}` : ""}`,
        });
        return;
      }
      resolve({
        ok: false,
        exitCode: code,
        detail: `${program} exited ${String(code)}${stderr.length > 0 ? `: ${stderr.trim().slice(-300)}` : ""}`,
      });
    });
    return promise;
  };
}

/** Probe whether `bun` is on PATH. */
export function bunAvailable(): Promise<boolean> {
  return createProgramRunner({ timeoutMs: 15_000 })("bun", ["--version"], {
    kind: "program",
    program: "bun",
    args: ["--version"],
    expectedExitCode: 0,
    timeoutSec: 15,
  }).then((result) => result.ok);
}
