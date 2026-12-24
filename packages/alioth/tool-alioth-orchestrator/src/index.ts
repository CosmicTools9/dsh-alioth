/**
 * `tool-alioth-orchestrator` model-facing tools:
 * - `alioth_app_create`: pure deterministic scaffold (preflight entities → register
 *   declared entities → `alioth_app_write` + `flow-plan.json` → `alioth_app_inspect`
 *   read-back → optional first workflow step gate). NEVER runs semantic hollow stages
 *   and NEVER publishes/deploys. Child steps execute via `ctx.tools.execute` so
 *   approvals, guard-alioth sandboxes and session logs apply per step.
 * - `alioth_publish`: explicit publish with `confirmed: true` (model must explain and
 *   obtain user confirmation first). `artifact` mode (default, enforced on the online
 *   bundle) runs the fail-closed local preconditions + `pipeline_manifest.json` write
 *   and leaves deployment to Meta import. `meta-deploy` (internal profile only, gated
 *   by deployment `publishMode: 'meta-deploy'`) runs Meta's build → release → restart
 *   chain with `.prev` rollback inside an AliothMeta checkout.
 * @module @dsh-alioth/tool-alioth-orchestrator
 */

import type { Context } from "@deepseek-ai/cordis";
import z from "@deepseek-ai/schemastery";
import { defineTool } from "@deepseek-ai/dsh-tools";
import { appPrototypeRel, prototypePreviewUrl } from "@dsh-alioth/skill-alioth";
import {
  readRuntimeVerify,
  runtimeVerificationSatisfied,
} from "@dsh-alioth/verify-alioth";
import { registerRuntimeGateTools } from "./runtime-gate-tools.ts";
import {
  buildPlan,
  buildPrimitives,
  runDeterministicScaffold,
  type CreateArgs,
} from "./primitives.ts";
import { runMetaDeploy } from "./meta-deploy.ts";
import { readFile } from "node:fs/promises";
import path from "node:path";

export const name = "tool-alioth-orchestrator";
export const inject = ["tools", "aliothEnv"];

export type PublishMode = "artifact" | "meta-deploy";

export interface Config {
  /**
   * Optional workflow adapter: when set, both scaffold and publish evaluate the
   * first AppAgent workflow step gate (`alioth_workflow_step` / `alioth_workflow_complete`).
   */
  readonly adapter?: string;
  /**
   * Pre-Proc artifact tree root — anchors every artifact path this pipeline reads or
   * writes (`Pre-Proc/{ns}/Apps/{app}/…`, the module mirrors, the evidence reports).
   * REQUIRED, not defaulted: the pipeline drives the sibling tool plugins by name, and
   * those resolve their own configured root. A default here would let a mount that
   * configures the tools but not the pipeline look complete while the pipeline reads a
   * *different* tree — the module mirror then fails reporting a path the operator never
   * configured. Mount it with the same expression the tool rows use
   * (`process.env.ALIOTH_PRE_PROC_ROOT ?? $HOME/.dsh-alioth/Pre-Proc`).
   */
  readonly preProcRoot: string;
  /**
   * Deployment's permitted publish mode: `'artifact'` (default) forbids `meta-deploy`
   * even if the model requests it. Online SaaS bundles MUST pin `'artifact'`.
   */
  readonly publishMode?: PublishMode;
  /** AliothMeta checkout root for `meta-deploy` mode (must also contain preProcRoot's Pre-Proc tree). */
  readonly metaRoot?: string;
  /**
   * Require canonical runtime-verify.json with verdict='ready' before alioth_publish
   * writes any release manifest or runs meta-deploy (default false for artifact profile;
   * internal dev overlay pins true).
   */
  readonly requireRuntimeVerify?: boolean;
  /** Runtime control plane base URL for alioth_runtime_control / alioth_runtime_verify. */
  readonly runtimeControlUrl?: string;
  /** Explicit runtime control token (fallback library env/file resolution applies). */
  readonly runtimeControlToken?: string;
  readonly runtimeControlTokenFile?: string;
}

export const Config: z<Config> = z.object({
  adapter: z.string(),
  preProcRoot: z.string().required(),
  publishMode: z.union(["artifact", "meta-deploy"] as const),
  metaRoot: z.string(),
  requireRuntimeVerify: z.boolean(),
  runtimeControlUrl: z.string(),
  runtimeControlToken: z.string(),
  runtimeControlTokenFile: z.string(),
});

async function readAppModulesForPlan(
  preProcRoot: string,
  namespace: string,
  app: string,
): Promise<CreateArgs["modules"]> {
  const raw = await readFile(
    path.join(preProcRoot, namespace, "Apps", app, "app.json"),
    "utf8",
  ).catch(() => null);
  if (raw === null) return [];
  const parsed = JSON.parse(raw) as { config?: { modules?: unknown } };
  const list = Array.isArray(parsed.config?.modules)
    ? parsed.config.modules
    : [];
  const out: { id: string; name: string }[] = [];
  for (const item of list) {
    if (typeof item === "string") out.push({ id: item, name: item });
    else if (
      item !== null &&
      typeof item === "object" &&
      "id" in item &&
      typeof item.id === "string"
    ) {
      const name =
        "name" in item && typeof item.name === "string" ? item.name : item.id;
      out.push({ id: item.id, name });
    }
  }
  return out;
}

export function apply(ctx: Context, config: Config): void {
  const adapterName = config.adapter;
  const preProcRoot = config.preProcRoot;

  ctx.tools.register(
    defineTool({
      name: "alioth_app_create",
      description:
        "Pure deterministic app scaffold (NO semantic hollow stages, NO publish/deploy): " +
        "validates declared entities atomically before writing (preflight), registers them via " +
        "alioth_entity_write, writes the contract-validated tree via alioth_app_write plus flow-plan.json, " +
        "and verifies read-back with alioth_app_inspect. Child steps run through ctx.tools.execute " +
        "(approvals and sandbox guards apply). Semantic alignment is a precondition: align concepts " +
        "with alioth_schema_semantic_search first. For full AppAgent tracks use alioth_workflow_step / " +
        "alioth_workflow_complete afterwards; to publish use alioth_publish with confirmed: true.",
      parameters: {
        namespace: {
          type: "string",
          required: true,
          description:
            "The caller's own workspace namespace — resolve with alioth_workspace_current first.",
        },
        code: {
          type: "string",
          required: true,
          description: "App code (directory under Apps/).",
        },
        name: {
          type: "string",
          required: true,
          description: "App display name.",
        },
        modules: {
          type: "array",
          required: true,
          items: {
            type: "object",
            additionalProperties: false,
            properties: {
              id: { type: "string", required: true },
              name: { type: "string", required: true },
              description: { type: "string" },
              icon: { type: "string" },
            },
          },
          description: "Module specs (as alioth_app_write).",
        },
        blocks: {
          type: "array",
          items: { type: "string" },
        },
        services: {
          type: "array",
          items: { type: "string" },
        },
        semanticConcepts: {
          type: "array",
          items: { type: "string" },
          description:
            "Extended plan: key concepts from semantic analysis (written into flow-plan.json).",
        },
        computations: {
          type: "json",
          description:
            "Extended plan: computation specs [{target,formula,dependsOn,trigger}] (written into flow-plan.json).",
        },
        constraints: {
          type: "json",
          description:
            "Extended plan: constraint specs [{field,rule,message}] (written into flow-plan.json).",
        },
        businessRules: {
          type: "json",
          description:
            "Extended plan: business rules [{entity,condition,action}] (written into flow-plan.json).",
        },
        appMeta: {
          type: "json",
          description:
            "Extended plan: app-level metadata (brand/navigation/routing) driving app.json fields.",
        },
        coreConstraints: {
          type: "array",
          items: { type: "string" },
          description:
            "Extended plan: <=2 cross-stage invariants as `name：fact` lines.",
        },
        entities: {
          type: "array",
          items: {
            type: "object",
            additionalProperties: false,
            properties: {
              table: { type: "string", required: true },
              name: { type: "string", required: true },
              inherits: { type: "array", items: { type: "string" } },
              category: { type: "string" },
              coordinates: {
                type: "object",
                additionalProperties: false,
                properties: {
                  scene: { type: "string", required: true },
                  factor: { type: "string", required: true },
                  function: { type: "string", required: true },
                },
              },
              fields: {
                type: "array",
                items: {
                  type: "object",
                  additionalProperties: false,
                  properties: {
                    name: { type: "string", required: true },
                    category: { type: "string", required: true },
                    dataType: { type: "string", required: true },
                    title: { type: "string" },
                    required: { type: "boolean" },
                    targetTable: { type: "string" },
                    localKey: { type: "string" },
                    junctionTable: { type: "string" },
                  },
                },
              },
            },
          },
          description:
            "New entities to register (alioth_entity_write semantics). Existing entities: reference them implicitly via field targetTable.",
        },
      },
      output: {
        schema: {
          type: "object",
          additionalProperties: false,
          properties: {
            namespace: { type: "string", required: true },
            code: { type: "string", required: true },
            entitiesRegistered: { type: "number", required: true },
            filesWritten: { type: "number", required: true },
            verified: { type: "boolean", required: true },
            workflowGate: { type: "string", required: true },
            stages: {
              type: "array",
              items: { type: "string" },
              required: true,
            },
            summary: { type: "string", required: true },
          },
        },
        render: (_args, value) => [
          {
            type: "text",
            text:
              `Scaffolded ${value.namespace}/${value.code}: ${value.entitiesRegistered} entities registered, ` +
              `${value.filesWritten} files written, verified=${value.verified} (not published)`,
          },
        ],
      },
      async execute(args, exec) {
        const createArgs = args as unknown as CreateArgs;
        const scaffold = await runDeterministicScaffold(
          ctx,
          exec,
          createArgs,
          adapterName,
          preProcRoot,
        );
        return {
          namespace: args.namespace,
          code: args.code,
          entitiesRegistered: scaffold.entitiesRegistered,
          filesWritten: scaffold.filesWritten,
          verified: scaffold.verified,
          workflowGate: scaffold.workflowGate,
          stages: [...scaffold.stages],
          summary: scaffold.summary,
        };
      },
      presentCall: (args) => ({
        card: "generic",
        title: `Scaffold Alioth app ${args.namespace}/${args.code}`,
        kind: "other",
        rawInput: args as Record<string, unknown>,
      }),
    }),
  );

  ctx.tools.register(
    defineTool({
      name: "alioth_publish",
      description:
        "Explicit application publish (NEVER called implicitly by alioth_app_create). Requires confirmed: true — " +
        "explain what will be published and obtain explicit user confirmation BEFORE calling. " +
        "Always verifies local fail-closed preconditions (extension-verify bound to current fingerprint, " +
        "no open degraded gates, quality & closure verdicts) and writes pipeline_manifest.json. " +
        'mode="artifact" (default; forced by deployment policy on the online bundle) produces deliverable ' +
        'artifacts only and performs NO server deployment. mode="meta-deploy" (internal profile only, ' +
        "requires deployment publishMode=meta-deploy and preProcRoot inside metaRoot) runs Meta build-ns.sh " +
        "release → release-to-namespace.sh → restart.sh (script /health gate) with .prev binary rollback.",
      parameters: {
        namespace: {
          type: "string",
          required: true,
          description:
            "Caller namespace (resolve via alioth_workspace_current).",
        },
        app: {
          type: "string",
          required: true,
          description: "App code under Pre-Proc/{namespace}/Apps/.",
        },
        confirmed: {
          type: "boolean",
          required: true,
          description:
            "MUST be true only after the user explicitly confirmed publishing.",
        },
        mode: {
          type: "string",
          enum: ["artifact", "meta-deploy"],
          description:
            "Publish mode; defaults to the deployment configured publishMode.",
        },
        requireRuntimeVerify: {
          type: "boolean",
          description:
            "Require canonical runtime-verify.json verdict='ready' before publishing; defaults to deployment config requireRuntimeVerify.",
        },
      },
      output: {
        schema: {
          type: "object",
          additionalProperties: false,
          properties: {
            namespace: { type: "string", required: true },
            app: { type: "string", required: true },
            mode: { type: "string", required: true },
            published: { type: "boolean", required: true },
            previewRel: { type: "string" },
            previewUrl: { type: "string" },
            summary: { type: "string", required: true },
          },
        },
        render: (_args, value) => [
          {
            type: "text",
            text: `Published ${value.namespace}/${value.app} (mode=${value.mode}, published=${value.published}): ${value.summary}`,
          },
        ],
      },
      async execute(args, exec) {
        if (args.confirmed !== true) {
          throw new Error(
            "alioth_publish: confirmed must be true — explain the release scope and obtain explicit user confirmation first (publish is irreversible until rolled back)",
          );
        }
        const deploymentMode = config.publishMode ?? "artifact";
        const mode = (args.mode as PublishMode | undefined) ?? deploymentMode;
        if (mode === "meta-deploy" && deploymentMode !== "meta-deploy") {
          throw new Error(
            "alioth_publish: meta-deploy disabled by deployment policy (deployment publishMode is artifact)",
          );
        }
        const needRuntimeVerify =
          (args.requireRuntimeVerify as boolean | undefined) ??
          config.requireRuntimeVerify ??
          false;
        if (needRuntimeVerify) {
          const appDir = path.join(
            preProcRoot,
            args.namespace,
            "Apps",
            args.app,
          );
          if (!(await runtimeVerificationSatisfied(appDir))) {
            const state = await readRuntimeVerify(appDir);
            const observed =
              state.canonical?.verdict ??
              (state.degraded
                ? `degraded:${state.degraded.verdict}`
                : "missing runtime-verify.json");
            throw new Error(
              `alioth_publish: runtime verification gate not satisfied (observed=${observed}; require canonical runtime-verify.json verdict='ready'). ` +
                "Run alioth_runtime_verify against real health/page probes first — degraded/missing/failed never unlocks.",
            );
          }
        }
        const modules = await readAppModulesForPlan(
          preProcRoot,
          args.namespace,
          args.app,
        );
        const createArgs = {
          namespace: args.namespace,
          code: args.app,
          name: args.app,
          modules,
        } as unknown as CreateArgs;
        const prims = buildPrimitives(
          ctx,
          exec,
          createArgs,
          adapterName,
          preProcRoot,
        );
        const plan = buildPlan(createArgs);
        const pre = await prims.publishing(plan, 1);
        const checks = pre.result.runtimeValidation?.checks ?? [];
        const valid = pre.result.runtimeValidation?.valid ?? false;
        const failed = checks.filter((c) => !c.ok);
        if (!valid) {
          const detail = failed
            .map((c) => `${c.name}: ${c.detail}`)
            .join(" | ");
          throw new Error(
            `alioth_publish: publish preconditions failed — ${detail || pre.output.evidence}`,
          );
        }

        if (mode === "meta-deploy") {
          const metaRoot =
            config.metaRoot ?? process.env.ALIOTH_META_ROOT ?? "";
          if (metaRoot === "") {
            throw new Error(
              "alioth_publish: meta-deploy requires metaRoot (config metaRoot or ALIOTH_META_ROOT)",
            );
          }
          const deployed = await runMetaDeploy({
            metaRoot,
            preProcRoot,
            namespace: args.namespace,
          });
          return {
            namespace: args.namespace,
            app: args.app,
            mode: "meta-deploy",
            published: true,
            previewRel: `Pre-Proc/${args.namespace}/Apps/${args.app}/prototype.html`,
            summary: `deployed via ${deployed.steps.join(" -> ")}; preview URL (console login required): ${prototypePreviewUrl(appPrototypeRel(args.namespace, args.app))}`,
          };
        }

        const previewRel = appPrototypeRel(args.namespace, args.app);
        return {
          namespace: args.namespace,
          app: args.app,
          mode: "artifact",
          published: true,
          ...(pre.result.previewUrl !== undefined
            ? { previewRel, previewUrl: pre.result.previewUrl }
            : {}),
          summary: `local release manifest pipeline_manifest.json written and preconditions passed; no server deployment performed (import into AliothMeta/NS to deploy; resolve attached model-requests in Meta model center first). ${pre.result.previewUrl === undefined ? `prototype.html not present at ${previewRel} — run prototype build before previewing` : ""}`,
        };
      },
      presentCall: (args) => ({
        card: "generic",
        title: `Publish Alioth app ${args.namespace}/${args.app}`,
        kind: "other",
        rawInput: args as Record<string, unknown>,
      }),
    }),
  );

  registerRuntimeGateTools(ctx, preProcRoot, {
    ...(config.runtimeControlUrl
      ? { runtimeControlUrl: config.runtimeControlUrl }
      : {}),
    ...(config.runtimeControlToken
      ? { runtimeControlToken: config.runtimeControlToken }
      : {}),
    ...(config.runtimeControlTokenFile
      ? { runtimeControlTokenFile: config.runtimeControlTokenFile }
      : {}),
  });
}
