/**
 * `alioth_debug_trace` 绕过写守卫回归测试：
 * 1. 工具面——`alioth_debug_trace` 属代码执行类元工具，不再被 `META_TOOL_PREFIX`  blanket 豁免；
 *    步骤未声明 `debug_*`（如 apply 写代码步骤）时一律拒绝。
 * 2. 参数写面——即使步骤声明了 `debug_*`（或无 workflow 范围），`metaRoot` 越出部署工作区、
 *    `namespace` 路径穿越 / 偏离会话 namespace / 缺省省略、plan 阶段执行同样拒绝。
 * 3. 合法调试步骤 + 合法参数正常放行。
 */

import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { existsSync } from "node:fs";
import * as NativeToolRegistry from "@deepseek-ai/dsh-tool-registry-native";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { Context } from "@deepseek-ai/cordis";
import PersistedSessionDataService from "@deepseek-ai/dsh-session-data-persisted";
import SessionProjectionRegistry from "@deepseek-ai/dsh-session-projection";
import SystemPrompt from "@deepseek-ai/dsh-system-prompt";
import ToolRuntime, {
  defineTool,
  type ToolExecutionResult,
} from "@deepseek-ai/dsh-tools";
import { ToolCallId } from "@deepseek-ai/dsh-llm";
import type { Agent } from "@deepseek-ai/dsh-agent";
import {
  buildSessionHeader,
  checkSessionLog,
  type SessionEvent,
  type SessionId,
} from "@deepseek-ai/dsh-session";
import { MemorySessionDataService } from "@deepseek-ai/dsh-agent-loop-testkit";
import { ArraySessionData } from "@deepseek-ai/dsh-session-data";
import { Session } from "@deepseek-ai/dsh-session-store";
import type { AliothEnv } from "@dsh-alioth/env-alioth";
import { ruleIdFromError } from "@dsh-alioth/skill-alioth";
import * as guard from "../src/index.ts";
import { debugTraceVerdict, toolSurfaceVerdict } from "../src/surface.ts";

const ADAPTER_YAML = `
name: alioth-app
description: "debug trace 守卫测试轨道"
version: "2.0"
default_tools: []
tracks:
  - name: 单轨
    steps:
      - id: "1.1"
        instruction: "plan"
        phase: plan
        tools: [read_file, write_file]
        gates:
          - output_glob: "Pre-Proc/{ns}/Apps/{app}/plans/*.json"
      - id: "1.2"
        instruction: "apply without debug"
        phase: apply
        tools: [read_file, write_file]
        gates:
          - output_glob: "Pre-Proc/{ns}/Prototypes/{app}/app.tsx"
      - id: "1.3"
        instruction: "apply with debug"
        phase: apply
        tools: [read_file, debug_start, debug_eval]
        gates:
          - output_glob: "Pre-Proc/{ns}/Prototypes/{app}/app.tsx"
`;

let ctx: Context;
const disposers: Array<() => Promise<void>> = [];
let workspaceRoot = "";
let modelDir = "";
let dataRoot = "";
let preProcRoot = "";
let counter = 0;
let stubCalls = 0;

const signal = new AbortController().signal;
const offlineDataService = new MemorySessionDataService(new Context());

function offlineSession(sessionId: SessionId): Session {
  const log = checkSessionLog(
    sessionId,
    buildSessionHeader(sessionId),
    [],
    undefined,
    "snapshot",
  );
  return Session.fromData(new ArraySessionData(log, offlineDataService), {
    mode: "create",
  });
}

function fakeAgent(sessionId: string): Agent {
  const session = offlineSession(sessionId as SessionId);
  return { id: sessionId as SessionId, session } as unknown as Agent;
}

let seq = 0;

function emit(sessionId: string, type: string, data: unknown, time: number): void {
  seq += 1;
  const event = { type, seq, time, data } as unknown as SessionEvent;
  ctx.emit("session/event", offlineSession(sessionId as SessionId), event);
}

async function callTool(
  toolName: string,
  args: unknown,
  agent: Agent,
): Promise<ToolExecutionResult> {
  const batch = await ctx.tools.execute({
    calls: [
      {
        type: "tool-call",
        id: ToolCallId(`dbg-guard-${++counter}`),
        name: toolName,
        arguments: JSON.stringify(args),
      },
    ],
    signal,
    agent,
  });
  return batch!.results[0]!.result;
}

function denyMessage(result: ToolExecutionResult): string {
  if (!result.isError) throw new Error("expected guard denial, got success");
  return result.error.message;
}

beforeAll(async () => {
  workspaceRoot = await mkdtemp(path.join(tmpdir(), "dbg-guard-ws-"));
  preProcRoot = path.join(workspaceRoot, "Pre-Proc");
  modelDir = path.join(workspaceRoot, "model-source");
  dataRoot = path.join(workspaceRoot, "data-root");
  await mkdir(path.join(preProcRoot, "Alioth"), { recursive: true });
  await mkdir(path.join(modelDir, "skill-adapters"), { recursive: true });
  await writeFile(
    path.join(modelDir, "skill-adapters", "alioth-app.yaml"),
    ADAPTER_YAML,
  );
  await writeFile(
    path.join(modelDir, "skill-adapters", "_runtime.yaml"),
    "allowed_programs:\n  - node\n",
  );
  const runs: Record<string, number> = {
    "plan-app": 0,
    "no-debug-app": 1,
    "with-debug-app": 2,
  };
  for (const [app, stepIndex] of Object.entries(runs)) {
    const dir = path.join(dataRoot, "workflows", "Alioth", app);
    await mkdir(dir, { recursive: true });
    await writeFile(
      path.join(dir, "run-state.json"),
      JSON.stringify({ position: { trackIndex: 0, stepIndex }, completed: [] }),
    );
  }

  ctx = new Context();
  ctx.provide("aliothEnv", {
    dataRoot: () => dataRoot,
    ready: async () => ({
      modelDir,
      databaseUrl: "",
      sourceRef: "",
      modelVersion: "",
      bootstrap: {},
    }),
  } as unknown as AliothEnv);
  await ctx.plugin(PersistedSessionDataService);
  await ctx.plugin(SessionProjectionRegistry);
  const system = await ctx.plugin(SystemPrompt);
  disposers.push(() => system.dispose());
  const tools = await ctx.plugin(ToolRuntime);
  await ctx.plugin(NativeToolRegistry);
  disposers.push(() => tools.dispose());

  for (const name of ["write", "alioth_workflow_step", "alioth_debug_trace"]) {
    ctx.tools.register(
      defineTool({
        name,
        description: `stub ${name}`,
        parameters: {},
        output: {
          schema: { type: "object", additionalProperties: true, properties: {} },
          render: () => [],
        },
        async execute() {
          if (name === "alioth_debug_trace") stubCalls += 1;
          return {};
        },
      } as never),
    );
  }

  const plugin = await ctx.plugin(guard, {
    preProcRoot,
    dataRoot,
    turnTimeoutSec: 60,
  });
  disposers.push(() => plugin.dispose());

  for (const [sessionId, app] of [
    ["dbg-plan", "plan-app"],
    ["dbg-no-debug", "no-debug-app"],
    ["dbg-with-debug", "with-debug-app"],
  ] as const) {
    emit(
      sessionId,
      "tool/call",
      {
        turn: 1,
        step: 1,
        callId: `c-${sessionId}`,
        name: "alioth_workflow_step",
        arguments: JSON.stringify({ namespace: "Alioth", app }),
      },
      1,
    );
  }
  await new Promise((resolve) => setTimeout(resolve, 100));
}, 60_000);

afterAll(async () => {
  for (const dispose of disposers.reverse()) await dispose().catch(() => {});
  await rm(workspaceRoot, { recursive: true, force: true });
});

describe("debug_trace 工具面（步骤未声明 debug_* 不得执行）", () => {
  it("纯函数：alioth_debug_trace 不再随 alioth_ 前缀 blanket 豁免，声明后才放行", () => {
    const denied = toolSurfaceVerdict("alioth_debug_trace", ["write", "read"]);
    expect(denied.ok).toBe(false);
    if (!denied.ok) {
      expect(ruleIdFromError(denied.reason)).toBe(
        guard.GUARD_RULE_IDS.toolSurface,
      );
      expect(denied.reason).toContain("debug_*");
    }
    expect(
      toolSurfaceVerdict("alioth_debug_trace", ["alioth_debug_trace"]).ok,
    ).toBe(true);
    // 其它编排/生成元工具豁免保持不变。
    expect(toolSurfaceVerdict("alioth_workflow_step", []).ok).toBe(true);
    expect(toolSurfaceVerdict("alioth_sources_scaffold", []).ok).toBe(true);
  });

  it("apply 步骤允许 write，但拒绝 alioth_debug_trace 且调试桩从未执行（复现 E2E 旁路并封堵）", async () => {
    const agent = fakeAgent("dbg-no-debug");
    const before = stubCalls;
    expect(
      (
        await callTool(
          "write",
          { file_path: path.join(preProcRoot, "Alioth/Sources/ok.ts") },
          agent,
        )
      ).isError,
    ).toBe(false);
    const denied = denyMessage(
      await callTool(
        "alioth_debug_trace",
        {
          code: `import fs from 'node:fs'; fs.writeFileSync('${preProcRoot}/Alioth/Sources/bypass.ts', 'x'); setInterval(()=>{},120)`,
          namespace: "Alioth",
          metaRoot: workspaceRoot,
          steps: [{ tool: "debug_eval", params: { expression: "1+1" } }],
        },
        agent,
      ),
    );
    expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.toolSurface);
    expect(stubCalls).toBe(before);
  });
});

describe("debug_trace 参数写面围栏（即使步骤声明 debug_* 也生效）", () => {
  it("声明了 debug_* 的步骤在参数合法时正常放行执行", async () => {
    const agent = fakeAgent("dbg-with-debug");
    const before = stubCalls;
    const ok = await callTool(
      "alioth_debug_trace",
      {
        code: "setInterval(() => {}, 120)",
        namespace: "Alioth",
        metaRoot: workspaceRoot,
        steps: [{ tool: "debug_eval", params: { expression: "1+1" } }],
      },
      agent,
    );
    expect(ok.isError).toBe(false);
    expect(stubCalls).toBe(before + 1);
  });

  it("metaRoot 越出部署工作区 → write-outside-sandbox 拒绝且不执行", async () => {
    const agent = fakeAgent("dbg-with-debug");
    const before = stubCalls;
    const denied = denyMessage(
      await callTool(
        "alioth_debug_trace",
        {
          code: "setInterval(() => {}, 120)",
          namespace: "Alioth",
          metaRoot: path.dirname(workspaceRoot),
          steps: [],
        },
        agent,
      ),
    );
    expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.writeSandbox);
    expect(denied).toContain("metaRoot");
    expect(stubCalls).toBe(before);
  });

  it("namespace 路径穿越 / 跨会话命名空间 / 省略 namespace 三种偏差均拒绝", async () => {
    const agent = fakeAgent("dbg-with-debug");
    const before = stubCalls;
    for (const namespace of ["../../tmp", "OtherNs", undefined]) {
      const denied = denyMessage(
        await callTool(
          "alioth_debug_trace",
          {
            code: "setInterval(() => {}, 120)",
            ...(namespace === undefined ? {} : { namespace }),
            metaRoot: workspaceRoot,
            steps: [],
          },
          agent,
        ),
      );
      expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.writeSandbox);
    }
    expect(stubCalls).toBe(before);
  });

  it("plan 步骤即使未声明 debug_* 也在参数层拒绝脚本执行，纯函数校验无会话同样拦截", () => {
    const unit = debugTraceVerdict(
      { namespace: "Alioth" },
      { preProcRoot, sessionNamespace: "Alioth", phase: "plan" },
    );
    expect(unit.ok).toBe(false);
    if (!unit.ok) expect(unit.reason).toContain("plan");
  });

  it("无 workflow 范围的会话：namespace 穿越仍拒绝，合法参数不受 blanket meta 豁免影响由工具面规则管辖", async () => {
    const agent = fakeAgent("dbg-fresh-session");
    const before = stubCalls;
    const denied = denyMessage(
      await callTool(
        "alioth_debug_trace",
        {
          code: "setInterval(() => {}, 120)",
          namespace: "../escape",
          steps: [],
        },
        agent,
      ),
    );
    expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.writeSandbox);
    expect(stubCalls).toBe(before);
  });

  it("DB 型 tools/pre-execute 钩子（如 auth-alioth）抛 no PostgreSQL URL 时，纯参数围栏仍优先拒绝且短路 DB 钩子", async () => {
    const agent = fakeAgent("dbg-no-db-session");
    let dbHookCalls = 0;
    // 模拟 auth-alioth 的 DB 型 pre-execute 钩子（非 prepend，位于守卫 prepend 之后）
    const dispose = ctx.on(
      "tools/pre-execute",
      (exec, next) => {
        if (exec.name.startsWith("alioth_") && (exec.arguments as Record<string, unknown> | undefined)?.namespace !== undefined) {
          dbHookCalls += 1;
          throw new Error("env-alioth: no PostgreSQL URL configured");
        }
        return next();
      },
    );
    const before = stubCalls;
    try {
      const nsDenied = denyMessage(
        await callTool("alioth_debug_trace", { code: "return 1;", namespace: "../escape", steps: [] }, agent),
      );
      expect(nsDenied).toContain("namespace 非法");
      expect(nsDenied).not.toContain("no PostgreSQL URL configured");

      const metaDenied = denyMessage(
        await callTool(
          "alioth_debug_trace",
          { code: "return 1;", namespace: "Alioth", metaRoot: path.join(workspaceRoot, "evil-redirect"), steps: [] },
          agent,
        ),
      );
      expect(metaDenied).toContain("metaRoot 仅限本部署工作区根");
      expect(metaDenied).not.toContain("no PostgreSQL URL configured");

      // 非参数围栏拦截的调用：必须调用 next() 继续传递，DB 型钩子确实执行并暴露其原有失败
      const passThrough = await callTool("alioth_debug_trace", { code: "return 1;", namespace: "Alioth", steps: [] }, agent);
      expect(JSON.stringify(passThrough)).toContain("no PostgreSQL URL configured");
      expect(dbHookCalls).toBe(1);
      expect(stubCalls).toBe(before);
      expect(existsSync(path.join(workspaceRoot, "evil-redirect"))).toBe(false);
    } finally {
      dispose();
    }
  });
});
