/**
 * anchors.ts — `Formal/anchors.tsv` 的唯一解析器（规约锚点单源）
 *
 * 两条检查共用：`check-formal-proofs.ts`（锚点在 Lean 中存在性）与
 * `check-formal-anchors.ts`（锚点表 ⇄ R1 表格双向一致）。解析逻辑 MUST 只有这一份，
 * 否则两个判据会对同一份数据给出不同读法。
 *
 * 格式（TSV）：`module<TAB>theorem<TAB>规约锚点`；`#` 起首为注释，空行跳过。
 */

export interface Anchor {
  module: string;
  theorem: string;
  spec: string;
}

/** 解析锚点单源（TSV）。少于两列的行忽略（视为格式错误而非锚点）。 */
export function parseAnchors(text: string): Anchor[] {
  const out: Anchor[] = [];
  for (const raw of text.split('\n')) {
    const line = raw.trim();
    if (line === '' || line.startsWith('#')) continue;
    const parts = line.split('\t');
    if (parts.length < 2) continue;
    const theorem = parts[1].trim();
    if (theorem === '') continue;
    out.push({ module: parts[0].trim(), theorem, spec: (parts[2] ?? '').trim() });
  }
  return out;
}
