import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { afterEach, describe, expect, it } from 'vitest'
import { apply } from '../src/index.ts'
import { resolveVerifyBridgeBinary, runVerifyBridge } from '../src/verify-bridge.ts'

const cleanups: string[] = []
const savedEnv = process.env.ALIOTH_VERIFY_BRIDGE_BIN

function makeDir(tag: string): string {
  const dir = mkdtempSync(path.join(tmpdir(), `verify-bridge-${tag}-`))
  cleanups.push(dir)
  return dir
}

afterEach(() => {
  if (savedEnv === undefined) delete process.env.ALIOTH_VERIFY_BRIDGE_BIN
  else process.env.ALIOTH_VERIFY_BRIDGE_BIN = savedEnv
  while (cleanups.length > 0) {
    rmSync(cleanups.pop()!, { recursive: true, force: true })
  }
})

function writeStub(name: string, body: string): string {
  const file = path.join(makeDir('stub'), name)
  writeFileSync(file, `#!/usr/bin/env node\n${body}\n`, { mode: 0o755 })
  chmodSync(file, 0o755)
  return file
}

function writeBinaryFile(filePath: string): string {
  mkdirSync(path.dirname(filePath), { recursive: true })
  writeFileSync(filePath, '#!/usr/bin/env node\nprocess.exit(0)\n', { mode: 0o755 })
  chmodSync(filePath, 0o755)
  return filePath
}

describe('resolveVerifyBridgeBinary', () => {
  it('prioritizes explicit config over env, release over debug, and throws actionable error when missing', () => {
    const metaRoot = makeDir('meta')
    delete process.env.ALIOTH_VERIFY_BRIDGE_BIN
    const release = path.join(metaRoot, 'Meta', 'backend', 'target', 'release', 'app_agent_verify_bridge')
    const debug = path.join(metaRoot, 'Meta', 'backend', 'target', 'debug', 'app_agent_verify_bridge')

    expect(() => resolveVerifyBridgeBinary(metaRoot)).toThrow(/cargo build --manifest-path Meta\/backend\/Cargo\.toml -p app-agent --bin app_agent_verify_bridge/)
    expect(() => resolveVerifyBridgeBinary(metaRoot)).toThrow(/ALIOTH_VERIFY_BRIDGE_BIN/)

    writeBinaryFile(debug)
    expect(resolveVerifyBridgeBinary(metaRoot)).toBe(debug)

    writeBinaryFile(release)
    expect(resolveVerifyBridgeBinary(metaRoot)).toBe(release)

    const envBin = path.join(makeDir('env'), 'env-bridge')
    process.env.ALIOTH_VERIFY_BRIDGE_BIN = envBin
    expect(resolveVerifyBridgeBinary(metaRoot)).toBe(envBin)
    expect(resolveVerifyBridgeBinary(metaRoot, '/explicit/verify-bridge')).toBe('/explicit/verify-bridge')
  })
})

describe('runVerifyBridge', () => {
  it('passes argv flags only when provided and supports jsonReportPath', async () => {
    const stub = writeStub('echo-bridge', `
const argv = process.argv.slice(2)
process.stdout.write(JSON.stringify({ tool: 'verify_artifacts', success: true, data: { violation_count: 0, failure_count: 0, echoedArgs: argv }, error: null }))
`)
    const root = makeDir('ws')
    const minimal = await runVerifyBridge(root, { tool: 'verify_artifacts', namespace: 'WZ', app: 'demo' }, { binPath: stub })
    expect(minimal.ok).toBe(true)
    expect(minimal.data.echoedArgs).toEqual(['--tool', 'verify_artifacts', '--root', root, '--namespace', 'WZ', '--app', 'demo'])

    const full = await runVerifyBridge(root, {
      tool: 'verify_artifacts',
      namespace: 'WZ',
      app: 'demo',
      goal: 'ship it',
      timeoutSecs: 120,
      skipProgramGates: true,
    }, { binPath: stub, jsonReportPath: '/tmp/report.json' })
    expect(full.data.echoedArgs).toEqual([
      '--tool', 'verify_artifacts', '--root', root, '--namespace', 'WZ', '--app', 'demo',
      '--goal', 'ship it', '--timeout-secs', '120', '--skip-program-gates', '--json-report', '/tmp/report.json',
    ])
  })

  it('computes honest ok verdicts for verify_artifacts and e2e_verify and separates degraded flag', async () => {
    const stub = writeStub('verdict-bridge', `
const args = process.argv.slice(2)
const mode = args[args.indexOf('--app') + 1]
let data
if (args[2] === '--root' && mode === 'clean') {
  data = { violation_count: 0, failure_count: 0, program_checks_degraded: true }
} else if (mode === 'dirty') {
  data = { violation_count: 2, violations: [{ dimension: 'contract', message: 'bad' }], failure_count: 0 }
} else if (mode === 'degraded') {
  data = { ok: false, passed: false, status: 'degraded', degraded: true }
} else {
  data = { ok: true, passed: true, status: 'verified' }
}
if (process.env.STUB_NOISY_STDOUT === '1') process.stdout.write('bridge log line\\n')
process.stdout.write(JSON.stringify({ tool: 'x', success: true, data, error: null }) + '\\n')
`)
    process.env.STUB_NOISY_STDOUT = '1'
    try {
      const degradedPass = await runVerifyBridge('/tmp', { tool: 'verify_artifacts', namespace: 'WZ', app: 'clean' }, { binPath: stub })
      expect(degradedPass.ok).toBe(true)
      expect(degradedPass.bridgeDegraded).toBe(true)

      const dirty = await runVerifyBridge('/tmp', { tool: 'verify_artifacts', namespace: 'WZ', app: 'dirty' }, { binPath: stub })
      expect(dirty.ok).toBe(false)

      const e2eDegraded = await runVerifyBridge('/tmp', { tool: 'e2e_verify', namespace: 'WZ', app: 'degraded' }, { binPath: stub })
      expect(e2eDegraded.ok).toBe(false)
      expect(e2eDegraded.bridgeDegraded).toBe(true)

      const e2ePass = await runVerifyBridge('/tmp', { tool: 'e2e_verify', namespace: 'WZ', app: 'pass' }, { binPath: stub })
      expect(e2ePass.ok).toBe(true)
      expect(e2ePass.bridgeDegraded).toBe(false)
    } finally {
      delete process.env.STUB_NOISY_STDOUT
    }
  })

  it('rejects on non-zero exit and truncates stderr tail to at most 2000 chars', async () => {
    const stub = writeStub('fail-bridge', `
process.stderr.write('x'.repeat(5000) + 'bridge fatal tail')
process.exit(2)
`)
    await expect(runVerifyBridge('/tmp', { tool: 'verify_artifacts', namespace: 'WZ', app: 'demo' }, { binPath: stub }))
      .rejects.toThrow(/退出码 2/)
    let message = ''
    await runVerifyBridge('/tmp', { tool: 'verify_artifacts', namespace: 'WZ', app: 'demo' }, { binPath: stub }).catch((err: unknown) => {
      message = err instanceof Error ? err.message : String(err)
    })
    expect(message).toContain('bridge fatal')
    expect(message.length).toBeLessThan(2200)
  })
})

describe('tool integration', () => {
  it('wires alioth_verify_artifacts end-to-end with derived workspace root and verifyBridgeBin config', async () => {
    const ws = makeDir('tool-ws')
    const preProcRoot = path.join(ws, 'Pre-Proc')
    mkdirSync(preProcRoot, { recursive: true })
    const expectedWs = ws
    const stub = writeStub('tool-bridge', `
const argv = process.argv.slice(2)
const root = argv[argv.indexOf('--root') + 1]
const app = argv[argv.indexOf('--app') + 1]
const pass = root === ${JSON.stringify(expectedWs)} && app === 'good'
process.stdout.write(JSON.stringify({
  tool: 'verify_artifacts',
  success: true,
  data: { violation_count: pass ? 0 : 3, violations: pass ? [] : [{ message: 'root mismatch or bad app' }], failure_count: 0, root },
  error: null,
}))
`)
    const tools = new Map<string, { execute: (args: Record<string, unknown>) => Promise<Record<string, unknown>> }>()
    const fakeCtx = {
      tools: {
        register: (def: { name: string; execute: (args: Record<string, unknown>) => Promise<Record<string, unknown>> }) => {
          tools.set(def.name, def)
        },
      },
      get: () => undefined,
    }
    apply(fakeCtx as never, { preProcRoot, approvalMode: 'bypass', verifyBridgeBin: stub })
    const verifyTool = tools.get('alioth_verify_artifacts')
    expect(verifyTool).toBeDefined()
    const passResult = await verifyTool!.execute({ namespace: 'WZ', app: 'good' })
    expect(passResult.ok).toBe(true)
    expect(passResult.violationCount).toBe(0)
    const failResult = await verifyTool!.execute({ namespace: 'WZ', app: 'other' })
    expect(failResult.ok).toBe(false)
    expect(failResult.violationCount).toBe(3)
    expect(tools.has('alioth_e2e_verify')).toBe(true)
  })
})
