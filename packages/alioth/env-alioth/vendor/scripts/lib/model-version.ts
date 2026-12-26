/**
 * model-version.ts — 「本机已应用模型版本」的唯一读取面（DB 派生产物头部 `# model_version:` 与
 * 快照锚点绑定用）。
 *
 * 两个来源，取**较新者**（等值取台账）：
 *   ① 发布台账 `isahl_meta.model_publish_records` 最新 `verified` 行 —— 本机发布历史
 *      （写入面唯一 = 发布链 `Meta/backend/src/model_publish/pipeline.rs`）；
 *   ② 已应用标记 `.tmp/model-applied.json` —— 本机 dev 库最近一次成功重放的模型锚点
 *      （写入面唯一 = `scripts/db/reset-db.sh`）。
 *
 * 为什么要两源：消费机不发布（本机无写通道）⇒ 台账停在最后一次随快照带过来的版本，而库可能
 * 已经通过 `reset-db --ddl=model` 前进到新模型（2026-11-19 实测：台账 v10.0.45 / 库 v10.0.91）。
 * 只读台账会把产物头行与快照锚点盖成旧版本。反过来，标记可能是**回退重建**（灾备快照）留下的
 * 旧版本 ⇒ 只读标记同样会写错。故取较新者；等值取台账（可审计：有 `created_at` / `notice` / tag）。
 *
 * MUST NOT 在消费机补写台账：该表是平台发布 timeline 的只读投影
 * （`Meta/backend/src/lib.rs` 启动时导入 VersionManager），补行 = 伪造发布记录。
 *
 * 解析序（各生成器一致）：`ALIOTH_MODEL_VERSION` 环境变量 > 本模块（两源取较新）> 调用方回退链。
 * 两源均不可判 ⇒ 返回 `null`，由调用方按各自契约回退（fk/relation 回退发布仓；value-domain
 * fail-loud），**不在此处吞掉**。
 */
import { readAppliedMarker, resolveAppliedMarkerPath } from "./model-applied-marker";
import { compareVersions } from "./version-compare";

export type ModelVersionSource = "ledger" | "applied-marker";

export type ModelVersionPick = {
  version: string | null;
  /** 取值来源（`version === null` 时为 `null`） */
  source: ModelVersionSource | null;
};

/** 发布台账的最新 `verified` 版本；DB 不可达/无记录 ⇒ `null`（不吞错、不猜）。 */
export async function dbModelVersion(
  sql: { unsafe: (query: string) => Promise<unknown> },
): Promise<string | null> {
  try {
    const rows = (await sql.unsafe(
      "select version from isahl_meta.model_publish_records " +
        "where status = 'verified' and deleted_at is null " +
        "order by created_at desc, id desc limit 1",
    )) as Array<{ version?: unknown }>;
    const v = rows[0]?.version;
    return typeof v === "string" && v !== "" ? v : null;
  } catch {
    return null;
  }
}

/** 已应用标记里的版本（缺失/不可解析/`version` 为空 ⇒ `null`）。 */
export function appliedModelVersion(file: string = resolveAppliedMarkerPath()): string | null {
  const marker = readAppliedMarker(file);
  return marker.known ? marker.version : null;
}

/**
 * 两源取较新（等值取台账）。纯函数：供单测与 shell 侧同构判定对读。
 *
 * @param ledger 台账最新 `verified` 版本（可空）
 * @param applied 已应用标记版本（可空）
 */
export function pickAppliedModelVersion(
  ledger: string | null,
  applied: string | null,
): ModelVersionPick {
  const norm = (v: string | null): string | null =>
    typeof v === "string" && v.trim() !== "" && v.trim() !== "unknown" ? v.trim() : null;
  const l = norm(ledger);
  const a = norm(applied);
  if (l !== null && a !== null) {
    return compareVersions(a, l) > 0
      ? { version: a, source: "applied-marker" }
      : { version: l, source: "ledger" };
  }
  if (l !== null) return { version: l, source: "ledger" };
  if (a !== null) return { version: a, source: "applied-marker" };
  return { version: null, source: null };
}

/**
 * 生成器入口：`ALIOTH_MODEL_VERSION` > 两源取较新 > `null`。
 * 调用方拿到 `null` 后按各自契约继续（发布仓回退 / fail-loud）。
 */
export async function resolveAppliedModelVersion(
  sql: { unsafe: (query: string) => Promise<unknown> },
  markerFile: string = resolveAppliedMarkerPath(),
): Promise<string | null> {
  const fromEnv = process.env.ALIOTH_MODEL_VERSION;
  if (fromEnv !== undefined && fromEnv !== "") return fromEnv;
  return pickAppliedModelVersion(await dbModelVersion(sql), appliedModelVersion(markerFile)).version;
}
