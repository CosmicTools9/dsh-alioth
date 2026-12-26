/**
 * 压缩后确定性任务锚（对齐 Meta `task_anchor.rs` 与 `context_guard.rs` 的常驻锚层）。
 *
 * 锚内容每次从磁盘 `flow-plan.json` 真值派生（`app_meta.goal` + `core_constraints` 前 2 条），
 * 不进 LLM 摘要链路；压缩后注入的首部带固定标记 `[任务锚（压缩后常驻重注）]`。
 * @module @dsh-alioth/guard-alioth/anchor
 */

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";

/** 与上游 `context_guard.rs` 去除旧锚时匹配的固定前缀一致。 */
export const TASK_ANCHOR_MESSAGE_PREFIX = "[任务锚（压缩后常驻重注）]";

function asString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() !== ""
    ? value.trim()
    : undefined;
}

/**
 * 读取 `Pre-Proc/<ns>/Apps/<app>/flow-plan.json` 派生任务锚正文；无文件或 goal 与 core 全空时返回 `null`。
 * 上游 `TaskAnchor::load` 只取 `core_constraints` 前两条（保持跨阶段最小不可漂移集）。
 */
export function readFlowPlanAnchor(
  preProcRoot: string,
  namespace: string,
  app: string,
): string | null {
  const file = path.join(preProcRoot, namespace, "Apps", app, "flow-plan.json");
  if (!existsSync(file)) return null;
  try {
    const parsed: unknown = JSON.parse(readFileSync(file, "utf8"));
    if (typeof parsed !== "object" || parsed === null) return null;
    const appMeta = "app_meta" in parsed ? parsed.app_meta : undefined;
    const goal =
      typeof appMeta === "object" && appMeta !== null && "goal" in appMeta
        ? asString(appMeta.goal)
        : undefined;
    const rawCore =
      "core_constraints" in parsed ? parsed.core_constraints : undefined;
    const coreConstraints = Array.isArray(rawCore)
      ? rawCore
          .map(asString)
          .filter((item): item is string => item !== undefined)
          .slice(0, 2)
      : [];
    if (goal === undefined && coreConstraints.length === 0) return null;
    const parts: string[] = [];
    if (goal !== undefined) parts.push(`goal（原始任务目标）：\n${goal}`);
    if (coreConstraints.length > 0) {
      parts.push(
        `core_constraints（跨阶段不可漂移）：\n${coreConstraints.map((line) => `- ${line}`).join("\n")}`,
      );
    }
    return parts.join("\n");
  } catch {
    return null;
  }
}
