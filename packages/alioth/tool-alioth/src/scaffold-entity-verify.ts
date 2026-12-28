/**
 * `alioth_sources_scaffold` 实体表与继承父表真实性校验。
 *
 * 背景：实测曾把 `inherits: "isahl.zc_id"` 这类编造父表名写入 `service.json` 并跑通桥生成——
 * 原链路只对 `service.json` 做字段类型契约校验，不校验表/父表在参考库中是否真实存在。
 * 本模块在写任何文件、调用桥之前，对照参考库 `information_schema.tables` 做真实存在性核验。
 *
 * 命名规则严格对齐桥 `ontology-gen-bridge`：
 * - 表名解析对齐 `schema.rs::normalize_table_key`（取最后一个 `.` 分段并去双引号）与
 *   `main.rs::fetch_table_schemas`（首段为 schema 前缀，缺省 `isahl`）；
 * - 父表字符串解析对齐 `manifest_input.rs::first_inherit`（string-or-array 取首个非空字符串）；
 *   空值在预检即按 `service.schema.json`（`inherits` minLength=1）给出明确拒绝，避免预检放行后又被下游契约拒绝。
 */
import { acquirePostgres, type PgHandle } from "@dsh-alioth/env-alioth";

export type ScaffoldOpenHandle = (url: string) => Promise<PgHandle>;

export interface EntityTableClaim {
  readonly serviceId: string;
  readonly entityName: string;
  readonly table: string;
  readonly inherits?: string | readonly string[] | null | undefined;
}

const BARE_TABLE_CODE_RE = /^[a-zA-Z_][a-zA-Z0-9_-]*$/;
const SCHEMA_NAME_RE = /^[a-zA-Z_][a-zA-Z0-9_]*$/;

function stripDoubleQuotes(text: string): string {
  const t = text.trim();
  return t.length >= 2 && t.startsWith('"') && t.endsWith('"')
    ? t.slice(1, -1).trim()
    : t;
}

/** 对齐桥 `normalize_table_key`：取最后一个 `.` 分段并去双引号。 */
export function normalizeIsahlTableCode(raw: string): string {
  const trimmed = raw.trim();
  return stripDoubleQuotes(trimmed.split(".").pop() ?? trimmed);
}

function extractSchemaAndCode(raw: string): { schema: string; code: string } {
  const trimmed = raw.trim();
  if (trimmed.includes(".")) {
    const schema = stripDoubleQuotes(trimmed.split(".")[0] ?? "");
    return { schema, code: normalizeIsahlTableCode(trimmed) };
  }
  return { schema: "isahl", code: normalizeIsahlTableCode(trimmed) };
}

/** 对齐桥 `first_inherit`：string-or-array 取首个非空字符串，否则返回 undefined。 */
function firstNonEmptyInherit(
  raw: string | readonly string[] | null | undefined,
): string | undefined {
  if (raw === null || raw === undefined) return undefined;
  const parts: readonly unknown[] = Array.isArray(raw) ? raw : [raw];
  for (const part of parts) {
    if (typeof part === "string" && part.trim() !== "") return part.trim();
  }
  return undefined;
}

interface PendingCheck {
  readonly field: "table" | "inherits";
  readonly display: string;
  readonly schema: string;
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
    const labelBase = `${claim.serviceId}/${claim.entityName}`;
    if (typeof claim.table !== "string") {
      throw new Error(
        `alioth_sources_scaffold: ${labelBase} table 表名格式非法 ${String(claim.table)}`,
      );
    }
    const t = extractSchemaAndCode(claim.table);
    checks.push({
      field: "table",
      display: claim.table,
      schema: t.schema,
      code: t.code,
      label: `${labelBase} table`,
    });
    const inhRaw = firstNonEmptyInherit(claim.inherits);
    if (inhRaw === undefined) {
      throw new Error(
        `alioth_sources_scaffold: ${labelBase} inherits 不能为空（service.json schema 要求 minLength=1 的父表名）—— 请先用 alioth_schema_semantic_search 或 lookup_model_registry 查询真实继承父表代码（如根基类父表），禁止空串或编造父表`,
      );
    }
    const inh = extractSchemaAndCode(inhRaw);
    checks.push({
      field: "inherits",
      display: inhRaw,
      schema: inh.schema,
      code: inh.code,
      label: `${labelBase} inherits`,
    });
  }
  if (checks.length === 0) return;

  for (const check of checks) {
    if (
      !BARE_TABLE_CODE_RE.test(check.code) ||
      !SCHEMA_NAME_RE.test(check.schema)
    ) {
      throw new Error(
        `alioth_sources_scaffold: ${check.label} 表名格式非法 "${check.display}" —— 须为真实物理表标识（如 isahl.zc_id_agre-pricing 或 zc_id_agre-pricing；无父表 inherits 可传空字符串）`,
      );
    }
  }

  const schemas = [...new Set(checks.map((c) => c.schema))];
  const schemaPlaceholders = schemas.map((_, i) => `$${i + 1}`).join(", ");
  const handle = await openHandle(databaseUrl);
  try {
    const result = await handle.query<{
      table_schema: string;
      table_name: string;
    }>(
      `SELECT table_schema, table_name FROM information_schema.tables WHERE table_schema IN (${schemaPlaceholders})`,
      schemas,
    );
    const found = new Set(
      result.rows.map((row) => `${row.table_schema}.${row.table_name}`),
    );
    const missing = checks.filter(
      (check) => !found.has(`${check.schema}.${check.code}`),
    );
    if (missing.length > 0) {
      const detail = missing.map((m) => `${m.label}="${m.display}"`).join("; ");
      throw new Error(
        `alioth_sources_scaffold: 实体表/继承父表在参考库中不存在: ${detail} —— 禁止编造表名或父表，请先用 alioth_schema_semantic_search 或 lookup_model_registry 查询真实表与父表`,
      );
    }
  } finally {
    await handle.close();
  }
}
