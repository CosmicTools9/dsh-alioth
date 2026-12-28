/**
 * Model-facing AppAgent workflow tools. The skill-adapter tracks/steps/gates
 * (from the model snapshot's `skill-adapters/*.yaml`) become a driveable
 * dialogue flow: `alioth_workflow_step` shows the current step's instruction
 * and gates; `alioth_workflow_complete` runs the gates (artifact globs +
 * external programs), advances the deterministic state machine, and returns
 * the next step. No LLM inside this path — the model executes the steps.
 *
 * Multi-track alignment with AppAgent `run_skill`:
 * - `adapter` selects any `skill-adapters/*.yaml` in the model snapshot (file
 *   name `alioth-module.yaml` or bare stem `alioth-module`), defaulting to the
 *   configured adapter (`alioth-app.yaml`). `_runtime.yaml` / traversal rejected.
 * - `context` supplies explicit template variables (`module`/`block`/`service`/
 *   `crate`…), mirroring upstream `run_skill(context)`. Missing `module`/`block`
 *   are adopted from `flow-plan.json` ONLY when exactly one candidate exists;
 *   otherwise the call fails fast with a repair contract + candidate list.
 * - Run state files are isolated per adapter + subject scope via `runMetaFor`
 *   (default run keeps legacy `run-state.json` for the console status reader).
 * @module @dsh-alioth/tool-alioth-workflow
 */
import type { Context } from "@deepseek-ai/cordis";
import { ensureNamespaceFaces, provisionPrototypeRoot } from "@dsh-alioth/env-alioth";
import { existsSync } from "node:fs";
import path from "node:path";
import { readdir, readFile } from "node:fs/promises";
import z from "@deepseek-ai/schemastery";
import { defineTool, type ObjectValueSchemaSpec } from "@deepseek-ai/dsh-tools";
import {
  ADAPTER_TOOL_TO_DSH,
  checkStepGates,
  syncContentRootCargoMembers,
  completeCurrentStep,
  createProgramRunner,
  currentStep,
  deriveTemplateVariables,
  describeUnresolvedVariables,
  formatRepairError,
  GATE_PROGRAM_WHITELIST,
  loadAdapter,
  loadRun,
  manualToolSurface,
  missingToolSurface,
  parseRuntimeAllowedPrograms,
  precheckStepInputs,
  repairContractFor,
  runMetaFor,
  saveRun,
  scaffoldPreconditionError,
  type Adapter,
  type GateContext,
  type RunMeta,
  type RunState,
  type Step,
  type StepGate,
} from "@dsh-alioth/skill-alioth";

export const name = "tool-alioth-workflow";
export const inject = ["tools", "aliothEnv"];

/** Deployment choices for the workflow bridge. */
export interface Config {
  /** Pre-Proc artifact tree root; gate globs resolve under it (env ALIOTH_PRE_PROC_ROOT). */
  readonly preProcRoot: string;
  /** Default adapter file under the snapshot's `skill-adapters/` (default alioth-app.yaml). */
  readonly adapter?: string;
  /** Run-state root; default `<dataRoot>/workflows`. */
  readonly workflowRoot?: string;
  /**
   * Content root (upstream repo-root layout): the dir that contains Pre-Proc/
   * plus the provisioned `.agents/` references, `Framework/` utilities and
   * gate `scripts/`. Defaults to the parent of preProcRoot — set it explicitly
   * when preProcRoot lives under a shared temp root (tests).
   */
  readonly contentRoot?: string;
}

export const Config: z<Config> = z.object({
  preProcRoot: z.string().required(),
  adapter: z.string().default("alioth-app.yaml"),
  workflowRoot: z.string(),
  contentRoot: z.string(),
});

const NAMESPACE_PATTERN_RE = /^[A-Z][a-zA-Z0-9-]*$/;
const APP_PATTERN_RE = /^[a-zA-Z0-9][a-zA-Z0-9-]*$/;
const ADAPTER_FILE_RE = /^[a-zA-Z0-9][a-zA-Z0-9-]*\.yaml$/;

function assertNsApp(namespace: string, app: string): void {
  if (!NAMESPACE_PATTERN_RE.test(namespace)) {
    throw new Error(
      `alioth_workflow: invalid namespace ${JSON.stringify(namespace)} (expected ^[A-Z][a-zA-Z0-9-]*$)`,
    );
  }
  if (!APP_PATTERN_RE.test(app)) {
    throw new Error(
      `alioth_workflow: invalid app code ${JSON.stringify(app)} (expected ^[a-zA-Z0-9][a-zA-Z0-9-]*$)`,
    );
  }
}

/**
 * One gate as presented to the model (read-only projection of the adapter's
 * `StepGate`): both forms, program parameters, and the content predicate
 * (`requireJsonEquals` is the expected value as JSON text — the adapter value
 * is any JSON value). Nothing here weakens execution: the gates still run
 * through `checkStepGates`.
 */
export interface GateView {
  readonly kind: "output-glob" | "program";
  readonly outputGlob?: string;
  readonly program?: string;
  readonly args?: string[];
  readonly expectedExitCode?: number;
  readonly timeoutSec?: number;
  readonly requireJsonPointer?: string;
  readonly requireJsonEquals?: string;
}

export function apply(ctx: Context, config: Config): void {
  const adapterName = config.adapter ?? "alioth-app.yaml";
  const preProcRoot = path.resolve(config.preProcRoot);
  // Content root (upstream repo-root layout): the dir containing Pre-Proc/ +
  // the provisioned `.agents/` references, `Framework/` utilities and gate
  // `scripts/`. Program gates run here; PROTOTYPE_TOOL_ROOT points here.
  const contentRoot = path.resolve(
    config.contentRoot ?? path.dirname(preProcRoot),
  );
  const workflowRoot =
    config.workflowRoot ?? path.join(ctx.aliothEnv.dataRoot(), "workflows");
  let provisioned = false;
  function ensureContentRoot(): { contentRoot: string } {
    if (!provisioned) {
      provisionPrototypeRoot(preProcRoot, contentRoot);
      provisioned = true;
    }
    // Cheap (<1ms) and must also cover namespaces registered AFTER first workflow call.
    ensureNamespaceFaces(preProcRoot);
    // Root Cargo.toml members must include user service crates before `cargo test -p` / cargo-check.sh gates.
    syncContentRootCargoMembers(preProcRoot, contentRoot);
    return { contentRoot };
  }
  const adapterCache = new Map<string, Adapter>();

  /** Normalize `alioth-module` or `alioth-module.yaml` to a safe flat adapter file name. */
  function normalizeAdapterFile(raw?: string): string {
    const trimmed = raw?.trim();
    if (trimmed === undefined || trimmed === "") return adapterName;
    const file = trimmed.endsWith(".yaml") ? trimmed : `${trimmed}.yaml`;
    if (!ADAPTER_FILE_RE.test(file)) {
      throw new Error(
        `alioth_workflow: invalid adapter ${JSON.stringify(raw)} (expected flat name like alioth-module.yaml; traversal and _runtime rejected)`,
      );
    }
    return file;
  }

  async function listAdapterFiles(): Promise<readonly string[]> {
    const info = await ctx.aliothEnv.ready();
    const names = await readdir(
      path.join(info.modelDir, "skill-adapters"),
    ).catch(() => [] as string[]);
    return names
      .filter((name) => name.endsWith(".yaml") && !name.startsWith("_"))
      .sort();
  }

  async function adapterForFile(file: string): Promise<Adapter> {
    const cached = adapterCache.get(file);
    if (cached !== undefined) return cached;
    const info = await ctx.aliothEnv.ready();
    if (!existsSync(path.join(info.modelDir, "skill-adapters", file))) {
      const available = await listAdapterFiles();
      throw new Error(
        `alioth_workflow: adapter ${JSON.stringify(file)} 不在模型快照 skill-adapters/ 中（可用：${available.join(", ")}）`,
      );
    }
    const adapter = await loadAdapter(info.modelDir, file);
    adapterCache.set(file, adapter);
    return adapter;
  }

  /**
   * Gate-program whitelist for the runner: the vendored `_runtime.yaml` mirror,
   * falling back to the code-truth floor when the mirror is absent or empty
   * (upstream RunCommandTool behavior — a missing mirror must never widen the
   * surface to "anything").
   */
  async function allowedGatePrograms(): Promise<readonly string[]> {
    const info = await ctx.aliothEnv.ready();
    const source = await readFile(
      path.join(info.modelDir, "skill-adapters", "_runtime.yaml"),
      "utf8",
    ).catch(() => "");
    const mirrored = parseRuntimeAllowedPrograms(source);
    return mirrored.length > 0 ? mirrored : GATE_PROGRAM_WHITELIST;
  }

  interface PreparedRun {
    readonly adapterFile: string;
    readonly adapter: Adapter;
    readonly variables: Readonly<Record<string, string>>;
    readonly meta: RunMeta;
    readonly state: RunState;
    readonly context: GateContext;
  }

  /** Shared resolution for step & complete: adapter + context vars → fail-fast preconditions → run state. */
  async function prepareRun(input: {
    namespace: string;
    app: string;
    adapter?: string | undefined;
    context?: Record<string, unknown> | undefined;
  }): Promise<PreparedRun> {
    assertNsApp(input.namespace, input.app);
    const adapterFile = normalizeAdapterFile(input.adapter);
    const adapter = await adapterForFile(adapterFile);
    if (input.context !== undefined) {
      for (const [key, value] of Object.entries(input.context)) {
        if (typeof value !== "string") {
          throw new Error(
            `alioth_workflow: context.${key} 值必须为字符串（收到 ${typeof value}）`,
          );
        }
      }
    }
    const derived = await deriveTemplateVariables({
      adapter,
      preProcRoot,
      namespace: input.namespace,
      app: input.app,
      ...(input.context === undefined ? {} : { context: input.context }),
    });
    if (!derived.ok) {
      throw new Error(
        `alioth_workflow: ${describeUnresolvedVariables(derived, adapter.name)}\n` +
          formatRepairError(
            repairContractFor(
              "unresolved-template-var",
              adapter.name,
              derived.missing.join(", "),
            ),
          ),
      );
    }
    const scaffoldError = scaffoldPreconditionError({
      preProcRoot,
      namespace: input.namespace,
      ...derived,
    });
    if (scaffoldError !== null) {
      throw new Error(
        `alioth_workflow: ${scaffoldError}\n` +
          formatRepairError(
            repairContractFor(
              "step-input-missing",
              adapter.name,
              scaffoldError,
            ),
          ),
      );
    }
    const meta = runMetaFor(
      input.namespace,
      input.app,
      adapterFile,
      derived.variables,
      adapterName,
    );
    const state = await loadRun(workflowRoot, meta, adapter);
    return {
      adapterFile,
      adapter,
      variables: derived.variables,
      meta,
      state,
      context: { preProcRoot, variables: derived.variables },
    };
  }

  /**
   * Gate form as presented to the model — the **whole** adapter gate, read-only:
   * both forms keep their `output_glob`, program gates keep args/expected exit
   * code/timeout, and a content predicate keeps both halves
   * (`require_json_pointer` + the expected value as JSON text). Presentation
   * only: the executor still runs the gate through skill-alioth's
   * `checkStepGates` (no re-implementation, no weakening).
   */
  function gateView(gate: StepGate): GateView {
    const predicate = {
      ...(gate.requireJsonPointer === undefined
        ? {}
        : { requireJsonPointer: gate.requireJsonPointer }),
      ...(gate.requireJsonEquals === undefined
        ? {}
        : { requireJsonEquals: JSON.stringify(gate.requireJsonEquals) }),
    };
    if (gate.kind === "output-glob") {
      return { kind: "output-glob", outputGlob: gate.outputGlob, ...predicate };
    }
    return {
      kind: "program",
      program: gate.program,
      args: [...gate.args],
      expectedExitCode: gate.expectedExitCode,
      timeoutSec: gate.timeoutSec,
      ...(gate.outputGlob === undefined ? {} : { outputGlob: gate.outputGlob }),
      ...predicate,
    };
  }

  /** Output-schema node for one {@link GateView} (presentation only). */
  const GATE_VIEW_SCHEMA = {
    type: "object",
    additionalProperties: false,
    properties: {
      kind: { type: "string", required: true },
      outputGlob: { type: "string" },
      program: { type: "string" },
      args: { type: "array", items: { type: "string" } },
      expectedExitCode: { type: "number" },
      timeoutSec: { type: "number" },
      requireJsonPointer: { type: "string" },
      requireJsonEquals: { type: "string" },
    },
  } as const satisfies ObjectValueSchemaSpec;

  /** The step's resolved write surface: every `output_glob` the step gates on
   * (plan steps write only these; the reviewer sees the same set the guard
   * enforces). */
  function stepWriteGlobs(step: Step, context: GateContext): string[] {
    const resolved = step.gates.flatMap((gate) =>
      gate.outputGlob === undefined
        ? []
        : [
            gate.outputGlob.replace(
              /\{(\w+)\}/g,
              (match, key: string) => context.variables[key] ?? match,
            ),
          ],
    );
    return [...new Set(resolved)];
  }

  const MAX_INPUT_CHARS = 4000;

  /** Engine-injected step inputs (upstream `Step.inputs`): the engine reads
   * each template path under preProcRoot/contentRoot so the model doesn't have
   * to explore; unreadable files are reported without content. */
  async function readStepInputs(
    step: Step,
    context: GateContext,
  ): Promise<{ path: string; content?: string }[]> {
    const resolved: { path: string; content?: string }[] = [];
    for (const template of [...step.inputs, ...(step.optionalInputs ?? [])]) {
      const target = template.replace(
        /\{(\w+)\}/g,
        (match, key: string) => context.variables[key] ?? match,
      );
      const candidate = target.startsWith("Pre-Proc/")
        ? path.join(context.preProcRoot, target.slice("Pre-Proc/".length))
        : path.resolve(contentRoot, target);
      const allowedRoots = [
        path.resolve(context.preProcRoot) + path.sep,
        path.resolve(contentRoot) + path.sep,
      ];
      const content = allowedRoots.some((root) => candidate.startsWith(root))
        ? await readFile(candidate, "utf8")
            .then((text) =>
              text.length > MAX_INPUT_CHARS
                ? `${text.slice(0, MAX_INPUT_CHARS)}\n…(truncated)`
                : text,
            )
            .catch(() => undefined)
        : undefined;
      resolved.push(
        content === undefined ? { path: target } : { path: target, content },
      );
    }
    return resolved;
  }

  /** Resolve reference_paths templates to existing absolute paths under contentRoot or modelDir. */
  async function resolveReferencePaths(
    refs: readonly string[],
    context: GateContext,
  ): Promise<string[]> {
    const modelDir = (await ctx.aliothEnv.ready()).modelDir;
    return refs.map((ref) => {
      const rel = ref.replace(
        /\{(\w+)\}/g,
        (match, key: string) => context.variables[key] ?? match,
      );
      const candidates = [
        path.isAbsolute(rel) ? rel : path.resolve(contentRoot, rel),
        path.isAbsolute(rel) ? rel : path.resolve(modelDir, rel),
        ...(rel.startsWith("Pre-Proc/")
          ? [path.join(context.preProcRoot, rel.slice("Pre-Proc/".length))]
          : []),
      ];
      return candidates.find((candidate) => existsSync(candidate)) ?? rel;
    });
  }

  const CONTEXT_PARAMETER = {
    type: "object",
    additionalProperties: true,
    description:
      '可选模板变量字典（string→string），对应 AppAgent run_skill 的 context：如 {"module": "<模块id>"} / ' +
      '{"block": "<blockId>"} / {"service": "<服务id>"} / {"crate": "<crate 包名>"}。未提供时 module/block ' +
      "仅在 flow-plan.json 候选恰为 1 个时自动派生，否则 fail-fast 并列出候选。",
  } as const;

  const ADAPTER_PARAMETER = {
    type: "string",
    description:
      "可选 skill-adapter（文件名 alioth-module.yaml 或短名 alioth-module）；省略用部署默认 adapter。" +
      "全部可用 adapter 见 alioth_workflow_info。",
  } as const;

  ctx.tools.register(
    defineTool({
      name: "alioth_workflow_info",
      description:
        `Introspect AppAgent workflow definitions in this deployment: by default the configured adapter ` +
        `(${adapterName}) plus availableAdapters listing every skill-adapters/*.yaml track; pass adapter to ` +
        "introspect a specific adapter (e.g. alioth-design-directions.yaml, alioth-module.yaml). " +
        "Also returns the runtime program allowlist. This is the sanctioned way to view the flow: " +
        "NEVER read adapter or vendor files with filesystem tools. Drive tracks step by step with " +
        "alioth_workflow_step / alioth_workflow_complete.",
      parameters: { adapter: ADAPTER_PARAMETER },
      output: {
        schema: {
          type: "object",
          additionalProperties: false,
          properties: {
            adapter: { type: "string", required: true },
            adapterFile: { type: "string", required: true },
            tracks: {
              type: "array",
              required: true,
              items: {
                type: "object",
                additionalProperties: false,
                properties: {
                  id: { type: "string", required: true },
                  name: { type: "string", required: true },
                  steps: {
                    type: "array",
                    required: true,
                    items: {
                      type: "object",
                      additionalProperties: false,
                      properties: {
                        id: { type: "string", required: true },
                        instruction: { type: "string", required: true },
                        phase: { type: "string", required: true },
                        tools: {
                          type: "array",
                          required: true,
                          items: { type: "string" },
                        },
                        gates: {
                          type: "array",
                          required: true,
                          items: GATE_VIEW_SCHEMA,
                        },
                      },
                    },
                  },
                },
              },
            },
            availableAdapters: {
              type: "array",
              required: true,
              items: {
                type: "object",
                additionalProperties: false,
                properties: {
                  file: { type: "string", required: true },
                  name: { type: "string", required: true },
                  version: { type: "string", required: true },
                  description: { type: "string", required: true },
                  trackCount: { type: "number", required: true },
                  stepCount: { type: "number", required: true },
                },
              },
            },
            runtime: {
              type: "object",
              required: true,
              additionalProperties: false,
              properties: {
                allowedPrograms: {
                  type: "array",
                  required: true,
                  items: { type: "string" },
                },
              },
            },
          },
        },
        render: (_args, value) => [
          {
            type: "text",
            text:
              `AppAgent adapter ${String(value.adapter)} (${String(value.adapterFile)}): ${value.tracks.length} track(s) — ` +
              value.tracks
                .map(
                  (track: { id: string; steps: unknown[] }) =>
                    `${track.id} (${track.steps.length} steps)`,
                )
                .join(", ") +
              ` | available: ${value.availableAdapters.map((a: { file: string }) => a.file).join(", ")}`,
          },
        ],
      },
      async execute(args) {
        const adapterFile = normalizeAdapterFile(args.adapter);
        const adapter = await adapterForFile(adapterFile);
        const files = await listAdapterFiles();
        const summaries = await Promise.all(
          files.map(async (file) => {
            const item = await adapterForFile(file);
            return {
              file,
              name: item.name,
              version: item.version,
              description: item.description,
              trackCount: item.tracks.length,
              stepCount: item.tracks.reduce(
                (sum, track) => sum + track.steps.length,
                0,
              ),
            };
          }),
        );
        return {
          adapter: adapterFile,
          adapterFile,
          tracks: adapter.tracks.map((track) => ({
            id: track.name,
            name: track.name,
            steps: track.steps.map((step) => ({
              id: step.id,
              instruction: step.instruction,
              phase: step.phase,
              tools: [...step.tools],
              gates: step.gates.map(gateView),
            })),
          })),
          availableAdapters: summaries,
          runtime: { allowedPrograms: [...(await allowedGatePrograms())] },
        };
      },
      presentCall: (args) => ({
        card: "generic",
        title: "AppAgent workflow info",
        kind: "other",
        rawInput: args as Record<string, unknown>,
      }),
    }),
  );

  ctx.tools.register(
    defineTool({
      name: "alioth_workflow_step",
      description:
        `Show the current AppAgent workflow step for a run (default adapter ${adapterName}; pass adapter + context ` +
        "to drive module/block/service/gui/design-directions tracks): instruction, allowed tools, and gates. " +
        "Call this at the start of each step and after alioth_workflow_complete advances. A finished run returns " +
        "finished=true. PROGRAMMATIC-FIRST: artifact content is generated by programmatic tools " +
        "(alioth_app_write / alioth_app_configure / alioth_entity_write / alioth_sources_scaffold); " +
        "write_file is NOT available for artifacts. Supply structured parameters, never raw JSON.",
      parameters: {
        namespace: {
          type: "string",
          required: true,
          description:
            "The caller's own workspace namespace — resolve with alioth_workspace_current first.",
        },
        app: {
          type: "string",
          required: true,
          description: "App code (directory under Apps/).",
        },
        adapter: ADAPTER_PARAMETER,
        context: CONTEXT_PARAMETER,
      },
      output: {
        schema: {
          type: "object",
          additionalProperties: false,
          properties: {
            finished: { type: "boolean", required: true },
            adapterFile: { type: "string", required: true },
            track: { type: "string", required: true },
            stepId: { type: "string", required: true },
            instruction: { type: "string", required: true },
            phase: { type: "string", required: true },
            variables: {
              type: "object",
              required: true,
              additionalProperties: true,
            },
            planWriteGlobs: {
              type: "array",
              required: true,
              items: { type: "string" },
            },
            tools: { type: "array", required: true, items: { type: "string" } },
            harnessTools: {
              type: "array",
              required: true,
              items: { type: "string" },
            },
            manualTools: {
              type: "array",
              required: true,
              items: {
                type: "object",
                additionalProperties: false,
                properties: {
                  adapterTool: { type: "string", required: true },
                  reason: { type: "string", required: true },
                },
              },
            },
            missingTools: {
              type: "array",
              required: true,
              items: { type: "string" },
            },
            gates: { type: "array", required: true, items: GATE_VIEW_SCHEMA },
            referencePaths: {
              type: "array",
              required: true,
              items: { type: "string" },
            },
            inputs: {
              type: "array",
              required: true,
              items: {
                type: "object",
                additionalProperties: false,
                properties: {
                  path: { type: "string", required: true },
                  content: { type: "string" },
                },
              },
            },
          },
        },
        render: (_args, value) => [
          {
            type: "text",
            text: value.finished
              ? "Workflow finished"
              : `[${String(value.track)}] step ${String(value.stepId)}: ${String(value.instruction)}`,
          },
        ],
      },
      async execute(args) {
        const prepared = await prepareRun(args);
        const current = currentStep(prepared.state);
        if (current === undefined) {
          return {
            finished: true,
            adapterFile: prepared.adapterFile,
            track: "",
            stepId: "",
            instruction: "",
            phase: "apply",
            variables: {},
            planWriteGlobs: [],
            tools: [],
            harnessTools: [],
            manualTools: [],
            missingTools: [],
            gates: [],
            referencePaths: [],
            inputs: [],
          };
        }
        // Step declared tools are an execution contract (upstream default_tools ∪ step.tools).
        const toolsApi = ctx.tools as unknown as {
          definitions?: () => Array<{ name: string }>;
          getAll: () => Array<{ name: string }>;
        };
        const definitions = typeof toolsApi.definitions === "function"
          ? toolsApi.definitions()
          : toolsApi.getAll();
        const registered = new Set(
          definitions.map((definition) => definition.name),
        );
        const declared = current.step.tools;
        const manual = manualToolSurface(prepared.adapter).filter((entry) =>
          declared.includes(entry.adapterTool),
        );
        const missing = missingToolSurface(prepared.adapter, registered).filter(
          (entry) => declared.includes(entry.adapterTool),
        );
        const context = prepared.context;
        // Upstream `precheck_step_inputs` (FAIL-FAST, run_skill.rs).
        const precheck = precheckStepInputs({
          declaredInputs: current.step.inputs,
          ownOutputs: stepWriteGlobs(current.step, context),
          preProcRoot: context.preProcRoot,
          contentRoot,
          variables: context.variables,
        });
        if (precheck.missing.length > 0) {
          throw new Error(
            `alioth_workflow: step ${current.step.id} 声明输入缺失（${precheck.missing.length} 项，未启动、未推进）\n` +
              formatRepairError(
                repairContractFor(
                  "step-input-missing",
                  current.step.id,
                  precheck.missing.join(", "),
                ),
              ),
          );
        }
        return {
          finished: false,
          adapterFile: prepared.adapterFile,
          track: current.track.name,
          stepId: current.step.id,
          instruction: current.step.instruction,
          phase: current.step.phase,
          variables: { ...context.variables },
          planWriteGlobs: stepWriteGlobs(current.step, context),
          tools: [...declared],
          harnessTools: declared
            .flatMap((tool) => ADAPTER_TOOL_TO_DSH[tool] ?? [])
            .filter((name) => registered.has(name)),
          manualTools: manual.map((entry) => ({
            adapterTool: entry.adapterTool,
            reason: entry.reason,
          })),
          missingTools: missing.map((entry) => entry.adapterTool),
          gates: current.step.gates.map(gateView),
          referencePaths: await resolveReferencePaths(
            current.step.referencePaths,
            context,
          ),
          inputs: await readStepInputs(current.step, context),
        };
      },
      presentCall: (args) => ({
        card: "generic",
        title: `Workflow step ${args.namespace}/${args.app}`,
        kind: "other",
        rawInput: args as Record<string, unknown>,
      }),
    }),
  );

  ctx.tools.register(
    defineTool({
      name: "alioth_workflow_complete",
      description:
        `Run the current workflow step's gates for a run (default adapter ${adapterName}; pass the same adapter + ` +
        "context used for alioth_workflow_step): artifact globs are checked on disk, program gates execute " +
        "through the deployment runner. All gates must pass; the state machine then advances and the next step " +
        "is returned. On gate failure nothing advances and every failed gate is listed.",
      parameters: {
        namespace: {
          type: "string",
          required: true,
          description:
            "The caller's own workspace namespace — resolve with alioth_workspace_current first.",
        },
        app: {
          type: "string",
          required: true,
          description: "App code (directory under Apps/).",
        },
        adapter: ADAPTER_PARAMETER,
        context: CONTEXT_PARAMETER,
      },
      output: {
        schema: {
          type: "object",
          additionalProperties: false,
          properties: {
            finished: { type: "boolean", required: true },
            completedStep: { type: "string", required: true },
            gateResults: {
              type: "array",
              items: {
                type: "object",
                additionalProperties: false,
                properties: {
                  status: { type: "string", required: true },
                  detail: { type: "string", required: true },
                },
              },
            },
            nextStep: { type: "string", required: true },
          },
        },
        render: (_args, value) => [
          {
            type: "text",
            text: value.finished
              ? `Completed ${String(value.completedStep)} — workflow finished`
              : `Completed ${String(value.completedStep)} — next: ${String(value.nextStep)}`,
          },
        ],
      },
      async execute(args) {
        const prepared = await prepareRun(args);
        const current = currentStep(prepared.state);
        if (current === undefined) {
          return {
            finished: true,
            completedStep: "",
            gateResults: [],
            nextStep: "",
          };
        }
        const context = prepared.context;
        const { contentRoot: gateCwd } = ensureContentRoot();
        const runner = createProgramRunner({
          cwd: gateCwd,
          preProcRoot,
          variables: prepared.variables,
          allowedPrograms: await allowedGatePrograms(),
          env: {
            PROTOTYPE_TOOL_ROOT: gateCwd,
            // Service/DTO gates run against the namespace workspace
            // (Pre-Proc/{ns}/Cargo.toml) where the service crates are members.
            CARGO_WORKSPACE_DIR: path.join(preProcRoot, args.namespace),
          },
        });
        const results = await checkStepGates(
          current.step.gates,
          context,
          runner,
        );
        const failed = results.filter((result) => result.status === "fail");
        if (failed.length > 0) {
          const lines = failed.map((result) =>
            formatRepairError(
              result.repair ??
                repairContractFor("unknown", current.step.id, result.detail),
            ),
          );
          throw new Error(
            `alioth_workflow: gates failed for step ${current.step.id}` +
              `（${failed.length}/${results.length} 门禁未通过，未推进）\n${lines.join("\n")}`,
          );
        }
        const advanced = completeCurrentStep(prepared.state);
        await saveRun(workflowRoot, prepared.meta, advanced.state);
        const next = currentStep(advanced.state);
        return {
          finished: advanced.transition.finished,
          completedStep: current.step.id,
          gateResults: results.map((result) => ({
            status: result.status,
            detail: result.detail,
          })),
          nextStep: next === undefined ? "" : next.step.id,
        };
      },
      presentCall: (args) => ({
        card: "generic",
        title: `Complete workflow step ${args.namespace}/${args.app}`,
        kind: "other",
        rawInput: args as Record<string, unknown>,
      }),
    }),
  );
}
