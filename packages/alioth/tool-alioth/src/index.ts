/**
 * Model-facing Alioth app-artifact tools. Four tools:
 * - `alioth_app_list` — enumerate apps under a namespace (or all namespaces)
 *   with contract validity per app; the discovery entry for the model.
 * - `alioth_app_inspect` — read-only validation of an existing `app.json`.
 * - `alioth_app_write` — generate a validated app artifact tree (app.json,
 *   module.json per module, extensions/*.yaml skeletons, Sources/ dirs) under
 *   the configured Pre-Proc root. Write goes through the approval seam when
 *   the deployment composes one (`approvalMode: 'required'`); otherwise the
 *   deployment must choose `'bypass'` explicitly.
 * - `alioth_app_configure` — merge enrichment fields AND grow the app
 *   (add modules/blocks) programmatically.
 * @module @dsh-alioth/tool-alioth
 */

import { existsSync } from 'node:fs'
import { mkdir, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import path from 'node:path'
import type { Context } from '@deepseek-ai/cordis'
import z from '@deepseek-ai/schemastery'
import { defineTool, type ToolRunContext } from '@deepseek-ai/dsh-tools'
import { generateApp, generateExtensions, generateModule, generateNamespaceWorkspace, generateService, sourceModuleDirs, validateArtifact, displayModelVersion, modelVersionAnchor, satisfiesModelVersion } from '@dsh-alioth/gen-alioth'
import { validateCoordinates, flowPlanFromWire, } from '@dsh-alioth/skill-alioth'
import type {} from '@deepseek-ai/dsh-user-approval'
import { findFrameworkBackend, runBridgeGenerate, verifyCargoCompile, type CargoVerifyMode } from './gen-bridge.ts'
import { runVerifyBridge } from './verify-bridge.ts'
import { ensureModelSchemaRefDatabase } from './model-schema-ref.ts'
import { verifyScaffoldEntityTables, type ScaffoldOpenHandle } from './scaffold-entity-verify.ts'
import { registerKnowledgeVerifyTools } from './knowledge-verify-tools.ts'
import { registerModelingBridgeTools } from './modeling-tools.ts'
import { registerAppAgentTools } from './app-agent-tools.ts'

export const name = 'tool-alioth'
export const inject = ['tools']

/** Deployment choice: the Alioth Pre-Proc artifact tree root (e.g. `<repo>/Pre-Proc`). */
export interface Config {
  preProcRoot: string
  /**
   * Write-approval mode for `alioth_app_write`. `'required'` fails the write
   * without a composed ApprovalService and routes every write through it
   * (grant = `allowed-once`); `'bypass'` writes without asking — choose it
   * only for unattended/CI deployments.
   */
  approvalMode?: 'required' | 'bypass'
  /** `ontology-gen-bridge` binary path (fallback env `ALIOTH_GEN_BRIDGE_BIN`). */
  genBridgeBin?: string
  /** Test seam for opening the reference DB when verifying scaffold entity tables (defaults to env-alioth `acquirePostgres`). */
  scaffoldOpenRefHandle?: ScaffoldOpenHandle
  /** `app_agent_verify_bridge` binary path (fallback env `ALIOTH_VERIFY_BRIDGE_BIN`). */
  verifyBridgeBin?: string
  /** DSN handed to `app_agent_verify_bridge` for AppAgent `ctx.pool` tools (fallback env `ALIOTH_DATABASE_URL`; empty string forces offline pool). */
  verifyDatabaseUrl?: string
  /** Read-only DSN of a database containing physical isahl tables (fallback env `ALIOTH_MODEL_SCHEMA_DATABASE_URL`). */
  modelSchemaDatabaseUrl?: string
  /** Rust compile verification policy (fallback env `ALIOTH_CARGO_VERIFY`, default `if-available`). */
  cargoVerify?: CargoVerifyMode
}

/** Schemastery configuration for the alioth tool consumer. */
export const Config: z<Config> = z.object({
  preProcRoot: z.string().required(),
  approvalMode: z.union(['required', 'bypass'] as const).default('bypass'),
  genBridgeBin: z.string(),
  verifyBridgeBin: z.string(),
  verifyDatabaseUrl: z.string(),
  modelSchemaDatabaseUrl: z.string(),
  cargoVerify: z.union(['required', 'if-available', 'off'] as const),
})

/** Alioth namespace contract: `^[A-Z][a-zA-Z0-9-]*$` (Gateway runtime requirement). */
const NAMESPACE_PATTERN_RE = /^[A-Z][a-zA-Z0-9-]*$/

/** App code is a directory name under `Apps/`: letters, digits, hyphens only. */
const APP_PATTERN_RE = /^[a-zA-Z0-9][a-zA-Z0-9-]*$/

/** Module id lives under `Sources/Modules/` and `config.modules`: same charset as app code. */
const MODULE_PATTERN_RE = /^[a-zA-Z0-9][a-zA-Z0-9-]*$/

/** Fields an Alioth `app.json` must carry; anything else is reported, not rejected. */
const REQUIRED_FIELDS = ['id', 'code', 'namespace', 'name', 'version', 'config'] as const

function asString(value: unknown): string | null {
  return typeof value === 'string' ? value : null
}

function asStringArray(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string') : []
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/** Version used for newly grown modules when the existing app.json lacks one. */
const DEFAULT_VERSION = '0.1.0'

/**
 * The slice of `ctx.aliothEnv` this plugin reads. Deliberately structural and optional:
 * artifact writing must not require a database, and `modelInfo()` resolves the model source
 * alone (no registry bootstrap) — so a deployment that only writes artifacts still gets the
 * version stamped into them, and one without the env service falls back to the contract floor.
 */
interface ModelInfoSource {
  modelInfo(): Promise<{ readonly version: string }>
}

/** The deployment's model version, or null when the env service is absent/unresolvable. */
async function modelInfoOf(ctx: Context): Promise<{ readonly version: string } | null> {
  try {
    const env = ctx.get('aliothEnv') as ModelInfoSource | undefined
    if (typeof env?.modelInfo !== 'function') return null
    return { version: (await env.modelInfo()).version }
  } catch {
    return null
  }
}

/**
 * Route one tool call through the composed ApprovalService when the deployment
 * chose `approvalMode: 'required'`. Grants are `allowed-once`; anything else
 * fails the call. Shared by every destructive/persisting tool.
 */
async function requestApproval(
  ctx: Context,
  exec: ToolRunContext,
  toolName: string,
  reason: string,
): Promise<void> {
  const approval = ctx.get('approval')
  if (approval === undefined) {
    throw new Error(`${toolName}: approvalMode=required but no ApprovalService is composed`)
  }
  if (exec.agent === undefined) {
    throw new Error(`${toolName}: approvalMode=required but the call has no agent to route approval`)
  }
  const outcome = await approval.request({
    agent: exec.agent,
    toolName,
    callId: exec.callId,
    reason,
    signal: exec.signal,
  })
  if (outcome !== 'allowed-once') {
    throw new Error(`${toolName}: denied by approval (${outcome})`)
  }
}

/**
 * Register the `alioth_app_inspect` and `alioth_app_write` tools on `ctx.tools`.
 * @param ctx - registrant context carrying the tool registry.
 * @param config - deployment's explicit Pre-Proc root and approval posture.
 */
export function apply(ctx: Context, config: Config): void {
  const root = path.resolve(config.preProcRoot)
  const approvalMode = config.approvalMode ?? 'bypass'

  ctx.tools.register(defineTool({
    name: 'alioth_app_list',
    description:
      'Enumerate Alioth apps under the configured Pre-Proc tree. With `namespace`, lists the '
      + 'apps of that namespace; without it, lists every namespace and its apps. Each app '
      + 'entry carries code, name, version, status, module ids, and contract validity — '
      + 'invalid artifacts are flagged, not hidden. Use this to discover existing apps '
      + 'before creating or extending one; never guess an app code.',
    parameters: {
      namespace: {
        type: 'string',
        description: 'Optional namespace filter — resolve with alioth_workspace_current first; omit = all namespaces. Letters, digits, hyphens only.',
      },
    },
    output: {
      schema: {
        type: 'object',
        additionalProperties: false,
        properties: {
          namespaces: {
            type: 'array',
            required: true,
            items: {
              type: 'object',
              additionalProperties: false,
              properties: {
                namespace: { type: 'string', required: true },
                apps: {
                  type: 'array',
                  required: true,
                  items: {
                    type: 'object',
                    additionalProperties: false,
                    properties: {
                      code: { type: 'string', required: true },
                      name: { type: 'string', required: true },
                      version: { type: 'string', required: true },
                      status: { type: 'string', required: true },
                      modules: { type: 'array', required: true, items: { type: 'string' } },
                      valid: { type: 'boolean', required: true },
                      missing: { type: 'array', required: true, items: { type: 'string' } },
                    },
                  },
                },
              },
            },
          },
        },
      },
      render: (_args, value) => [{
        type: 'text',
        text: value.namespaces
          .map((ns: { namespace: string; apps: Array<{ code: string; valid: boolean }> }) =>
            `${ns.namespace}: ${ns.apps.length} app(s) — ${ns.apps.map(app => `${app.code}${app.valid ? '' : ' (invalid)'}`).join(', ') || 'none'}`)
          .join('\n'),
      }],
    },
    async execute(args) {
      if (args.namespace !== undefined && !NAMESPACE_PATTERN_RE.test(args.namespace)) {
        throw new Error(`alioth_app_list: invalid namespace ${JSON.stringify(args.namespace)} (expected ^[A-Z][a-zA-Z0-9-]*$)`)
      }
      const namespaceDirs = args.namespace === undefined
        ? await readdir(root, { withFileTypes: true }).then(entries =>
          entries.filter(entry => entry.isDirectory() && !entry.name.startsWith('.')).map(entry => entry.name)).catch(() => [])
        : [args.namespace]
      const namespaces: Array<{
        namespace: string
        apps: Array<{
          code: string
          name: string
          version: string
          status: string
          modules: string[]
          valid: boolean
          missing: string[]
        }>
      }> = []
      for (const namespace of namespaceDirs) {
        const appsRoot = path.join(root, namespace, 'Apps')
        const appDirs = await readdir(appsRoot, { withFileTypes: true }).then(entries =>
          entries.filter(entry => entry.isDirectory() && !entry.name.startsWith('.')).map(entry => entry.name)).catch(() => [])
        const apps: Array<{
          code: string
          name: string
          version: string
          status: string
          modules: string[]
          valid: boolean
          missing: string[]
        }> = []
        for (const app of appDirs) {
          const appFile = path.join(appsRoot, app, 'app.json')
          let parsed: unknown
          let parseError: string | null = null
          try {
            parsed = JSON.parse(await readFile(appFile, 'utf8'))
          } catch (error) {
            parseError = error instanceof Error ? error.message : String(error)
          }
          if (parseError !== null || typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
            apps.push({
              code: app,
              name: '',
              version: '',
              status: '',
              modules: [],
              valid: false,
              missing: REQUIRED_FIELDS.slice(),
            })
            continue
          }
          const record = parsed as Record<string, unknown>
          const configObj = typeof record.config === 'object' && record.config !== null
            ? record.config as Record<string, unknown>
            : {}
          const validation = validateArtifact('app', record)
          apps.push({
            code: asString(record.code) ?? app,
            name: asString(record.name) ?? '',
            version: asString(record.version) ?? '',
            status: asString(record.status) ?? '',
            modules: asStringArray(configObj.modules),
            valid: validation.valid,
            missing: validation.valid ? [] : REQUIRED_FIELDS.filter(key => !(key in record)),
          })
        }
        apps.sort((a, b) => String(a.code).localeCompare(String(b.code)))
        namespaces.push({ namespace, apps })
      }
      namespaces.sort((a, b) => String(a.namespace).localeCompare(String(b.namespace)))
      return { namespaces }
    },
    presentCall: args => ({
      card: 'generic',
      title: args.namespace === undefined ? 'List Alioth apps' : `List Alioth apps in ${args.namespace}`,
      kind: 'other',
      rawInput: args.namespace === undefined ? {} : { namespace: args.namespace },
    }),
  }))

  ctx.tools.register(defineTool({
    name: 'alioth_app_inspect',
    description:
      'Inspect an Alioth app artifact (app.json) under the configured Pre-Proc tree. '
      + 'Returns the app code, version, namespace, status, description, brand, goal, '
      + 'non-scope, required modules and blocks, routing, navigation groups, roles, and '
      + 'any missing required fields — the full readback of everything app_write and '
      + 'app_configure can set. Use this before creating or extending an Alioth app so '
      + 'the model reads the real artifact — never guess an app\'s contents.',
    parameters: {
      namespace: {
        type: 'string',
        required: true,
        description: 'The caller\'s own workspace namespace — resolve with alioth_workspace_current first. Letters, digits, hyphens only.',
      },
      app: {
        type: 'string',
        required: true,
        description: 'App code as in the directory name under Apps/, e.g. "ai-i-need-a". Letters, digits, hyphens only.',
      },
    },
    output: {
      schema: {
        type: 'object',
        additionalProperties: false,
        properties: {
          code: { type: 'string', required: true },
          name: { type: 'string', required: true },
          version: { type: 'string', required: true },
          namespace: { type: 'string', required: true },
          minAliothVersion: { type: 'string', required: true },
          status: { type: 'string', required: true },
          description: { type: 'string', required: true },
          goal: { type: 'string', required: true },
          nonScope: { type: 'array', required: true, items: { type: 'string' } },
          brand: {
            type: 'object', required: true, additionalProperties: false,
            properties: {
              primary: { type: 'string' },
              logo: { type: 'string' },
            },
          },
          modules: { type: 'array', required: true, items: { type: 'string' } },
          blocks: { type: 'array', required: true, items: { type: 'string' } },
          routing: {
            type: 'object', required: true, additionalProperties: false,
            properties: {
              base: { type: 'string', required: true },
              defaultRoute: { type: 'string', required: true },
            },
          },
          navigationGroups: { type: 'array', required: true, items: { type: 'string' } },
          roles: {
            type: 'object', required: true, additionalProperties: false,
            properties: {
              defaultRoles: { type: 'array', required: true, items: { type: 'string' } },
              adminRoles: { type: 'array', required: true, items: { type: 'string' } },
            },
          },
          missing: { type: 'array', required: true, items: { type: 'string' } },
          /** The model this deployment consumes ('' when the env service is unreachable). */
          modelVersion: { type: 'string', required: true },
          /** Whether the deployment's model satisfies this artifact's declared minimum. */
          modelVersionSatisfied: { type: 'boolean', required: true },
        },
      },
      render: (_args, value) => [{
        type: 'text',
        text: `Alioth app ${value.namespace}/${value.code} v${value.version}: `
          + `${value.modules.length} modules, ${value.blocks.length} blocks`
          + `, model dependency >=${value.minAliothVersion}`
          + (value.modelVersion === '' ? ' (deployment model unknown)' : ` on model ${value.modelVersion}${value.modelVersionSatisfied ? '' : ' — NOT satisfied'}`)
          + (value.missing.length > 0 ? `, missing required: ${value.missing.join(', ')}` : ''),
      }],
    },
    async execute(args) {
      // The parameter schema DSL cannot express `pattern`, so validate the
      // free-form strings here — before any path resolution. This is the
      // security boundary that keeps reads inside preProcRoot.
      if (!NAMESPACE_PATTERN_RE.test(args.namespace)) {
        throw new Error(`alioth_app_inspect: invalid namespace ${JSON.stringify(args.namespace)} (expected ^[A-Z][a-zA-Z0-9-]*$)`)
      }
      if (!APP_PATTERN_RE.test(args.app)) {
        throw new Error(`alioth_app_inspect: invalid app code ${JSON.stringify(args.app)} (expected ^[a-zA-Z0-9][a-zA-Z0-9-]*$)`)
      }
      const resolved = path.resolve(root, args.namespace, 'Apps', args.app, 'app.json')
      // Invariant: the namespace/app patterns exclude separators, so the resolved path
      // always stays under preProcRoot. Assert it rather than silently widening.
      if (!resolved.startsWith(root + path.sep)) {
        throw new Error(`alioth_app_inspect: path escapes preProcRoot: ${resolved}`)
      }
      let raw: string
      try {
        raw = await readFile(resolved, 'utf8')
      } catch (error) {
        const isMissing = error instanceof Error
          && 'code' in error
          && (error as NodeJS.ErrnoException).code === 'ENOENT'
        throw new Error(isMissing
          ? `alioth_app_inspect: no app.json at ${resolved}`
          : `alioth_app_inspect: failed to read ${resolved}: ${error instanceof Error ? error.message : String(error)}`)
      }
      let parsed: unknown
      try {
        parsed = JSON.parse(raw)
      } catch (error) {
        throw new Error(`alioth_app_inspect: invalid JSON in ${resolved}: ${error instanceof Error ? error.message : String(error)}`)
      }
      if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
        throw new Error(`alioth_app_inspect: app.json must be a JSON object: ${resolved}`)
      }
      const record = parsed as Record<string, unknown>
      const configObj = typeof record.config === 'object' && record.config !== null
        ? record.config as Record<string, unknown>
        : {}
      const routingObj = typeof record.routing === 'object' && record.routing !== null
        ? record.routing as Record<string, unknown>
        : {}
      const permissions = typeof record.permissions === 'object' && record.permissions !== null
        ? record.permissions as Record<string, unknown>
        : {}
      const navigation = Array.isArray(record.navigation) ? record.navigation : []
      const navigationGroups = navigation.map((group): string => {
        if (typeof group === 'object' && group !== null && 'group' in group) {
          const label = (group as Record<string, unknown>).group
          return typeof label === 'string' ? label : '<unnamed>'
        }
        return '<unnamed>'
      })
      const brand = typeof record.brand === 'object' && record.brand !== null
        ? record.brand as Record<string, unknown>
        : {}
      const deploymentModel = await modelInfoOf(ctx)
      return {
        code: asString(record.code) ?? '',
        name: asString(record.name) ?? '',
        version: asString(record.version) ?? '',
        namespace: asString(record.namespace) ?? '',
        minAliothVersion: asString(record.min_alioth_version) ?? '',
        status: asString(record.status) ?? '',
        description: asString(record.description) ?? '',
        goal: asString(record.goal) ?? '',
        nonScope: asStringArray(record.non_scope),
        brand: {
          primary: asString(brand.primary) ?? '',
          logo: asString(brand.logo) ?? '',
        },
        modules: asStringArray(configObj.modules),
        blocks: asStringArray(configObj.blocks),
        routing: {
          base: asString(routingObj.base) ?? '',
          defaultRoute: asString(routingObj.defaultRoute) ?? '',
        },
        navigationGroups,
        roles: {
          defaultRoles: asStringArray(permissions.defaultRoles),
          adminRoles: asStringArray(permissions.adminRoles),
        },
        missing: REQUIRED_FIELDS.filter(key => !(key in record)),
        // 依赖显示：产物声明的下限 vs 部署实际提供的模型。任一侧不可判定（env 不可达 /
        // 版本非发行形态）即如实报 false——显示面不猜。
        modelVersion: displayModelVersion(deploymentModel?.version ?? ''),
        modelVersionSatisfied: satisfiesModelVersion(
          asString(record.min_alioth_version) ?? '',
          deploymentModel?.version ?? '',
        ) ?? false,
      }
    },
    presentCall: args => ({
      card: 'generic',
      title: `Inspect Alioth app ${args.namespace}/${args.app}`,
      kind: 'other',
      rawInput: { namespace: args.namespace, app: args.app },
    }),
  }))

  ctx.tools.register(defineTool({
    name: 'alioth_app_write',
    description:
      'Generate and persist a validated Alioth app artifact tree: app.json, module.json '
      + 'per module, extensions/*.yaml skeletons, and Sources/Modules/* directories — all '
      + 'under Pre-Proc/{namespace}/Apps/{code}/. Generated app.json/module.json always '
      + 'pass the in-repo contracts before anything is written. Refuses to overwrite an '
      + 'existing app: inspect it first. Requires approval when the deployment sets '
      + 'approvalMode=required. Pass `plan` (the flow-plan wire form) to have the extension '
      + 'files generated FROM the plan — constraints/rules/statemachines/workflows/profiles, '
      + 'deterministically, zero LLM; omit it and you get honest empty skeletons.',
    parameters: {
      namespace: {
        type: 'string',
        required: true,
        description: 'The caller\'s own workspace namespace — resolve with alioth_workspace_current first. Letters, digits, hyphens only.',
      },
      code: {
        type: 'string',
        required: true,
        description: 'New app code (directory name under Apps/). Letters, digits, hyphens only.',
      },
      name: {
        type: 'string',
        required: true,
        description: 'Human-readable app name.',
      },
      description: {
        type: 'string',
        description: 'Optional one-line app description (contract-declared field).',
      },
      modules: {
        type: 'array',
        required: true,
        items: {
          type: 'object',
          additionalProperties: false,
          properties: {
            id: { type: 'string', required: true },
            name: { type: 'string', required: true },
            description: { type: 'string' },
            icon: { type: 'string' },
          },
        },
        description: 'Module specs: id (hyphenated), name, optional description/icon.',
      },
      blocks: {
        type: 'array',
        items: { type: 'string' },
        description: 'Block ids to declare in config.blocks.',
      },
      navigation: {
        type: 'array',
        items: {
          type: 'object',
          additionalProperties: false,
          properties: {
            group: { type: 'string', required: true },
            icon: { type: 'string' },
            modules: { type: 'array', items: { type: 'string' }, required: true },
          },
        },
        description: 'Navigation groups; defaults to one 系统管理 group over all modules.',
      },
      defaultRoles: { type: 'array', items: { type: 'string' } },
      adminRoles: { type: 'array', items: { type: 'string' } },
      version: { type: 'string', description: 'App version; default 0.1.0.' },
      base: { type: 'string', description: 'Routing base; default /apps/{code}.' },
      defaultRoute: { type: 'string', description: 'Default route; default first module.' },
      brand: {
        type: 'object', additionalProperties: false,
        properties: {
          primary: { type: 'string', description: 'Primary brand color (hex).' },
          logo: { type: 'string', description: 'Logo asset path.' },
        },
      },
      goal: { type: 'string', description: 'App goal (17-field alignment).' },
      nonScope: { type: 'array', items: { type: 'string' }, description: 'Explicit non-scope statements.' },
      plan: {
        type: 'json',
        description: 'Optional flow plan (flow-plan.json wire form: constraints/business_rules/workflow_steps/'
          + 'created_modules/ontology_model_json/…). When given, extensions/*.yaml are derived from it; '
          + 'a malformed plan is rejected instead of silently generating skeletons.',
      },
    },
    output: {
      schema: {
        type: 'object',
        additionalProperties: false,
        properties: {
          namespace: { type: 'string', required: true },
          code: { type: 'string', required: true },
          files: { type: 'array', required: true, items: { type: 'string' } },
          moduleIds: { type: 'array', required: true, items: { type: 'string' } },
        },
      },
      render: (_args, value) => [{
        type: 'text',
        text: `Wrote Alioth app ${value.namespace}/${value.code}: ${value.files.length} files, modules ${value.moduleIds.join(', ')}`,
      }],
    },
    async execute(args, exec) {
      if (!NAMESPACE_PATTERN_RE.test(args.namespace)) {
        throw new Error(`alioth_app_write: invalid namespace ${JSON.stringify(args.namespace)} (expected ^[A-Z][a-zA-Z0-9-]*$)`)
      }
      if (!APP_PATTERN_RE.test(args.code)) {
        throw new Error(`alioth_app_write: invalid app code ${JSON.stringify(args.code)} (expected ^[a-zA-Z0-9][a-zA-Z0-9-]*$)`)
      }
      const modules = args.modules.map((module: { id: string; name: string; description?: string; icon?: string }) => {
        if (!MODULE_PATTERN_RE.test(module.id)) {
          throw new Error(`alioth_app_write: invalid module id ${JSON.stringify(module.id)} (expected ^[a-zA-Z0-9][a-zA-Z0-9-]*$)`)
        }
        return module
      })
      // `plan` 是 flow-plan 的 wire 形态：用同一个编解码器收（snake/camel 两态 + 旧别名 + 缺键即拒），
      // 非法计划**拒绝**而不是退回骨架——退回骨架会让调用方以为计划生效了。
      // 两态显式：不给 plan ⇒ `null`（只发骨架）；给了但不合法 ⇒ 拒绝（不静默退骨架）。
      const plan = args.plan === undefined ? null : flowPlanFromWire(args.plan)
      if (args.plan !== undefined && plan === null) {
        throw new Error('alioth_app_write: plan 不是合法的 flow-plan wire 形态（缺必需键）；拒绝据此生成扩展')
      }
      const spec = {
        id: String(Date.now()),
        namespace: args.namespace,
        code: args.code,
        name: args.name,
        modules,
        ...(args.description === undefined ? {} : { description: args.description }),
        ...(args.version === undefined ? {} : { version: args.version }),
        ...(args.blocks === undefined ? {} : { blocks: args.blocks }),
        ...(args.navigation === undefined ? {} : { navigation: args.navigation }),
        ...(args.defaultRoles === undefined ? {} : { defaultRoles: args.defaultRoles }),
        ...(args.adminRoles === undefined ? {} : { adminRoles: args.adminRoles }),
        ...(args.base === undefined ? {} : { base: args.base }),
        ...(args.defaultRoute === undefined ? {} : { defaultRoute: args.defaultRoute }),
        ...(args.brand === undefined ? {} : { brand: args.brand }),
        ...(args.goal === undefined ? {} : { goal: args.goal }),
        ...(args.nonScope === undefined ? {} : { nonScope: args.nonScope }),
        // 产物必须声明它对模型的依赖：app.json 的 min_alioth_version 打部署自己的模型版本
        // （env 服务不可达时退到契约下限）。这样「这个 app 是在哪个模型下生成的」在产物里就有据可查。
        minAliothVersion: modelVersionAnchor((await modelInfoOf(ctx))?.version),
      }
      const generated = generateApp(spec)
      // Contract gate: never persist an artifact that fails its own contract.
      const appValidation = validateArtifact('app', generated.app)
      if (!appValidation.valid) {
        throw new Error(`alioth_app_write: generated app.json fails the app contract: ${appValidation.errors.join('; ')}`)
      }
      for (const module of generated.modules) {
        const validation = validateArtifact('module', module)
        if (!validation.valid) {
          throw new Error(`alioth_app_write: generated module.json for ${String(module.id)} fails the module contract: ${validation.errors.join('; ')}`)
        }
      }

      const appDir = path.resolve(root, args.namespace, 'Apps', args.code)
      if (!appDir.startsWith(root + path.sep)) {
        throw new Error(`alioth_app_write: path escapes preProcRoot: ${appDir}`)
      }
      const existing = await readFile(path.join(appDir, 'app.json'), 'utf8').then(
        () => true,
        () => false,
      )
      if (existing) {
        throw new Error(`alioth_app_write: app ${args.namespace}/${args.code} already exists — inspect it first (alioth_app_inspect)`)
      }

      if (approvalMode === 'required') {
        await requestApproval(ctx, exec, 'alioth_app_write', `Write Alioth app artifact tree under ${appDir}`)
      }

      await mkdir(appDir, { recursive: true })
      const files: string[] = []
      await writeFile(path.join(appDir, 'app.json'), `${JSON.stringify(generated.app, null, 2)}\n`)
      files.push('app.json')
      for (const module of generated.modules) {
        const moduleDir = path.join(appDir, 'modules', String(module.id))
        await mkdir(moduleDir, { recursive: true })
        await writeFile(path.join(moduleDir, 'module.json'), `${JSON.stringify(module, null, 2)}\n`)
        files.push(`modules/${String(module.id)}/module.json`)
      }
      const extensionsDir = path.join(appDir, 'extensions')
      await mkdir(extensionsDir, { recursive: true })
      // 上游 `compose_from_flow_plan` 的模块候选集 = used_modules ∪ created_modules（去重）——
      // 只读 used_modules 会让新建模块从 profiles 注册表里消失（上游缺陷 24 的原形）。
      // 逐字段条件展开：`exactOptionalPropertyTypes` 下整体展开会把可选属性带成 `| undefined`。
      const extensionPlan = plan === null
        ? {}
        : {
            ...(plan.constraints === undefined ? {} : { constraints: plan.constraints }),
            ...(plan.businessRules === undefined ? {} : { businessRules: plan.businessRules }),
            ...(plan.workflowSteps === undefined ? {} : { workflowSteps: plan.workflowSteps }),
            ...(plan.ontologyModelJson === undefined ? {} : { ontologyModelJson: plan.ontologyModelJson }),
            modules: [...new Set([...plan.usedModules, ...plan.createdModules])],
          }
      for (const [file, content] of Object.entries(generateExtensions(args.code, extensionPlan))) {
        await writeFile(path.join(extensionsDir, file), content)
        files.push(`extensions/${file}`)
      }
      // Namespace-level Sources mirror (fb28b5e02): Sources/Apps/Modules/{id}
      // lives under the namespace, not inside the app dir.
      for (const sourceDir of sourceModuleDirs(modules)) {
        await mkdir(path.resolve(root, args.namespace, sourceDir), { recursive: true })
      }
      return {
        namespace: args.namespace,
        code: args.code,
        files,
        moduleIds: modules.map(module => module.id),
      }
    },
    presentCall: args => ({
      card: 'generic',
      title: `Write Alioth app ${args.namespace}/${args.code}`,
      kind: 'other',
      rawInput: { namespace: args.namespace, code: args.code, modules: args.modules },
    }),
  }))

  ctx.tools.register(defineTool({
    name: 'alioth_app_configure',
    description:
      'Programmatic app enrichment and growth: merge brand / navigation / routing / '
      + 'permissions / goal / non_scope into an existing app.json AND add modules (each new '
      + 'module gets a contract-valid module.json plus a Sources/Modules dir and joins '
      + 'config.modules and navigation) or replace blocks. Contract-validates before write. '
      + 'Deterministic — no LLM generation; the model supplies structured parameters only. '
      + 'Idempotent: fields not provided are left untouched; provided fields replace; '
      + 're-adding an existing module id is a no-op. Refuses to write when the merged '
      + 'app.json fails its contract. Use this instead of writing app.json by hand.',
    parameters: {
      namespace: { type: 'string', required: true },
      app: { type: 'string', required: true },
      modules: {
        type: 'array',
        items: {
          type: 'object',
          additionalProperties: false,
          properties: {
            id: { type: 'string', required: true },
            name: { type: 'string', required: true },
            description: { type: 'string' },
            icon: { type: 'string' },
          },
        },
        description: 'New module specs to add to the app (existing ids are no-ops).',
      },
      blocks: {
        type: 'array',
        items: { type: 'string' },
        description: 'Replaces config.blocks wholesale.',
      },
      brand: {
        type: 'object', additionalProperties: false,
        properties: {
          primary: { type: 'string' },
          logo: { type: 'string' },
        },
      },
      navigation: {
        type: 'array',
        items: {
          type: 'object', additionalProperties: false,
          properties: {
            group: { type: 'string', required: true },
            icon: { type: 'string' },
            modules: { type: 'array', items: { type: 'string' }, required: true },
          },
        },
      },
      defaultRoles: { type: 'array', items: { type: 'string' } },
      adminRoles: { type: 'array', items: { type: 'string' } },
      base: { type: 'string' },
      defaultRoute: { type: 'string' },
      status: { type: 'string', description: 'Lifecycle status, e.g. "developing" or "archived" (contract-declared field).' },
      goal: { type: 'string' },
      nonScope: { type: 'array', items: { type: 'string' } },
    },
    output: {
      schema: {
        type: 'object',
        additionalProperties: false,
        properties: {
          namespace: { type: 'string', required: true },
          app: { type: 'string', required: true },
          updated: { type: 'array', required: true, items: { type: 'string' } },
          file: { type: 'string', required: true },
        },
      },
      render: (_args, value) => [{
        type: 'text',
        text: `Configured ${value.namespace}/${value.app}: updated ${value.updated.join(', ')}`,
      }],
    },
    async execute(args, _exec) {
      const root = path.resolve(config.preProcRoot)
      const appFile = path.resolve(root, args.namespace, 'Apps', args.app, 'app.json')
      if (!appFile.startsWith(root + path.sep)) {
        throw new Error(`alioth_app_configure: path escapes preProcRoot: ${appFile}`)
      }
      const existing = await readFile(appFile, 'utf8').catch(() => undefined)
      if (existing === undefined) {
        throw new Error(`alioth_app_configure: no app.json at ${appFile} — create the app first (alioth_app_write)`)
      }
      const app = JSON.parse(existing) as Record<string, unknown>
      const updated: string[] = []
      if (args.brand !== undefined) {
        const current = typeof app.brand === 'object' && app.brand !== null ? app.brand as Record<string, unknown> : {}
        const merged = { ...current }
        for (const [key, value] of Object.entries(args.brand)) {
          if (value !== undefined) { merged[key] = value; updated.push(`brand.${key}`) }
        }
        if (Object.keys(merged).length > 0) { app.brand = merged }
      }
      if (args.navigation !== undefined) {
        app.navigation = args.navigation as unknown
        updated.push('navigation')
      }
      if (args.defaultRoles !== undefined || args.adminRoles !== undefined) {
        const permissions = typeof app.permissions === 'object' && app.permissions !== null
          ? app.permissions as Record<string, unknown> : {}
        if (args.defaultRoles !== undefined) { permissions.defaultRoles = args.defaultRoles; updated.push('permissions.defaultRoles') }
        if (args.adminRoles !== undefined) { permissions.adminRoles = args.adminRoles; updated.push('permissions.adminRoles') }
        app.permissions = permissions
      }
      if (args.base !== undefined || args.defaultRoute !== undefined) {
        const routing = typeof app.routing === 'object' && app.routing !== null ? app.routing as Record<string, unknown> : {}
        if (args.base !== undefined) { routing.base = args.base; updated.push('routing.base') }
        if (args.defaultRoute !== undefined) { routing.defaultRoute = args.defaultRoute; updated.push('routing.defaultRoute') }
        app.routing = routing
      }
      if (args.goal !== undefined) { app.goal = args.goal; updated.push('goal') }
      if (args.status !== undefined) { app.status = args.status; updated.push('status') }
      if (args.nonScope !== undefined) { app.non_scope = args.nonScope; updated.push('non_scope') }
      if (args.blocks !== undefined) {
        const config = typeof app.config === 'object' && app.config !== null
          ? app.config as Record<string, unknown>
          : {}
        config.blocks = [...args.blocks]
        app.config = config
        updated.push('config.blocks')
      }
      if (args.modules !== undefined) {
        const config = typeof app.config === 'object' && app.config !== null
          ? app.config as Record<string, unknown>
          : {}
        const moduleIds = asStringArray(config.modules)
        const ownerVersion = typeof app.version === 'string' ? app.version : DEFAULT_VERSION
        const ownerNamespace = typeof app.namespace === 'string' ? app.namespace : args.namespace
        const newModules: Array<{ id: string; name: string; description?: string; icon?: string }> = []
        for (const module of args.modules) {
          if (!MODULE_PATTERN_RE.test(module.id)) {
            throw new Error(`alioth_app_configure: invalid module id ${JSON.stringify(module.id)} (expected ^[a-zA-Z0-9][a-zA-Z0-9-]*$)`)
          }
          if (!moduleIds.includes(module.id)) {
            moduleIds.push(module.id)
            newModules.push(module)
          }
        }
        if (newModules.length > 0) {
          config.modules = moduleIds
          app.config = config
          const appDir = path.dirname(appFile)
          for (const module of newModules) {
            const generated = generateModule({ namespace: ownerNamespace, version: ownerVersion }, module)
            const validation = validateArtifact('module', generated)
            if (!validation.valid) {
              throw new Error(`alioth_app_configure: generated module.json for ${module.id} fails the module contract: ${validation.errors.join('; ')}`)
            }
            await mkdir(path.join(appDir, 'modules', module.id), { recursive: true })
            await writeFile(path.join(appDir, 'modules', module.id, 'module.json'), `${JSON.stringify(generated, null, 2)}\n`)
            await mkdir(path.join(appDir, 'Sources', 'Modules', module.id), { recursive: true })
            updated.push(`modules.${module.id}`)
          }
          // Every module must be reachable: append new ids to the 系统管理 group when
          // present, else the first group; a navigation-less app gets the default group.
          const navigation = Array.isArray(app.navigation) ? app.navigation : null
          if (navigation === null || navigation.length === 0) {
            app.navigation = [{ group: '系统管理', icon: 'Settings', modules: moduleIds }]
          } else {
            const target = (navigation.find(group => isRecord(group) && group.group === '系统管理') ?? navigation[0])
            if (isRecord(target)) {
              const existing = asStringArray(target.modules)
              for (const id of newModules.map(module => module.id)) {
                if (!existing.includes(id)) { existing.push(id) }
              }
              target.modules = existing
            }
            app.navigation = navigation
          }
          updated.push('navigation')
        }
      }

      // Contract gate: never persist an artifact that fails its own contract.
      const validation = validateArtifact('app', app)
      if (!validation.valid) {
        throw new Error(`alioth_app_configure: merged app.json fails the app contract: ${validation.errors.join('; ')}`)
      }
      if (updated.length === 0) {
        return { namespace: args.namespace, app: args.app, updated: [], file: appFile }
      }
      await writeFile(appFile, `${JSON.stringify(app, null, 2)}\n`, 'utf8')
      return { namespace: args.namespace, app: args.app, updated, file: appFile }
    },
    presentCall: args => ({
      card: 'generic',
      title: `Configure Alioth app ${args.namespace}/${args.app}`,
      kind: 'other',
      rawInput: { namespace: args.namespace, app: args.app },
    }),
  }))

  ctx.tools.register(defineTool({
    name: 'alioth_app_delete',
    description:
      'Permanently delete an Alioth app artifact tree (app.json, modules, extensions, '
      + 'Sources) under Pre-Proc/{namespace}/Apps/{app}/. Destructive and irreversible: '
      + 'requires confirm: true, fails when the app does not exist, and routes through the '
      + 'approval seam when the deployment sets approvalMode=required. List and inspect '
      + 'before deleting; prefer alioth_app_configure status=archived for soft retirement.',
    parameters: {
      namespace: {
        type: 'string',
        required: true,
        description: 'The caller\'s own workspace namespace — resolve with alioth_workspace_current first. Letters, digits, hyphens only.',
      },
      app: {
        type: 'string',
        required: true,
        description: 'App code as in the directory name under Apps/. Letters, digits, hyphens only.',
      },
      confirm: {
        type: 'boolean',
        description: 'Must be true; the delete is irreversible.',
      },
    },
    output: {
      schema: {
        type: 'object',
        additionalProperties: false,
        properties: {
          namespace: { type: 'string', required: true },
          app: { type: 'string', required: true },
          files: { type: 'array', required: true, items: { type: 'string' } },
        },
      },
      render: (_args, value) => [{
        type: 'text',
        text: `Deleted Alioth app ${value.namespace}/${value.app}: ${value.files.length} paths removed`,
      }],
    },
    async execute(args, exec) {
      if (!NAMESPACE_PATTERN_RE.test(args.namespace)) {
        throw new Error(`alioth_app_delete: invalid namespace ${JSON.stringify(args.namespace)} (expected ^[A-Z][a-zA-Z0-9-]*$)`)
      }
      if (!APP_PATTERN_RE.test(args.app)) {
        throw new Error(`alioth_app_delete: invalid app code ${JSON.stringify(args.app)} (expected ^[a-zA-Z0-9][a-zA-Z0-9-]*$)`)
      }
      const appDir = path.resolve(root, args.namespace, 'Apps', args.app)
      if (!appDir.startsWith(root + path.sep)) {
        throw new Error(`alioth_app_delete: path escapes preProcRoot: ${appDir}`)
      }
      const appFile = path.join(appDir, 'app.json')
      const existing = await readFile(appFile, 'utf8').then(
        () => true,
        () => false,
      )
      if (!existing) {
        throw new Error(`alioth_app_delete: no app.json at ${appFile}`)
      }
      if (args.confirm !== true) {
        throw new Error('alioth_app_delete: destructive — pass confirm: true to delete the app tree')
      }
      if (approvalMode === 'required') {
        await requestApproval(ctx, exec, 'alioth_app_delete', `Delete Alioth app artifact tree under ${appDir}`)
      }
      const files = await readdir(appDir, { recursive: true }).catch(() => [])
      await rm(appDir, { recursive: true, force: true })
      return { namespace: args.namespace, app: args.app, files }
    },
    presentCall: args => ({
      card: 'generic',
      title: `Delete Alioth app ${args.namespace}/${args.app}`,
      kind: 'other',
      rawInput: { namespace: args.namespace, app: args.app },
    }),
  }))

  ctx.tools.register(defineTool({
    name: 'alioth_sources_scaffold',
    description:
      'Deterministic backend Sources generation (mirror layout) via the Rust ontology-gen-bridge '
      + 'full-leg pipeline (the same alioth-gen generator AppAgent uses). For each declared service '
      + 'with entities: writes contract-validated Sources/Apps/Services/{id}/service.json and invokes '
      + 'ontology-gen-bridge (live information_schema types, full models/repositories/handlers/'
      + 'generated legs; never an empty mount-only shell). Services with zero entities get contract '
      + 'service.json only (bridge codegen deferred until entities are declared). Existing namespace '
      + 'Cargo.toml is kept and updated idempotently by the bridge (members + workspace dependencies). '
      + 'Before any file is written, every declared entity table and non-empty inherits parent table must exist '
      + 'in the reference DB isahl schema (inherits is required non-empty per service.json schema; fabricated names fail fast with zero files written). '
      + 'Requires configured ALIOTH_GEN_BRIDGE_BIN. Reference DB (carrying physical isahl tables for '
      + 'information_schema introspection) resolves from modelSchemaDatabaseUrl / '
      + 'ALIOTH_MODEL_SCHEMA_DATABASE_URL, or auto-provisions an isolated <db>_model_ref database on the '
      + 'ALIOTH_DATABASE_URL server from model snapshot 001/002 DDL when unset (registry DB never mutated). '
      + 'Refuses overwriting an '
      + 'existing service.json unless regenerate: true (which preserves handwritten lib.rs/Cargo.toml/'
      + 'handlers). Optional cargo verification follows cargoVerify policy inside an AliothMeta checkout. '
      + '后端与原型生成后，进入 workflow 验证步时用 alioth_verify_artifacts 与 alioth_e2e_verify 两个原子验证工具验收。',
    parameters: {
      namespace: {
        type: 'string',
        required: true,
        description: 'The caller\'s own workspace namespace — resolve with alioth_workspace_current first.',
      },
      services: {
        type: 'array',
        required: true,
        items: {
          type: 'object',
          additionalProperties: false,
          properties: {
            id: { type: 'string', required: true },
            domain: { type: 'string', required: true },
            layer: { type: 'number', required: true },
            dtoDependencies: { type: 'array', items: { type: 'string' } },
            entities: {
              type: 'array',
              required: true,
              items: {
                type: 'object',
                additionalProperties: false,
                properties: {
                  name: { type: 'string', required: true },
                  table: { type: 'string', required: true, description: 'Real physical table code (bare zc_id_... or isahl.-prefixed); verified against the reference DB.' },
                  inherits: { type: 'string', required: true, description: 'Non-empty real parent/base table code (bare like zc_id_object, isahl. prefix optional) verified in the reference DB — required by service.json schema, never "" or a made-up name.' },
                  coordinates: {
                    type: 'object',
                    additionalProperties: false,
                    properties: {
                      scene: { type: 'string', required: true },
                      factor: { type: 'string', required: true },
                      function: { type: 'string', required: true },
                    },
                  },
                },
              },
            },
          },
        },
        description: 'Service declarations (one service per ontology domain group).',
      },
      regenerate: {
        type: 'boolean',
        description: 'When true, allow existing service.json/backend crates to be regenerated without overwriting protected hand-written files (omit --write-all).',
      },
    },
    output: {
      schema: {
        type: 'object',
        additionalProperties: false,
        properties: {
          namespace: { type: 'string', required: true },
          serviceIds: { type: 'array', required: true, items: { type: 'string' } },
          files: { type: 'array', required: true, items: { type: 'string' } },
          summary: { type: 'string', required: true },
        },
      },
      render: (_args, value) => [{
        type: 'text',
        text: `Scaffolded ${String(value.namespace)} Sources: ${value.serviceIds.length} service(s), ${value.files.length} files`,
      }],
    },
    async execute(args) {
      if (args.services.length === 0) {
        throw new Error('alioth_sources_scaffold: declare at least one service')
      }
      const regenerate = args.regenerate === true
      const nsLower = args.namespace.toLowerCase()
      const aliothVersion = modelVersionAnchor((await modelInfoOf(ctx))?.version)
      const specs = args.services.map(service => generateService({
        id: service.id,
        namespace: args.namespace,
        domain: service.domain,
        services: [],
        layer: service.layer,
        dtoDependencies: service.dtoDependencies ?? [],
        backendCrate: `${nsLower}-service-${service.id}`,
        hasBackend: true,
        hasFrontend: false,
        aliothVersion,
        ontology: {
          entities: (service.entities ?? []).map(entity => ({
            name: entity.name,
            table: entity.table,
            inherits: entity.inherits,
            ...(entity.coordinates === undefined ? {} : { coordinates: entity.coordinates }),
          })),
        },
      }))
      for (const service of args.services) {
        for (const entity of service.entities ?? []) {
          const issues = validateCoordinates(entity.coordinates)
          if (issues.length > 0) {
            throw new Error(`alioth_sources_scaffold: entity ${entity.name} (service ${service.id}) coordinate check failed — align via alioth_schema_semantic_search or omit the coordinates (Unclear): ${issues.map(issue => issue.message).join('; ')}`)
          }
        }
      }
      for (const [index, service] of specs.entries()) {
        const validation = validateArtifact('service', service)
        if (!validation.valid) {
          throw new Error(`alioth_sources_scaffold: service ${args.services[index]?.id ?? index} fails contract: ${validation.errors.join('; ')}`)
        }
      }

      const nsRoot = path.resolve(root, args.namespace)
      const sourcesRoot = path.join(nsRoot, 'Sources')
      const workspaceManifest = path.join(nsRoot, 'Cargo.toml')
      const refused: string[] = []
      for (const service of args.services) {
        const serviceJson = path.join(sourcesRoot, 'Apps', 'Services', service.id, 'service.json')
        if (!regenerate && existsSync(serviceJson)) {
          refused.push(`Sources/Apps/Services/${service.id}/service.json`)
        }
      }
      if (refused.length > 0) {
        throw new Error(`alioth_sources_scaffold: refusing existing service.json (pass regenerate: true to regenerate via bridge): ${refused.join(', ')}`)
      }

      const servicePlans = args.services.map((service, index) => {
        const serviceDir = path.join(sourcesRoot, 'Apps', 'Services', service.id)
        if (!serviceDir.startsWith(sourcesRoot + path.sep)) {
          throw new Error(`alioth_sources_scaffold: invalid service id path ${service.id}`)
        }
        const serviceJson = path.join(serviceDir, 'service.json')
        const keepExistingManifest = regenerate && existsSync(serviceJson)
        return {
          service,
          serviceDir,
          serviceJson,
          keepExistingManifest,
          spec: specs[index],
          entitiesCount: keepExistingManifest ? null : (service.entities ?? []).length,
        }
      })

      // Services needing bridge codegen require binary + reference DB + Framework preflight BEFORE writing.
      const needsBridge = servicePlans.some(p => p.keepExistingManifest || p.entitiesCount !== 0)
      const binaryPath = config.genBridgeBin ?? process.env.ALIOTH_GEN_BRIDGE_BIN ?? ''
      let modelSchemaDatabaseUrl = config.modelSchemaDatabaseUrl ?? process.env.ALIOTH_MODEL_SCHEMA_DATABASE_URL ?? ''
      const cargoVerify: CargoVerifyMode = config.cargoVerify
        ?? (process.env.ALIOTH_CARGO_VERIFY as CargoVerifyMode | undefined)
        ?? 'if-available'
      if (needsBridge) {
        if (binaryPath === '') {
          throw new Error('alioth_sources_scaffold: ontology-gen-bridge binaryPath not configured — set tool-alioth config genBridgeBin or env ALIOTH_GEN_BRIDGE_BIN (no TS shell fallback)')
        }
        if (modelSchemaDatabaseUrl === '') {
          const envService = ctx.get('aliothEnv') as {
            ready?: () => Promise<{ databaseUrl: string; modelDir: string }>;
          } | undefined;
          try {
            if (envService?.ready === undefined) {
              throw new Error('aliothEnv service unavailable (cannot resolve modelDir / databaseUrl for auto ref DB)');
            }
            const envInfo = await envService.ready();
            const ref = await ensureModelSchemaRefDatabase({
              adminDatabaseUrl: envInfo.databaseUrl || process.env.ALIOTH_DATABASE_URL || '',
              modelDir: envInfo.modelDir,
            });
            modelSchemaDatabaseUrl = ref.databaseUrl;
            ctx.logger.info(`alioth_sources_scaffold: using model schema reference DB (${ref.mode}, isahl tables=${ref.tableCount})`);
          } catch (autoErr) {
            throw new Error(
              'alioth_sources_scaffold: modelSchemaDatabaseUrl not configured and auto-provisioning a local '
              + `isahl reference DB failed (${autoErr instanceof Error ? autoErr.message : String(autoErr)}) — `
              + 'set ALIOTH_MODEL_SCHEMA_DATABASE_URL to a read-only reference DB carrying physical isahl tables',
            );
          }
        }
        if (findFrameworkBackend(nsRoot) === null) {
          const envService = ctx.get('aliothEnv') as { provisionContentRoot?: (root: string) => string } | undefined
          envService?.provisionContentRoot?.(root)
          if (findFrameworkBackend(nsRoot) === null) {
            throw new Error(`alioth_sources_scaffold: Framework/backend (common, crud) not resolvable above ${nsRoot} — set ALIOTH_PRE_PROC_ROOT under a provisioned content root or AliothMeta Pre-Proc`)
          }
        }
      }

      // 写任何文件前先核验即将写入的实体 table / inherits 在参考库 isahl schema 中真实存在。
      const entityClaims = servicePlans
        .filter(plan => plan.entitiesCount !== null && plan.entitiesCount > 0)
        .flatMap(plan => (plan.service.entities ?? []).map(entity => ({
          serviceId: plan.service.id,
          entityName: entity.name,
          table: entity.table,
          inherits: entity.inherits,
        })))
      if (entityClaims.length > 0) {
        await verifyScaffoldEntityTables(modelSchemaDatabaseUrl, entityClaims, config.scaffoldOpenRefHandle)
      }

      const written: string[] = []
      const bridgeNotes: string[] = []
      const verifyNotes: string[] = []
      const verifyTargets: { readonly id: string; readonly outDir: string; readonly crateName: string }[] = []
      if (!existsSync(workspaceManifest)) {
        const initialManifest = generateNamespaceWorkspace(args.namespace, args.services.map(service => service.id))
        await mkdir(nsRoot, { recursive: true })
        await writeFile(workspaceManifest, initialManifest)
        written.push('Cargo.toml')
      }
      for (const plan of servicePlans) {
        const relativeServiceJson = `Sources/Apps/Services/${plan.service.id}/service.json`
        if (!plan.keepExistingManifest) {
          await mkdir(plan.serviceDir, { recursive: true })
          await writeFile(plan.serviceJson, `${JSON.stringify(plan.spec, null, 2)}\n`)
          written.push(relativeServiceJson)
        }
        if (plan.entitiesCount === 0 && !plan.keepExistingManifest) {
          bridgeNotes.push(`${plan.service.id}: contract-only service.json (0 entities; bridge codegen deferred until entities declared)`)
          continue
        }
        const report = await runBridgeGenerate({
          binaryPath,
          modelSchemaDatabaseUrl,
          serviceDir: plan.serviceDir,
          writeAll: !plan.keepExistingManifest,
        })
        for (const rel of report.written) {
          written.push(`Sources/Apps/Services/${plan.service.id}/backend/${rel}`)
        }
        bridgeNotes.push(`${plan.service.id}: bridge generated ${report.written.length} file(s), enriched ${report.enriched_field_count} schema column(s), preserved ${report.skipped_handwritten.length} hand-written file(s)`)
        verifyTargets.push({
          id: plan.service.id,
          outDir: report.out_dir,
          crateName: report.crate_name ?? `${nsLower}-service-${plan.service.id}`,
        })
      }
      // Gateway wiring (namespace onboarding): the vendored gateway's build.rs
      // auto-generates route registration from Sources/Services/*/service.json —
      // the only manual upstream step is the Cargo.toml optional dep + feature.
      // Wire them here so `build-ns.sh {ns}` builds out of the box.
      const gatewayManifest = path.join(path.dirname(root), 'Gateway', 'backend', 'Cargo.toml')
      let gatewayWired = false
      if (existsSync(gatewayManifest)) {
        let manifest = await readFile(gatewayManifest, 'utf8')
        const insertIntoSection = (text: string, section: string, line: string): string => {
          const header = text.indexOf(section)
          if (header < 0) return text
          const next = text.slice(header + 1).search(/^\[/m)
          const at = next < 0 ? text.length : header + 1 + next
          return text.slice(0, at) + line + '\n' + text.slice(at)
        }
        for (const service of args.services) {
          const depKey = `${nsLower}-service-${service.id}`
          const depLine = `${depKey} = { path = "../../Pre-Proc/${args.namespace}/Sources/Apps/Services/${service.id}/backend", optional = true }`
          if (!manifest.includes(`${depKey} =`)) {
            manifest = insertIntoSection(manifest, '[dependencies]', depLine)
            changed('dep', depKey)
          }
        }
        const featureName = args.namespace.toLowerCase()
        const featureKeys = args.services.map(service => `"${nsLower}-service-${service.id}"`)
        const featureMatch = new RegExp(`^${featureName} = \\[(.*)\\]`, 'm').exec(manifest)
        if (featureMatch === null) {
          manifest = insertIntoSection(manifest, '[features]', `${featureName} = [${featureKeys.join(', ')}]`)
          changed('feature', featureName)
        } else {
          const existing = featureMatch[1] ?? ''
          const missing = featureKeys.filter(key => !existing.includes(key))
          if (missing.length > 0) {
            manifest = manifest.replace(featureMatch[0], `${featureName} = [${existing}${existing.trim().length > 0 ? ', ' : ''}${missing.join(', ')}]`)
            changed('feature-merge', featureName)
          }
        }
        function changed(kind: string, what: string): void {
          gatewayWired = true
          ctx.logger.info(`alioth_sources_scaffold: gateway ${kind} wired — ${what}`)
        }
        if (gatewayWired) await writeFile(gatewayManifest, manifest)
      }

      // Cargo check runs AFTER Gateway optional-dep wiring: root-workspace `cargo check -p <crate>`
      // resolves service crates through Gateway's path deps (`[patch.crates-io]` applies only from
      // that root workspace, not from a standalone nested Pre-Proc/{ns} workspace).
      for (const target of verifyTargets) {
        const verify = await verifyCargoCompile(target.outDir, target.crateName, cargoVerify)
        verifyNotes.push(`${target.id} cargo check: ${verify.status} (${verify.detail})`)
      }

      return {
        namespace: args.namespace,
        serviceIds: args.services.map(service => service.id),
        files: written,
        summary: [
          `scaffolded ${args.services.length} service(s) under Pre-Proc/${args.namespace}/Sources/Apps/Services`,
          ...(bridgeNotes.length > 0 ? bridgeNotes : ['workspace/service manifests already up to date']),
          ...verifyNotes,
          gatewayWired ? 'gateway Cargo.toml wired' : '',
        ].filter(Boolean).join('; '),
      }
    },
    presentCall: args => ({
      card: 'generic',
      title: `Scaffold Sources ${args.namespace} (${args.services.length} services)`,
      kind: 'other',
      rawInput: args as Record<string, unknown>,
    }),
  }))

  const verifyWorkspaceRoot = path.dirname(root)
  const frameworkBackend = findFrameworkBackend(root)
  const verifyMetaRoot = frameworkBackend === null ? undefined : path.resolve(frameworkBackend, '..', '..')
  const verifyOptions = {
    ...(config.verifyBridgeBin ? { binPath: config.verifyBridgeBin } : {}),
    ...(verifyMetaRoot === undefined ? {} : { metaRoot: verifyMetaRoot }),
  }
  const presentVerify = (args: { namespace: string; app: string }, label: string) => ({
    card: 'generic' as const,
    title: `${label} ${args.namespace}/${args.app}`,
    kind: 'other' as const,
    rawInput: args as unknown as Record<string, unknown>,
  })

  ctx.tools.register(defineTool({
    name: 'alioth_verify_artifacts',
    description:
      '复用 Meta 原生 VerifyArtifactsTool 的产物契约/规则/goal 保真校验；ok 为 false 时必须修复后再发布。'
      + '经 app_agent_verify_bridge 对 workspace 根下的 Pre-Proc/<namespace>/Apps/<app> 执行产物级校验。',
    parameters: {
      namespace: { type: 'string', required: true, description: 'Namespace code, e.g. WZ.' },
      app: { type: 'string', required: true, description: 'App code directory under Pre-Proc/<namespace>/Apps.' },
      goal: { type: 'string', description: 'Optional goal text for goal-fidelity verification.' },
      skipProgramGates: { type: 'boolean', description: 'Skip program build/test gates (bridge marks degraded).' },
    },
    output: {
      schema: {
        type: 'object',
        additionalProperties: false,
        properties: {
          ok: { type: 'boolean', required: true },
          success: { type: 'boolean', required: true },
          tool: { type: 'string', required: true },
          violationCount: { type: 'number', required: true },
          violations: { type: 'array', required: true, items: { type: 'string' } },
          failureCount: { type: 'number', required: true },
          degraded: { type: 'boolean', required: true },
          summary: { type: 'string', required: true },
          raw: { type: 'object', additionalProperties: true, properties: {}, required: true },
        },
      },
      render: (_args, value) => [{
        type: 'text',
        text: `ok=${value.ok} violations=${value.violationCount} failures=${value.failureCount} degraded=${value.degraded} — ${value.summary}`,
      }],
    },
    async execute(args) {
      const verdict = await runVerifyBridge(verifyWorkspaceRoot, {
        tool: 'verify_artifacts',
        namespace: args.namespace,
        app: args.app,
        ...(args.goal === undefined ? {} : { goal: args.goal }),
        ...(args.skipProgramGates === undefined ? {} : { skipProgramGates: args.skipProgramGates }),
      }, verifyOptions)
      const rawViolations = Array.isArray(verdict.data.violations) ? verdict.data.violations : []
      const violations = rawViolations.map(item => (
        typeof item === 'object' && item !== null && 'message' in item
          ? String(item.message)
          : JSON.stringify(item)
      ))
      const violationCount = typeof verdict.data.violation_count === 'number' ? verdict.data.violation_count : violations.length
      const failureCount = typeof verdict.data.failure_count === 'number' ? verdict.data.failure_count : 0
      return {
        ok: verdict.ok,
        success: verdict.success,
        tool: verdict.tool,
        violationCount,
        violations,
        failureCount,
        degraded: verdict.bridgeDegraded,
        summary: verdict.error ?? (verdict.ok ? 'artifacts verified' : `${violationCount} violation(s), ${failureCount} failure(s)`),
        raw: JSON.parse(JSON.stringify(verdict.data)),
      }
    },
    presentCall: args => presentVerify(args, 'VerifyArtifacts'),
  }))

  ctx.tools.register(defineTool({
    name: 'alioth_e2e_verify',
    description:
      '复用 Meta 原生 E2eVerifyTool 做链路断言与 check-e2e-app.mjs 浏览器级 E2E；环境降级（degraded/skipped）返回 ok=false 绝不冒充通过。',
    parameters: {
      namespace: { type: 'string', required: true, description: 'Namespace code, e.g. WZ.' },
      app: { type: 'string', required: true, description: 'App code directory under Pre-Proc/<namespace>/Apps.' },
      goal: { type: 'string', description: 'Optional goal text for E2E verification.' },
      timeoutSecs: { type: 'number', description: 'Bridge E2E timeout in seconds (default 300).' },
      skipProgramGates: { type: 'boolean', description: 'Skip program gates before E2E.' },
    },
    output: {
      schema: {
        type: 'object',
        additionalProperties: false,
        properties: {
          ok: { type: 'boolean', required: true },
          success: { type: 'boolean', required: true },
          tool: { type: 'string', required: true },
          violationCount: { type: 'number', required: true },
          violations: { type: 'array', required: true, items: { type: 'string' } },
          failureCount: { type: 'number', required: true },
          degraded: { type: 'boolean', required: true },
          summary: { type: 'string', required: true },
          raw: { type: 'object', additionalProperties: true, properties: {}, required: true },
        },
      },
      render: (_args, value) => [{
        type: 'text',
        text: `ok=${value.ok} violations=${value.violationCount} failures=${value.failureCount} degraded=${value.degraded} — ${value.summary}`,
      }],
    },
    async execute(args) {
      const verdict = await runVerifyBridge(verifyWorkspaceRoot, {
        tool: 'e2e_verify',
        namespace: args.namespace,
        app: args.app,
        ...(args.goal === undefined ? {} : { goal: args.goal }),
        ...(args.timeoutSecs === undefined ? {} : { timeoutSecs: args.timeoutSecs }),
        ...(args.skipProgramGates === undefined ? {} : { skipProgramGates: args.skipProgramGates }),
      }, verifyOptions)
      return {
        ok: verdict.ok,
        success: verdict.success,
        tool: verdict.tool,
        violationCount: 0,
        violations: [],
        failureCount: typeof verdict.data.failure_count === 'number' ? verdict.data.failure_count : 0,
        degraded: verdict.bridgeDegraded,
        summary: verdict.error ?? (verdict.ok ? 'e2e verified' : `e2e status=${String(verdict.data.status ?? 'unknown')}`),
        raw: JSON.parse(JSON.stringify(verdict.data)),
      }
    },
    presentCall: args => presentVerify(args, 'E2eVerify'),
  }))

  registerKnowledgeVerifyTools(ctx, root)
  registerModelingBridgeTools(ctx, verifyWorkspaceRoot, {
    ...(config.verifyBridgeBin ? { verifyBridgeBin: config.verifyBridgeBin } : {}),
    ...(verifyMetaRoot === undefined ? {} : { verifyMetaRoot }),
    ...(config.verifyDatabaseUrl !== undefined ? { databaseUrl: config.verifyDatabaseUrl } : {}),
  })
  registerAppAgentTools(ctx, {
    workspaceRoot: verifyWorkspaceRoot,
    ...(config.verifyBridgeBin ? { verifyBridgeBin: config.verifyBridgeBin } : {}),
    ...(verifyMetaRoot === undefined ? {} : { verifyMetaRoot }),
    ...(config.verifyDatabaseUrl !== undefined ? { databaseUrl: config.verifyDatabaseUrl } : {}),
  })
}
