/**
 * `alioth_sources_scaffold` 实体表与继承父表真实性校验。
 *
 * 背景：实测曾把 `inherits: "isahl.zc_id"` 这类编造父表名写入 `service.json` 并跑通桥生成——
 * 原链路只对 `service.json` 做字段类型契约校验，不校验表/父表在物理 `isahl` 参考库中是否存在。
 * 本模块在写任何文件、调用桥之前，对照参考库 `information_schema.tables` 做真实存在性核验。
 *
 * 命名兼容：既有 `service.json` 中 `table` 存在 `isahl."zc_id_x"`、`isahl.zc_id_x`、裸 `zc_id_x`
 * 三种写法，`inherits` 同样允许裸代码或带 `isahl.` 前缀；归一化后统一按裸表名查 `isahl` schema。
 */
import { acquirePostgres, type PgHandle } from "@dsh-alioth/env-alioth";

export type ScaffoldOpenHandle = (url: string) => Promise<PgHandle>;

export interface EntityTableClaim {
  readonly serviceId: string;
  readonly entityName: string;
  readonly table: string;
  readonly inherits: string;
}

const BARE_TABLE_CODE_RE = /^[a-zA-Z_][a-zA-Z0-9_-]*$/;

/** 将 `isahl."zc_id_x"` / `isahl.zc_id_x` / `"zc_id_x"` / `zc_id_x` 归一化为裸表代码。 */
export function normalizeIsahlTableCode(raw: string): string {
  let text = raw.trim();
  for (let pass = 0; pass < 2; pass += 1) {
    if (text.startsWith('"') && text.endsWith('"') && text.length >= 2) {
      text = text.slice(1, -1).trim();
    }
    if (pass === 0 && text.toLowerCase().startsWith("isahl.")) {
      text = text.slice("isahl.".length).trim();
    }
  }
  return text;
}

interface PendingCheck {
  readonly field: "table" | "inherits";
  readonly raw: string;
  readonly code: string;
  readonly label: string;
}

export async function verifyScaffoldEntityTables(
  databaseUrl: string,
  claims: readonly EntityTableClaim[],
  openHandle: ScaffoldOpenHandle = (url) => acquirePostgres({ url }),
): Promise<void> {
  const checks: PendingCheck[] = [];
  for (const claim of claims) {
    for (const field of ["table", "inherits"] as const) {
      const raw = field === "table" ? claim.table : claim.inherits;
      const code = typeof raw === "string" ? normalizeIsahlTableCode(raw) : "";
      checks.push({
        field,
        raw,
        code,
        label: `${claim.serviceId}/${claim.entityName} ${field}`,
      });
    }
  }
  if (checks.length === 0) return;

  for (const check of checks) {
    if (!BARE_TABLE_CODE_RE.test(check.code)) {
      throw new Error(
        `alioth_sources_scaffold: ${check.label} 表名格式非法 "${String(check.raw)}" —— 须为 isahl 物理表代码（如 zc_id_agre-pricing，可带 isahl. 前缀），禁止编造或非表标识`,
      );
    }
  }

  const uniqueCodes = [...new Set(checks.map((c) => c.code))];
  const placeholders = uniqueCodes.map((_, i) => `$${i + 1}`).join(", ");
  const handle = await openHandle(databaseUrl);
  try {
    const result = await handle.query<{ table_name: string }>(
      `SELECT table_name FROM information_schema.tables WHERE table_schema = 'isahl' AND table_name IN (${placeholders})`,
      uniqueCodes,
    );
    const found = new Set(result.rows.map((row) => row.table_name));
    const missing = checks.filter((check) => !found.has(check.code));
    if (missing.length > 0) {
      const detail = missing.map((m) => `${m.label}="${m.raw}"`).join("; ");
      throw new Error(
        `alioth_sources_scaffold: 实体表/继承父表在参考库 isahl schema 中不存在: ${detail} —— 禁止编造表名或父表，请先用 alioth_schema_semantic_search 或 lookup_model_registry 查询真实表与父表`,
      );
    }
  } finally {
    await handle.close();
  }
}
