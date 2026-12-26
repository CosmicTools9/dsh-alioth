#!/usr/bin/env bun
/// <reference types="bun" />
/**
 * check-ns-schema-allowlist.ts — ns schema 建表白名单门禁
 *
 * 规约: `data-plane-architecture` :: `ns-schema-category-closed-set`
 *       （判据实现 = 本脚本；白名单登记面 = `Pre-Proc/<ns>/schema-allowlist.tsv`）
 *
 * 判据:
 *   · 所有业务语义（实体/桥/标量/状态/业务事件）MUST 落 `isahl`；ns schema 只允许
 *     外部镜像 / 水位 / 协议 / 幂等 / 作业状态五类非语义表。
 *   · 本仓（提交仓对应的 ns）`Pre-Proc/<ns>/**` 内的 `CREATE SCHEMA` / `CREATE TABLE`
 *     （含 `SELECT ... INTO`）目标 MUST 在 `Pre-Proc/<ns>/schema-allowlist.tsv` 登记；
 *     未登记、类别非法、重复登记 ⇒ 阻断。
 *   · 迁移期存量业务表登记在 `Pre-Proc/<ns>/schema-legacy-business.tsv`（只减不增）；
 *     两个文件都未登记 ⇒ 新增违规，fail closed。域迁移完成后 legacy 行 MUST 删除。
 *   · 平台 schema（`isahl` / `isahl_*` / `public` / `postgis` / `pg_catalog` /
 *     `information_schema`）不属本判据面（`isahl` 结构由 `check-isahl-ddl-boundary` 拦）。
 *   · 未限定表名（无 schema）与动态标识符（Rust 字符串 CREATE 目标含 `{}` 插值）⇒ fail closed
 *     （search_path 不可依赖；无法证明目标 = 无法证明安全）。
 *   · 测试面同判（`backend/tests/**`、`*_test.rs`、`.sql` fixture）：冒烟测试直连 ns 库建表
 *     同样会留下「额外跑出来的」schema/表；只有 `CREATE TEMP|TEMPORARY TABLE` 放行。
 *   · 接入判据（2026-11-22）：`Pre-Proc/<ns>/` 三份单源 TSV（allowlist / legacy / alignment）
 *     齐备即自动启用，不再硬编码 ns 名单；三份全缺 = 未接入（仅提示词约束），
 *     部分缺 = 接入不完整 fail closed。
 *
 * 用法:
 *   bun scripts/check/check-ns-schema-allowlist.ts                  # 审计（打印违规，rc 0）
 *   bun scripts/check/check-ns-schema-allowlist.ts --fail           # 门禁（有违规 rc 1）
 *   bun scripts/check/check-ns-schema-allowlist.ts --cached --fail  # pre-commit：只审暂存区
 *   bun scripts/check/check-ns-schema-allowlist.ts <file...>        # 显式文件（fixture/自测）
 *   bun scripts/check/check-ns-schema-allowlist.ts --self-test
 */
import { basename } from "node:path";

import { extractRustLiterals } from "../lib/rust-literals";
import { splitStatements } from "../lib/sql-split";
import { sqlTokens } from "../lib/sql-ident-tokens";
import { commitRoot, defineCheck, type Violation } from "./lib/check-interface";

const PLATFORM_SCHEMAS = new Set([
  "isahl",
  "public",
  "postgis",
  "pg_catalog",
  "information_schema",
]);
export const NS_SCHEMA_CATEGORIES = new Set([
  "external-mirror",
  "watermark",
  "protocol",
  "idempotency",
  "job-state",
  "knowledge-base",
]);
const READINESS = new Set(["ready", "needs-decision", "needs-column", "ngac", "whitelist"]);

interface TableSet {
  schemas: Set<string>;
  tables: Set<string>;
}

type Finding = Violation;

function parseTableList(
  text: string,
  file: string,
  columns: number,
  categories: ReadonlySet<string> | null,
): { set: TableSet; findings: Finding[] } {
  const schemas = new Set<string>();
  const tables = new Set<string>();
  const findings: Finding[] = [];
  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const raw = lines[i].trim();
    if (raw === "" || raw.startsWith("#")) continue;
    const cols = raw.split("\t").map((s) => s.trim());
    if (cols.length !== columns) {
      findings.push({
        path: file,
        message: `第 ${i + 1} 行字段数 ${cols.length} ≠ ${columns}`,
      });
      continue;
    }
    if (cols.some((c) => c === "")) {
      findings.push({ path: file, message: `第 ${i + 1} 行存在空字段` });
      continue;
    }
    const [schema, table, category] = cols;
    if (categories !== null && !categories.has(category)) {
      findings.push({
        path: file,
        message: `第 ${i + 1} 行类别非法: ${category}（允许 ${[...categories].join("|")}）`,
      });
      continue;
    }
    const key = `${schema.toLowerCase()}.${table.toLowerCase()}`;
    if (tables.has(key)) {
      findings.push({ path: file, message: `重复登记: ${key}` });
      continue;
    }
    tables.add(key);
    schemas.add(schema.toLowerCase());
  }
  return { set: { schemas, tables }, findings };
}

/** 对齐矩阵：每个 legacy 业务表一行；readiness 闭集。 */
function parseAlignment(text: string, file: string): { keys: Set<string>; findings: Finding[] } {
  const keys = new Set<string>();
  const findings: Finding[] = [];
  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const raw = lines[i].trim();
    if (raw === "" || raw.startsWith("#")) continue;
    const cols = raw.split("\t").map((s) => s.trim());
    if (cols.length !== 9) {
      findings.push({
        path: file,
        message: `第 ${i + 1} 行字段数 ${cols.length} ≠ 9（schema/table/domain/slice/dk_function/type_state/relation_value/readiness/note）`,
      });
      continue;
    }
    const [schema, table, , , , , , readiness] = cols;
    if (!schema || !table) {
      findings.push({ path: file, message: `第 ${i + 1} 行缺 schema/table` });
      continue;
    }
    if (!READINESS.has(readiness)) {
      findings.push({ path: file, message: `第 ${i + 1} 行 readiness 非法: ${readiness}` });
      continue;
    }
    if (
      (readiness === "needs-decision" || readiness === "needs-column") &&
      !/DR-\d+/.test(cols[8])
    ) {
      findings.push({
        path: file,
        message: `第 ${i + 1} 行 ${readiness} 缺决策引用（note MUST 含 DR-N）`,
      });
      continue;
    }
    const key = `${schema.toLowerCase()}.${table.toLowerCase()}`;
    if (keys.has(key)) {
      findings.push({ path: file, message: `对齐矩阵重复行: ${key}` });
      continue;
    }
    keys.add(key);
  }
  return { keys, findings };
}

function nsOf(root: string): string {
  return /^Alioth-NS-(.+)$/.exec(basename(commitRoot(root)))?.[1] ?? "IPSA";
}

function pathsOf(ns: string): {
  allowlist: string;
  legacy: string;
  alignment: string;
  roots: string[];
} {
  return {
    allowlist: `Pre-Proc/${ns}/schema-allowlist.tsv`,
    legacy: `Pre-Proc/${ns}/schema-legacy-business.tsv`,
    alignment: `Pre-Proc/${ns}/ontology-alignment.tsv`,
    roots: [`Pre-Proc/${ns}/`],
  };
}

function norm(id: string): string {
  return id.replace(/^"|"$/g, "").toLowerCase();
}

/** 从 `CREATE` / `SELECT INTO` 起始位置解析目标（返回 null = 非 schema/table 语句）。 */
function targetOf(tokens: readonly string[]): {
  kind: "schema" | "table" | "unqualified-table";
  schema?: string;
  table?: string;
} | null {
  const upper = tokens.map((t) => t.toUpperCase());
  const createAt = upper.indexOf("CREATE");
  if (createAt === -1) {
    if (upper[0] === "SELECT") {
      const intoAt = upper.indexOf("INTO");
      if (intoAt === -1) return null;
      return parseTarget(tokens, intoAt + 1, "table");
    }
    return null;
  }
  let i = createAt + 1;
  if (upper[i] === "TEMP" || upper[i] === "TEMPORARY") return null;
  if (upper[i] === "SCHEMA") return parseTarget(tokens, i + 1, "schema");
  if (upper[i] === "UNLOGGED") i++;
  if (upper[i] !== "TABLE") return null;
  return parseTarget(tokens, i + 1, "table");
}

function parseTarget(
  tokens: readonly string[],
  start: number,
  kind: "schema" | "table",
): { kind: "schema" | "table" | "unqualified-table"; schema?: string; table?: string } | null {
  let i = start;
  while (["IF", "NOT", "EXISTS"].includes(tokens[i]?.toUpperCase() ?? "")) i++;
  const first = tokens[i];
  if (first === undefined) return null;
  if (kind === "schema") return { kind: "schema", schema: norm(first) };
  if (tokens[i + 1] === "." && tokens[i + 2] !== undefined) {
    return { kind: "table", schema: norm(first), table: norm(tokens[i + 2]) };
  }
  return { kind: "unqualified-table", table: norm(first) };
}

function auditStatement(file: string, statement: string, allowed: TableSet): Finding[] {
  if (!/\bCREATE\b/i.test(statement) && !/^\s*SELECT\b/i.test(statement)) return [];
  const target = targetOf(sqlTokens(statement));
  if (target === null) return [];
  if (target.kind === "schema") {
    const schema = target.schema ?? "";
    if (PLATFORM_SCHEMAS.has(schema) || schema.startsWith("isahl_")) return [];
    if (allowed.schemas.has(schema)) return [];
    return [
      {
        path: file,
        message: `未登记的 ns schema: ${schema}`,
        detail: statement.trim().slice(0, 160),
      },
    ];
  }
  if (target.kind === "unqualified-table") {
    return [
      {
        path: file,
        message: `未限定 schema 的 CREATE TABLE: ${target.table ?? "<unknown>"}（search_path 不可依赖，fail closed）`,
        detail: statement.trim().slice(0, 160),
      },
    ];
  }
  const schema = target.schema ?? "";
  const table = target.table ?? "";
  if (PLATFORM_SCHEMAS.has(schema) || schema.startsWith("isahl_")) return [];
  if (allowed.tables.has(`${schema}.${table}`)) return [];
  return [
    {
      path: file,
      message: `未登记的 ns 业务表: ${schema}.${table}（业务语义 MUST 落 isahl；非语义表登记 schema-allowlist.tsv，迁移债务登记 schema-legacy-business.tsv）`,
      detail: statement.trim().slice(0, 160),
    },
  ];
}

function auditSqlText(file: string, sql: string, allowed: TableSet): Finding[] {
  return splitStatements(sql).flatMap((stmt) => auditStatement(file, stmt.text, allowed));
}

function auditRustSource(file: string, src: string, allowed: TableSet): Finding[] {
  return extractRustLiterals(src).flatMap((lit) => {
    if (!/\bCREATE\b/i.test(lit.text)) return [];
    // 只判 CREATE 目标标识符位置的插值；`DEFAULT '{}'::jsonb` 不误判。
    if (
      /\bCREATE\s+(?:SCHEMA|(?:UNLOGGED\s+)?TABLE)\s+(?:IF\s+NOT\s+EXISTS\s+)?[^\s;(]*\{/i.test(
        lit.text,
      )
    ) {
      return [
        {
          path: `${file}:${lit.line}`,
          message: "动态 DDL 标识符（CREATE 目标含 {} 插值）：无法证明目标 schema/table，fail closed",
          detail: lit.text.trim().slice(0, 160),
        },
      ];
    }
    return auditSqlText(`${file}:${lit.line}`, lit.text, allowed);
  });
}

function isScannable(path: string, roots: readonly string[]): boolean {
  if (!path.endsWith(".rs") && !path.endsWith(".sql")) return false;
  if (!roots.some((root) => path.startsWith(root))) return false;
  // 测试面同样建表：`#[ignore]` 冒烟测试直连 ns 库，曾用 `CREATE TABLE ipsa_inventory.hook_probe`
  // 在 dev 库留下第四张「额外表」。临时表（CREATE TEMP …）由 targetOf 放行，故不在此豁免测试文件。
  return true;
}

/** 本地机密表清单（`scripts/db/local-secret-tables.txt`）与 ns 迁移面一致性：
 *  删表/改名后清单不同步 ⇒ 凭据不再加密留档；且 `isahl_audit.*` 在运行时清空面，
 *  旧名不命中机密豁免 ⇒ 重置会清掉唯一真相源。 */
function auditLocalSecretList(
  paths: { allowlist: string },
  readText: (rel: string) => string,
  allowed: TableSet,
): Finding[] {
  const rel = "scripts/db/local-secret-tables.txt";
  const text = readText(rel);
  if (text === "") return [];
  const ns = (paths.allowlist.split("/")[1] ?? "").toLowerCase();
  const findings: Finding[] = [];
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (line === "" || line.startsWith("#")) continue;
    const dot = line.indexOf(".");
    if (dot <= 0) continue;
    const schema = line.slice(0, dot).replace(/^"|"$/g, "").toLowerCase();
    if (ns === "" || !schema.startsWith(`${ns}_`)) continue;
    const table = line.slice(dot + 1).replace(/^"|"$/g, "").toLowerCase();
    if (!allowed.tables.has(`${schema}.${table}`)) {
      findings.push({
        path: rel,
        message: `本地机密清单引用未登记的 ns 表: ${schema}.${table}（表迁移/删除后 MUST 同步清单，否则凭据不被加密留档、也不豁免运行时清空）`,
      });
    }
  }
  return findings;
}

/** 接入状态：三份单源 TSV 齐备 = full（启用）；全缺 = none（仅提示词约束）；部分缺 = partial（fail closed）。 */
function enrollment(
  readText: (rel: string) => string,
  required: readonly string[],
): { state: "none" | "partial" | "full"; missing: string[] } {
  const missing = required.filter((p) => readText(p) === "");
  if (missing.length === required.length) return { state: "none", missing };
  if (missing.length > 0) return { state: "partial", missing };
  return { state: "full", missing };
}

/** 判定核（predicate 与 selfTest 共用；读经注入）。 */
function auditFiles(
  files: readonly string[],
  readText: (rel: string) => string,
  paths: { allowlist: string; legacy: string; alignment: string; roots: string[] },
): Finding[] {
  const allowText = readText(paths.allowlist);
  const legacyText = readText(paths.legacy);
  const alignmentText = readText(paths.alignment);
  if (allowText === "") {
    return [{ path: paths.allowlist, message: "白名单文件缺失或为空：无法证明 ns 建表面，fail closed" }];
  }
  if (legacyText === "") {
    return [{ path: paths.legacy, message: "迁移债务文件缺失或为空：无法证明存量业务表，fail closed" }];
  }
  if (alignmentText === "") {
    return [{ path: paths.alignment, message: "对齐矩阵缺失或为空：无法证明业务语义已对齐，fail closed" }];
  }
  const allow = parseTableList(allowText, paths.allowlist, 5, NS_SCHEMA_CATEGORIES);
  const legacy = parseTableList(legacyText, paths.legacy, 4, null);
  const alignment = parseAlignment(alignmentText, paths.alignment);
  const allowed: TableSet = {
    schemas: new Set([...allow.set.schemas, ...legacy.set.schemas]),
    tables: new Set([...allow.set.tables, ...legacy.set.tables]),
  };
  const findings: Finding[] = [...allow.findings, ...legacy.findings, ...alignment.findings];
  for (const key of legacy.set.tables) {
    if (!alignment.keys.has(key)) {
      findings.push({ path: paths.alignment, message: `未对齐的业务表: ${key}（每张 legacy 表 MUST 有 Alioth 载体行）` });
    }
  }
  for (const key of alignment.keys) {
    if (!legacy.set.tables.has(key)) {
      findings.push({ path: paths.alignment, message: `对齐矩阵多余行: ${key}（不在 schema-legacy-business.tsv）` });
    }
  }
  findings.push(...auditLocalSecretList(paths, readText, allowed));
  for (const file of files) {
    if (!isScannable(file, paths.roots)) continue;
    const text = readText(file);
    findings.push(
      ...(file.endsWith(".rs")
        ? auditRustSource(file, text, allowed)
        : auditSqlText(file, text, allowed)),
    );
  }
  return findings;
}

const check = defineCheck({
  id: "ns-schema-allowlist",
  label: "ns schema 建表白名单",
  domain: "requested",
  hints: [
    "业务语义表改走 isahl 模型中心（Meta 模型中心 / 决策单），不建 ns 业务表",
    "外部镜像 / 水位 / 协议 / 幂等 / 作业状态表登记 Pre-Proc/<ns>/schema-allowlist.tsv",
    "迁移期存量业务表只减不增：Pre-Proc/<ns>/schema-legacy-business.tsv；域迁移完成后删除对应行",
    "每张 legacy 业务表 MUST 在 Pre-Proc/<ns>/ontology-alignment.tsv 有 Alioth 载体行（slice/dk_function/type/relation/readiness）",
  ],
  predicate(ctx) {
    const ns = nsOf(ctx.root);
    const paths = pathsOf(ns);
    // 接入判据（2026-11-22）：三份单源 TSV 齐备才启用——不再硬编码 ns 名单。
    // 三份全缺 = 该 ns 未接入（仅提示词约束，不误阻断）；部分缺 = 接入不完整，fail closed。
    const required = [paths.allowlist, paths.legacy, paths.alignment];
    const enr = enrollment((p) => ctx.readText(p), required);
    if (enr.state === "none") return [];
    if (enr.state === "partial") {
      return enr.missing.map((p) => ({
        path: p,
        message: `ns schema 门禁接入不完整：缺 ${p}（三份单源 TSV 齐备即自动启用）`,
      }));
    }
    const files =
      ctx.fileDomainMode === "staged"
        ? ctx.files
        : ctx.argv.length > 0
          ? ctx.argv
          : ctx.walk([".rs", ".sql"]);
    const findings = auditFiles(files, ctx.readText, paths);
    // 无任何可扫描文件 = 判据面失效（staged 模式下空域是正常，不 fail）
    if (!files.some((f) => isScannable(f, paths.roots)) && ctx.fileDomainMode === "none") {
      findings.push({
        path: paths.roots.join(", "),
        message: "未找到可扫描的 .rs/.sql：判据面为空，fail closed",
      });
    }
    return findings;
  },
  selfTest() {
    const fails: string[] = [];
    const allow = [
      "ipsa_ingress\tnonce\tprotocol\towner\treason",
      "ipsa_ingress\tdocument\texternal-mirror\towner\treason",
      "ipsa_report\texport_job\tjob-state\towner\treason",
    ].join("\n");
    const legacy = ["ipsa_outbound\tpick_order\toutbound\towner"].join("\n");
    const alignment = [
      "ipsa_outbound\tpick_order\toutbound\ttask\t↓_\tzc_id_task-picking\tzc_id_deta-task + qk_*\tready\tprobe",
    ].join("\n");
    const paths = {
      allowlist: "Pre-Proc/IPSA/schema-allowlist.tsv",
      legacy: "Pre-Proc/IPSA/schema-legacy-business.tsv",
      alignment: "Pre-Proc/IPSA/ontology-alignment.tsv",
      roots: ["Pre-Proc/IPSA/"],
    };
    const memo = new Map<string, string>([
      [paths.allowlist, allow],
      [paths.legacy, legacy],
      [paths.alignment, alignment],
    ]);
    const read = (p: string): string => memo.get(p) ?? "";
    if (parseTableList(allow, paths.allowlist, 5, NS_SCHEMA_CATEGORIES).findings.length !== 0) {
      fails.push("合法白名单不应有 findings");
    }
    if (parseTableList("x\ty\tbogus\tu\tr", paths.allowlist, 5, NS_SCHEMA_CATEGORIES).findings.length === 0) {
      fails.push("非法类别应命中");
    }
    if (
      parseTableList(
        "x\ty\tprotocol\tu\tr\nx\ty\tjob-state\tu\tr",
        paths.allowlist,
        5,
        NS_SCHEMA_CATEGORIES,
      ).findings.length === 0
    ) {
      fails.push("重复登记应命中");
    }
    const allowed: TableSet = {
      schemas: new Set(["ipsa_ingress", "ipsa_report", "ipsa_outbound"]),
      tables: new Set([
        "ipsa_ingress.nonce",
        "ipsa_ingress.document",
        "ipsa_report.export_job",
        "ipsa_outbound.pick_order",
      ]),
    };
    const cases: Array<[string, boolean, string]> = [
      ["CREATE TABLE ipsa_outbound.promo_rule (id bigint);", true, "新增业务表命中"],
      ["CREATE TABLE IF NOT EXISTS ipsa_outbound.promo_rule (id bigint);", true, "IF NOT EXISTS 命中"],
      ["CREATE UNLOGGED TABLE ipsa_outbound.promo_rule (id bigint);", true, "UNLOGGED 命中"],
      ["CREATE TABLE ipsa_outbound.pick_order (id bigint);", false, "legacy 放行"],
      ["CREATE TABLE ipsa_ingress.nonce (id text);", false, "白名单放行"],
      ["CREATE TABLE IF NOT EXISTS ipsa_ingress.nonce (id text);", false, "白名单 IF NOT EXISTS 放行"],
      ['CREATE TABLE "IPSA_INGRESS"."Nonce" (id text);', false, "引号/大小写归一放行"],
      ['CREATE TABLE "IPSA_OUTBOUND"."Promo" (id bigint);', true, "引号/大小写归一命中"],
      ["CREATE SCHEMA IF NOT EXISTS ipsa_newdomain;", true, "新 schema 命中"],
      ['CREATE SCHEMA IF NOT EXISTS "IPSA_NEW";', true, "引号新 schema 命中"],
      ["CREATE SCHEMA IF NOT EXISTS ipsa_outbound;", false, "legacy schema 放行"],
      ["CREATE TABLE isahl.zc_id_probe (id bigint);", false, "平台 schema 放行"],
      ["CREATE TABLE promo_rule (id bigint);", true, "未限定 schema fail closed"],
      ["CREATE TABLE IF NOT EXISTS promo_rule (id bigint);", true, "未限定 IF NOT EXISTS fail closed"],
      ["SELECT id INTO ipsa_outbound.promo_rule FROM x;", true, "SELECT INTO 命中"],
      ["CREATE TEMP TABLE tmp_probe (id bigint);", false, "临时表不判"],
    ];
    for (const [sql, wantHit, label] of cases) {
      const got = auditStatement("probe.sql", sql, allowed).length > 0;
      if (got !== wantHit) fails.push(`${label}: want ${wantHit ? "违规" : "放行"}, got ${String(got)}`);
    }
    const withoutNonce: TableSet = {
      schemas: allowed.schemas,
      tables: new Set([...allowed.tables].filter((k) => k !== "ipsa_ingress.nonce")),
    };
    if (
      auditStatement("probe.sql", "CREATE TABLE ipsa_ingress.nonce (id text);", withoutNonce)
        .length === 0
    ) {
      fails.push("删除白名单条目后应命中");
    }
    if (
      auditRustSource("probe.rs", 'let q = format!("CREATE TABLE {} (id bigint)", name);', allowed)
        .length === 0
    ) {
      fails.push("动态 DDL 应 fail closed");
    }
    const required = [paths.allowlist, paths.legacy, paths.alignment];
    if (enrollment(read, required).state !== "full") {
      fails.push("三份单源 TSV 齐备应判 full（门禁启用）");
    }
    if (enrollment(() => "", required).state !== "none") {
      fails.push("三份全缺应判 none（未接入 ns 不判）");
    }
    const partial = enrollment(
      (p) => (p === paths.alignment ? "" : (memo.get(p) ?? "")),
      required,
    );
    if (partial.state !== "partial" || partial.missing.length !== 1) {
      fails.push("缺一份 TSV 应判 partial（fail closed）");
    }
    if (
      auditRustSource("probe.rs", 'let q = r#"CREATE TABLE ipsa_outbound.promo_rule (id bigint);"#;', allowed)
        .length === 0
    ) {
      fails.push("Rust raw string DDL 应命中");
    }
    memo.set(
      "Pre-Proc/IPSA/x.rs",
      'const DDL: &str = "CREATE TABLE ipsa_outbound.promo_rule (id bigint);";',
    );
    if (auditFiles(["Pre-Proc/IPSA/x.rs"], read, paths).length === 0) {
      fails.push("fixture 文件扫描应命中");
    }
    const missingAlignment = new Map(memo);
    missingAlignment.set(paths.alignment, "");
    if (auditFiles([], (p) => missingAlignment.get(p) ?? "", paths).length === 0) {
      fails.push("对齐矩阵缺失应 fail closed");
    }
    if (
      parseAlignment(
        "ipsa_outbound\tpick_order\toutbound\ttask\t↓_\ttype\trel\tneeds-decision\t无决策引用",
        paths.alignment,
      ).findings.length === 0
    ) {
      fails.push("needs-decision 缺 DR 引用应命中");
    }
    for (const f of fails) console.error(`ns-schema-allowlist selfTest 失败：${f}`);
    return fails.length === 0 ? 0 : 1;
  },
});

if (import.meta.main) process.exit(await check.main());
