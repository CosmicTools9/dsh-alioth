/**
 * 物理 `isahl` 参考库解析与按需供给（服务 `ontology-gen-bridge` 代码生成的 `information_schema` 列结构读取）。
 *
 * 背景：`env-alioth` 强制 `ALIOTH_DATABASE_URL` 为注册表专用库（不含物理 `isahl` 业务表），
 * 而 `ontology-gen-bridge --database-url` 查的是 `information_schema.columns WHERE table_schema='isahl'`。
 * 解析顺序：
 * 1. 显式 `modelSchemaDatabaseUrl` / `ALIOTH_MODEL_SCHEMA_DATABASE_URL`（调用方负责）；
 * 2. 现有 DSN（如本地已挂物理 `isahl` 表的开发参考库）直接复用；
 * 3. 在同一 PG 实例内派生独立库 `<db>_model_ref`（不动注册表库），从模型快照
 *    `001_schema.sql` + `002_isahl_tables.sql` 幂等装载物理表结构（快照 DDL 为纯 DDL，无 COPY stdin 数据流）。
 *
 * 外部托管 PG 若无 CREATEDB 权限或快照缺 SQL，返回显式失败原因，由调用方给出配置指引——绝不伪造表结构。
 * @module @dsh-alioth/tool-alioth/model-schema-ref
 */

import { readFile } from "node:fs/promises";
import path from "node:path";
import { acquirePostgres, type PgHandle } from "@dsh-alioth/env-alioth";

export interface ModelSchemaRefResult {
  readonly databaseUrl: string;
  readonly mode: "existing-db" | "provisioned-ref";
  readonly tableCount: number;
}

type OpenHandle = (url: string) => Promise<PgHandle>;

export interface EnsureModelSchemaRefInput {
  readonly adminDatabaseUrl: string;
  readonly modelDir: string;
  readonly refDatabaseName?: string;
  /** 测试注入缝（生产缺省 = env-alioth `acquirePostgres`，单连接串行 lane 自动重连）。 */
  readonly openHandle?: OpenHandle;
}

const inFlight = new Map<string, Promise<ModelSchemaRefResult>>();

async function countIsahlTables(handle: PgHandle): Promise<number> {
  const r = await handle.query<{ n: string | number }>(
    "SELECT count(*)::int AS n FROM information_schema.tables WHERE table_schema = 'isahl'",
  );
  return Number(r.rows[0]?.n ?? 0);
}

/**
 * 按 `;` 切分纯 DDL 脚本（跳过单引号字符串含 `''` 转义与双引号标识符、行注释 `-- ...`）。
 * 含 `$$` 美元引号体时不切分，整体作为单事务执行以保全函数体分号。
 */
export function splitDdlStatements(sql: string): readonly string[] {
  if (sql.includes("$$")) return [sql];
  const out: string[] = [];
  let buf = "";
  let inSingle = false;
  let inDouble = false;
  let inLineComment = false;
  for (let i = 0; i < sql.length; i++) {
    const ch = sql[i] as string;
    const next = sql[i + 1];
    if (inLineComment) {
      buf += ch;
      if (ch === "\n") inLineComment = false;
      continue;
    }
    if (!inSingle && !inDouble && ch === "-" && next === "-") {
      inLineComment = true;
      buf += ch;
      continue;
    }
    if (!inDouble && ch === "'") {
      if (inSingle && next === "'") {
        buf += "''";
        i++;
        continue;
      }
      inSingle = !inSingle;
      buf += ch;
      continue;
    }
    if (!inSingle && ch === '"') {
      inDouble = !inDouble;
      buf += ch;
      continue;
    }
    if (ch === ";" && !inSingle && !inDouble) {
      const stripped = buf.replace(/--[^\n]*/g, "").trim();
      if (stripped !== "") out.push(buf.trim());
      buf = "";
      continue;
    }
    buf += ch;
  }
  const tail = buf.replace(/--[^\n]*/g, "").trim();
  if (tail !== "") out.push(buf.trim());
  return out;
}

async function applyDdlScript(handle: PgHandle, sql: string): Promise<void> {
  // 逐语句执行释放表锁，避免单一大事务累计锁超 max_locks_per_transaction 共享池上限。
  for (const statement of splitDdlStatements(sql)) {
    await handle.query(statement);
  }
}

async function doEnsure(
  input: EnsureModelSchemaRefInput,
  openHandle: OpenHandle,
): Promise<ModelSchemaRefResult> {
  const adminUrl = input.adminDatabaseUrl.trim();
  if (adminUrl === "")
    throw new Error("ALIOTH_DATABASE_URL 未配置，无法定位 PostgreSQL 实例");

  const probe = await openHandle(adminUrl);
  try {
    const directCount = await countIsahlTables(probe);
    if (directCount > 0) {
      return {
        databaseUrl: adminUrl,
        mode: "existing-db",
        tableCount: directCount,
      };
    }
  } finally {
    await probe.close();
  }

  const baseDb =
    decodeURIComponent(new URL(adminUrl).pathname.slice(1)) || "alioth";
  const rawName = (input.refDatabaseName ?? `${baseDb}_model_ref`)
    .replace(/[^a-zA-Z0-9_]/g, "_")
    .slice(0, 60);
  const refDbName = rawName.endsWith("_model_ref")
    ? rawName
    : `${rawName}_model_ref`;
  const maintUrlObj = new URL(adminUrl);
  maintUrlObj.pathname = "/postgres";
  const maint = await openHandle(maintUrlObj.toString());
  try {
    const exists = await maint.query(
      "SELECT 1 FROM pg_database WHERE datname = $1",
      [refDbName],
    );
    if (exists.rows.length === 0) {
      try {
        await maint.query(`CREATE DATABASE "${refDbName}"`);
      } catch (error) {
        if (!(error !== null && typeof error === "object" && "code" in error && error.code === "42P04")) throw error;
      }
    }
  } finally {
    await maint.close();
  }

  const refUrlObj = new URL(adminUrl);
  refUrlObj.pathname = `/${refDbName}`;
  const refUrl = refUrlObj.toString();
  const refHandle = await openHandle(refUrl);
  try {
    const before = await countIsahlTables(refHandle);
    if (before > 0) {
      return {
        databaseUrl: refUrl,
        mode: "provisioned-ref",
        tableCount: before,
      };
    }
    const sql002 = path.join(input.modelDir, "002_isahl_tables.sql");
    let ddl001 = "";
    try {
      ddl001 = await readFile(
        path.join(input.modelDir, "001_schema.sql"),
        "utf8",
      );
    } catch {
      ddl001 = "CREATE SCHEMA IF NOT EXISTS isahl;";
    }
    const body002 = await readFile(sql002, "utf8").catch(() => "");
    if (body002.trim() === "") {
      throw new Error(
        `模型快照缺少 002_isahl_tables.sql（${input.modelDir}）——请配置 ALIOTH_MODEL_SCHEMA_DATABASE_URL 指向含物理 isahl 表的只读参考库`,
      );
    }
    await applyDdlScript(
      refHandle,
      `${ddl001}\nCREATE SCHEMA IF NOT EXISTS isahl;\n`,
    );
    await applyDdlScript(refHandle, body002);
    const after = await countIsahlTables(refHandle);
    if (after === 0) {
      throw new Error(
        `参考库 ${refDbName} 装载后 information_schema 中 isahl 表仍为 0`,
      );
    }
    return { databaseUrl: refUrl, mode: "provisioned-ref", tableCount: after };
  } finally {
    await refHandle.close();
  }
}

/**
 * 解析可用的物理 `isahl` 参考库 DSN；同 `(adminDatabaseUrl, modelDir)` 并发调用合并为一次供给，
 * 失败会清除缓存使下次调用可重试。
 */
export function ensureModelSchemaRefDatabase(
  input: EnsureModelSchemaRefInput,
): Promise<ModelSchemaRefResult> {
  const key = `${input.adminDatabaseUrl}::${input.modelDir}::${input.refDatabaseName ?? ""}`;
  const existing = inFlight.get(key);
  if (existing !== undefined) return existing;
  const created = doEnsure(
    input,
    input.openHandle ?? ((url) => acquirePostgres({ url })),
  ).catch((error: unknown) => {
    inFlight.delete(key);
    throw error;
  });
  inFlight.set(key, created);
  return created;
}
