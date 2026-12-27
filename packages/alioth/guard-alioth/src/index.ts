/**
 * `@dsh-alioth/guard-alioth` — AppAgent 执行层守卫插件（Wave 2 / T4）。
 *
 * 把上游 AppAgent 在**工具注册层**做的执行约束落到 harness 的三条缝上：
 *
 * 1. `ctx.tools.guard()`（同步全局层；2026-10-25 起——`tools/pre-execute`
 *    waterfall 在 web profile 的 per-agent preset realm 里派发，宿主面监听
 *    收不到，实测写沙箱静默失效）：
 *    - 工具面强制——调用名必须在当前步骤声明的 harness 工具面内（`enforceToolSurface`）；
 *    - namespace 写沙箱——写类调用的路径必须落在 `Pre-Proc/{ns}/{Sources,Prototypes,Apps,AppAgentTraces}/`；
 *    - plan 写面收窄——plan 步的写入必须命中该步 `output_glob`；
 *    - 读围栏——读类调用的路径必须落在 `Pre-Proc/{ns}/` 或模型源目录内（`readFence`）。
 *    无 ns 可解析（headless / 未选工作区）时**不猜**：放行并留一条显式降级证据。
 * 2. 修复墙（自恢复口径）：`RetryBudget` 记调用/错误签名（调用签名在裁决内、错误签名在
 *    `session/event` 的 tool/result 观察面）。守卫前置只拒绝「连续重复同一调用」（ping-pong）
 *    与「已失败过 N 次的完全相同参数调用」两种特定调用，拒绝结果带 `ALIOTH_GUARD_DENIAL`
 *    结构化 code 不再回喂错误计数；第 2 次 / 第 maxRepeatError 次同错误签名改为在
 *    `agent/pre-step` 注入一次性换方法/汇报阻塞提示。绝不因某工具反复失败而全局锁死
 *    read/write/workflow 等所有工具的下一步（原实现 trim-retry 即拒一切且文案谎称已裁剪）。
 *    同一错误签名在同一工具上达 maxRepeatError 后，该工具进入「防抖动冷却」：参数微调不能绕过，
 *    但任何其它非冷却工具（read/write/grep/alioth_workflow_* 等）一旦放行即自动解除冷却。
 * 3. `agent/pre-step`：闭环证据追问（上限 1 次/turn，与澄清提问/终态汇报互斥）与
 *    turn 预算超限后的下一步阻断（`reject`，原因带规则码前缀）。
 *
 * `session/event` 是唯一的观察面：喂 `ledger`（用量/turn 台账/预算）与 `scope`
 * （本会话最近一次 `alioth_workflow_*` 调用的 `{ns,app}`）。范围与当前步骤每次判定
 * 现读磁盘，绝不使用过期缓存。
 *
 * 服务面 `ctx.aliothGuard`：`whitelistSource()`（门禁程序白名单生效来源：`file` /
 * `code_default` + 可区分原因）、`activeScope(sessionId)`、`usage(sessionId)`、
 * `degradations()`（降级不得只活在日志里）。
 * @module @dsh-alioth/guard-alioth
 */

import path from 'node:path'
import { readFileSync } from 'node:fs'
import { Context } from '@deepseek-ai/cordis'
import z from '@deepseek-ai/schemastery'
import { createUserMessage } from '@deepseek-ai/dsh-llm'
import type { Session } from '@deepseek-ai/dsh-session'
import type { ToolExecution, ToolGuardDenial } from '@deepseek-ai/dsh-tools'
import { MAX_REPEAT_CALL, MAX_REPEAT_ERROR, RetryBudget, ruleIdFromError } from '@dsh-alioth/skill-alioth'
import type { PriceTable, UsageSummary } from '@dsh-alioth/verify-alioth'
import { SessionLedger, type TurnViolation } from './ledger.ts'
import { AccountMeter, type MeteringSink } from './metering.ts'
import { decideClosureNudge, type NudgeDecision } from './nudge.ts'
import { GUARD_RULE_IDS, guardFeedback, type GuardRuleId } from './rules.ts'
import { RunScopeResolver, WORKFLOW_SCOPE_TOOLS, type ActiveScope } from './scope.ts'
import { readFlowPlanAnchor, TASK_ANCHOR_MESSAGE_PREFIX } from './anchor.ts'
import {
  debugTraceVerdict,
  fullAccessVerdict,
  planWriteVerdict,
  readPathsOf,
  readVerdict,
  sandboxVerdict,
  toolSurfaceVerdict,
  writePathOf,
} from './surface.ts'
import { readWhitelistSource, type WhitelistSourceReport } from './whitelist.ts'

// harness 0.1.7 起 `MessageSourceMap` 是「各 producer 在自身模块声明 kind」的合并可扩展联合，
// **没有 catch-all 的 `plugin` kind**（见 dsh-llm/message.ts 的注释）。本插件注入的消息是
// 自己的生产者，故在此声明自有 kind——上游 dsh-tools 的 `tool-registry` 即同一模式。
declare module '@deepseek-ai/dsh-llm' {
  interface MessageSourceMap {
    /** guard-alioth 注入的闭环证据追问（每 turn 至多一次，与澄清提问/终态汇报互斥）。 */
    'alioth-guard': { kind: 'alioth-guard' }
  }
}

export const name = 'guard-alioth'
export const inject = ['aliothEnv', 'tools']

/** 适配器文件名缺省值（与 workflow 插件同一模型分发的 `skill-adapters/` 目录）。 */
export const DEFAULT_ADAPTER = 'alioth-app.yaml'

/** 降级证据表上限（bounded，避免长驻进程无界增长）。 */
const DEGRADATION_LIMIT = 100

/**
 * 内置默认价表（cents / 1K tokens，DeepSeek 官方人民币牌价，缓存未命中口径）：
 * deepseek-chat ¥2/1M 输入、¥8/1M 输出；deepseek-reasoner ¥4/1M、¥16/1M。
 * 部署可用 `priceTable` 文件整体覆盖（给 `{}` 即显式关闭成本口径）。
 */
export const DEFAULT_PRICE_TABLE: PriceTable = {
  'deepseek-chat': { centsPerInK: 0.2, centsPerOutK: 0.8 },
  'deepseek-reasoner': { centsPerInK: 0.4, centsPerOutK: 1.6 },
  'deepseek-v3': { centsPerInK: 0.2, centsPerOutK: 0.8 },
  'deepseek-r1': { centsPerInK: 0.4, centsPerOutK: 1.6 },
}

export interface Config {
  /** Pre-Proc 产物树根；写沙箱的绝对路径按此判定。 */
  readonly preProcRoot: string
  /** 状态根；run state 落在 `<dataRoot>/workflows/{ns}/{app}/run-state.json`。 */
  readonly dataRoot: string
  /** 适配器文件名（`skill-adapters/` 下），与 workflow 插件的部署选择一致。 */
  readonly adapter?: string
  /** 预置 contentRoot（referencePaths 只读参考根；缺省 = dirname(preProcRoot)，与 workflow 一致）。 */
  readonly contentRoot?: string
  /** 工具面强制开关；默认 true。 */
  readonly enforceToolSurface?: boolean
  /** 读围栏开关（读类工具的路径须落在命名空间根或模型源目录内）；默认 true。 */
  readonly readFence?: boolean
  /** 闭环证据追问开关；默认 true。 */
  readonly nudge?: boolean
  /** 压缩完成后在下一步确定性重注磁盘任务锚（goal + core_constraints）；默认 true。 */
  readonly taskAnchorOnCompact?: boolean
  /** 同一调用签名连续重复上限（死循环判定）；默认由 skill-alioth 给出。 */
  readonly maxRepeatCall?: number
  /** 同一错误签名重复上限（第 2 次裁剪重试，第 N 次转人工）。 */
  readonly maxRepeatError?: number
  /** 单 turn 步数上限；缺省不限（部署选择）。 */
  readonly maxStepsPerTurn?: number
  /** 单 turn 墙钟上限（秒）；缺省不限（部署选择）。 */
  readonly turnTimeoutSec?: number
  /** 模型单价表：JSON 文件路径（`{ "<model>": { centsPerInK, centsPerOutK } }`）；缺省 → 成本口径 `unavailable`。 */
  readonly priceTable?: string
  /** 单 turn 估算成本上限（分）；与 `priceTable` 同时给出才生效。 */
  readonly maxTurnCostCents?: number
}

export const Config: z<Config> = z.object({
  preProcRoot: z.string().required(),
  dataRoot: z.string().required(),
  adapter: z.string().default(DEFAULT_ADAPTER),
  contentRoot: z.string(),
  enforceToolSurface: z.boolean().default(true),
  readFence: z.boolean().default(true),
  nudge: z.boolean().default(true),
  taskAnchorOnCompact: z.boolean().default(true),
  maxRepeatCall: z.number(),
  maxRepeatError: z.number(),
  maxStepsPerTurn: z.number(),
  turnTimeoutSec: z.number(),
  priceTable: z.string(),
  maxTurnCostCents: z.number(),
})

/** 一条显式降级证据（`unknown-scope` / 步骤不可读等）。 */
export interface Degradation {
  /** 会话 id；无 agent 的调用为 `null`。 */
  readonly sessionId: string | null
  readonly ruleId: GuardRuleId
  readonly reason: string
  /** Unix epoch 毫秒。 */
  readonly time: number
}

/** `ctx.aliothGuard` 服务面。 */
export interface AliothGuardService {
  /** 门禁程序白名单的生效来源（`file` = 运行时镜像；`code_default` = 回退代码常量 + 可区分原因）。 */
  whitelistSource(): Promise<WhitelistSourceReport>
  /** 现取会话的运行范围；无 workflow 调用记录 → `null`（未知范围）。 */
  activeScope(sessionId: string): Promise<ActiveScope | null>
  /** 会话用量与成本口径（成本不可得时显式 `unavailable`）。 */
  usage(sessionId: string): UsageSummary
  /**
   * 账户计量视图（C2）：会话绑定账户时的计划/当月已落账成本/配额 + 本会话台账。
   * 无账户（headless/未绑定）→ `null`。
   */
  accountUsage(sessionId: string): Promise<AccountUsageView | null>
  /** 已记录的降级证据（有界列表）。 */
  degradations(): readonly Degradation[]
}

/** 账户计量视图（`alioth_usage` 工具与运营面共用）。 */
export interface AccountUsageView {
  readonly account: string
  readonly plan: 'L0' | 'L1'
  /** 当月已落账成本（分）；账本存在无价桶时为 `null`（口径不可得，不以 0 冒充）。 */
  readonly monthlyCostCents: number | null
  /** 部署配置的月度预算（分）；未配置为 `null`（不判上限）。 */
  readonly quotaCents: number | null
  /** 本会话的台账汇总（与 `usage(sessionId)` 同口径）。 */
  readonly session: UsageSummary
}

declare module '@deepseek-ai/cordis' {
  interface Context {
    aliothGuard: AliothGuardService
  }
}

/** 守卫拒绝结果的结构化错误 code：使 `session/event` 观察面 100% 区分「守卫拦截」与「工具真实执行失败」。 */
export const GUARD_DENIAL_CODE = 'ALIOTH_GUARD_DENIAL'

const GUARD_RULE_ID_SET = new Set<string>(Object.values(GUARD_RULE_IDS))
const NAVIGATION_MISS_TOOLS = new Set(['read', 'read_file', 'glob', 'grep', 'search_files', 'ls', 'list_dir'])

function denyWithReason(reason: string, ruleId: string): ToolGuardDenial {
  return { reason, info: { name: 'GuardDenial', code: GUARD_DENIAL_CODE, reason: ruleId } }
}

/** 修复墙特定调用拒绝 → 纠正反馈文本（只拒绝这一条特定调用，不锁死后续其它工具）。 */
function wallFeedback(kind: 'loop' | 'repeat-failed', tool: string, target: string, failures?: number): string {
  if (kind === 'loop') {
    return guardFeedback({
      ruleId: GUARD_RULE_IDS.repairWall,
      repairClass: 'retryable',
      message: `检测到重复调用死循环：${tool} 的同一参数调用已连续重复达到上限（本条重复调用已拦截）`,
      action: '仅本条重复调用被拒：请立即换不同参数或换其它工具（如 read/write/alioth_workflow_step）继续推进，本 turn 不会被锁死',
      evidence: target,
    })
  }
  return guardFeedback({
    ruleId: GUARD_RULE_IDS.repairWall,
    repairClass: 'retryable',
    message: `${tool} 的完全相同参数调用已真实失败 ${String(failures ?? 2)} 次，禁止原样重复发送`,
    action: '本条原样重发被拒：请修改参数或换用其它工具/方法（可先 read/读证据定位根因），其余工具调用不受影响',
    evidence: target,
  })
}

/** 判断一条工具失败结果是否应计入错误签名修复墙（对齐上游豁免 guard 拒绝 / interrupted / navigation_miss）。 */
function shouldCountToolFailure(tool: string, text: string, errorCode: string | undefined, meta: unknown): boolean {
  if (errorCode === GUARD_DENIAL_CODE || errorCode === 'ABORTED' || errorCode === 'ABORTED_BEFORE_DISPATCH') return false
  if (typeof meta === 'object' && meta !== null && (meta as { failure_kind?: unknown }).failure_kind === 'navigation_miss') return false
  if (errorCode === 'ENOENT' && NAVIGATION_MISS_TOOLS.has(tool)) return false
  if (text.startsWith('Error: tool call aborted')) return false
  const ruleId = ruleIdFromError(text)
  // 任何守卫自身策略拒绝（工具面/写沙箱/读围栏/修复墙等）都不是被守卫工具的真实执行缺陷，不喂修复墙。
  if (ruleId !== null && GUARD_RULE_ID_SET.has(ruleId)) return false
  return true
}

export function apply(ctx: Context, config: Config): void {
  const preProcRoot = path.resolve(config.preProcRoot)
  const contentRoot = path.resolve(config.contentRoot ?? path.dirname(preProcRoot))
  const adapter = config.adapter ?? DEFAULT_ADAPTER
  const enforceToolSurface = config.enforceToolSurface ?? true
  const readFence = config.readFence ?? true
  const nudgeEnabled = config.nudge ?? true
  const degradations: Degradation[] = []
  const degradedKeys = new Set<string>()
  const budgets = new Map<string, RetryBudget>()
  /** 会话级工具防抖动冷却集合（某工具同错误签名达 maxRepeatError 后置位；任一非冷却工具放行即清空）。 */
  const interlockedTools = new Map<string, Set<string>>()
  const MAX_INTERLOCKED_TOOLS_PER_SESSION = 16

  const prices = loadPrices()
  const ledger = new SessionLedger({
    ...config.maxStepsPerTurn === undefined ? {} : { maxStepsPerTurn: config.maxStepsPerTurn },
    ...config.turnTimeoutSec === undefined ? {} : { turnTimeoutSec: config.turnTimeoutSec },
    ...config.maxTurnCostCents === undefined ? {} : { maxTurnCostCents: config.maxTurnCostCents },
    ...prices === undefined ? {} : { prices },
  })

  // ── 账户计量（C2）：身份/落账面都是结构化查找（缺席即只算不落/不判） ──────
  interface BillingMeterLike {
    recordUsage(account: string, entries: readonly {
      day: string; model: string; tokensIn: number; tokensOut: number; calls: number; costCents: number | null
    }[]): Promise<void>
    usageMonthly(account: string): Promise<{ costCents: number | null }>
  }
  interface AuthAccountLike {
    accountForSession(sessionId: string): Promise<{
      userId: string; username: string; namespace: string; role: 'admin' | 'user'
      plan: 'L0' | 'L1'; monthlyCostCents: number | null
    } | null>
  }
  function serviceOf<T>(name: string, probe: (value: unknown) => boolean): T | undefined {
    try {
      const value = (ctx.get as (name: string) => unknown).call(ctx, name)
      return typeof value === 'object' && value !== null && probe(value) ? value as T : undefined
    } catch {
      return undefined
    }
  }
  // 结构化查找是惰性的：本插件在 bundle 行序上先于 billing/auth 挂载，启动期
  // 捕获会把「尚未 provide」误固化为「永不存在」（m2 实测 authAccount=false 导致
  // 读围栏的 namespace 后备通道失效）——每次使用时现查。
  const billingMeterOf = (): BillingMeterLike | undefined => serviceOf<BillingMeterLike>('aliothBilling', value =>
    typeof (value as BillingMeterLike).recordUsage === 'function' && typeof (value as BillingMeterLike).usageMonthly === 'function')
  const authAccountOf = (): AuthAccountLike | undefined => serviceOf<AuthAccountLike>('aliothAuth', value =>
    typeof (value as AuthAccountLike).accountForSession === 'function')
  const meter = new AccountMeter({
    ...prices === undefined ? {} : { prices },
    ...billingMeterOf() === undefined ? {} : { sink: billingMeterOf() as MeteringSink },
  })

  /**
   * 价表：默认用内置 DeepSeek 牌价（成本口径从第一轮起可得）；部署用
   * `priceTable` 指向 JSON 文件整体覆盖——文件不可读/结构非法 → 降级留痕并置
   * `undefined`：成本口径如实 `unavailable` 且**不判**上限（MUST NOT 以 0 冒充，
   * 也不静默吞掉配置错误）。
   */
  function loadPrices(): PriceTable | undefined {
    const file = config.priceTable
    if (file === undefined) {
      return DEFAULT_PRICE_TABLE
    }
    try {
      const parsed: unknown = JSON.parse(readFileSync(path.resolve(file), 'utf8'))
      if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
        throw new Error('价表须为对象：{ "<model>": { centsPerInK, centsPerOutK } }')
      }
      const table: Record<string, { centsPerInK: number; centsPerOutK: number }> = {}
      for (const [model, entry] of Object.entries(parsed as Record<string, unknown>)) {
        const record = entry as { centsPerInK?: unknown; centsPerOutK?: unknown } | null
        if (typeof record?.centsPerInK !== 'number' || typeof record?.centsPerOutK !== 'number') {
          throw new Error(`价表条目 ${model} 须含数字 centsPerInK/centsPerOutK`)
        }
        table[model] = { centsPerInK: record.centsPerInK, centsPerOutK: record.centsPerOutK }
      }
      return table
    } catch (error) {
      noteDegradation(
        null,
        GUARD_RULE_IDS.turnCost,
        `价表不可用（${file}）：${error instanceof Error ? error.message : String(error)}`,
      )
      return undefined
    }
  }

  /** 降级留痕：日志 + 有界证据表，按（会话, 规则码）去重，避免每次调用重复告警。 */
  function noteDegradation(sessionId: string | null, ruleId: GuardRuleId, reason: string): void {
    const dedupeKey = `${sessionId ?? 'no-agent'}\u0000${ruleId}`
    if (degradedKeys.has(dedupeKey)) {
      return
    }
    degradedKeys.add(dedupeKey)
    ctx.logger.warn(`guard-alioth: 降级 [rule:${ruleId}] ${reason}`)
    degradations.push({ sessionId, ruleId, reason, time: Date.now() })
    if (degradations.length > DEGRADATION_LIMIT) {
      degradations.shift()
    }
  }

  const resolver = new RunScopeResolver({
    modelDir: async () => (await ctx.aliothEnv.ready()).modelDir,
    workflowRoot: () => path.join(path.resolve(config.dataRoot), 'workflows'),
    adapter,
    preProcRoot: () => preProcRoot,
    onDegrade: (sessionId, key, reason) =>
      noteDegradation(sessionId, GUARD_RULE_IDS.unknownScope, `${key.namespace}/${key.app}: ${reason}`),
  })

  // 同步判定的三个依赖面（tools.guard() 不支持 await）：
  // 模型源目录在挂载时预载（首个工具调用远晚于 boot 完成）；
  // 会话命名空间由 agent/pre-step（异步、每步必经）填充——工具调用必然晚于本步 pre-step；
  // callId→工具名映射供观察面记录错误签名。
  let modelDirCache: string | null = null
  void ctx.aliothEnv.ready().then(env => { modelDirCache = env.modelDir }, () => {})
  const sessionNamespace = new Map<string, string>()
  const callToolNames = new Map<string, string>()
  const callToolArgs = new Map<string, unknown>()
  const MAX_TRACKED_CALL_IDS = 1024

  function rememberCall(callId: string, name: string, args: unknown): void {
    if (!callToolNames.has(callId) && callToolNames.size >= MAX_TRACKED_CALL_IDS) {
      const oldest = callToolNames.keys().next().value
      if (oldest !== undefined) {
        callToolNames.delete(oldest)
        callToolArgs.delete(oldest)
      }
    }
    callToolNames.set(callId, name)
    callToolArgs.set(callId, args)
  }

  function budgetFor(sessionId: string): RetryBudget {
    const existing = budgets.get(sessionId)
    if (existing !== undefined) {
      return existing
    }
    const created = new RetryBudget({
      ...config.maxRepeatCall === undefined ? {} : { maxRepeatCall: config.maxRepeatCall },
      ...config.maxRepeatError === undefined ? {} : { maxRepeatError: config.maxRepeatError },
    })
    budgets.set(sessionId, created)
    return created
  }

  /** 账户上下文解析（auth 缺席/解析失败 ⇒ null——不猜身份）。 */
  async function resolveAccountContext(sessionId: string): Promise<{
    userId: string; username: string; namespace: string; role: 'admin' | 'user'
    plan: 'L0' | 'L1'; monthlyCostCents: number | null
  } | null> {
    const authAccount = authAccountOf()
    if (authAccount === undefined) return null
    try {
      return await authAccount.accountForSession(sessionId)
    } catch {
      return null
    }
  }

  const aliothGuard: AliothGuardService = {
    async whitelistSource(): Promise<WhitelistSourceReport> {
      return readWhitelistSource((await ctx.aliothEnv.ready()).modelDir)
    },
    activeScope: (sessionId: string) => resolver.activeScope(sessionId),
    usage: (sessionId: string) => ledger.usage(sessionId),
    async accountUsage(sessionId: string): Promise<AccountUsageView | null> {
      const account = await resolveAccountContext(sessionId)
      if (account === null) return null
      const monthly = await meter.monthCost(account.namespace)
      return {
        account: account.namespace,
        plan: account.plan,
        monthlyCostCents: monthly,
        quotaCents: account.monthlyCostCents,
        session: ledger.usage(sessionId),
      }
    },
    degradations: () => [...degradations],
  }

  // ── 观察面：会话事件（唯一的观测入口） ──────────────────────────────────
  const compactionBySession = new Map<string, string>()
  const lastAnchoredCompactionId = new Map<string, string>()
  ctx.on('session/event', (session: Session, event) => {
    const sessionId = String(session.id)
    ledger.observe(sessionId, event)
    if (String(event.type) === 'compaction/end') {
      const raw: unknown = event.data
      if (typeof raw === 'object' && raw !== null && 'compactionId' in raw) {
        const hasError = 'error' in raw && raw.error !== undefined
        if (!hasError && typeof raw.compactionId === 'string') {
          compactionBySession.set(sessionId, raw.compactionId)
        }
      }
    }
    if (event.type === 'tool/call') {
      resolver.observeCall(sessionId, event.data.name, parseArguments(event.data.arguments))
      if (event.data.callId !== undefined) rememberCall(String(event.data.callId), event.data.name, parseArguments(event.data.arguments))
      if (WORKFLOW_SCOPE_TOOLS.includes(event.data.name)) {
        void resolver.refresh(sessionId)
      }
    }
    if (event.type === 'tool/result') {
      // 修复墙的错误签名记账（观察面）：只记真实工具执行失败，排除守卫拒绝/中断/只读导航缺路径。
      const data = event.data as {
        error?: { code?: string }
        meta?: unknown
        message?: { toolCallId?: string; isError?: boolean; content?: unknown }
      }
      const message = data.message
      if (message?.isError === true) {
        const callId = message.toolCallId !== undefined ? String(message.toolCallId) : undefined
        const tool = callId !== undefined ? callToolNames.get(callId) : undefined
        if (tool !== undefined) {
          const text = errorTextOf(message.content)
          if (shouldCountToolFailure(tool, text, data.error?.code, data.meta)) {
            const args = callId !== undefined ? callToolArgs.get(callId) : undefined
            const count = budgetFor(sessionId).recordError(tool, text, args)
            if (count >= (config.maxRepeatError ?? MAX_REPEAT_ERROR)) {
              let locked = interlockedTools.get(sessionId)
              if (locked === undefined) {
                locked = new Set<string>()
                interlockedTools.set(sessionId, locked)
              }
              if (locked.size < MAX_INTERLOCKED_TOOLS_PER_SESSION) locked.add(tool)
            }
          }
        }
      }
    }
    if (event.type === 'turn/start') {
      budgets.delete(sessionId)
      interlockedTools.delete(sessionId)
    }
    // turn 收口即落账（C2）：把台账增量按 日×模型 汇进账户账本。失败只留痕，
    // 不打断会话——落账是计量义务，不是执行前提。
    if (event.type === 'turn/end') {
      const pending = ledger.usageSlice(sessionId, meter.offsetOf(sessionId))
      if (pending.length > 0) {
        void meter.flush(sessionId, pending, event.time).catch(error =>
          ctx.logger.warn(
            `guard-alioth: 用量落账失败（${sessionId}）：${error instanceof Error ? error.message : String(error)}`,
          ))
      }
    }
  })

  // ── 执行面：同步裁决（tools.guard() 全局层，preset realm 内同样生效） ────
  // 【2026-10-25 迁移】原先挂在 tools/pre-execute / tools/post-execute waterfall
  // 上——这两个事件经 scopeTarget(agent) 在 per-agent preset realm 里派发，
  // 宿主面插件的监听在 web profile 收不到（m2 实测：写沙箱静默失效，靠 harness
  // 自带 fs-sandbox 兜底掩盖；headless 无 realm 故一直有效、测试全绿）。
  // ctx.tools.guard() 是 harness 的官方宿主级单调守卫缝：global 层先于 scope
  // 链判定、同步、返回拒绝理由即拒——把全部判定同步化后注册于此。
  // 修复墙同步化：调用签名在裁决内记账；错误签名由 session/event 的
  // tool/result 观察记账；超限动作转为「下一次调用前置拒绝」（反馈文本同源）。

  /** 修复墙证据（同步口径：缓存快照，读不出则如实说明）。 */
  function wallTarget(sessionId: string): string {
    const scope = resolver.cachedScope(sessionId)
    if (scope === null) {
      return '未完成项：本会话尚无 alioth_workflow_* 调用记录，无法解析运行范围'
    }
    return scope.stepId === null
      ? `未完成项：${scope.namespace}/${scope.app} 的运行已结束（无当前步骤）`
      : `未完成项：${scope.namespace}/${scope.app} 的当前步骤 ${scope.stepId} 仍未通过`
  }

  /**
   * 同步裁决入口（带工具级防抖动冷却）：
   * 冷却中的工具本身被拒且拒绝结果不会解除冷却；任一非冷却工具被放行即证明模型已切换到取证/修复面，清空冷却。
   */
  function adjudicate(exec: ToolExecution): ToolGuardDenial | undefined {
    const sessionId = exec.agent === undefined ? null : String(exec.agent.id)
    const locked = sessionId !== null ? interlockedTools.get(sessionId) : undefined
    if (sessionId !== null && locked !== undefined && locked.has(exec.name)) {
      ctx.logger.warn(`guard-alioth: 修复墙防抖动冷却拦截（${exec.name}）`)
      const reason = guardFeedback({
        ruleId: GUARD_RULE_IDS.repairWall,
        repairClass: 'retryable',
        message: `工具 ${exec.name} 因同一错误签名失败已达 ${String(config.maxRepeatError ?? MAX_REPEAT_ERROR)} 次，处于防抖动冷却中（参数微调不能绕过）`,
        action: '本条冷却中工具调用被拒：请先用其它非冷却工具（read/grep/edit/write/alioth_workflow_step 等）取证或修改产物；任一非冷却工具放行后冷却立即解除',
        evidence: wallTarget(sessionId),
      })
      return denyWithReason(reason, GUARD_RULE_IDS.repairWall)
    }
    const verdict = adjudicateInner(exec)
    if (verdict === undefined && sessionId !== null && locked !== undefined && locked.size > 0) {
      interlockedTools.delete(sessionId)
    }
    return verdict
  }

  /**
   * 纯同步参数围栏（仅内存缓存与路径计算，绝不访问 aliothEnv/数据库）：
   * 完全控制升级 + alioth_debug_trace 的 metaRoot / namespace / plan 写面围栏。
   * 供 `adjudicateInner`（ctx.tools.guard）与前置 `tools/pre-execute` 钩子共用。
   */
  function pureParamFence(exec: ToolExecution): ToolGuardDenial | undefined {
    // 共享在线空间：完全控制的单次升级在参数层直接拒绝，审批卡不会渲染。
    const escalation = fullAccessVerdict(exec.name, exec.arguments)
    if (!escalation.ok) {
      return denyWithReason(escalation.reason, ruleIdFromError(escalation.reason) ?? GUARD_RULE_IDS.fullAccessEscalation)
    }
    const sessionId = exec.agent === undefined ? null : String(exec.agent.id)
    // alioth_debug_trace 参数围栏：先于会话范围/工具面分支执行，任何模式下都禁止 metaRoot 重定向、
    // namespace 路径穿越、跨命名空间调试与 plan 阶段脚本执行。
    if (exec.name === 'alioth_debug_trace') {
      const scopeNow = sessionId !== null ? resolver.cachedScope(sessionId) : null
      const dtVerdict = debugTraceVerdict(exec.arguments, {
        preProcRoot,
        sessionNamespace: scopeNow?.namespace ?? (sessionId !== null ? sessionNamespace.get(sessionId) : undefined),
        phase: scopeNow?.phase,
      })
      if (!dtVerdict.ok) {
        return denyWithReason(dtVerdict.reason, ruleIdFromError(dtVerdict.reason) ?? GUARD_RULE_IDS.writeSandbox)
      }
    }
    return undefined
  }

  // 纯参数围栏前置到 tools/pre-execute（prepend）：harness pipeline 先跑 tools/pre-execute waterfall，
  // 通过后才 checkGuards（ctx.tools.guard）。auth-alioth 等 DB 型钩子在 ALIOTH_DATABASE_URL 未配/库不可达时
  // 会先抛 DB 异常中断 waterfall，掩盖参数围栏拒绝原因（返回无关的 DB 报错）。这里在 waterfall 最前执行纯参数围栏：
  // 命中即短路返回 deny（不调用 next，DB 型钩子与工具本体均不执行）；未命中调用 next() 继续后续策略链与主守卫。
  ctx.on('tools/pre-execute', async (exec, next) => {
    const denial = pureParamFence(exec)
    if (denial !== undefined) {
      ctx.logger.warn(`guard-alioth: pre-execute 优先拦截 ${exec.name}（纯参数围栏，不依赖 DB）`)
      return {
        kind: 'deny' as const,
        reason: denial.reason,
        ...(denial.info === undefined ? {} : { info: denial.info }),
      }
    }
    return next()
  }, { prepend: true })

  /** 具体同步裁决（不含冷却门）；返回拒绝对象（含结构化 code）或 undefined 放行。 */
  function adjudicateInner(exec: ToolExecution): ToolGuardDenial | undefined {
    rememberCall(String(exec.callId), exec.name, exec.arguments)
    const paramFence = pureParamFence(exec)
    if (paramFence !== undefined) return paramFence
    const sessionId = exec.agent === undefined ? null : String(exec.agent.id)
    if (sessionId === null) {
      noteDegradation(
        null,
        GUARD_RULE_IDS.unknownScope,
        `${exec.name}: 调用没有 agent（headless），无法解析 {ns,app}——按未知范围放行`,
      )
      return undefined
    }
    // 修复墙精确拦截（同步面）：只拦「连续重复同签名」与「已失败 N 次的完全相同参数调用」，
    // 绝不因错误预算 aggregate 为 trim-retry/escalate 而全局拒绝其它工具（保持自恢复通道畅通）。
    const budget = budgetFor(sessionId)
    const maxRepeatCall = config.maxRepeatCall ?? MAX_REPEAT_CALL
    const maxRepeatError = config.maxRepeatError ?? MAX_REPEAT_ERROR
    if (budget.wouldBeConsecutive(exec.name, exec.arguments) >= maxRepeatCall) {
      const evidence = `${wallTarget(sessionId)}；触发：同一调用参数连续重复`
      ctx.logger.warn(`guard-alioth: 修复墙拦截连续重复调用（${exec.name}）`)
      return denyWithReason(wallFeedback('loop', exec.name, evidence), GUARD_RULE_IDS.repairWall)
    }
    budget.recordCall(exec.name, exec.arguments)
    const failures = budget.callFailures(exec.name, exec.arguments)
    const repeatFailedLimit = Math.max(2, maxRepeatError - 1)
    if (failures >= repeatFailedLimit) {
      const evidence = `${wallTarget(sessionId)}；触发：同一参数调用真实失败 ${String(failures)} 次`
      ctx.logger.warn(`guard-alioth: 修复墙拦截原样重发（${exec.name}，已失败 ${String(failures)} 次）`)
      return denyWithReason(wallFeedback('repeat-failed', exec.name, evidence, failures), GUARD_RULE_IDS.repairWall)
    }
    const writePath = writePathOf(exec.name, exec.arguments)
    if (writePath === undefined && !enforceToolSurface) {
      return undefined
    }
    const scope = resolver.cachedScope(sessionId)
    if (scope === null) {
      // workflow 元工具是范围建立调用，自身免判定；其余读面在下方读围栏判定。
      if (!WORKFLOW_SCOPE_TOOLS.includes(exec.name)) {
        if (readFence) {
          const readPaths = readPathsOf(exec.name, exec.arguments)
          if (readPaths !== undefined && readPaths.length > 0) {
            // 读围栏的 namespace 后备通道：workflow 范围缺席时用会话绑定账户的
            // namespace（agent/pre-step 已填充缓存）；无缓存（headless/未绑定）→
            // 显式降级放行，与写沙箱同一姿态。
            const namespace = sessionNamespace.get(sessionId) ?? null
            if (namespace !== null && modelDirCache !== null) {
              const fence = readVerdict(readPaths, namespace, preProcRoot, path.resolve(modelDirCache), contentRoot)
              if (!fence.ok) {
                ctx.logger.warn(`guard-alioth: 拒绝 ${exec.name}（读围栏）`)
                return denyWithReason(fence.reason, ruleIdFromError(fence.reason) ?? GUARD_RULE_IDS.readFence)
              }
              return undefined
            }
            noteDegradation(
              sessionId,
              GUARD_RULE_IDS.unknownScope,
              `${exec.name}: 无法解析会话命名空间（无 workflow 范围与账户绑定）——读围栏按未知范围放行`,
            )
          }
        }
        noteDegradation(
          sessionId,
          GUARD_RULE_IDS.unknownScope,
          `${exec.name}: 本会话没有 alioth_workflow_* 调用记录，无法解析 {ns,app}——按未知范围放行（不猜 ns）`,
        )
      }
      return undefined
    }
    if (readFence) {
      const readPaths = readPathsOf(exec.name, exec.arguments)
      if (readPaths !== undefined && readPaths.length > 0 && modelDirCache !== null) {
        const fence = readVerdict(readPaths, scope.namespace, preProcRoot, path.resolve(modelDirCache), contentRoot)
        if (!fence.ok) {
          ctx.logger.warn(`guard-alioth: 拒绝 ${exec.name}（读围栏）`)
          return denyWithReason(fence.reason, ruleIdFromError(fence.reason) ?? GUARD_RULE_IDS.readFence)
        }
      }
    }
    if (enforceToolSurface && scope.stepId !== null) {
      const verdict = toolSurfaceVerdict(exec.name, scope.allowedTools)
      if (!verdict.ok) {
        ctx.logger.warn(`guard-alioth: 拒绝 ${exec.name}（工具面）`)
        return denyWithReason(verdict.reason, ruleIdFromError(verdict.reason) ?? GUARD_RULE_IDS.toolSurface)
      }
    }
    if (writePath !== undefined) {
      const sandbox = sandboxVerdict(writePath, scope.namespace, preProcRoot)
      if (!sandbox.ok) {
        ctx.logger.warn(`guard-alioth: 拒绝 ${exec.name}（写沙箱）`)
        return denyWithReason(sandbox.reason, ruleIdFromError(sandbox.reason) ?? GUARD_RULE_IDS.writeSandbox)
      }
      if (scope.stepId !== null && scope.phase === 'plan') {
        const plan = planWriteVerdict(writePath, scope.namespace, preProcRoot, scope.planWriteGlobs)
        if (!plan.ok) {
          ctx.logger.warn(`guard-alioth: 拒绝 ${exec.name}（plan 写面）`)
          return denyWithReason(plan.reason, ruleIdFromError(plan.reason) ?? GUARD_RULE_IDS.planWriteScope)
        }
      }
    }
    return undefined
  }

  ctx.tools.guard(exec => adjudicate(exec))

  // ── 执行前（步骤级）：账户绑定/月度预算、turn 预算阻断、闭环证据追问 ─────
  ctx.on('agent/pre-step', async ({ agent, turn }, next) => {
    const sessionId = String(agent.id)
    // 步进缝刷新两份同步判定的缓存：范围快照（步进/推进后立即新）与
    // 会话命名空间（读围栏的后备通道）。
    void resolver.refresh(sessionId)
    const boundAccount = await resolveAccountContext(sessionId)
    if (boundAccount !== null) sessionNamespace.set(sessionId, boundAccount.namespace)
    const violation: TurnViolation | null = ledger.takeViolation(sessionId)
    if (violation !== null) {
      ctx.logger.warn(`guard-alioth: 阻断下一步（turn 预算）${violation.reason}`)
      return { kind: 'reject' }
    }
    // 账户月度预算（C2）：auth 缺席 / 无身份 / 部署未配配额 ⇒ 不判；成本口径
    // 不可得（存在无价模型）⇒ 留降级证据不判——两者都绝不以 0 冒充。
    const account = await resolveAccountContext(sessionId)
    meter.setAccount(sessionId, account?.namespace ?? null)
    if (account !== null && account.monthlyCostCents !== null) {
      const budget = account.monthlyCostCents
      const persisted = await meter.monthCost(account.namespace)
      if (persisted === null) {
        noteDegradation(
          sessionId,
          GUARD_RULE_IDS.accountBudget,
          `账户 ${account.namespace} 的月度成本口径不可得（存在无价模型或无落账面）——不判预算`,
        )
      } else {
        const inflight = meter.unflushedCost(sessionId, ledger.usageSlice(sessionId, meter.offsetOf(sessionId)))
        if (inflight !== null && persisted + inflight > budget) {
          const reason = guardFeedback({
            ruleId: GUARD_RULE_IDS.accountBudget,
            repairClass: 'not-fixable',
            message: `账户 ${account.namespace} 本月估算成本 ${persisted + inflight} 分已超过月度预算 ${budget} 分`,
            action: '停止继续调用模型；需要更高预算时由运营调整该账户的月度配额',
            evidence: `persisted=${persisted} sessionInflight=${inflight} quota=${budget}`,
          })
          ctx.logger.warn(`guard-alioth: 阻断下一步（账户预算）${reason}`)
          return { kind: 'reject' }
        }
      }
    }
    const decision: NudgeDecision = decideClosureNudge(
      nudgeEnabled,
      ledger.turnRecord(sessionId, turn),
    )
    const admitted = await next()
    if (admitted.kind !== 'enter') {
      return admitted
    }
    const messages = [...admitted.messages]
    if (config.taskAnchorOnCompact !== false) {
      const compactionId = compactionBySession.get(sessionId)
      if (compactionId !== undefined && lastAnchoredCompactionId.get(sessionId) !== compactionId) {
        const scopeKey = resolver.sessionScope(sessionId)
        const body = scopeKey === null ? null : readFlowPlanAnchor(preProcRoot, scopeKey.namespace, scopeKey.app)
        if (body !== null) {
          messages.push(createUserMessage({
            content: [{ type: 'text', text: `${TASK_ANCHOR_MESSAGE_PREFIX}\n${body}` }],
            source: { kind: 'alioth-guard' },
          }))
          lastAnchoredCompactionId.set(sessionId, compactionId)
          ctx.logger.info(`guard-alioth: 压缩后确定性重注任务锚（session ${sessionId}）`)
        }
      }
    }
    const wallSignals = budgets.get(sessionId)?.takeWallSignals() ?? []
    if (wallSignals.length > 0) {
      const lines = wallSignals.slice(0, 2).map(signal => signal.tier === 'escalate'
        ? `• 已达修复墙阈值（${signal.tool}，同一错误签名第 ${String(signal.count)} 次）：${signal.detail}\n  下一步：停止同构重试；若无新的证据支持新方法，请向用户汇报阻塞根因、已完成产物与证据并结束本轮等待人工指示（可用 ask_user_question 提问）。`
        : `• 同一错误签名第 ${String(signal.count)} 次出现（${signal.tool}）：${signal.detail}\n  下一步：禁止原样重发相同参数调用（守卫会拦截）；请先读证据定位根因，换不同参数或不同工具/方法推进。`)
      ctx.logger.info(`guard-alioth: 注入修复墙一次性纠正提示（session ${sessionId}，${String(wallSignals.length)} 条信号）`)
      messages.push(createUserMessage({
        content: [{ type: 'text', text: `[修复墙提示（单次注入，不阻断其它工具调用）]\n${lines.join('\n')}` }],
        source: { kind: 'alioth-guard' },
      }))
    }
    if (decision.nudge) {
      ledger.markNudged(sessionId, turn)
      ctx.logger.warn(`guard-alioth: 注入闭环证据追问（turn ${turn}）`)
      messages.push(createUserMessage({
        content: [{ type: 'text', text: decision.text }],
        source: { kind: 'alioth-guard' },
      }))
    }
    if (messages.length === admitted.messages.length) return admitted
    return {
      ...admitted,
      kind: 'enter',
      messages,
      ...admitted.startsRequestSeries === true ? { startsRequestSeries: true as const } : {},
    }
  })

  ctx.provide('aliothGuard', aliothGuard)
}

/** 从 tool/result 的 content 块提取错误文本（修复墙的错误签名口径）。 */
function errorTextOf(content: unknown): string {
  if (typeof content !== 'object' || content === null || !Array.isArray(content)) return 'tool error'
  return content
    .filter((block): block is { type: string; text?: string } =>
      typeof block === 'object' && block !== null && (block as { type?: string }).type === 'text')
    .map(block => block.text ?? '')
    .join('\n')
    .slice(0, 400) || 'tool error'
}

/** 会话事件里的工具参数是模型原始 JSON 字符串（未解析）；坏输入按「无参数」处理。 */
function parseArguments(raw: string): unknown {
  try {
    return JSON.parse(raw)
  } catch {
    return undefined
  }
}

export { SessionLedger, type SessionLedgerOptions, type TurnLedger, type TurnViolation } from './ledger.ts'
export { AccountMeter, type AccountMeterOptions, type MeterFlushEntry, type MeteringSink } from './metering.ts'
export { decideClosureNudge, CLOSURE_NUDGE_TEXT, type NudgeDecision, type NudgeView } from './nudge.ts'
export { GUARD_RULE_IDS, guardDenyReason, guardFeedback, type GuardRuleId } from './rules.ts'
export { RunScopeResolver, WORKFLOW_SCOPE_TOOLS, type ActiveScope, type ScopeKey } from './scope.ts'
export {
  debugTraceVerdict,
  declaredToolSurface,
  fullAccessVerdict,
  pathOrigin,
  planWriteVerdict,
  readPathsOf,
  readVerdict,
  sandboxVerdict,
  toolSurfaceVerdict,
  writePathOf,
  META_TOOL_PREFIX,
  NON_EXEMPT_META_TOOLS,
  SANDBOX_WRITE_BLACKLIST,
  SANDBOX_ZONES,
  WRITE_TOOL_PATH_ARG,
  type Adjudication,
  type DebugTraceVerdictContext,
  type PathOrigin,
} from './surface.ts'
export {
  classifyRuntimeMirror,
  readWhitelistSource,
  RUNTIME_MIRROR_PATH,
  type AllowedProgramsSource,
  type WhitelistSourceReport,
} from './whitelist.ts'
