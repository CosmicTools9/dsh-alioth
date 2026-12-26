/**
 * 会话 → 运行范围（scope）解析。
 *
 * 【设计事实】默认 run state 以 `{namespace, app}` 为键落在
 * `<workflowRoot>/{ns}/{app}/run-state.json`；非默认 adapter 或不同 module/block/service
 * 主体按 `runMetaFor` 落到同目录 `run-state.<scope>.json`，**不按 session 键**。因此解析两步：
 *
 * 1. 从 `session/event` 观察本会话最近一次 `alioth_workflow_*` 调用的参数
 *    （`namespace` / `app` / `adapter` / `context`），缓存 `sessionId → ScopeKey`；
 * 2. 用 `loadAdapter(modelDir, adapterFile)` + `deriveTemplateVariables`（与 workflow
 *    同一变量派生函数）+ `runMetaFor`（与 workflow 同一 meta）`loadRun` 现取当前 step。
 *
 * 本会话没有任何 workflow 调用记录 → `null`（= 未知范围）：调用点按契约 §3 显式降级
 * （放行 + 留痕），**绝不猜 ns**。范围已知但 run state / adapter 读不出来时，namespace
 * 仍然可信，故返回「无当前步骤」的范围（`stepId: null`：跳过工具面与 plan 判定，
 * 沙箱仍生效）并留一条降级证据——降级不得只活在日志里。
 * @module @dsh-alioth/guard-alioth/scope
 */

import {
  currentStep,
  deriveTemplateVariables,
  loadAdapter,
  loadRun,
  runMetaFor,
  type StepPhase,
} from "@dsh-alioth/skill-alioth";
import { declaredToolSurface } from "./surface.ts";

/** 运行范围键（run state 的键 + 可选 adapter/context 维度）。 */
export interface ScopeKey {
  readonly namespace: string;
  readonly app: string;
  readonly adapter?: string;
  readonly context?: Record<string, string>;
}

/**
 * 当前生效范围。`stepId: null` 表示运行已结束或步骤不可读——调用点据此跳过
 * 「当前步骤存在时」才成立的判定，而不是把空允许清单误解为「全部禁止」。
 */
export interface ActiveScope {
  readonly namespace: string;
  readonly app: string;
  readonly phase: StepPhase;
  readonly allowedTools: readonly string[];
  readonly planWriteGlobs: readonly string[];
  readonly stepId: string | null;
}

/** 触发范围刷新的元工具（都带 `{namespace, app}` 参数）。 */
export const WORKFLOW_SCOPE_TOOLS: readonly string[] = [
  "alioth_workflow_step",
  "alioth_workflow_complete",
];

const SAFE_ADAPTER_FILE_RE = /^[a-zA-Z0-9][a-zA-Z0-9-]*\.yaml$/;

function safeAdapterFile(raw: string | undefined, fallback: string): string {
  const base = raw?.trim();
  const normalized =
    base === undefined || base === ""
      ? fallback.endsWith(".yaml")
        ? fallback
        : `${fallback}.yaml`
      : base.endsWith(".yaml")
        ? base
        : `${base}.yaml`;
  return SAFE_ADAPTER_FILE_RE.test(normalized)
    ? normalized
    : fallback.endsWith(".yaml")
      ? fallback
      : `${fallback}.yaml`;
}

/** 解析器的外部依赖（IO 与留痕都在边界上）。 */
export interface ScopeDeps {
  /** 模型快照目录（`ctx.aliothEnv.ready().modelDir`）。 */
  readonly modelDir: () => Promise<string>;
  /** run state 根（`<dataRoot>/workflows`）。 */
  readonly workflowRoot: () => string;
  /** 适配器文件名（`skill-adapters/` 下）——会话未指定 adapter 时的默认值。 */
  readonly adapter: string;
  /** Pre-Proc 根（模板变量 flow-plan 派生用；缺席时仅不读 flow-plan，其余行为不变）。 */
  readonly preProcRoot?: () => string;
  /** 范围已解析但步骤不可读时的显式降级留痕。 */
  readonly onDegrade: (
    sessionId: string,
    key: ScopeKey,
    reason: string,
  ) => void;
}

function resolveTemplate(
  template: string,
  variables: Readonly<Record<string, string>>,
): string {
  return template.replace(
    /\{(\w+)\}/g,
    (match, key: string) => variables[key] ?? match,
  );
}

/**
 * 会话范围解析器：会话键缓存 + 步骤快照缓存。
 * 观察面（workflow 元工具调用、每步 pre-step）异步刷新快照，判定面同步读缓存；
 * 无快照但键已知 → 保守范围（`stepId: null`）。
 */
export class RunScopeResolver {
  private readonly keys = new Map<string, ScopeKey>();
  private readonly snapshots = new Map<string, ActiveScope>();
  private readonly deps: ScopeDeps;

  constructor(deps: ScopeDeps) {
    this.deps = deps;
  }

  /**
   * 登记一次工具调用；只有 workflow 元工具携带 `{namespace, app}` 时更新缓存。
   * `adapter` 仅接受扁平 `<name>.yaml`（防路径穿越）；非法 adapter 忽略不污染范围键。
   */
  observeCall(sessionId: string, tool: string, args: unknown): void {
    if (
      !WORKFLOW_SCOPE_TOOLS.includes(tool) ||
      typeof args !== "object" ||
      args === null
    ) {
      return;
    }
    const record = args as Record<string, unknown>;
    const namespace = record.namespace;
    const app = record.app;
    if (
      typeof namespace !== "string" ||
      typeof app !== "string" ||
      namespace === "" ||
      app === ""
    ) {
      return;
    }
    const defaultFile = safeAdapterFile(undefined, this.deps.adapter);
    const adapterFile = safeAdapterFile(
      typeof record.adapter === "string" ? record.adapter : undefined,
      defaultFile,
    );
    const context: Record<string, string> = {};
    if (
      typeof record.context === "object" &&
      record.context !== null &&
      !Array.isArray(record.context)
    ) {
      for (const [k, v] of Object.entries(
        record.context as Record<string, unknown>,
      )) {
        if (typeof v === "string" && v.trim() !== "") context[k] = v;
      }
    }
    this.keys.set(sessionId, {
      namespace,
      app,
      adapter: adapterFile,
      ...(Object.keys(context).length > 0 ? { context } : {}),
    });
  }

  /** 缓存的会话范围键（无 workflow 调用记录 → `null`）。 */
  sessionScope(sessionId: string): ScopeKey | null {
    return this.keys.get(sessionId) ?? null;
  }

  /** 同步判定用的当前快照：键未知 → `null`；键已知无快照 → 保守范围。 */
  cachedScope(sessionId: string): ActiveScope | null {
    const key = this.keys.get(sessionId);
    if (key === undefined) return null;
    return (
      this.snapshots.get(sessionId) ?? {
        namespace: key.namespace,
        app: key.app,
        phase: "apply",
        allowedTools: [],
        planWriteGlobs: [],
        stepId: null,
      }
    );
  }

  /** 异步刷新快照（观察面调用；读盘失败由 activeScope 自行留痕并返回保守范围）。 */
  async refresh(sessionId: string): Promise<void> {
    const scope = await this.activeScope(sessionId);
    if (scope !== null) this.snapshots.set(sessionId, scope);
  }

  /**
   * 现取当前范围：读 adapter + 派生变量 + run state（与 workflow 同一 meta/变量口径），
   * 派生 phase、工具面与 plan 写面。步骤不可读 → `stepId: null` + 降级留痕。
   */
  async activeScope(sessionId: string): Promise<ActiveScope | null> {
    const key = this.keys.get(sessionId);
    if (key === undefined) {
      return null;
    }
    try {
      const defaultFile = safeAdapterFile(undefined, this.deps.adapter);
      const adapterFile = safeAdapterFile(key.adapter, defaultFile);
      const adapter = await loadAdapter(
        await this.deps.modelDir(),
        adapterFile,
      );
      const derived = await deriveTemplateVariables({
        adapter,
        preProcRoot: this.deps.preProcRoot?.() ?? "",
        namespace: key.namespace,
        app: key.app,
        ...(key.context === undefined ? {} : { context: key.context }),
      });
      const variables = derived.variables;
      const meta = runMetaFor(
        key.namespace,
        key.app,
        adapterFile,
        variables,
        defaultFile,
      );
      const run = await loadRun(this.deps.workflowRoot(), meta, adapter);
      const current = currentStep(run);
      if (current === undefined) {
        return {
          namespace: key.namespace,
          app: key.app,
          phase: "apply",
          allowedTools: [],
          planWriteGlobs: [],
          stepId: null,
        };
      }
      const outputGlobs = current.step.gates.flatMap((gate) =>
        gate.outputGlob === undefined
          ? []
          : [resolveTemplate(gate.outputGlob, variables)],
      );
      return {
        namespace: key.namespace,
        app: key.app,
        phase: current.step.phase,
        allowedTools: declaredToolSurface(adapter, current.step),
        planWriteGlobs: current.step.phase === "plan" ? outputGlobs : [],
        stepId: current.step.id,
      };
    } catch (error) {
      this.deps.onDegrade(
        sessionId,
        key,
        `adapter/run state 不可读（${error instanceof Error ? error.message : String(error)}）：` +
          "跳过工具面与 plan 判定，写沙箱仍按已知 namespace 生效",
      );
      return {
        namespace: key.namespace,
        app: key.app,
        phase: "apply",
        allowedTools: [],
        planWriteGlobs: [],
        stepId: null,
      };
    }
  }
}
