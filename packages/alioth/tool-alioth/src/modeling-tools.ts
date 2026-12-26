/**
 * Model-facing bridges to Meta AppAgent high-value modeling tools
 * (`analyze_ontology` / `compose_app` / `generate_service_api`) via the single
 * Rust `app_agent_verify_bridge` binary — zero logic duplication, honest `ok`.
 */

import { mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { Context } from "@deepseek-ai/cordis";
import { defineTool } from "@deepseek-ai/dsh-tools";
import { runVerifyBridge, type RunVerifyToolInput } from "./verify-bridge.ts";

type BridgeToolKind =
  "analyze_ontology" | "compose_app" | "generate_service_api";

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

function present(titlePrefix: string) {
  return (args: { namespace: string; app: string }) => ({
    card: "generic" as const,
    title: `${titlePrefix} ${args.namespace}/${args.app}`,
    kind: "other" as const,
    rawInput: args as unknown as Record<string, unknown>,
  });
}

export function registerModelingBridgeTools(
  ctx: Context,
  workspaceRoot: string,
  options: {
    readonly verifyBridgeBin?: string | undefined;
    readonly verifyMetaRoot?: string | undefined;
    readonly databaseUrl?: string | undefined;
  },
): void {
  const bridgeDatabaseUrl = options.databaseUrl ?? process.env.ALIOTH_DATABASE_URL;
  const runOpts = {
    ...(options.verifyBridgeBin ? { binPath: options.verifyBridgeBin } : {}),
    ...(options.verifyMetaRoot ? { metaRoot: options.verifyMetaRoot } : {}),
    ...(bridgeDatabaseUrl !== undefined ? { databaseUrl: bridgeDatabaseUrl } : {}),
  };

  const invoke = async (
    tool: BridgeToolKind,
    input: Omit<RunVerifyToolInput, "tool">,
  ) => {
    const v = await runVerifyBridge(workspaceRoot, { tool, ...input }, runOpts);
    const status = typeof v.data.status === "string" ? v.data.status : "";
    return {
      ok: v.ok,
      success: v.success,
      tool: v.tool,
      status,
      degraded: v.bridgeDegraded,
      summary:
        v.error ??
        (v.ok
          ? `${tool} succeeded`
          : `${tool} failed (success=${String(v.success)})`),
      raw: JSON.parse(JSON.stringify(v.data)),
    };
  };

  ctx.tools.register(
    defineTool({
      name: "alioth_analyze_ontology",
      description:
        "桥接 Meta 原生 AnalyzeOntologyTool（用户/需求描述 → 本体规划 → flow-plan.json 落盘）。" +
        "前置：目标 Pre-Proc/{ns}/Apps/{app} 需有已批准需求（默认不绕过 PRD 门禁；可显式传 seedRequirement 经生产 requirements API 播种）。ok=true 才代表真实产出成功。",
      parameters: {
        namespace: { type: "string", required: true },
        app: { type: "string", required: true },
        userDescription: {
          type: "string",
          required: true,
          description: "本体分析的用户/业务需求描述",
        },
        goal: { type: "string", description: "可选会话目标文本" },
        seedRequirement: {
          type: "string",
          description:
            "可选：显式经生产 requirements API 为本应用播种一条已批准需求陈述（不传则要求已存在批准需求，否则工具被 PRD 门禁拒绝）",
        },
        catalogJson: {
          type: "string",
          description:
            "可选离线 PlatformCatalog JSON 文件路径（DB 目录不可达时回退读取该快照）",
        },
        llmResponseFile: {
          type: "string",
          description:
            "可选离线规划 LLM 应答文本 JSON 文件路径（与 llmResponse 互斥；缺省离线桥不调用外部 LLM，会如实报 LLM 调用失败）",
        },
        llmResponse: {
          type: "string",
          description:
            "可选内联本体规划 LLM 应答 JSON 文本（模型直接给出 OntologyPlanning 契约 JSON；工具代写临时文件并清理，无需模型管理临时路径）",
        },
        skipProgramGates: {
          type: "boolean",
          description: "跳过 program 门禁（工具标记 degraded）",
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
        const inline = args.llmResponse?.trim() ?? "";
        if (inline !== "" && (args.llmResponseFile?.trim() ?? "") !== "") {
          return {
            ok: false,
            success: false,
            tool: "analyze_ontology",
            status: "bad_request",
            degraded: false,
            summary: "llmResponse 与 llmResponseFile 互斥，只传一个",
            raw: {},
          };
        }
        if (inline === "") {
          return invoke("analyze_ontology", {
            namespace: args.namespace,
            app: args.app,
            userDescription: args.userDescription,
            ...(args.goal === undefined ? {} : { goal: args.goal }),
            ...(args.seedRequirement === undefined
              ? {}
              : { seedRequirement: args.seedRequirement }),
            ...(args.catalogJson === undefined
              ? {}
              : { catalogJson: args.catalogJson }),
            ...(args.llmResponseFile === undefined
              ? {}
              : { llmResponseFile: args.llmResponseFile }),
            ...(args.skipProgramGates === undefined
              ? {}
              : { skipProgramGates: args.skipProgramGates }),
          });
        }
        const dir = await mkdtemp(path.join(os.tmpdir(), "alioth-ontology-llm-"));
        try {
          const file = path.join(dir, "response.txt");
          await writeFile(file, args.llmResponse ?? "", "utf8");
          return await invoke("analyze_ontology", {
            namespace: args.namespace,
            app: args.app,
            userDescription: args.userDescription,
            llmResponseFile: file,
            ...(args.goal === undefined ? {} : { goal: args.goal }),
            ...(args.seedRequirement === undefined
              ? {}
              : { seedRequirement: args.seedRequirement }),
            ...(args.catalogJson === undefined
              ? {}
              : { catalogJson: args.catalogJson }),
            ...(args.skipProgramGates === undefined
              ? {}
              : { skipProgramGates: args.skipProgramGates }),
          });
        } finally {
          await rm(dir, { recursive: true, force: true });
        }
      },
      presentCall: present("AnalyzeOntology"),
    }),
  );

  ctx.tools.register(
    defineTool({
      name: "alioth_compose_app",
      description:
        "桥接 Meta 原生 ComposeAppTool（读 flow-plan.json → composer 组装 → 写 app.json / extensions 并做产物落盘确认）。" +
        "前置：flow-plan.json 已存在且带当前需求指纹；PRD 门禁与坐标/组装门按原生判据执行，失败返回 ok=false 及原始错误。",
      parameters: {
        namespace: { type: "string", required: true },
        app: { type: "string", required: true },
        seedRequirement: {
          type: "string",
          description: "可选显式播种已批准需求陈述（默认不绕过 PRD 门禁）",
        },
        skipProgramGates: {
          type: "boolean",
          description:
            "跳过 bun prototype build 等 program 门（仅离线/测试环境显式使用）",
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
        return invoke("compose_app", {
          namespace: args.namespace,
          app: args.app,
          ...(args.seedRequirement === undefined
            ? {}
            : { seedRequirement: args.seedRequirement }),
          ...(args.skipProgramGates === undefined
            ? {}
            : { skipProgramGates: args.skipProgramGates }),
        });
      },
      presentCall: present("ComposeApp"),
    }),
  );

  ctx.tools.register(
    defineTool({
      name: "alioth_generate_service_api",
      description:
        "桥接 Meta 原生 GenerateServiceApiTool（读 flow-plan.json / mapped-entities.json 经 service_gen 生成 Service backend crate 并注册）。注意：完整实体生成会写工作区 Gateway/Cargo.toml，需在目标工作区根执行；无映射实体时原生返回 noop 成功。坐标未解析（坐标门）或 PRD 未过一律 ok=false。",
      parameters: {
        namespace: { type: "string", required: true },
        app: { type: "string", required: true },
        seedRequirement: {
          type: "string",
          description: "可选显式播种已批准需求陈述（默认不绕过 PRD 门禁）",
        },
        skipProgramGates: { type: "boolean" },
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
        return invoke("generate_service_api", {
          namespace: args.namespace,
          app: args.app,
          ...(args.seedRequirement === undefined
            ? {}
            : { seedRequirement: args.seedRequirement }),
          ...(args.skipProgramGates === undefined
            ? {}
            : { skipProgramGates: args.skipProgramGates }),
        });
      },
      presentCall: present("GenerateServiceApi"),
    }),
  );
}
