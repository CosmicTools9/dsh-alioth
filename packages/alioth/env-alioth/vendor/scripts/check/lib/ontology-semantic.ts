/**
 * ontology-semantic.ts — 本体语义一致性检查族的共享核（change add-ontology-semantic-consistency-gates）
 *
 * 分层：本模块只放**纯判定函数** + SQL 文本常量 + psql 元组执行器；DB 连接、旗标、
 * 报告格式由各检查脚本（check-ontology-semantic-*.ts）自持——判定核可夹具自证（R1），
 * 不依赖磁盘 / argv / cwd。
 *
 * 谓词族（规约正本 = openspec/specs/ontology-semantic-consistency）：
 *   P1 duplicate-classes        meta_collections 同 (schema,name) 多表 = 同语义类重复
 *   P2 reference-divergence     字典族表 ∉ 平台契约(seed_tables ∪ seed_scope) ∪ 登记面 = 漂移
 *   P3 relation-conflicts       引用声明与物理面冲突（悬空目标 / local_key 缺列 / 桥键缺列 /
 *                               共享桥目标不一致）
 *   P4 code-domain-conflicts    同一 code 值绑定多个 dk_function = 跨域语义混用
 *
 * fail-visible 家法：语义判定输入**可得但违规** = 红；DB 不可达 = 环境降级（可见 skip，
 * 由各脚本判定，本模块只给 isEnvGone 判别）；契约文件存在但不可解析 = 红（fail-loud）。
 */

import { execFileSync } from "node:child_process";

import {
  VALUE_DOMAIN_BASE_TABLES,
  VALUE_DOMAIN_FAMILY_PREFIXES,
} from "../../gen-value-domain-schema";
import { callerRepoRoot } from "../../lib/caller-root";
import { resolveReadonlyDbUrl, UNRESOLVED_DSN } from "../../lib/repo-role";

// ─────────────────────────────────────────────────────────────────────────────
// 类型
// ─────────────────────────────────────────────────────────────────────────────

/** 语义违规（键 = 基线/报告的稳定锚点）。 */
export interface SemanticViolation {
  /** 稳定键（如 `junction-target-mismatch:zc_id_a_rr_b`） */
  key: string;
  /** 单行结论 */
  message: string;
  /** 明细（可选，多行） */
  detail?: string;
}

export interface CollectionRow {
  schema: string;
  /** 模型语义名（中文显示名，meta_collections.name = 语义唯一权威） */
  name: string;
  table: string;
}

export interface RefDecl {
  /** 声明方表 */
  collection: string;
  /** 字段名 */
  field: string;
  kind: "m2o" | "m2n";
  /** 目标表（reference_config.target_table） */
  target?: string;
  /** m2o 本地键（reference_config.local_key） */
  localKey?: string;
  /** m2n 桥表（reference_config.junction_table） */
  junction?: string;
  junctionLeftKey?: string;
  junctionRightKey?: string;
}

/** 平台参考契约（Alioth/model-contract.json 的两列）。 */
export interface ReferenceContract {
  seedTables: ReadonlySet<string>;
  seedScope: ReadonlySet<string>;
  version?: string;
}

// ─────────────────────────────────────────────────────────────────────────────
// 字典族判定（单源 = gen-value-domain-schema 的族常量；MUST NOT 复制第二份）
// ─────────────────────────────────────────────────────────────────────────────

export function isDictFamilyTable(table: string): boolean {
  return (
    (VALUE_DOMAIN_BASE_TABLES as readonly string[]).includes(table) ||
    VALUE_DOMAIN_FAMILY_PREFIXES.some((p) => table.startsWith(p))
  );
}

// ─────────────────────────────────────────────────────────────────────────────
// P1 同语义类重复
// ─────────────────────────────────────────────────────────────────────────────

/** 语义名归一：trim + 折叠内部空白——防「尾随空格/双空格」绕过同语义判定（逃逸探针封堵）。 */
function normalizeName(name: string): string {
  return name.replace(/\s+/g, " ").trim();
}

export function duplicateClassViolations(
  collections: readonly CollectionRow[],
): SemanticViolation[] {
  const groups = new Map<string, CollectionRow[]>();
  for (const c of collections) {
    const k = `${c.schema}\u{1}|${normalizeName(c.name)}`;
    const bucket = groups.get(k);
    if (bucket) bucket.push(c);
    else groups.set(k, [c]);
  }
  const out: SemanticViolation[] = [];
  for (const [k, rows] of [...groups.entries()].sort()) {
    if (rows.length < 2) continue;
    out.push({
      key: `duplicate-class:${k}`,
      message: `schema=${rows[0].schema} 语义名「${rows[0].name}」被 ${rows.length} 个类重复声明：${rows.map((r) => r.table).join(", ")}`,
      detail:
        "meta_collections.name = 表语义唯一权威（check-table-display-names 同源判据）；同名多表 = 同语义类重复建模。",
    });
  }
  return out;
}

// ─────────────────────────────────────────────────────────────────────────────
// P2 参考库漂移（登记面判据）
// ─────────────────────────────────────────────────────────────────────────────

export type ContractLoad =
  | { kind: "ok"; contract: ReferenceContract }
  | { kind: "missing" }
  | { kind: "broken"; reason: string };

export function loadReferenceContract(text: string | null): ContractLoad {
  if (text === null) return { kind: "missing" };
  let v: unknown;
  try {
    v = JSON.parse(text);
  } catch (e) {
    return {
      kind: "broken",
      reason: `model-contract.json 解析失败: ${(e as Error).message}`,
    };
  }
  if (typeof v !== "object" || v === null) {
    return { kind: "broken", reason: "model-contract.json 根不是对象" };
  }
  const obj = v as Record<string, unknown>;
  const seedTables = obj["seed_tables"];
  const seedScope = obj["seed_scope"];
  if (!Array.isArray(seedTables)) {
    return { kind: "broken", reason: "seed_tables 缺失或不是数组" };
  }
  if (typeof seedScope !== "object" || seedScope === null) {
    return { kind: "broken", reason: "seed_scope 缺失或不是对象" };
  }
  return {
    kind: "ok",
    contract: {
      seedTables: new Set(
        seedTables.filter((t): t is string => typeof t === "string"),
      ),
      seedScope: new Set(
        Object.keys(seedScope).filter(
          (t) => typeof (seedScope as Record<string, unknown>)[t] === "string",
        ),
      ),
      version: typeof obj["version"] === "string" ? obj["version"] : undefined,
    },
  };
}

/** 登记面解析结果：畸形行（≠ 四段）fail-loud——登记必须携带完整理由链，防「只写表名静默豁免」逃逸。 */
export type RegistrationLoad =
  | { kind: "ok"; keys: ReadonlySet<string> }
  | { kind: "malformed"; lines: string[] };

/** 登记面 TSV 解析：`#` 注释/空行跳过；每行 MUST 四段（table/scope/reason/change），畸形即报。 */
export function parseRegistrations(text: string): RegistrationLoad {
  const out = new Set<string>();
  const bad: string[] = [];
  for (const raw of text.split("\n")) {
    const line = raw.trimEnd();
    if (line.length === 0 || line.startsWith("#")) continue;
    const parts = line.split("\t");
    if (parts.length !== 4 || parts.some((p) => p.trim().length === 0)) {
      bad.push(line);
      continue;
    }
    out.add(parts[0].trim());
  }
  if (bad.length > 0) return { kind: "malformed", lines: bad };
  return { kind: "ok", keys: out };
}

export function referenceDivergenceViolations(
  dictTables: readonly string[],
  contract: ReferenceContract,
  registered: ReadonlySet<string>,
): SemanticViolation[] {
  const out: SemanticViolation[] = [];
  for (const t of [...dictTables].sort()) {
    if (
      contract.seedTables.has(t) ||
      contract.seedScope.has(t) ||
      registered.has(t)
    )
      continue;
    out.push({
      key: `reference-divergence:${t}`,
      message: `字典族表 ${t} 既不在平台契约（seed_tables/seed_scope）也未登记`,
      detail:
        "MAT 型静默丢失面：重建链（契约 + 种子）不含该表。修复二选一：模型中心把表纳入契约（seed_tables 或显式 seed_scope 声明）；或在 scripts/check/data/ontology-reference-registrations.tsv 登记（含理由）。",
    });
  }
  return out;
}

// ─────────────────────────────────────────────────────────────────────────────
// P3 关系方向冲突
// ─────────────────────────────────────────────────────────────────────────────

export function relationConflictViolations(
  declaredCollections: ReadonlySet<string>,
  physicalTables: ReadonlySet<string>,
  columnsOf: ReadonlyMap<string, ReadonlySet<string>>,
  refs: readonly RefDecl[],
): SemanticViolation[] {
  const out: SemanticViolation[] = [];
  const exists = (t: string) =>
    declaredCollections.has(t) || physicalTables.has(t);

  for (const r of refs) {
    if (r.target && !exists(r.target)) {
      out.push({
        key: `dangling-target:${r.collection}.${r.field}`,
        message: `${r.collection}.${r.field}（${r.kind}）目标表 ${r.target} 既无模型声明也无物理表`,
        detail: "悬空引用目标 = 模型/物理面漂移。",
      });
    }
    if (r.kind === "m2o" && r.localKey) {
      const cols = columnsOf.get(r.collection);
      if (!cols || !cols.has(r.localKey)) {
        out.push({
          key: `m2o-local-key-missing:${r.collection}.${r.localKey}`,
          message: `m2o 声明 ${r.collection}.${r.field} 的 local_key「${r.localKey}」不是该表的物理列`,
          detail: "本地键缺列 = 声明与物理面冲突。",
        });
      }
    }
    if (r.kind === "m2n" && r.junction) {
      const jcols = columnsOf.get(r.junction);
      if (!jcols) {
        out.push({
          key: `junction-missing:${r.junction}`,
          message: `m2n 桥表 ${r.junction}（${r.collection}.${r.field}）无物理列面（表缺失）`,
          detail: "桥表不存在 = 声明与物理面冲突。",
        });
      } else {
        for (const k of [r.junctionLeftKey, r.junctionRightKey]) {
          if (k && !jcols.has(k)) {
            out.push({
              key: `junction-key-missing:${r.junction}.${k}`,
              message: `桥表 ${r.junction} 的键列「${k}」不存在（${r.collection}.${r.field} 声明）`,
              detail: "桥键缺列 = 声明与物理面冲突。",
            });
          }
        }
      }
    }
  }

  // 共享桥目标歧义（收窄判据，2026-10-26 实测校准）：**同一声明表**经同一 junction 声明 ≥2 个
  // 不同目标 = 行语义真歧义（桥行无法判别 ref_right 属哪个关系）⇒ 冲突。跨表共享桥的多目标
  // （继承家族多态桥，如 zc_id_lifecycle_r_primary-status 492 声明 × 21 状态表）= 既定惯用法，
  // 不在本判据面内。
  const byJunction = new Map<string, RefDecl[]>();
  for (const r of refs) {
    if (r.kind === "m2n" && r.junction) {
      const bucket = byJunction.get(r.junction);
      if (bucket) bucket.push(r);
      else byJunction.set(r.junction, [r]);
    }
  }
  for (const [junction, rs] of [...byJunction.entries()].sort()) {
    const byCollection = new Map<string, Set<string>>();
    for (const r of rs) {
      const t = r.target ?? "(未声明)";
      const bucket = byCollection.get(r.collection);
      if (bucket) bucket.add(t);
      else byCollection.set(r.collection, new Set([t]));
    }
    const ambiguous = [...byCollection.entries()].filter(
      ([, targets]) => targets.size > 1,
    );
    if (ambiguous.length === 0) continue;
    out.push({
      key: `junction-target-mismatch:${junction}`,
      message: `桥表 ${junction} 上 ${ambiguous.length} 个声明表各自声明了多个不同目标：${ambiguous
        .map(([c, ts]) => `${c}→{${[...ts].sort().join(" / ")}}`)
        .join("；")}`,
      detail:
        "同一表经同一桥的不同关系共享行空间且无判别列 = 行语义歧义；跨表多态桥（继承家族）不在此面。",
    });
  }

  out.sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
  return out;
}

// ─────────────────────────────────────────────────────────────────────────────
// P4 code 跨域冲突（dk_function 坐标域）
// ─────────────────────────────────────────────────────────────────────────────

export interface CodeBindingRow {
  table: string;
  code: string;
  dkFunction: string | null;
}

export function codeDomainViolations(
  rows: readonly CodeBindingRow[],
): SemanticViolation[] {
  const fnOf = new Map<string, Set<string>>();
  const tablesOf = new Map<string, Set<string>>();
  for (const r of rows) {
    if (r.dkFunction === null) continue;
    const f = fnOf.get(r.code);
    if (f) f.add(r.dkFunction);
    else fnOf.set(r.code, new Set([r.dkFunction]));
    const t = tablesOf.get(r.code);
    if (t) t.add(r.table);
    else tablesOf.set(r.code, new Set([r.table]));
  }
  const out: SemanticViolation[] = [];
  for (const [code, fns] of [...fnOf.entries()].sort()) {
    if (fns.size < 2) continue;
    const tables = [...(tablesOf.get(code) ?? [])].sort().join(", ");
    out.push({
      key: `code-domain-conflict:${code}`,
      message: `code「${code}」绑定 ${fns.size} 个 dk_function 坐标（${[...fns].sort().join(" / ")}），出现在 ${tables}`,
      detail:
        "同一 code 值跨功能域 = 枚举/主体语义混用（DTO_DESIGN_SPEC §6 命名分层的机械面）。",
    });
  }
  return out;
}

/** P4 探针 SQL：给定表集（已确认含 code+dk_function 列），UNION 抽取绑定行。 */
export function codeDomainProbeSql(
  tables: readonly string[],
  withDeletedAt: ReadonlySet<string>,
): string {
  const parts = tables.map((t) => {
    const guard = withDeletedAt.has(t) ? " AND deleted_at IS NULL" : "";
    return `SELECT code, dk_function FROM isahl."${t}" WHERE code IS NOT NULL${guard}`;
  });
  return parts.join("\n  UNION ALL\n");
}

// ─────────────────────────────────────────────────────────────────────────────
// SQL 文本常量（各检查共用；psql -A -t -F '\t' 元组输出，零正则解析）
// ─────────────────────────────────────────────────────────────────────────────

export const SQL_COLLECTIONS = `
SELECT schema, COALESCE(name, ''), table_name
FROM isahl_meta.meta_collections
ORDER BY schema, table_name`;

export const SQL_REF_DECLS = `
SELECT fk_collection, name, data_type,
       COALESCE(config->'reference_config'->>'target_table', ''),
       COALESCE(config->'reference_config'->>'local_key', ''),
       COALESCE(config->'reference_config'->>'junction_table', ''),
       COALESCE(config->'reference_config'->>'junction_left_key', ''),
       COALESCE(config->'reference_config'->>'junction_right_key', '')
FROM isahl_meta.meta_fields
WHERE category = 'reference'
ORDER BY fk_collection, name`;

export const SQL_PHYSICAL_COLUMNS = `
SELECT table_name, column_name
FROM information_schema.columns
WHERE table_schema = 'isahl'
ORDER BY table_name, column_name`;

export const SQL_PHYSICAL_TABLES = `
SELECT table_name
FROM information_schema.tables
WHERE table_schema = 'isahl'
ORDER BY table_name`;

// ─────────────────────────────────────────────────────────────────────────────

/** 错误明细提取（psql 抛错面 = {stderr?, message?}；供各检查的降级判定与报告共用）。 */
export function errorDetail(e: unknown): string {
  if (e && typeof e === "object" && "stderr" in e) {
    const stderr = (e as { stderr?: unknown }).stderr;
    if (typeof stderr === "string" && stderr.trim().length > 0)
      return stderr.trim();
  }
  return e instanceof Error ? e.message : String(e);
}

// ─────────────────────────────────────────────────────────────────────────────
// psql 元组执行器（与 check-task-hierarchy-cycles 同通道同约定）
// ─────────────────────────────────────────────────────────────────────────────

export function defaultDbUrl(): string {
  return resolveReadonlyDbUrl(callerRepoRoot()).url ?? UNRESOLVED_DSN;
}

/** 执行 SQL，返回非空行元组（tab 分隔；调用方 split("\\t")）。失败抛错（含 stderr）。 */
export function runSqlTuples(
  dbUrl: string,
  sqlText: string,
  timeoutMs = 60_000,
): string[] {
  const stdout = execFileSync(
    "psql",
    [dbUrl, "-v", "ON_ERROR_STOP=1", "-A", "-t", "-F", "\t", "-c", sqlText],
    {
      encoding: "utf-8",
      timeout: timeoutMs,
      stdio: ["ignore", "pipe", "pipe"],
      /* 默认 maxBuffer = 1MiB：dev 库 1088 个集合的全量 code-domain 绑定行会超限，
         表现为 `spawnSync psql ENOBUFS`（环境态错误伪装成语义违规）。 */
      maxBuffer: 64 * 1024 * 1024,
    },
  );
  return stdout.split("\n").filter((l) => l.length > 0);
}

/** 环境态连接失败判别（= check-task-hierarchy-cycles 的 envGone 同款口径）。
 *
 * 服务端报错按 `lc_messages` 本地化（本机默认中文：「关系 "isahl_meta.meta_collections" 不存在」
 * 「无法连接到服务器」）⇒ 只匹配英文会把**环境态**误判成**语义违规**（ns 壳库无 isahl_meta 时
 * 恒红）。判词 MUST 同时覆盖英文与中文措辞。 */
export function isEnvGone(detail: string): boolean {
  return /could not connect|connection refused|ECONNREFUSED|does not exist|password authentication failed|ETIMEDOUT|无法连接|拒绝连接|连接被拒绝|不存在/i.test(
    detail,
  );
}
