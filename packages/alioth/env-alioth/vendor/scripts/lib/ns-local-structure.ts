/**
 * ns-local-structure.ts — ns 本地结构清单的**解析单一实现**。
 *
 * 清单正本：`<ns 仓>/Pre-Proc/<NS>/docs/model-patches/ns-local-structure.tsv`（生成物；勿手改）。
 * grammar（行）：`kind<TAB>table<TAB>name`；`#` 起首为注释/表头；TABLE 行 name 为空，
 * COLUMN/INDEX/CONSTRAINT 行 table 指向被补丁加列/索引/约束的表。
 *
 * 契约（清单头注，正本见文件第 2 行）：**目标库有、参考库无（仅 isahl）** ⇒ 漂移判据按本清单
 * 豁免，未列对象仍计漂移。消费方 = 各「模型参考库存在性」类判据（本模块只解析，不判定）。
 */
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

/** 清单在 ns 仓内的相对路径（`<ns 仓>/Pre-Proc/<NS>/<本常量>`）。 */
export const NS_LOCAL_MANIFEST = "docs/model-patches/ns-local-structure.tsv";

/**
 * 调用方仓根下全部清单文件（绝对路径，按 ns 名排序）。
 *
 * `Pre-Proc/<NS>` 在平台仓是符号链接 ⇒ 逐项 `existsSync` 穿链接探测，不用 `Dirent.isDirectory()`。
 */
export function nsLocalManifestPaths(root: string): string[] {
  const preProc = join(root, "Pre-Proc");
  let nsNames: string[] = [];
  try {
    nsNames = readdirSync(preProc);
  } catch {
    return []; // 无 Pre-Proc 面（平台子仓 / 非 ns 仓）
  }
  const out: string[] = [];
  for (const ns of nsNames.sort()) {
    const path = join(preProc, ns, NS_LOCAL_MANIFEST);
    if (existsSync(path)) out.push(path);
  }
  return out;
}

/** 单份清单 → `TABLE` 行表名（剥 `isahl.` 前缀与引号）。列/索引/约束行由各自判据消费。 */
export function parseNsLocalTables(text: string): string[] {
  const out: string[] = [];
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (!line || line.startsWith("#")) continue;
    const [kind, table] = line.split("\t");
    if (kind !== "TABLE" || !table) continue;
    out.push(table.replace(/^isahl\./, "").replace(/"/g, ""));
  }
  return out;
}

/** 合并多份清单（跨 ns 去重）。缺失/不可读清单按空处理（判定面由此收缩为「无豁免」）。 */
export function loadNsLocalTables(root: string): Set<string> {
  const tables = new Set<string>();
  for (const path of nsLocalManifestPaths(root)) {
    let text: string;
    try {
      text = readFileSync(path, "utf-8");
    } catch {
      continue;
    }
    for (const table of parseNsLocalTables(text)) tables.add(table);
  }
  return tables;
}
