//! ns-subject-pending.ts —— 「ns 本我声明待办」在册登记读取（唯一数据源 =
//! `scripts/check/baselines/ns-self-subject-pending.txt`；语义正本 =
//! `openspec/specs/namespace-subject-bootstrap`）。
//!
//! 为什么要有这个 lib：同一 ns 状态被**多个**门禁判（`check-ns-subject-bootstrap.sh` 的断言 5 与
//! `check-actor-identity-integrity.ts` 的岗位/视角断言）。登记面是「谁是豁免方」的单一真相源，
//! 任一门禁 MUST 尊重它——否则「在册待声明」这一受制裁状态会被另一门禁判红（2026-10-16 实测：
//! MAT 在册，subject-bootstrap 放行而 actor-identity 报 3 项违规）。
//!
//! shell 侧孪生读取器 = `scripts/check/check-ns-subject-bootstrap.sh::is_pending`（同文件、同格式）。
//! 文件格式：`<ns>\t<状态说明>`；`#` 开头与空行为注释。**只减不增**（条目所在 ns 达成后由该 ns 移除）。

import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

/** 在册登记的 ns 集合（读不到文件 ⇒ 空集：登记面缺失不等于全部豁免，由各门禁自身 fail-loud 兜底）。 */
export function pendingSubjectNses(root: string): Set<string> {
  const p = join(root, "scripts/check/baselines/ns-self-subject-pending.txt");
  const out = new Set<string>();
  if (!existsSync(p)) return out;
  for (const line of readFileSync(p, "utf8").split("\n")) {
    const t = line.trim();
    if (t === "" || t.startsWith("#")) continue;
    const ns = t.split(/\s+/)[0] ?? "";
    if (ns !== "") out.add(ns);
  }
  return out;
}
