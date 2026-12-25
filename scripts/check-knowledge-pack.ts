/**
 * check-knowledge-pack — 消费侧随包知识包完整性 + 可选上游源漂移门禁。
 *
 * 默认模式（无外部仓依赖，CI / 离线恒可跑）：
 *   - 读取 `skill-alioth` 内置 `manifest.json` 中每个技能文档并核对 manifest 记录的 sha256
 *     （`readKnowledgeDoc` 内部强制 sha256 比对，不符即抛错）；
 *   - 断言文档不含 `docs/specs/` 平台文本规约引用、不含平台内部并行/checkout/git 运维技能；
 *   - 断言 `MANUAL_ADAPTER_TOOLS` 的理由文本不再引用不存在的 `ego-browser 技能` 等未下发技能。
 *
 * 可选严格上游漂移模式（`--source-root <AliothMeta checkout>` 或 env `ALIOTH_META_ROOT`）：
 *   - 调 `checkKnowledgeSourceDrift(sourceRoot)` 比对每条 `sourceSha256` 与当前上游源文件 SHA；
 *   - 任何 `drifted` / `source_missing` 行均令进程退出码 = 1（fail-closed），提示重蒸馏更新知识包。
 *
 * 退出码：0 = 全部通过；1 = 任一违规。
 */
import { createHash } from "node:crypto";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  checkKnowledgeSourceDrift,
  readKnowledgeDoc,
} from "../packages/alioth/skill-alioth/src/knowledge.ts";
import type { KnowledgeSourceDriftRow } from "../packages/alioth/skill-alioth/src/knowledge.ts";
import { getKnowledgeManifest } from "../packages/alioth/skill-alioth/src/knowledge.ts";
import { MANUAL_ADAPTER_TOOLS } from "../packages/alioth/skill-alioth/src/mapping.ts";

export interface KnowledgePackCheckResult {
  readonly ok: boolean;
  readonly checkedSkills: number;
  readonly problems: readonly string[];
  readonly driftRows: readonly { skill: string; status: string }[];
}

export interface KnowledgePackSourceDriftResult {
  readonly ok: boolean;
  readonly rows: readonly KnowledgeSourceDriftRow[];
  readonly problems: readonly string[];
}

/** Compare manifest `sourceSha256` against an upstream checkout; fail-closed on any non-in-sync row. */
export function checkKnowledgePackSourceDrift(
  sourceRoot: string,
): KnowledgePackSourceDriftResult {
  const rows = checkKnowledgeSourceDrift(sourceRoot);
  const problems: string[] = [];
  for (const row of rows) {
    if (row.status !== "in_sync") {
      problems.push(
        `上游源漂移 ${row.skill}: ${row.status}（上游已变更，须重新蒸馏并更新 manifest sourceSha256）`,
      );
    }
  }
  return { ok: problems.length === 0, rows, problems };
}

export async function checkKnowledgePack(
  sourceRoot?: string,
): Promise<KnowledgePackCheckResult> {
  const problems: string[] = [];
  const manifest = getKnowledgeManifest();
  const names = Object.keys(manifest.skills);
  const forbiddenSkillRefs = [
    "alioth-pj-join-loop",
    "dag-safe-commit-rewrite",
    "shared-checkout-commit-survival",
    "gate-triage-dispatch",
  ];

  for (const name of names) {
    const entry = manifest.skills[name];
    if (entry === undefined) continue;
    try {
      let offset = 0;
      let text = "";
      for (let i = 0; i < 100; i++) {
        const page = await readKnowledgeDoc({ name, offset, maxChars: 8000 });
        text += page.content;
        offset = page.nextOffset;
        if (page.done) break;
      }
      if (
        createHash("sha256").update(text, "utf8").digest("hex") !== entry.sha256
      ) {
        problems.push(`${name}: 分页拼接内容 sha256 与 manifest 不符`);
      }
      if (text.includes("docs/specs/"))
        problems.push(`${name}: 含消费侧不可达 docs/specs/ 路径引用`);
      if (/appcreator|app-creator/i.test(text))
        problems.push(`${name}: 含禁用残留词面`);
      for (const bad of forbiddenSkillRefs) {
        if (text.includes(bad))
          problems.push(`${name}: 引用平台开发侧内部流程标识 ${bad}`);
      }
    } catch (error) {
      problems.push(
        `${name}: ${error instanceof Error ? error.message : String(error)}`,
      );
    }
  }

  for (const [tool, reason] of Object.entries(MANUAL_ADAPTER_TOOLS)) {
    if (/ego-browser 技能|技能目视验证/.test(reason)) {
      problems.push(`MANUAL_ADAPTER_TOOLS.${tool}: 仍引用未随包下发的技能文本`);
    }
  }

  let driftRows: { skill: string; status: string }[] = [];
  if (sourceRoot !== undefined && sourceRoot.trim() !== "") {
    const drift = checkKnowledgePackSourceDrift(sourceRoot);
    driftRows = drift.rows.map((r) => ({
      skill: r.skill,
      status: r.status,
    }));
    for (const problem of drift.problems) problems.push(problem);
  }

  return {
    ok: problems.length === 0,
    checkedSkills: names.length,
    problems,
    driftRows,
  };
}

async function main(): Promise<void> {
  const args = process.argv.slice(2);
  const flagIdx = args.indexOf("--source-root");
  const sourceRoot =
    flagIdx >= 0 ? args[flagIdx + 1] : process.env.ALIOTH_META_ROOT;
  const result = await checkKnowledgePack(sourceRoot);
  console.log(JSON.stringify(result, null, 2));
  if (!result.ok) process.exitCode = 1;
}

const isMain =
  process.argv[1] !== undefined &&
  path.resolve(process.argv[1]) ===
    path.resolve(fileURLToPath(import.meta.url));
if (isMain) {
  main().catch((e) => {
    console.error(e);
    process.exitCode = 1;
  });
}
