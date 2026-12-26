/**
 * Model-facing bridges to Meta AppAgent generic pipeline / debug / OpenSpec
 * tools via the single Rust `app_agent_verify_bridge` binary.
 *
 * Top-level model surface stays tiny (3 tools): `alioth_app_agent_tool`
 * serves progressive disclosure of the ~25 whitelisted pipeline tools via
 * `pipeline_catalog` + `pipeline`; `alioth_openspec_status` and
 * `alioth_debug_trace` wrap the remaining dedicated bridge subcommands.
 */

import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { mkdtemp, rm, rmdir, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { Context } from "@deepseek-ai/cordis";
import { defineTool } from "@deepseek-ai/dsh-tools";
import { readKnowledgeDoc } from "@dsh-alioth/skill-alioth";
import {
  runVerifyBridge,
  type RunVerifyToolInput,
  type VerifyBridgeTool,
  type VerifyToolVerdict,
} from "./verify-bridge.ts";

/**
 * `PIPELINE_TOOLS` names mirrored from Meta
 * `Meta/backend/app-agent/src/tool_face.rs` (verified against that table).
 * Explicitly excluded below: `publish`, `rollback`, `exec_sql`, `ask_user` —
 * the bridge rejects them as well. `refresh_manifest` only rewrites the local
 * pipeline_manifest.json (requires confirmed:true, never deploys) and is allowed.
 */
export const APP_AGENT_EXCLUDED_PIPELINE_TOOLS: readonly string[] = [
  "publish",
  "rollback",
  "exec_sql",
  "ask_user",
];

const ALL_PIPELINE_TOOLS: readonly string[] = [
  "analyze_ontology",
  "ask_user",
  "build_block",
  "build_module",
  "transfer_ontology",
  "adjudicate_coordinates",
  "generate_service_api",
  "compose_app",
  "verify_artifacts",
  "verify_config",
  "verify_extensions",
  "e2e_verify",
  "run_skill",
  "closure_audit",
  "defer_blocker",
  "verify_runtime",
  "publish",
  "rollback",
  "refresh_manifest",
  "patch_assets",
  "record_mapping_verdict",
  "draft_requirements",
  "extract_prd_requirements",
  "lookup_model_registry",
  "load_skill",
  "schema_introspect",
  "exchange_ontology",
  "exec_sql",
  "request_model_change",
  "remember_memory",
  "recall_memory",
  "decide_design_direction",
];

export const APP_AGENT_ALLOWED_PIPELINE_TOOLS: ReadonlySet<string> = new Set(
  ALL_PIPELINE_TOOLS.filter(
    (name) => !APP_AGENT_EXCLUDED_PIPELINE_TOOLS.includes(name),
  ),
);

const DEBUG_STEP_TOOLS: ReadonlySet<string> = new Set([
  "debug_start",
  "debug_breakpoint",
  "debug_resume",
  "debug_stack",
  "debug_eval",
  "debug_stop",
  "wait_paused",
]);

const CARGO_TOML_MINIMAL =
  '[workspace]\nmembers = []\nresolver = "2"\n\n[dependencies]\n\n[features]\ndefault = []\n';

/**
 * Resolve the workspace root handed to the bridge via `--root`.
 *
 * Priority: explicit arg → `defaultWorkspaceRoot`（dsh 实际 `Pre-Proc` 的父目录，
 * 保证桥产物落盘位置与 dsh 写盘/校验位置一致）→ `APPAGENT_VERIFY_BRIDGE_ROOT`
 * → `ALIOTH_META_ROOT` when it is a real Meta checkout (contains `Meta/backend`)
 * → isolated `<ALIOTH_DATA_ROOT|os.tmpdir()>/dsh-bridge-workspace`. For isolated
 * workspaces, seed `Pre-Proc/` and a minimal `Gateway/backend/Cargo.toml`
 * without ever overwriting an existing file.
 */
export function resolveBridgeWorkspace(
  explicit?: string,
  defaultWorkspaceRoot?: string,
): string {
  const explicitTrim = explicit?.trim();
  if (explicitTrim) return ensureBridgeWorkspace(path.resolve(explicitTrim));
  const defaultTrim = defaultWorkspaceRoot?.trim();
  if (defaultTrim) {
    return ensureBridgeWorkspace(path.resolve(defaultTrim));
  }
  const envRoot = process.env.APPAGENT_VERIFY_BRIDGE_ROOT?.trim();
  if (envRoot) return ensureBridgeWorkspace(path.resolve(envRoot));
  const metaRoot = process.env.ALIOTH_META_ROOT?.trim();
  if (metaRoot && existsSync(path.join(metaRoot, "Meta", "backend"))) {
    return ensureBridgeWorkspace(path.resolve(metaRoot));
  }
  const dataRoot = process.env.ALIOTH_DATA_ROOT?.trim();
  const base = dataRoot ? path.resolve(dataRoot) : os.tmpdir();
  return ensureBridgeWorkspace(path.join(base, "dsh-bridge-workspace"));
}

function ensureBridgeWorkspace(workspace: string): string {
  // Real Meta checkouts already carry their own layout; never touch them.
  if (existsSync(path.join(workspace, "Meta", "backend"))) return workspace;
  try {
    mkdirSync(path.join(workspace, "Pre-Proc"), { recursive: true });
    const cargoToml = path.join(workspace, "Gateway", "backend", "Cargo.toml");
    if (!existsSync(cargoToml)) {
      mkdirSync(path.dirname(cargoToml), { recursive: true });
      writeFileSync(cargoToml, CARGO_TOML_MINIMAL, "utf8");
    }
  } catch {
    // Best effort: the bridge reports real workspace problems fail-closed.
  }
  return workspace;
}

function modelOutput() {
  return {
    type: "object" as const,
    additionalProperties: false as const,
    properties: {
      ok: { type: "boolean" as const, required: true as const },
      success: { type: "boolean" as const, required: true as const },
      tool: { type: "string" as const, required: true as const },
      status: { type: "string" as const, required: true as const },
      degraded: { type: "boolean" as const, required: true as const },
      summary: { type: "string" as const, required: true as const },
      raw: {
        type: "object" as const,
        additionalProperties: true as const,
        properties: {},
        required: true as const,
      },
    },
  };
}

type BridgeJson =
  | string
  | number
  | boolean
  | null
  | BridgeJson[]
  | { [key: string]: BridgeJson };

interface BridgeToolResult {
  ok: boolean;
  success: boolean;
  tool: string;
  status: string;
  degraded: boolean;
  summary: string;
  raw: Record<string, BridgeJson>;
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function fromVerdict(
  verdict: VerifyToolVerdict,
  fallbackTool: string,
): BridgeToolResult {
  const status =
    typeof verdict.data.status === "string" ? verdict.data.status : "";
  return {
    ok: verdict.ok,
    success: verdict.success,
    tool: verdict.tool || fallbackTool,
    status,
    degraded: verdict.bridgeDegraded,
    summary:
      verdict.error ??
      (verdict.ok
        ? `${verdict.tool || fallbackTool} succeeded`
        : `${verdict.tool || fallbackTool} failed (success=${String(verdict.success)})`),
    raw: JSON.parse(JSON.stringify(verdict.data)) as Record<string, BridgeJson>,
  };
}

function degradedResult(
  tool: string,
  message: string,
  options?: { readonly raw?: Record<string, BridgeJson> },
): BridgeToolResult {
  return {
    ok: false,
    success: false,
    tool,
    status: "bridge_unavailable",
    degraded: true,
    summary: message,
    raw: options?.raw ?? {},
  };
}

async function withTempJson<T>(
  payload: unknown,
  fileLabel: string,
  fn: (filePath: string) => Promise<T>,
): Promise<T> {
  const dir = await mkdtemp(path.join(os.tmpdir(), "alioth-app-agent-"));
  try {
    const file = path.join(dir, fileLabel);
    await writeFile(file, JSON.stringify(payload), "utf8");
    return await fn(file);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

export interface RegisterAppAgentToolsOptions {
  readonly verifyBridgeBin?: string | undefined;
  /** 仅用于定位桥二进制/Meta checkout，绝不作为产物落盘工作根。 */
  readonly verifyMetaRoot?: string | undefined;
  /** dsh 实际工作区根（`Pre-Proc` 的父目录）；桥读写 `Pre-Proc` 默认落在这里。 */
  readonly workspaceRoot?: string | undefined;
  /** 桥 `ctx.pool` DSN（缺省读 env ALIOTH_DATABASE_URL）；传空字符串显式强制离线 127.0.0.1:1 池。 */
  readonly databaseUrl?: string | undefined;
}

/** 本地经完整性校验知识包回答 `load_skill`（替代桥在隔离工作区找 `.agents/skills` 必败的路径）。 */
export async function executeLocalLoadSkill(
  params: Record<string, unknown>,
  dataDir?: string,
): Promise<BridgeToolResult> {
  const str = (v: unknown): string | undefined =>
    typeof v === "string" && v.trim() !== "" ? v : undefined;
  const num = (v: unknown): number | undefined =>
    typeof v === "number" && Number.isFinite(v) ? v : undefined;
  try {
    const r = await readKnowledgeDoc(
      {
        ...(str(params.name) === undefined ? {} : { name: str(params.name) as string }),
        ...(str(params.ref) === undefined ? {} : { ref: str(params.ref) as string }),
        ...(num(params.offset) === undefined ? {} : { offset: num(params.offset) as number }),
        ...(num(params.max_chars ?? params.maxChars) === undefined
          ? {}
          : { maxChars: num(params.max_chars ?? params.maxChars) as number }),
      },
      dataDir,
    );
    return {
      ok: true,
      success: true,
      tool: "load_skill",
      status: r.mode,
      degraded: false,
      summary:
        r.mode === "catalog"
          ? `消费侧 SOP 目录（${r.availableSkills.length} 个技能）`
          : `${r.name} offset=${r.offset}/${r.totalChars} done=${r.done}`,
      raw: {
        mode: r.mode,
        skill: r.name,
        name: r.name,
        description: r.description,
        content: r.content,
        total_chars: r.totalChars,
        offset: r.offset,
        next_offset: r.nextOffset,
        done: r.done,
        references: [...r.refs],
        available_skills: [...r.availableSkills],
        source_sha256: r.sourceSha256,
        sha256: r.sha256,
      },
    };
  } catch (error) {
    return {
      ok: false,
      success: false,
      tool: "load_skill",
      status: "error",
      degraded: false,
      summary: errorMessage(error),
      raw: {},
    };
  }
}

export function registerAppAgentTools(
  ctx: Context,
  options: RegisterAppAgentToolsOptions = {},
): void {
  const invoke = async (
    tool: VerifyBridgeTool,
    args: {
      namespace?: string | undefined;
      app?: string | undefined;
      metaRoot?: string | undefined;
    },
    extra: Partial<
      Pick<
        RunVerifyToolInput,
        | "targetTool"
        | "paramsFile"
        | "stepsFile"
        | "databaseUrl"
        | "unattended"
        | "userMessageId"
      >
    >,
    rootOverride?: string,
  ): Promise<VerifyToolVerdict> => {
    const workspace = resolveBridgeWorkspace(
      args.metaRoot,
      options.workspaceRoot,
    );
    const root = rootOverride ?? workspace;
    const metaRoot = args.metaRoot ?? options.verifyMetaRoot ?? workspace;
    const bridgeDatabaseUrl = options.databaseUrl ?? process.env.ALIOTH_DATABASE_URL;
    const runOpts = {
      ...(options.verifyBridgeBin ? { binPath: options.verifyBridgeBin } : {}),
      metaRoot,
      ...(bridgeDatabaseUrl !== undefined ? { databaseUrl: bridgeDatabaseUrl } : {}),
    };
    return runVerifyBridge(
      root,
      {
        tool,
        namespace: args.namespace ?? "Default",
        app: args.app ?? "app",
        ...extra,
      },
      runOpts,
    );
  };

  ctx.tools.register(
    defineTool({
      name: "alioth_app_agent_tool",
      description:
        "AppAgent 通用流水线工具桥（渐近披露）。action=list/describe 经 pipeline_catalog 返回白名单工具的 JSON schema；action=call 经 pipeline 调用白名单内单个工具（显式排除 publish/rollback/exec_sql/ask_user；支持 refresh_manifest 本地重写 pipeline_manifest.json，需 confirmed=true 且不部署）。DB 类工具经桥 --database-url 连接部署库（默认 ALIOTH_DATABASE_URL）；load_skill 由本地完整性校验知识包直接应答（离线/沙箱均可用）；decide_design_direction 支持 interactionMode（默认 direction_id 非空→human_in_loop 并绑定本会话真实最近 user/message 锚点，否则→unattended 自动策略；模型自报 user_message_id 一律剥离）。ok=true 仅当真实执行成功且未降级。",
      parameters: {
        action: {
          type: "string",
          required: true,
          enum: ["list", "describe", "call"] as const,
          description:
            "list 列出全部白名单工具；describe 查询单个工具 schema；call 调用工具",
        },
        tool: {
          type: "string",
          description: "工具名：describe 必填，call 必填且必须在白名单内",
        },
        params: {
          type: "object",
          additionalProperties: true,
          description:
            "call 时传给目标工具的参数字典（透传至 bridge --params-file）",
        },
        metaRoot: {
          type: "string",
          description:
            "可选桥工作区根覆盖（默认使用 dsh Pre-Proc 所属工作根，与 alioth_app_write / 验证工具一致）",
        },
        namespace: {
          type: "string",
          description: "可选 namespace（默认 Default）",
        },
        app: { type: "string", description: "可选 app code（默认 app）" },
        interactionMode: {
          type: "string",
          enum: ["human_in_loop", "unattended"] as const,
          description:
            "可选交互模式覆盖（仅 tool=decide_design_direction 消费；不在 params 内）：unattended 走确定性自动策略；human_in_loop 绑定会话真实用户消息锚点",
        },
      },
      output: {
        schema: modelOutput(),
        render: (_args, v) => [
          {
            type: "text" as const,
            text: `${v.tool} ok=${v.ok} status=${v.status} — ${v.summary}`,
          },
        ],
      },
      async execute(args, exec) {
        if (args.action === "list") {
          try {
            const v = await invoke("pipeline_catalog", args, {});
            return fromVerdict(v, "pipeline_catalog");
          } catch (error) {
            return degradedResult("pipeline_catalog", errorMessage(error));
          }
        }
        const toolName = args.tool?.trim() ?? "";
        if (args.action === "describe") {
          if (toolName === "") {
            return {
              ok: false,
              success: false,
              tool: "pipeline_catalog",
              status: "bad_request",
              degraded: false,
              summary: "describe 需要 tool 参数",
              raw: {},
            };
          }
          try {
            const v = await invoke("pipeline_catalog", args, {
              targetTool: toolName,
            });
            return fromVerdict(v, "pipeline_catalog");
          } catch (error) {
            return degradedResult("pipeline_catalog", errorMessage(error));
          }
        }
        // action === "call"
        if (toolName === "") {
          return {
            ok: false,
            success: false,
            tool: "pipeline",
            status: "bad_request",
            degraded: false,
            summary: "call 需要非空 tool 参数",
            raw: {},
          };
        }
        if (!APP_AGENT_ALLOWED_PIPELINE_TOOLS.has(toolName)) {
          const reason = APP_AGENT_EXCLUDED_PIPELINE_TOOLS.includes(toolName)
            ? `已显式排除：${toolName}`
            : `${toolName} 不在 AppAgent 流水线白名单内`;
          return {
            ok: false,
            success: false,
            tool: "pipeline",
            status: "rejected",
            degraded: false,
            summary: `拒绝调用 ${toolName}（${reason}）`,
            raw: { rejected_tool: toolName },
          };
        }
        try {
          if (toolName === "load_skill") {
            return await executeLocalLoadSkill(args.params ?? {});
          }
          const cleanParams: Record<string, unknown> = { ...args.params };
          let extra: Partial<
            Pick<RunVerifyToolInput, "targetTool" | "paramsFile" | "unattended" | "userMessageId">
          > = { targetTool: toolName };
          if (toolName === "decide_design_direction") {
            delete cleanParams.user_message_id;
            delete cleanParams.interaction_mode;
            delete cleanParams.interactionMode;
            const directionId =
              typeof cleanParams.direction_id === "string" ? cleanParams.direction_id.trim() : "";
            const mode =
              args.interactionMode ?? (directionId !== "" ? "human_in_loop" : "unattended");
            if (mode === "unattended") {
              extra = { ...extra, unattended: true };
            } else {
              // 非废弃异步读会话事件，取最后一条真实 user/message 的 seq 作锚点（模型不可伪造）。
              let anchor: number | undefined;
              if (exec?.agent?.session !== undefined) {
                const events = await exec.agent.session.readEvents();
                for (let i = events.length - 1; i >= 0; i--) {
                  const item = events[i];
                  if (item?.type === "user/message" && typeof item.seq === "number") {
                    anchor = item.seq;
                    break;
                  }
                }
              }
              if (anchor === undefined) {
                return {
                  ok: false,
                  success: false,
                  tool: "pipeline",
                  status: "rejected",
                  degraded: false,
                  summary:
                    "human_in_loop 方向决策缺少本会话真实 user/message 锚点（拒绝伪造 decided_by=user）：请在收到用户明确选择后调用，或显式传 interactionMode='unattended' 走确定性自动策略",
                  raw: {},
                };
              }
              extra = { ...extra, unattended: false, userMessageId: anchor };
            }
          }
          return await withTempJson(
            cleanParams,
            "params.json",
            async (paramsFile) => {
              const v = await invoke(
                "pipeline",
                args,
                { ...extra, paramsFile },
              );
              return fromVerdict(v, `pipeline:${toolName}`);
            },
          );
        } catch (error) {
          return degradedResult("pipeline", errorMessage(error));
        }
      },
    }),
  );

  ctx.tools.register(
    defineTool({
      name: "alioth_openspec_status",
      description:
        "桥接 Meta 原生 OpenSpecStatusTool（在目标目录调用 openspec status/validate）。fail-closed：result.success=false 或 validation 以 INVALID / spawn error / timeout 开头时 ok=false。",
      parameters: {
        rootDir: {
          type: "string",
          description: "可选待检查项目根目录（默认解析后的桥工作区根）",
        },
        validate: {
          type: "boolean",
          description: "是否执行 openspec validate（默认 true）",
        },
        metaRoot: {
          type: "string",
          description:
            "可选桥工作区根覆盖（默认使用 dsh Pre-Proc 所属工作根，与 alioth_app_write / 验证工具一致）",
        },
      },
      output: {
        schema: modelOutput(),
        render: (_args, v) => [
          {
            type: "text" as const,
            text: `${v.tool} ok=${v.ok} status=${v.status} — ${v.summary}`,
          },
        ],
      },
      async execute(args) {
        const workspace = resolveBridgeWorkspace(
          args.metaRoot,
          options.workspaceRoot,
        );
        const rootDir = args.rootDir?.trim()
          ? path.resolve(args.rootDir)
          : workspace;
        const validate = args.validate ?? true;
        try {
          return await withTempJson(
            { validate },
            "params.json",
            async (paramsFile) => {
              const v = await invoke(
                "openspec_status",
                { ...args, metaRoot: args.metaRoot },
                { paramsFile },
                rootDir,
              );
              const validation =
                typeof v.data.validation === "string"
                  ? v.data.validation.trim()
                  : "";
              const failClosed = /^(INVALID|spawn error|timeout)/i.test(
                validation,
              );
              const ok = v.ok && !failClosed;
              return {
                ok,
                success: v.success,
                tool: v.tool || "openspec_status",
                status:
                  typeof v.data.status === "string"
                    ? v.data.status
                    : failClosed
                      ? "invalid"
                      : "",
                degraded: v.bridgeDegraded,
                summary:
                  v.error ??
                  (failClosed
                    ? `openspec_status validation failed: ${validation}`
                    : v.ok
                      ? "openspec status ok"
                      : `openspec_status failed (success=${String(v.success)})`),
                raw: JSON.parse(JSON.stringify(v.data)) as Record<string, BridgeJson>,
              };
            },
          );
        } catch (error) {
          return degradedResult("openspec_status", errorMessage(error));
        }
      },
    }),
  );

  ctx.tools.register(
    defineTool({
      name: "alioth_debug_trace",
      description:
        "桥接 Meta 真实 CDP 调试工具序列（debug_session，仅在步骤声明 debug_* 时由守卫放行）。code 会以完整 Node 权限在 Pre-Proc/<namespace>/.debug/<id>.mjs 落盘并执行（非沙箱代码执行，不可用来绕过 write/edit 面），自动前置 debug_start（script/runtime=node）并保证末尾 debug_stop；steps 仅允许 debug_breakpoint/debug_resume/debug_stack/debug_eval/debug_stop。metaRoot 仅限部署工作区根。结束时清理脚本与调试进程，ok=true 要求全部步骤成功且 cleaned_up=true。",
      parameters: {
        code: {
          type: "string",
          required: true,
          description:
            '待调试的 JS 脚本源码（ESM .mjs 模块作用域：用 import 而非 CommonJS require；默认 --inspect 非暂停启动，脚本内需用定时器等保持存活以便命中断点）',
        },
        steps: {
          type: "array",
          required: true,
        description:
          '顺序调试步骤列表（自动前置 debug_start、末尾补 debug_stop；params.session 省略时桥自动填当前会话 id）。脚本以非暂停模式启动，代码请用 setInterval 反复调用目标函数保持存活（例如函数内计算 + setInterval(() => target(), 120)），随后在函数体行下断点由周期执行命中。debug_breakpoint 的 line 为 0-based 行号（源码第 N 行填 N-1），file 省略或 "$SCRIPT" 自动填本次脚本名；wait_paused 超参为 timeout_ms（兼容 camelCase timeoutMs）。典型顺序：debug_breakpoint → wait_paused → debug_stack（读当前帧局部变量 locals）→ debug_resume。注意 debug_eval 走全局 Runtime.evaluate 只读全局变量/globalThis',
          items: {
            type: "object",
            additionalProperties: true,
            properties: {
              tool: {
                type: "string",
                required: true,
                description:
                  "debug_breakpoint | wait_paused | debug_resume | debug_stack | debug_eval | debug_stop",
              },
              params: {
                type: "object",
                additionalProperties: true,
                description:
                  '工具参数（session 可省略自动注入，"$SESSION" 亦自动替换）；debug_breakpoint 的 file 省略或 "$SCRIPT" 时自动指向本次临时脚本',
              },
            },
          },
        },
        metaRoot: {
          type: "string",
          description:
            "可选桥工作区根覆盖（默认使用 dsh Pre-Proc 所属工作根，与 alioth_app_write / 验证工具一致）",
        },
        namespace: {
          type: "string",
          description: "可选 namespace（默认 Default）",
        },
        app: { type: "string", description: "可选 app code（默认 app）" },
      },
      output: {
        schema: modelOutput(),
        render: (_args, v) => [
          {
            type: "text" as const,
            text: `${v.tool} ok=${v.ok} status=${v.status} — ${v.summary}`,
          },
        ],
      },
      async execute(args) {
        const ns = typeof args.namespace === "string" && args.namespace.trim() !== ""
          ? args.namespace.trim()
          : "Default";
        if (!/^[A-Z][a-zA-Z0-9-]*$/.test(ns)) {
          return {
            ok: false,
            success: false,
            tool: "debug_session",
            status: "bad_request",
            degraded: false,
            summary: `非法 namespace（须匹配 ^[A-Z][a-zA-Z0-9-]*$，禁止路径分隔符/穿越）：${ns}`,
            raw: {},
          };
        }
        if (
          options.workspaceRoot !== undefined &&
          typeof args.metaRoot === "string" &&
          args.metaRoot.trim() !== "" &&
          path.resolve(args.metaRoot) !== path.resolve(options.workspaceRoot)
        ) {
          return {
            ok: false,
            success: false,
            tool: "debug_session",
            status: "bad_request",
            degraded: false,
            summary: `metaRoot 仅限部署工作区根 ${path.resolve(options.workspaceRoot)}，拒绝重定向到：${args.metaRoot}`,
            raw: {},
          };
        }
        const workspace = resolveBridgeWorkspace(
          args.metaRoot,
          options.workspaceRoot,
        );
        const steps = args.steps as Array<{
          tool: string;
          params?: Record<string, unknown> | undefined;
        }>;
        for (const step of steps) {
          if (!DEBUG_STEP_TOOLS.has(step.tool)) {
            return {
              ok: false,
              success: false,
              tool: "debug_session",
              status: "bad_request",
              degraded: false,
              summary: `不支持的调试步骤工具：${step.tool}`,
              raw: { step_tool: step.tool },
            };
          }
        }
        const id = `${Date.now().toString(36)}-${randomUUID().slice(0, 8)}`;
        const scriptRel = `Pre-Proc/${ns}/.debug/${id}.mjs`;
        const scriptAbs = path.join(workspace, scriptRel);
        try {
          mkdirSync(path.dirname(scriptAbs), { recursive: true });
          writeFileSync(scriptAbs, args.code, "utf8");
          const scriptFileName = path.basename(scriptRel);
          const bodySteps = steps
            .filter(
              (step) =>
                step.tool !== "debug_start" && step.tool !== "debug_stop",
            )
            .map((step) => {
              const params = { ...step.params };
              if (
                step.tool === "wait_paused" &&
                typeof params.timeoutMs === "number" &&
                params.timeout_ms === undefined
              ) {
                params.timeout_ms = params.timeoutMs;
              }
              if (
                step.tool === "debug_breakpoint" &&
                (params.file === undefined || params.file === "$SCRIPT")
              ) {
                params.file = scriptFileName;
              }
              return { tool: step.tool, params };
            });
          const sessionSteps = [
            {
              tool: "debug_start",
              params: { script: scriptRel, runtime: "node" },
            },
            ...bodySteps,
            { tool: "debug_stop", params: {} },
          ];
          try {
            return await withTempJson(
              sessionSteps,
              "steps.json",
              async (stepsFile) => {
                const v = await invoke(
                  "debug_session",
                  { ...args, namespace: ns, metaRoot: workspace },
                  { stepsFile },
                );
                const rawSteps = Array.isArray(v.data.steps)
                  ? (v.data.steps as Array<Record<string, unknown>>)
                  : null;
                const allStepsOk =
                  rawSteps === null
                    ? v.success
                    : rawSteps.every((step) => step.success === true);
                const cleanedUp = v.data.cleaned_up === true;
                const ok = v.ok && allStepsOk && cleanedUp;
                const failedSteps =
                  rawSteps === null
                    ? []
                    : rawSteps
                        .filter((step) => step.success !== true)
                        .map((step) => String(step.tool ?? "unknown"));
                return {
                  ok,
                  success: v.success,
                  tool: v.tool || "debug_session",
                  status:
                    typeof v.data.status === "string"
                      ? v.data.status
                      : ok
                        ? "ok"
                        : "failed",
                  degraded: v.bridgeDegraded,
                  summary:
                    v.error ??
                    (ok
                      ? `debug_session ok (${sessionSteps.length} steps)`
                      : failedSteps.length > 0
                        ? `debug_session failed steps: ${failedSteps.join(", ")}`
                        : `debug_session failed (success=${String(v.success)}, cleaned_up=${String(v.data.cleaned_up)})`),
                  raw: JSON.parse(JSON.stringify(v.data)) as Record<string, BridgeJson>,
                };
              },
            );
          } catch (error) {
            return degradedResult("debug_session", errorMessage(error));
          }
        } finally {
          await rm(scriptAbs, { force: true });
          // Remove the .debug dir only when empty; never delete caller files.
          await rmdir(path.dirname(scriptAbs)).catch(() => {});
        }
      },
    }),
  );
}
