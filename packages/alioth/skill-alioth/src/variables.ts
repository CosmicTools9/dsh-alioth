/**
 * Template variable derivation for skill-adapter runs — aligned with upstream
 * AppAgent `run_skill.rs` (`ensure_template_vars` + `validate_scaffold_preconditions`).
 *
 * Upstream never guesses `{module}` / `{block}` when `flow-plan.json` offers 0 or
 * multiple candidates: it adopts a candidate ONLY when exactly one exists and
 * otherwise asks the caller for `context` with a concrete candidate list. Pure
 * helpers here are shared by `tool-alioth-workflow` and `guard-alioth` so both
 * resolve the same variables and the same run-state file.
 * @module @dsh-alioth/skill-alioth/variables
 */

import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import path from "node:path";
import type { Adapter } from "./adapter.ts";

/** Matches the enrichment suffix appended by `knowledge.ts::enrichStepInstruction`. */
const ENRICHMENT_MARK = "\n## 运行时领域铁律";
const KEY_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;

function textVars(text: string, into: Set<string>): void {
  for (const match of text.matchAll(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g)) {
    if (match[1] !== undefined) into.add(match[1]);
  }
}

/** Template variable names in an adapter's raw contract surface (enrichment suffix excluded). */
export function adapterTemplateVarNames(adapter: Adapter): readonly string[] {
  const set = new Set<string>();
  for (const ref of adapter.referencePaths) textVars(ref, set);
  for (const track of adapter.tracks) {
    for (const step of track.steps) {
      const markIndex = step.instruction.indexOf(ENRICHMENT_MARK);
      const rawInstruction =
        markIndex >= 0
          ? step.instruction.slice(0, markIndex)
          : step.instruction;
      textVars(rawInstruction, set);
      for (const ref of step.referencePaths) textVars(ref, set);
      for (const input of [...step.inputs, ...(step.optionalInputs ?? [])])
        textVars(input, set);
      for (const gate of step.gates) {
        if (gate.outputGlob !== undefined) textVars(gate.outputGlob, set);
        if (gate.kind === "program") {
          textVars(gate.program, set);
          for (const arg of gate.args) textVars(arg, set);
        }
      }
    }
  }
  return [...set];
}

export interface FlowPlanCandidates {
  readonly modules: readonly string[];
  readonly blocks: readonly string[];
}

function planIds(
  plan: Record<string, unknown>,
  field: string,
  objectKey: string,
): readonly string[] {
  const raw = plan[field];
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  for (const entry of raw) {
    const value =
      typeof entry === "string"
        ? entry
        : typeof entry === "object" && entry !== null
          ? (entry as Record<string, unknown>)[objectKey]
          : undefined;
    if (typeof value === "string" && value !== "" && !out.includes(value))
      out.push(value);
  }
  return out;
}

/** Read `flow-plan.json` `used_modules` / `created_blocks` candidates (upstream `legacy_plan_ids`). */
export async function readFlowPlanCandidates(
  preProcRoot: string,
  namespace: string,
  app: string,
): Promise<FlowPlanCandidates> {
  const empty: FlowPlanCandidates = { modules: [], blocks: [] };
  const file = path.join(preProcRoot, namespace, "Apps", app, "flow-plan.json");
  try {
    const parsed: unknown = JSON.parse(await readFile(file, "utf8"));
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed))
      return empty;
    const plan = parsed as Record<string, unknown>;
    if (typeof plan.namespace === "string" && plan.namespace !== namespace)
      return empty;
    return {
      modules: planIds(plan, "used_modules", "module_id"),
      blocks: planIds(plan, "created_blocks", "block_id"),
    };
  } catch {
    return empty;
  }
}

export interface DeriveVariablesInput {
  readonly adapter: Adapter;
  readonly preProcRoot: string;
  readonly namespace: string;
  readonly app: string;
  readonly context?: Readonly<Record<string, unknown>>;
}

export interface DeriveVariablesResult {
  readonly ok: boolean;
  readonly variables: Readonly<Record<string, string>>;
  readonly missing: readonly string[];
  readonly needed: readonly string[];
  readonly candidates: FlowPlanCandidates;
}

/**
 * Resolve template variables for an adapter run: explicit `context` (string values)
 * + authoritative `{ns, app}` → single-candidate flow-plan derivation for
 * `module`/`block`. `service`/`crate` are never guessed (upstream parity).
 */
export async function deriveTemplateVariables(
  input: DeriveVariablesInput,
): Promise<DeriveVariablesResult> {
  const explicit: Record<string, string> = {};
  for (const [key, value] of Object.entries(input.context ?? {})) {
    if (KEY_RE.test(key) && typeof value === "string" && value.trim() !== "")
      explicit[key] = value.trim();
  }
  const variables: Record<string, string> = {
    ...explicit,
    ns: input.namespace,
    app: input.app,
  };
  const needed = adapterTemplateVarNames(input.adapter);
  let missing = needed.filter((name) => !(name in variables));
  const candidates =
    needed.includes("module") || needed.includes("block")
      ? await readFlowPlanCandidates(
          input.preProcRoot,
          input.namespace,
          input.app,
        )
      : { modules: [], blocks: [] };
  if (missing.includes("module") && candidates.modules.length === 1) {
    variables.module = candidates.modules[0] as string;
  }
  if (missing.includes("block") && candidates.blocks.length === 1) {
    variables.block = candidates.blocks[0] as string;
  }
  missing = needed.filter((name) => !(name in variables));
  return { ok: missing.length === 0, variables, missing, needed, candidates };
}

/** Upstream-style remediation text for unresolved template variables. */
export function describeUnresolvedVariables(
  result: DeriveVariablesResult,
  skillName: string,
): string {
  const fmt = (list: readonly string[]): string =>
    list.length === 0 ? "[]" : `[${list.join(", ")}]`;
  const parts: string[] = [];
  let precondition = false;
  for (const name of result.missing) {
    if (name === "module") {
      parts.push(
        `模板变量 module：flow-plan.used_modules 候选（${result.candidates.modules.length} 个）${fmt(result.candidates.modules)}。请经 context 参数显式传入 {"module": "<模块id>"}；候选为空时先完成本体/模块规划。`,
      );
    } else if (name === "block") {
      if (result.candidates.blocks.length === 0) precondition = true;
      parts.push(
        `模板变量 block：flow-plan.created_blocks 候选（${result.candidates.blocks.length} 个）${fmt(result.candidates.blocks)}。候选为空 = 尚无 block 骨架——请先创建 block 骨架，再经 context 参数传入 {"block": "<block_id>"}。`,
      );
    } else {
      parts.push(
        `模板变量 ${name}：请经 context 参数显式传入 {"${name}": "<值>"}（如 service/crate 应对齐 Pre-Proc/{ns}/Sources/Apps/Services/<service>/backend/Cargo.toml 的 [package] name）。`,
      );
    }
  }
  return `${precondition ? "PRECONDITION_FAILED: " : ""}技能 '${skillName}' 需要模板变量 [${result.missing.join(", ")}]，但未提供且无法唯一派生。\n${parts.join("\n")}`;
}

/** Upstream `validate_scaffold_preconditions`: explicit block/module without scaffold fails fast. */
export function scaffoldPreconditionError(
  input: { readonly preProcRoot: string; readonly namespace: string } & DeriveVariablesResult,
): string | null {
  const sourcesApps = path.join(
    input.preProcRoot,
    input.namespace,
    "Sources",
    "Apps",
  );
  if (input.needed.includes("block") && input.variables.block !== undefined) {
    const blocksRoot = path.join(sourcesApps, "Blocks");
    const expected = path.join(blocksRoot, input.variables.block, "block.json");
    if (existsSync(blocksRoot) && !existsSync(expected)) {
      return `PRECONDITION_FAILED: block '${input.variables.block}' 尚无骨架（${expected} 不存在）。先运行 build_block / 脚手架创建该 block，再重试。已登记 block 候选（${input.candidates.blocks.join(", ") || "无"}）。`;
    }
  }
  if (input.needed.includes("module") && input.variables.module !== undefined) {
    const modulesRoot = path.join(sourcesApps, "Modules");
    const expected = path.join(
      modulesRoot,
      input.variables.module,
      "module.json",
    );
    if (existsSync(modulesRoot) && !existsSync(expected)) {
      return `PRECONDITION_FAILED: module '${input.variables.module}' 尚无骨架（${expected} 不存在）。先生成 module 骨架（module.json），再重试。flow-plan 模块候选（${input.candidates.modules.join(", ") || "无"}）。`;
    }
  }
  return null;
}
