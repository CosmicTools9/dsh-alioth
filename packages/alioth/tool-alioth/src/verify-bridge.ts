/**
 * Client bridge for AliothMeta `app_agent_verify_bridge`
 * (`verify_artifacts` / `e2e_verify` tools).
 */

import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";

export type VerifyBridgeTool =
  | "verify_artifacts"
  | "e2e_verify"
  | "analyze_ontology"
  | "compose_app"
  | "generate_service_api"
  | "openspec_status"
  | "debug_session"
  | "pipeline"
  | "pipeline_catalog";

export interface RunVerifyToolInput {
  tool: VerifyBridgeTool;
  namespace: string;
  app: string;
  goal?: string;
  timeoutSecs?: number;
  skipProgramGates?: boolean;
  userDescription?: string;
  llmResponseFile?: string;
  catalogJson?: string;
  seedRequirement?: string;
  targetTool?: string;
  paramsFile?: string;
  stepsFile?: string;
  /** Explicit PostgreSQL DSN for bridge `ctx.pool` (default env ALIOTH_DATABASE_URL; unset → offline 127.0.0.1:1 pool). */
  databaseUrl?: string;
  /** Engine-supplied interaction mode: run bridge ctx in InteractionMode::Unattended. */
  unattended?: boolean;
  /** Engine-supplied user-message anchor for human_in_loop approvals (never model params). */
  userMessageId?: number;
}

export interface VerifyToolVerdict {
  tool: string;
  success: boolean;
  ok: boolean;
  data: Record<string, unknown>;
  error: string | null;
  bridgeDegraded: boolean;
}

function tail(text: string, maxChars = 2000): string {
  return text.length <= maxChars ? text : text.slice(text.length - maxChars);
}

function redactDsn(text: string, dsn?: string): string {
  if (dsn === undefined || dsn === "") return text;
  let out = text.split(dsn).join("<redacted-dsn>");
  try {
    const password = new URL(dsn).password;
    if (password !== "") out = out.split(decodeURIComponent(password)).join("***").split(password).join("***");
  } catch {
    // non-URL DSN (keyword conninfo) already covered by full-string replace
  }
  return out;
}

export function resolveVerifyBridgeBinary(metaRoot: string, configured?: string): string {
  const explicit = configured?.trim();
  if (explicit) return explicit;
  const fromEnv = process.env.ALIOTH_VERIFY_BRIDGE_BIN?.trim();
  if (fromEnv) return fromEnv;
  const fromAppAgentEnv = process.env.APPAGENT_VERIFY_BRIDGE_BIN?.trim();
  if (fromAppAgentEnv) return fromAppAgentEnv;
  const release = path.join(
    metaRoot,
    "Meta",
    "backend",
    "target",
    "release",
    "app_agent_verify_bridge",
  );
  if (existsSync(release)) return release;
  const debug = path.join(
    metaRoot,
    "Meta",
    "backend",
    "target",
    "debug",
    "app_agent_verify_bridge",
  );
  if (existsSync(debug)) return debug;
  throw new Error(
    `未找到 app_agent_verify_bridge 可执行文件（已检查 metaRoot=${metaRoot} 下的 release/debug target）。`
      + " 请先执行 `cargo build --manifest-path Meta/backend/Cargo.toml -p app-agent --bin app_agent_verify_bridge` 构建，"
      + "或设置环境变量 ALIOTH_VERIFY_BRIDGE_BIN 指向已编译的 app_agent_verify_bridge。",
  );
}

function findMetaRoot(startDir: string): string {
  let cur = path.resolve(startDir);
  for (;;) {
    if (
      existsSync(path.join(cur, "Meta", "backend")) ||
      existsSync(path.join(cur, "scripts", "cargo-check.sh"))
    ) {
      return cur;
    }
    const parent = path.dirname(cur);
    if (parent === cur) return path.resolve(startDir);
    cur = parent;
  }
}

function parseStdout(stdout: string): Record<string, unknown> {
  const trimmed = stdout.trim();
  try {
    const value: unknown = JSON.parse(trimmed);
    if (value !== null && typeof value === "object" && !Array.isArray(value)) {
      return value as Record<string, unknown>;
    }
  } catch {
    // Fall through to brace slicing for leading/trailing non-JSON lines.
  }
  const start = stdout.indexOf("{");
  const end = stdout.lastIndexOf("}");
  if (start !== -1 && end > start) {
    try {
      const value: unknown = JSON.parse(stdout.slice(start, end + 1));
      if (value !== null && typeof value === "object" && !Array.isArray(value)) {
        return value as Record<string, unknown>;
      }
    } catch {
      // Report parse failure with stdout tail below.
    }
  }
  throw new Error(`app_agent_verify_bridge stdout 不是合法 JSON：${tail(stdout)}`);
}

/** Run `app_agent_verify_bridge` and compute an honest pass/fail verdict. */
export async function runVerifyBridge(
  root: string,
  input: RunVerifyToolInput,
  options?: {
    binPath?: string;
    metaRoot?: string;
    timeoutMs?: number;
    jsonReportPath?: string;
    databaseUrl?: string;
  },
): Promise<VerifyToolVerdict> {
  const metaRoot = options?.metaRoot ?? findMetaRoot(root);
  const binary = resolveVerifyBridgeBinary(metaRoot, options?.binPath);
  const argv = [
    "--tool",
    input.tool,
    "--root",
    root,
    "--namespace",
    input.namespace,
    "--app",
    input.app,
  ];
  if (input.goal !== undefined && input.goal !== "") {
    argv.push("--goal", input.goal);
  }
  if (input.timeoutSecs !== undefined) {
    argv.push("--timeout-secs", String(input.timeoutSecs));
  }
  if (input.skipProgramGates === true) {
    argv.push("--skip-program-gates");
  }
  if (input.userDescription !== undefined && input.userDescription !== "") {
    argv.push("--user-description", input.userDescription);
  }
  if (input.llmResponseFile !== undefined && input.llmResponseFile !== "") {
    argv.push("--llm-response-file", input.llmResponseFile);
  }
  if (input.catalogJson !== undefined && input.catalogJson !== "") {
    argv.push("--catalog-json", input.catalogJson);
  }
  if (input.seedRequirement !== undefined && input.seedRequirement !== "") {
    argv.push("--seed-requirement", input.seedRequirement);
  }
  if (input.targetTool !== undefined && input.targetTool !== "") {
    argv.push("--target-tool", input.targetTool);
  }
  if (input.paramsFile !== undefined && input.paramsFile !== "") {
    argv.push("--params-file", input.paramsFile);
  }
  if (input.stepsFile !== undefined && input.stepsFile !== "") {
    argv.push("--steps-file", input.stepsFile);
  }
  if (options?.jsonReportPath) {
    argv.push("--json-report", options.jsonReportPath);
  }
  const databaseUrl = (input.databaseUrl ?? options?.databaseUrl)?.trim();
  if (databaseUrl) {
    argv.push("--database-url", databaseUrl);
  }
  if (input.unattended === true) {
    argv.push("--unattended");
  }
  if (input.userMessageId !== undefined && Number.isFinite(input.userMessageId)) {
    argv.push("--user-message-id", String(Math.trunc(input.userMessageId)));
  }
  const timeoutMs =
    options?.timeoutMs ??
    Math.max((input.timeoutSecs ?? 300) * 1000 + 30_000, 60_000);

  const { promise, resolve } = Promise.withResolvers<{
    stdout: string;
    stderr: string;
    code: number;
  }>();
  execFile(
    binary,
    argv,
    { shell: false, timeout: timeoutMs, killSignal: "SIGKILL", maxBuffer: 16 * 1024 * 1024 },
    (error, out, err) => {
      const code =
        error === null
          ? 0
          : "code" in error && typeof error.code === "number"
            ? error.code
            : 1;
      resolve({
        code,
        stdout: String(out ?? ""),
        stderr:
          error !== null
            ? `${String(err ?? "")}\n${error.message}`.trim()
            : String(err ?? ""),
      });
    },
  );
  const { stdout, stderr, code } = await promise;

  if (code !== 0) {
    throw new Error(
      `app_agent_verify_bridge (${input.tool}) 退出码 ${code}：${redactDsn(tail(`${stderr}\n${stdout}`.trim(), 2000), databaseUrl)}`,
    );
  }

  const parsed = parseStdout(stdout);
  const success = parsed.success === true;
  const rawData = parsed.data;
  const data: Record<string, unknown> =
    rawData !== null && typeof rawData === "object" && !Array.isArray(rawData)
      ? (rawData as Record<string, unknown>)
      : {};
  const error =
    typeof parsed.error === "string"
      ? parsed.error
      : parsed.error === null || parsed.error === undefined
        ? null
        : JSON.stringify(parsed.error);
  const bridgeDegraded = Boolean(
    data.program_checks_degraded || data.degraded || data.skipped,
  );
  const ok =
    input.tool === "e2e_verify"
      ? success && data.ok === true && data.passed === true
      : input.tool === "verify_artifacts"
        ? success && (data.violation_count ?? 1) === 0 && (data.failure_count ?? 0) === 0
        : success && !bridgeDegraded;

  return {
    tool: typeof parsed.tool === "string" ? parsed.tool : input.tool,
    success,
    ok,
    data,
    error,
    bridgeDegraded,
  };
}
