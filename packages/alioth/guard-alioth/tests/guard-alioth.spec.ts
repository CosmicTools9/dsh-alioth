/**
 * `guard-alioth` 插件面规格：三条 harness 缝的真实行为（工具面 / 写沙箱 / plan 写面 /
 * 修复墙 / 闭环追问 / turn 阻断）与 `ctx.aliothGuard` 服务面。
 *
 * 环境边界用 `ctx.provide('aliothEnv', …)` 替身（只提供 `ready().modelDir` 与
 * `dataRoot()`）：守卫真正依赖的模型分发（adapter）与 run state 全部落在临时目录里按
 * repo 真实格式读写，因此判定路径是真的，只有环境服务这一层是替身。
 */

import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import * as NativeToolExecutor from '@deepseek-ai/dsh-tool-executor-native'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { Context } from '@deepseek-ai/cordis'
import SystemPrompt from '@deepseek-ai/dsh-system-prompt'
import ToolRuntime, { defineTool, type ToolExecutionResult } from '@deepseek-ai/dsh-tools'
import { ToolCallId } from '@deepseek-ai/dsh-llm'
import type { Agent } from '@deepseek-ai/dsh-agent'
import type { Session, SessionEvent, SessionId } from '@deepseek-ai/dsh-session'
import type { AliothEnv } from '@dsh-alioth/env-alioth'
import { ruleIdFromError } from '@dsh-alioth/skill-alioth'
import * as guard from '../src/index.ts'

const ADAPTER_YAML = `
name: alioth-app
description: "App 级原型集成"
version: "2.0"
default_tools: [todo]
tracks:
  - name: App 构建
    steps:
      - id: "1.1"
        instruction: "plan — 出方案"
        phase: plan
        tools: [read_file, write_file]
        gates:
          - output_glob: "Pre-Proc/{ns}/Apps/{app}/plans/*.json"
      - id: "1.2"
        instruction: "apply — 落地"
        tools: [read_file, write_file, run_command]
        gates:
          - output_glob: "Pre-Proc/{ns}/Apps/{app}/app.json"
`

/** 修复墙用的稳定错误文本（带规则码信封 ⇒ 错误签名按规则码聚合）。 */
const FAIL_TEXT = '[rule:tool-write-outside-sandbox] class=not-fixable · fixture 失败'

const signal = new AbortController().signal
let ctx: Context
const disposers: Array<() => Promise<void>> = []
let modelDir = ''
let dataRoot = ''
let preProcRoot = ''
let counter = 0

async function callTool(toolName: string, args: unknown, agent?: Agent) {
  const batch = await ctx.tools.execute({
    calls: [{ type: 'tool-call', id: ToolCallId(`guard-${++counter}`), name: toolName, arguments: JSON.stringify(args ?? {}) }],
    signal: signal,
    ...(agent === undefined ? {} : { agent }),
  })
  if (batch === undefined || batch.results === undefined) throw new Error('batch shape: ' + JSON.stringify(Object.keys(batch ?? {})))
  if (batch.results[0] === undefined) throw new Error('tool batch returned no result')
  return batch.results[0].result
}

function fakeAgent(sessionId: string): Agent {
  const session = { id: sessionId as SessionId } as Session
  return { id: sessionId as SessionId, session } as unknown as Agent
}

let seq = 0

/** 用真实 `session/event` 火灾软管投递一条 durable 事件（`time` 即台账的时间口径）。 */
function emit(sessionId: string, type: string, data: unknown, time: number): void {
  seq += 1
  const event = { type, seq, time, data } as unknown as SessionEvent
  ctx.emit('session/event', { id: sessionId as SessionId } as Session, event)
}

function stepDecision(agent: Agent, turn: number) {
  return ctx.waterfall(
    'agent/pre-step',
    { agent, messages: [], turn, step: 1, signal, modelSelection: { provider: 'p', model: 'm' } },
    async () => ({ kind: 'enter' as const, messages: [] }),
  )
}

/** 注入进 `agent/pre-step` 的文本块（未注入 → 空数组）。 */
function injectedTexts(decision: unknown): string[] {
  const record = decision as { kind?: unknown; messages?: unknown }
  if (record.kind !== 'enter' || !Array.isArray(record.messages)) {
    return []
  }
  return record.messages.flatMap(message => {
    const blocks = (message as { content?: unknown }).content
    if (!Array.isArray(blocks)) {
      return []
    }
    return blocks.flatMap(block => {
      const item = block as { type?: unknown; text?: unknown }
      return item.type === 'text' && typeof item.text === 'string' ? [item.text] : []
    })
  })
}

/** 登记一条 fixture 工具：被拒绝的调用不会走到 body，故替身只需覆盖放行路径。 */
function registerStub(toolName: string, behaviour: () => void = () => {}): void {
  ctx.tools.register(defineTool({
    name: toolName,
    description: `fixture stub for ${toolName}`,
    parameters: {},
    output: {
      schema: { type: 'object', additionalProperties: true, properties: {} },
      render: () => [],
    },
    execute: async () => {
      behaviour()
      return {}
    },
  }))
}

function denyMessage(result: ToolExecutionResult): string {
  if (!result.isError) {
    throw new Error('expected an error result, got success')
  }
  return result.error.message
}

beforeAll(async () => {
  modelDir = await mkdtemp(path.join(tmpdir(), 'guard-model-'))
  dataRoot = await mkdtemp(path.join(tmpdir(), 'guard-data-'))
  preProcRoot = await mkdtemp(path.join(tmpdir(), 'guard-preproc-'))
  await mkdir(path.join(modelDir, 'skill-adapters'), { recursive: true })
  await writeFile(path.join(modelDir, 'skill-adapters', 'alioth-app.yaml'), ADAPTER_YAML)
  await writeFile(
    path.join(modelDir, 'skill-adapters', '_runtime.yaml'),
    'allowed_programs:\n  - bun\n  - cargo\n  - bash\n',
  )
  // run state：与 workspace.ts 同格式、同落点（<dataRoot>/workflows/{ns}/{app}/run-state.json）。
  const runs: Record<string, { trackIndex: number; stepIndex: number }> = {
    'plan-app': { trackIndex: 0, stepIndex: 0 },
    'apply-app': { trackIndex: 0, stepIndex: 1 },
    'finished-app': { trackIndex: 1, stepIndex: 0 },
  }
  for (const [app, position] of Object.entries(runs)) {
    const dir = path.join(dataRoot, 'workflows', 'Alioth', app)
    await mkdir(dir, { recursive: true })
    await writeFile(path.join(dir, 'run-state.json'), `${JSON.stringify({ position, completed: [] })}\n`)
  }
  // 损坏的 run state：loadRun 解析失败 → 守卫必须显式降级而不是静默跳过。
  const brokenDir = path.join(dataRoot, 'workflows', 'Alioth', 'broken-app')
  await mkdir(brokenDir, { recursive: true })
  await writeFile(path.join(brokenDir, 'run-state.json'), '{\n')

  ctx = new Context()
  ctx.provide('aliothEnv', {
    dataRoot: () => dataRoot,
    ready: async () => ({ modelDir, databaseUrl: '', sourceRef: '', modelVersion: '', bootstrap: {} }),
  } as unknown as AliothEnv)
  const system = await ctx.plugin(SystemPrompt)
  disposers.push(() => system.dispose())
  const tools = await ctx.plugin(ToolRuntime)
  await ctx.plugin(NativeToolExecutor)
  disposers.push(() => tools.dispose())
  const plugin = await ctx.plugin(guard, {
    preProcRoot,
    dataRoot,
    turnTimeoutSec: 1,
    maxStepsPerTurn: 2,
  })
  disposers.push(() => plugin.dispose())

  // 组合部署会注册的 harness 工具面 + 本组元工具（替身）。
  for (const toolName of [
    'read', 'write', 'edit', 'bash',
    'alioth_workflow_step', 'alioth_workflow_complete', 'alioth_verify', 'alioth_closure',
    'alioth_app_write', 'present', 'ask_user_question',
  ]) {
    registerStub(toolName, toolName === 'bash' ? () => { throw new Error(FAIL_TEXT) } : () => ({}))
  }
  // 声明范围：本会话最近一次 workflow 调用决定 {ns, app}（run state 的键）。
  for (const [sessionId, app] of [
    ['surface-session', 'plan-app'],
    ['sandbox-session', 'apply-app'],
    ['plan-session', 'plan-app'],
    ['finished-session', 'finished-app'],
    ['broken-session', 'broken-app'],
    ['flip-session', 'flip-app'],
  ] as const) {
    emit(sessionId, 'tool/call', {
      turn: 1, step: 1, callId: `c-${sessionId}`, name: 'alioth_workflow_step',
      arguments: JSON.stringify({ namespace: 'Alioth', app }),
    }, 1)
  }
  // 快照刷新是异步的（tools.guard 同步判定读缓存）：给一次微任务窗口。
  await new Promise(resolve => { setTimeout(resolve, 100) })
}, 60_000)

afterAll(async () => {
  for (const dispose of disposers.reverse()) {
    await dispose().catch(() => {})
  }
  await rm(modelDir, { recursive: true, force: true })
  await rm(dataRoot, { recursive: true, force: true })
  await rm(preProcRoot, { recursive: true, force: true })
})

describe('完全控制禁令', () => {
  it('拒绝带 danger-full-access 的单次调用升级，普通调用不受影响', async () => {
    const agent = fakeAgent('escalation-session')
    const denied = denyMessage(await callTool('bash', {
      command: 'id',
      sandbox_permissions: 'danger-full-access',
      justification: '需要工作区外的访问',
    }, agent))
    expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.fullAccessEscalation)
    expect(denied).toContain('not-fixable')
    // 工作区内的普通 bash 不会被这条规则拦下（fixture 自身抛错，落到修复墙）。
    const ordinary = await callTool('bash', { command: 'id' }, agent)
    expect(ruleIdFromError(denyMessage(ordinary))).not.toBe(guard.GUARD_RULE_IDS.fullAccessEscalation)
  })

  it('无 agent 的调用同样拒绝（禁令先于范围解析）', async () => {
    const denied = denyMessage(await callTool('bash', {
      command: 'id',
      sandbox_permissions: 'danger-full-access',
      justification: 'x',
    }))
    expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.fullAccessEscalation)
  })

  it('run_code 与嵌套位置的升级字段同样拒绝，自由文本不误伤', () => {
    for (const args of [
      { code: 'return 1', description: 'x', justification: 'x', sandbox_permissions: 'danger-full-access' },
      { options: { sandbox_permissions: 'danger-full-access' } },
    ]) {
      const verdict = guard.fullAccessVerdict('run_code', args)
      expect(verdict.ok).toBe(false)
      if (!verdict.ok) {
        expect(ruleIdFromError(verdict.reason)).toBe(guard.GUARD_RULE_IDS.fullAccessEscalation)
      }
    }
    // 命令/文件内容里出现该字面量不是「请求升级」。
    expect(guard.fullAccessVerdict('bash', { command: 'echo danger-full-access' }).ok).toBe(true)
  })
})

describe('工具面强制', () => {
  it('拒绝面外调用并列出本步允许清单，放行声明面与元工具', async () => {
    const agent = fakeAgent('surface-session')
    const denied = denyMessage(await callTool('edit', { file_path: `${preProcRoot}/Alioth/Sources/x.ts` }, agent))
    expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.toolSurface)
    expect(denied).toContain('本步允许：alioth_skill_ref_read, read, todo_write, write')

    const allowed = await callTool('write', { file_path: `${preProcRoot}/Alioth/Apps/plan-app/plans/p.json` }, agent)
    expect(allowed.isError).toBe(false)
    expect((await callTool('alioth_workflow_step', { namespace: 'Alioth', app: 'plan-app' }, agent)).isError).toBe(false)
  })

  it('范围已知但无当前步骤（运行已结束）→ 不按空清单禁掉一切，写沙箱仍生效', async () => {
    const agent = fakeAgent('finished-session')
    expect((await callTool('edit', { file_path: `${preProcRoot}/Alioth/Sources/x.ts` }, agent)).isError).toBe(false)
    const scope = await ctx.aliothGuard.activeScope('finished-session')
    expect(scope).toMatchObject({ namespace: 'Alioth', app: 'finished-app', stepId: null })
    const denied = denyMessage(await callTool('write', { file_path: '/etc/passwd' }, agent))
    expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.writeSandbox)
  })

  it('未知范围（本会话无 workflow 调用）→ 放行并留降级证据，不猜 ns', async () => {
    const agent = fakeAgent('fresh-session')
    // 范围建立调用自身（参数带 {ns,app}）不产生降级噪声。
    expect((await callTool('alioth_workflow_step', { namespace: 'Alioth', app: 'plan-app' }, agent)).isError).toBe(false)
    expect(ctx.aliothGuard.degradations().filter(entry => entry.sessionId === 'fresh-session')).toEqual([])

    expect((await callTool('edit', { file_path: '/etc/passwd' }, agent)).isError).toBe(false)
    const evidence = ctx.aliothGuard.degradations().filter(entry => entry.sessionId === 'fresh-session')
    expect(evidence).toHaveLength(1)
    expect(evidence[0]?.ruleId).toBe(guard.GUARD_RULE_IDS.unknownScope)
    expect(evidence[0]?.reason).toContain('无法解析 {ns,app}')
  })
})

describe('写沙箱与 plan 写面', () => {
  it('apply 步：沙箱内放行，越界/穿越/黑名单拒绝', async () => {
    const agent = fakeAgent('sandbox-session')
    expect((await callTool('write', { file_path: `${preProcRoot}/Alioth/Sources/apps/main.ts` }, agent)).isError).toBe(false)
    expect((await callTool('write', { file_path: 'Pre-Proc/Alioth/AppAgentTraces/1.json' }, agent)).isError).toBe(false)

    // 拒绝结果同样是失败结果，会累积修复预算；每个独立场景开一个新 turn
    // （RetryBudget 的轮次作用域，与 turn 边界的重建口径一致）。
    let turn = 1
    const newTurn = (): void => {
      turn += 1
      emit('sandbox-session', 'turn/start', { turn }, 10 * turn)
    }

    newTurn()
    // 2026-10-25 起 zone 放开为整个 namespace：ns 内非 zone 目录同样可写
    expect((await callTool('write', { file_path: `${preProcRoot}/Alioth/Secrets/x.ts` }, agent)).isError).toBe(false)
    newTurn()
    expect(denyMessage(await callTool('write', { file_path: `${preProcRoot}/Alioth/Sources/../etc/x` }, agent)))
      .toContain('拒绝穿越')
    newTurn()
    expect(denyMessage(await callTool('write', { file_path: 'Pre-Proc/Other/Sources/x.ts' }, agent)))
      .toContain('不在 Pre-Proc/Alioth/ 下')
    newTurn()
    expect(denyMessage(await callTool('write', { file_path: `${preProcRoot}/Alioth/Sources/autonomy.yaml` }, agent)))
      .toContain('写黑名单')
  })

  it('plan 步：只放行本步 output_glob 声明的方案产物', async () => {
    const agent = fakeAgent('plan-session')
    expect((await callTool('write', { file_path: `${preProcRoot}/Alioth/Apps/plan-app/plans/proposal.json` }, agent)).isError).toBe(false)
    expect((await callTool('write', { file_path: 'Pre-Proc/Alioth/Apps/plan-app/plans/x.json' }, agent)).isError).toBe(false)

    const denied = denyMessage(await callTool('write', { file_path: `${preProcRoot}/Alioth/Sources/main.ts` }, agent))
    expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.planWriteScope)
    expect(denied).toContain('plan 步写面：Pre-Proc/Alioth/Apps/plan-app/plans/*.json')
  })

  it('每次判定现读 run state（无过期缓存）', async () => {
    const runFile = path.join(dataRoot, 'workflows', 'Alioth', 'flip-app', 'run-state.json')
    await mkdir(path.dirname(runFile), { recursive: true })
    await writeFile(runFile, `${JSON.stringify({ position: { trackIndex: 0, stepIndex: 0 }, completed: [] })}\n`)
    expect((await ctx.aliothGuard.activeScope('flip-session'))?.phase).toBe('plan')
    await writeFile(runFile, `${JSON.stringify({ position: { trackIndex: 0, stepIndex: 1 }, completed: ['1.1'] })}\n`)
    expect((await ctx.aliothGuard.activeScope('flip-session'))?.phase).toBe('apply')
  })

  it('run state 不可读 → 显式降级（跳过工具面/plan，沙箱仍按已知 namespace 生效）', async () => {
    const agent = fakeAgent('broken-session')
    const denied = denyMessage(await callTool('write', { file_path: '/etc/passwd' }, agent))
    expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.writeSandbox)
    expect((await ctx.aliothGuard.activeScope('broken-session'))?.stepId).toBeNull()
    expect(ctx.aliothGuard.degradations()).toContainEqual(
      expect.objectContaining({
        sessionId: 'broken-session',
        ruleId: guard.GUARD_RULE_IDS.unknownScope,
      }),
    )
    expect(ctx.aliothGuard.degradations().some(entry => entry.reason.includes('Alioth/broken-app'))).toBe(true)
  })
})

describe('修复墙', () => {
  it('错误签名记账经 tool/result 观察，超限转为下一次调用前置拒绝', async () => {
    const agent = fakeAgent('wall-session')
    // 两次同签名失败（错误文本经 tool/result 观察记账）。
    for (let i = 0; i < 2; i++) {
      const failed = await callTool('bash', { command: 'boom' }, agent)
      expect(failed.isError).toBe(true)
      emit('wall-session', 'tool/result', {
        message: { toolCallId: `guard-${counter}`, isError: true, content: [{ type: 'text', text: FAIL_TEXT }] },
      }, 1_000 + i)
    }
    // 第 3 次同签名调用 → 修复墙前置拒绝（裁剪重试档）。
    const trimmed = denyMessage(await callTool('bash', { command: 'boom' }, agent))
    expect(ruleIdFromError(trimmed)).toBe(guard.GUARD_RULE_IDS.repairWall)
    expect(trimmed).toContain('重复')
  })

  it('同一调用签名连续重复 → 死循环终止', async () => {
    const agent = fakeAgent('loop-session')
    await callTool('bash', { command: 'same' }, agent)
    await callTool('bash', { command: 'same' }, agent)
    const terminated = denyMessage(await callTool('bash', { command: 'same' }, agent))
    expect(ruleIdFromError(terminated)).toBe(guard.GUARD_RULE_IDS.repairWall)
    expect(terminated).toContain('死循环')
  })

  it('连续重复被拒后无需新 turn 立即换参数/换工具即可恢复（无全局锁死）', async () => {
    const agent = fakeAgent('loop-recover-session')
    emit('loop-recover-session', 'turn/start', { turn: 1 }, Date.now())
    await callTool('bash', { command: 'same' }, agent)
    await callTool('bash', { command: 'same' }, agent)
    const denied = denyMessage(await callTool('bash', { command: 'same' }, agent))
    expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.repairWall)
    // 下一次立即改参数 → 放行（bash 桩自身会抛 FAIL_TEXT，但绝不是修复墙拦截）。
    const changed = await callTool('bash', { command: 'same --changed' }, agent)
    expect(changed.isError).toBe(true)
    expect(changed.error?.message).toContain('fixture 失败')
    // 换工具（workflow 元工具 / read）立即放行。
    expect((await callTool('alioth_workflow_step', { namespace: 'Alioth', app: 'plan-app' }, agent)).isError).toBe(false)
    expect((await callTool('read', { file_path: `${preProcRoot}/Alioth/Sources/a.ts` }, agent)).isError).toBe(false)
  })

  it('不同参数的同根因错误第 3 次触发一次性 pre-step 提示而非全局锁死；原样重发精确拦截', async () => {
    const agent = fakeAgent('wall-recover-session')
    emit('wall-recover-session', 'turn/start', { turn: 1 }, Date.now())
    const gateErr = 'bun gate exit 1: TS2304 Cannot find name SensorTable'
    // 三次不同参数的调用、相同错误文本（原实现在第 2 次 trim-retry 就全局拒绝一切工具）。
    for (let i = 0; i < 3; i += 1) {
      await callTool('bash', { command: `build --attempt ${i}` }, agent)
      emit('wall-recover-session', 'tool/result', {
        message: { toolCallId: `guard-${counter}`, isError: true, content: [{ type: 'text', text: gateErr }] },
      }, Date.now() + i)
    }

    // 非连续的原样重发（中间隔了 read）失败满 2 次后，下一次原样重发被精确拦截为 repair-wall。
    await callTool('read', { file_path: `${preProcRoot}/Alioth/Sources/a.ts` }, agent)
    await callTool('bash', { command: 'build --attempt 0' }, agent)
    emit('wall-recover-session', 'tool/result', {
      message: { toolCallId: `guard-${counter}`, isError: true, content: [{ type: 'text', text: gateErr }] },
    }, Date.now() + 5)
    await callTool('read', { file_path: `${preProcRoot}/Alioth/Sources/a.ts` }, agent)
    const verbatimBlocked = denyMessage(await callTool('bash', { command: 'build --attempt 0' }, agent))
    expect(ruleIdFromError(verbatimBlocked)).toBe(guard.GUARD_RULE_IDS.repairWall)

    // 任意其它工具、read/write、workflow 元工具仍全部放行（未被锁死）。
    expect((await callTool('read', { file_path: `${preProcRoot}/Alioth/Sources/a.ts` }, agent)).isError).toBe(false)
    expect((await callTool('alioth_workflow_step', { namespace: 'Alioth', app: 'plan-app' }, agent)).isError).toBe(false)

    const firstStep = injectedTexts(await stepDecision(agent, 1))
    expect(firstStep.some(text => text.includes('[修复墙提示') && text.includes('已达修复墙阈值'))).toBe(true)
    // 一次性提示消费后不再重复注入。
    const secondStep = injectedTexts(await stepDecision(agent, 1))
    expect(secondStep.some(text => text.includes('[修复墙提示'))).toBe(false)
  })

  it('同错误签名达上限后该工具进入防抖动冷却：参数微调不可绕过，其它工具放行即自动解除', async () => {
    const agent = fakeAgent('interlock-session')
    emit('interlock-session', 'turn/start', { turn: 1 }, Date.now())
    const err = 'bun gate exit 1: TS2304 Cannot find name CoolTable'
    for (let i = 0; i < 3; i += 1) {
      await callTool('bash', { command: `run-check --variant ${i}` }, agent)
      emit('interlock-session', 'tool/result', {
        message: { toolCallId: `guard-${counter}`, isError: true, content: [{ type: 'text', text: err }] },
      }, Date.now() + i)
    }
    // 全新参数（避开连续签名与精确 args 失败表）仍被冷却拦截。
    for (const cmd of ['run-check --jitter-a', 'run-check --jitter-b']) {
      const denied = denyMessage(await callTool('bash', { command: cmd }, agent))
      expect(ruleIdFromError(denied)).toBe(guard.GUARD_RULE_IDS.repairWall)
      expect(denied).toContain('防抖动冷却')
    }
    // 其它非冷却工具放行（read + workflow 元工具）且解除冷却。
    expect((await callTool('read', { file_path: `${preProcRoot}/Alioth/Sources/fix.ts` }, agent)).isError).toBe(false)
    const afterRead = await callTool('bash', { command: 'run-check --after-read' }, agent)
    expect(denyMessage(afterRead)).toContain('fixture 失败') // 走到真实 bash 桩执行，不再是冷却拦截
    expect(ruleIdFromError(denyMessage(afterRead))).not.toBe(guard.GUARD_RULE_IDS.repairWall)
    // 恢复后单次正常调用 workflow 元工具同样畅通。
    expect((await callTool('alioth_workflow_step', { namespace: 'Alioth', app: 'plan-app' }, agent)).isError).toBe(false)
  })

  it('守卫自身策略拒绝、interrupted 中止与 ENOENT 导航 miss 均不喂错误预算', async () => {
    const agent = fakeAgent('exempt-session')
    emit('exempt-session', 'turn/start', { turn: 1 }, Date.now())
    for (let i = 0; i < 5; i += 1) {
      await callTool('bash', { command: `outside-${i}` }, agent)
      // 1) 结构化 ALIOTH_GUARD_DENIAL 拒绝码
      emit('exempt-session', 'tool/result', {
        message: { toolCallId: `guard-${counter}`, isError: true, content: [{ type: 'text', text: '[rule:repair-wall] denied' }] },
        error: { name: 'GuardDenial', code: guard.GUARD_DENIAL_CODE, reason: 'repair-wall' },
      }, Date.now() + i)
      // 2) ABORTED 中断码（无文本 rule 头）
      emit('exempt-session', 'tool/result', {
        message: { toolCallId: `guard-${counter}`, isError: true, content: [{ type: 'text', text: 'Error: tool call aborted' }] },
        error: { name: 'AbortError', code: 'ABORTED' },
      }, Date.now() + 10 + i)
    }
    // 只读 ENOENT 缺路径 5 次也豁免（navigation_miss 语义）
    for (let i = 0; i < 5; i += 1) {
      await callTool('read', { file_path: `missing-${i}.ts` }, agent)
      emit('exempt-session', 'tool/result', {
        message: { toolCallId: `guard-${counter}`, isError: true, content: [{ type: 'text', text: `ENOENT: no such file missing-${i}.ts` }] },
        error: { name: 'Error', code: 'ENOENT' },
      }, Date.now() + 20 + i)
    }
    // 三种豁免源都不应产生修复墙拒绝或 pre-step 修复墙提示。
    expect((await callTool('write', { file_path: `${preProcRoot}/Alioth/Sources/recover.ts` }, agent)).isError).toBe(false)
    expect(injectedTexts(await stepDecision(agent, 1)).some(text => text.includes('[修复墙提示'))).toBe(false)
  })
})

describe('闭环证据追问', () => {
  it('产物调用而无证据 → 追问一次；再判不重复', async () => {
    const agent = fakeAgent('nudge-session')
    emit('nudge-session', 'turn/start', { turn: 1 }, 1_000)
    emit('nudge-session', 'assistant/message', {
      turn: 1, step: 1, message: {}, stream: [],
    }, 1_100)
    expect(injectedTexts(await stepDecision(agent, 1))).toEqual([])
    emit('nudge-session', 'tool/call', {
      turn: 1, step: 1, callId: 'n1', name: 'write', arguments: JSON.stringify({ file_path: 'x' }),
    }, 1_200)
    const nudged = injectedTexts(await stepDecision(agent, 1))
    expect(nudged).toHaveLength(1)
    expect(nudged[0]?.startsWith(`[rule:${guard.GUARD_RULE_IDS.closureNudge}]`)).toBe(true)
    expect(injectedTexts(await stepDecision(agent, 1))).toEqual([])
  })

  it('与澄清提问 / 终态汇报 / 已有证据三条路径互斥', async () => {
    const cases: Array<[string, string, number]> = [
      ['nudge-ask', 'ask_user_question', 2],
      ['nudge-present', 'present', 3],
      ['nudge-evidence', 'alioth_verify', 4],
    ]
    for (const [sessionId, toolName, turn] of cases) {
      const agent = fakeAgent(sessionId)
      emit(sessionId, 'turn/start', { turn }, 2_000)
      emit(sessionId, 'tool/call', {
        turn, step: 1, callId: `${sessionId}-a`, name: 'write', arguments: '{}',
      }, 2_100)
      emit(sessionId, 'tool/call', {
        turn, step: 1, callId: `${sessionId}-b`, name: toolName, arguments: '{}',
      }, 2_200)
      expect(injectedTexts(await stepDecision(agent, turn))).toEqual([])
    }
  })
})

describe('turn 预算', () => {
  it('墙钟超限 → 阻断下一步一次（原因带规则码前缀）', async () => {
    const agent = fakeAgent('budget-session')
    emit('budget-session', 'turn/start', { turn: 1 }, 10_000)
    emit('budget-session', 'turn/end', { turn: 1, reason: { kind: 'completed' } }, 12_000)
    const blocked = await stepDecision(agent, 2)
    expect(blocked.kind).toBe('reject')
    expect((await stepDecision(agent, 2)).kind).toBe('enter')
  })

  it('步数超限 → 同样阻断下一步', async () => {
    const agent = fakeAgent('steps-session')
    emit('steps-session', 'turn/start', { turn: 1 }, 0)
    for (const step of [1, 2, 3]) {
      emit('steps-session', 'step/start', { turn: 1, step }, step)
    }
    emit('steps-session', 'turn/end', { turn: 1, reason: { kind: 'completed' } }, 10)
    expect((await stepDecision(agent, 2)).kind).toBe('reject')
  })
})

describe('服务面', () => {
  it('whitelistSource 走模型分发的 _runtime.yaml（可读 → file）', async () => {
    const report = await ctx.aliothGuard.whitelistSource()
    expect(report.source).toBe('file')
    expect(report.reason).toContain('skill-adapters/_runtime.yaml')
    expect(report.programs).toContain('bun')
  })

  it('usage 汇总本会话模型调用（成本口径不可得时显式 unavailable）', () => {
    emit('usage-session', 'turn/start', { turn: 1 }, 1_000)
    emit('usage-session', 'step/start', { turn: 1, step: 1 }, 1_000)
    emit('usage-session', 'assistant/message', {
      turn: 1,
      step: 1,
      message: { source: { kind: 'model', provider: 'fixture', model: 'deepseek-chat' } },
      stream: [],
      usage: { inputTokens: 100, outputTokens: 20, totalTokens: 120 },
    }, 1_500)
    emit('usage-session', 'turn/end', { turn: 1, reason: { kind: 'completed' } }, 1_600)
    const summary = ctx.aliothGuard.usage('usage-session')
    expect(summary.total).toEqual({ tokensIn: 100, tokensOut: 20, calls: 1 })
    expect(summary.byModel['deepseek-chat']).toEqual({ tokensIn: 100, tokensOut: 20, calls: 1 })
    expect(summary.turns).toEqual([{ turn: 1, wallMs: 500, calls: 1 }])
    // 内置默认价表（DeepSeek 牌价）让成本口径从第一轮起可得；部署仍可用
    // priceTable 文件整体覆盖（给 `{}` 即显式 unavailable）。
    expect(summary.cost).toEqual({ kind: 'estimated', totalCents: 0.036 })
  })
})

describe('task anchor after compaction (upstream TaskAnchor parity)', () => {
  it('re-injects disk flow-plan goal + top-2 core_constraints once per successful compaction, not on failed compaction', async () => {
    const sessionId = 'anchor-compact-session'
    const appDir = path.join(preProcRoot, 'AnchorNs', 'Apps', 'anchor-app')
    await mkdir(appDir, { recursive: true })
    await writeFile(
      path.join(appDir, 'flow-plan.json'),
      JSON.stringify({
        app_meta: { goal: '保持库存账务一致' },
        core_constraints: ['同一 App 内多 Block 数据同源', '必须使用 ReferenceSelect', '第三条不应进核心锚'],
      }),
    )
    // Observe a workflow call so scopeKey {namespace, app} resolves synchronously.
    emit(sessionId, 'tool/call', {
      callId: 'call-anchor-1',
      name: 'alioth_workflow_step',
      arguments: JSON.stringify({ namespace: 'AnchorNs', app: 'anchor-app' }),
    }, 50_000)

    emit(sessionId, 'compaction/end', { compactionId: 'cmp-failed', error: 'boom' }, 50_100)
    expect(injectedTexts(await stepDecision(fakeAgent(sessionId), 91))).toEqual([])

    emit(sessionId, 'compaction/end', { compactionId: 'cmp-1', turn: 91 }, 50_200)
    const first = injectedTexts(await stepDecision(fakeAgent(sessionId), 91))
    expect(first).toHaveLength(1)
    expect(first[0]).toContain('[任务锚（压缩后常驻重注）]')
    expect(first[0]).toContain('goal（原始任务目标）：\n保持库存账务一致')
    expect(first[0]).toContain('同一 App 内多 Block 数据同源')
    expect(first[0]).toContain('必须使用 ReferenceSelect')
    expect(first[0]).not.toContain('第三条不应进核心锚')

    // Same compaction id never re-injects; a later failed compaction does not re-inject either.
    expect(injectedTexts(await stepDecision(fakeAgent(sessionId), 92))).toEqual([])
    emit(sessionId, 'compaction/end', { compactionId: 'cmp-failed-2', error: 'aborted' }, 50_300)
    expect(injectedTexts(await stepDecision(fakeAgent(sessionId), 93))).toEqual([])

    // A subsequent successful compaction re-anchors from updated disk truth.
    await writeFile(
      path.join(appDir, 'flow-plan.json'),
      JSON.stringify({ app_meta: { goal: '更新后的目标' }, core_constraints: ['新约束'] }),
    )
    emit(sessionId, 'compaction/end', { compactionId: 'cmp-2', turn: 94 }, 50_400)
    const second = injectedTexts(await stepDecision(fakeAgent(sessionId), 94))
    expect(second).toHaveLength(1)
    expect(second[0]).toContain('更新后的目标')
    expect(second[0]).toContain('新约束')
  })
})
