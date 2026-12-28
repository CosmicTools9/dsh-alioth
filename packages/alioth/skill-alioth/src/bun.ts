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
 *   dir (NOT the repo root); missing local deps are self-healed via the ns
 *   workspace (or standalone `pnpm install --no-frozen-lockfile`) first, and
 *   missing dir or still-missing binary fails closed — never npx registry fetch.
 * - `target/debug/ontology-mapping` resolves to a provisioned/prebuilt binary
 *   (contract path, `ALIOTH_ONTOLOGY_MAPPING_BIN`, `/opt/alioth-tools/...`,
 *   or `Meta/backend/target/{release,debug}/ontology-mapping`).
 *
 * @module @dsh-alioth/skill-alioth/bun
 */

import { existsSync, readFileSync, realpathSync, readdirSync } from "node:fs";
import { execFile, spawn } from "node:child_process";
import path from "node:path";
import type { ProgramResult, ProgramRunner } from "./gates.ts";
import { isAllowedGateProgram } from "./gate-programs.ts";
import { ensureRealNodeModulesDir, syncContentRootCargoMembers, syncContentRootFrontendSupply } from "./content-workspace.ts";

export const ONTOLOGY_MAPPING_GATE_PROGRAM = "target/debug/ontology-mapping";

export interface ProgramRunnerOptions {
  /** Working directory for spawned programs (adapter scripts resolve relative to it). */
  readonly cwd?: string;
  /** Pre-Proc root used to locate module/service frontend dirs for npx gates. */
  readonly preProcRoot?: string;
  /** Override staged @alioth frontend workspace root (tests; default /opt/alioth-fe-ws). */
  readonly stagedFrontendRoot?: string;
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

/** Upstream `frontend_deps_present`: `node_modules` exists and is non-empty. */
function frontendDepsPresent(frontendDir: string): boolean {
  try {
    return readdirSync(path.join(frontendDir, "node_modules")).length > 0;
  } catch {
    return false;
  }
}

/** One bounded child-process dependency step (no shell, captures output tail). */
function runDepCommand(
  program: string,
  args: readonly string[],
  cwd: string,
  timeoutMs: number,
  env: NodeJS.ProcessEnv,
): Promise<{ ok: boolean; detail: string }> {
  const { promise, resolve } = Promise.withResolvers<{ ok: boolean; detail: string }>();
  execFile(
    program,
    [...args],
    { cwd, timeout: timeoutMs, maxBuffer: 8 * 1024 * 1024, env },
    (error, stdout, stderr) => {
      const tailText = `${stderr ?? ""}\n${stdout ?? ""}`.trim().slice(-500);
      if (error === null) {
        resolve({ ok: true, detail: tailText });
      } else {
        resolve({ ok: false, detail: `${error.message}${tailText ? `: ${tailText}` : ""}` });
      }
    },
  );
  return promise;
}

/**
 * 上游 `ensure_ns_frontend_workspace` + `install_ns_frontend_deps` 对齐（run_skill.rs）：
 * 挂载 ns 仓（`<ns-repo>/.alioth/platform.conf`）走平台同步通道 + ns 仓根 `pnpm install`；
 * 非挂载工作区在 contentRoot 根（缺根 package.json 的独立容器回退到 frontend 目录）执行
 * `pnpm install --no-frozen-lockfile`。任何步骤失败或安装后本地 bin 仍缺失均 fail-closed。
 */
async function ensureFrontendNpxDeps(
  gateCwd: string,
  bin: string,
  baseCwd: string,
  options: ProgramRunnerOptions,
): Promise<string | null> {
  const env = { ...process.env, ...options.env };
  const autoInstallDisabled = env.ALIOTH_FRONTEND_AUTO_INSTALL === "0" || env.ALIOTH_FRONTEND_AUTO_INSTALL === "false";
  const variables = options.variables ?? {};
  const ns = variables.ns ?? "";
  const preProcRoot = options.preProcRoot ?? path.join(baseCwd, "Pre-Proc");
  const mount = ns === "" ? "" : path.join(preProcRoot, ns);
  let realMount = mount;
  if (mount !== "") {
    try { realMount = realpathSync(mount); } catch { realMount = mount; }
  }
  const nsRepo = mount !== "" ? path.dirname(path.dirname(realMount)) : "";
  const isMountedNsRepo = nsRepo !== "" && existsSync(path.join(nsRepo, ".alioth", "platform.conf"));

  // Plain-directory container layout (`Pre-Proc/<ns>` directly under contentRoot):
  // contentRoot IS the workspace nsRepoOf resolves to. Supply sync MUST run BEFORE
  // any localBinAvailable early-return — otherwise an ancestor node_modules/.bin
  // (e.g. /data/node_modules -> /app/node_modules) short-circuits pnpm install and
  // the @alioth/* -> link: conversion, breaking the following vite/tsc gate.
  if (!isMountedNsRepo) {
    const supply = syncContentRootFrontendSupply(
      preProcRoot,
      baseCwd,
      options.stagedFrontendRoot !== undefined ? { stagedFrontendRoot: options.stagedFrontendRoot } : {},
    );
    const installRoot = existsSync(path.join(baseCwd, "package.json")) ? baseCwd : gateCwd;
    const needInstall = supply.changed || !frontendDepsPresent(gateCwd) || !localBinAvailable(gateCwd, installRoot, bin);
    if (needInstall) {
      if (autoInstallDisabled) {
        return `frontend dependency not found: 需在工作区根执行 pnpm install 补齐 ${bin}，但 ALIOTH_FRONTEND_AUTO_INSTALL 已禁用——拒绝 npx 联网拉包`;
      }
      ensureRealNodeModulesDir(installRoot);
      const install = await runDepCommand(
        "pnpm",
        ["install", "--no-frozen-lockfile"],
        installRoot,
        900_000,
        { ...env, npm_config_registry: env.npm_config_registry || "https://registry.npmmirror.com" },
      );
      if (!install.ok) {
        return `前端依赖补齐失败：pnpm install 未通过（cwd=${installRoot}）——${install.detail}；手工：cd ${installRoot} && pnpm install --no-frozen-lockfile`;
      }
    }
    if (!localBinAvailable(gateCwd, baseCwd, bin)) {
      return `frontend dependency not found: 依赖补齐后 ${bin} 仍不在 ${gateCwd} 及其父链 node_modules/.bin 中——拒绝 npx 联网拉包`;
    }
    return null;
  }

  // Mounted upstream ns repository branch (`<nsRepo>/.alioth/platform.conf` present).
  if (localBinAvailable(gateCwd, baseCwd, bin)) return null;
  if (autoInstallDisabled) {
    return `frontend dependency not found: ${bin} 不在 node_modules/.bin 中且 ALIOTH_FRONTEND_AUTO_INSTALL 已禁用——拒绝 npx 联网拉包`;
  }
  let installRoot = nsRepo;
  let needInstall = !frontendDepsPresent(gateCwd);
  await runDepCommand("bun", ["scripts/ns/sync-app-block-ownership.ts", ns, "--write"], baseCwd, 120_000, env);
  const wsFile = path.join(nsRepo, "pnpm-workspace.yaml");
  const pkgFile = path.join(gateCwd, "package.json");
  const readSafe = (file: string): string => {
    try { return readFileSync(file, "utf8"); } catch { return ""; }
  };
  const beforeWs = readSafe(wsFile);
  const beforePkg = readSafe(pkgFile);
  for (const verb of ["sync", "link"] as const) {
    const step = await runDepCommand("bun", ["scripts/ns/ns-frontend-workspace.ts", verb, "--ns", ns, "--write"], baseCwd, 120_000, env);
    if (!step.ok) {
      return `前端依赖补齐失败：ns 仓自持 workspace ${verb} 未通过（${step.detail}）`;
    }
  }
  needInstall = beforeWs !== readSafe(wsFile) || beforePkg !== readSafe(pkgFile) || !frontendDepsPresent(gateCwd);
  if (needInstall) {
    const install = await runDepCommand("pnpm", ["install", "--no-frozen-lockfile"], installRoot, 900_000, env);
    if (!install.ok) {
      return `前端依赖补齐失败：pnpm install 未通过（cwd=${installRoot}）——${install.detail}`;
    }
  }
  if (!localBinAvailable(gateCwd, baseCwd, bin)) {
    return `frontend dependency not found: 依赖补齐后 ${bin} 仍不在 ${gateCwd} 及其父链 node_modules/.bin 中——拒绝 npx 联网拉包`;
  }
  return null;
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
  return async (program, args, gate) => {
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
    const preProcRootForRunner = options.preProcRoot ?? path.join(baseCwd, "Pre-Proc");
    const isCargoWorkspaceGate =
      program === "cargo" || args.some((arg) => arg.endsWith("scripts/cargo-check.sh"));
    const isIsolationSupplyGate =
      (program === "bun" && args.some((arg) => /check-app-frontend-isolation\.ts$|check-namespace-frontend\.ts$/.test(arg))) ||
      (program === "bash" && args.some((arg) => arg.endsWith("check-namespace-frontend.sh")));

    if (isCargoWorkspaceGate) {
      syncContentRootCargoMembers(preProcRootForRunner, baseCwd);
    }
    if (isIsolationSupplyGate) {
      const supply = syncContentRootFrontendSupply(preProcRootForRunner, baseCwd, options.stagedFrontendRoot !== undefined ? { stagedFrontendRoot: options.stagedFrontendRoot } : {});
      const env = { ...process.env, ...options.env };
      if (supply.provisioned && (supply.changed || !existsSync(path.join(baseCwd, "pnpm-lock.yaml"))) &&
          env.ALIOTH_FRONTEND_AUTO_INSTALL !== "0" && env.ALIOTH_FRONTEND_AUTO_INSTALL !== "false") {
        ensureRealNodeModulesDir(baseCwd);
        const install = await runDepCommand(
          "pnpm",
          ["install", "--no-frozen-lockfile"],
          baseCwd,
          900_000,
          { ...env, npm_config_registry: env.npm_config_registry || "https://registry.npmmirror.com" },
        );
        if (!install.ok) {
          return {
            ok: false,
            exitCode: 1,
            detail: `隔离门禁前内容根 workspace 依赖入账失败（pnpm install）：${install.detail}`,
          };
        }
      }
    }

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
      const depError = await ensureFrontendNpxDeps(gateCwd, bin, baseCwd, {
        ...options,
        cwd: baseCwd,
      });
      if (depError !== null) {
        return { ok: false, exitCode: 1, detail: depError };
      }
      cwd = gateCwd;
    }

    const { promise, resolve } = Promise.withResolvers<ProgramResult>();
    // Container root `/` is not writable by `node` (cargo-check.sh's default target
    // parent is <root>/../.tmp); point cargo gates at a persistent, writable target
    // dir on contentRoot and reuse the image's sjtu-sparse registry config directly.
    const cargoEnvDefaults: Record<string, string> = isCargoWorkspaceGate
      ? {
          CARGO_MIRROR_SKIP: "1",
          CARGO_TARGET_DIR: options.env?.CARGO_TARGET_DIR || process.env.CARGO_TARGET_DIR || path.join(baseCwd, "alioth", "cargo-target"),
        }
      : {};
    const child = spawn(spawnProgram, [...args], {
      cwd,
      timeout: timeoutMs,
      env: { ...process.env, ...cargoEnvDefaults, ...options.env },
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
      // Diagnostics (ontology-mapping JSON error report, tsc/eslint findings, vite rollup
      // errors) are printed on stdout OR stderr. Dropping stdout previously left agents with
      // only "exited 1" and forced blind reverse-engineering of the binary.
      const clip = (raw: string, head: number, tail: number): string => {
        const t = raw.trim();
        return t.length > head + tail + 10 ? `${t.slice(0, head)}\n…\n${t.slice(-tail)}` : t;
      };
      const errTail = clip(stderr, 800, 800);
      const outTail = clip(stdout, 1000, 1000);
      const parts = [errTail, outTail].filter((s) => s.length > 0);
      resolve({
        ok: false,
        exitCode: code,
        detail: `${program} exited ${String(code)}${parts.length > 0 ? `: ${parts.join("\n")}` : ""}`,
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
