#!/usr/bin/env bun
/**
 * seed-sql.ts — 种子载体枚举 + SQL 段提取 + INSERT 行解析的**单一实现**
 *
 * 消费方（MUST 同源，MUST NOT 各自复制载体判定/占位符预处理/解析批处理）:
 *   - scripts/check/check-seed-leaf-targets.ts   （INSERT 目标 ∈ 叶表）
 *   - scripts/check/check-seed-key-uniqueness.ts （叶表内 notice/code 非空唯一）
 *
 * 载体面（与 `check-seed-leaf-targets` 既有口径逐字一致）:
 *   `Framework/seed/*.sql` ∪ `scripts/db/seed-*` ∪ `Pre-Proc/{ns}/seed/*.sql|*seed*.sh`
 *
 * SQL 获取: `.sql` → 全文；`.sh` → heredoc 块提取（词法状态机，非正则解析）。
 * psql 变量占位（`:'name'` / `:"name"` / `:name`）先等位替换为 NULL 字面量——占位符本身非 SQL
 * 语法（libpg_query 报 `syntax error at or near ":"`），不替换则整份文件落入审计盲区。
 *
 * 解析: libpg_query 真解析（`splitStatements` 分块，每块重建 WASM 实例）。pg-query-emscripten
 * 的 WASM 堆进程内不可回收 ⇒ 按语句数/字节双阈值切批（与既有检查同参）。
 */
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join, relative, sep } from "node:path";
import Module from "pg-query-emscripten";
import { splitStatements } from "../../lib/sql-split.ts";
import { isSeedSqlRel } from "../../lib/seed-sql.ts";

export type SeedArm = "both" | "platform" | "ns";
export const SEED_ARMS: readonly SeedArm[] = ["both", "platform", "ns"];
export const PLATFORM_CARRIER_RE = /^(Framework\/seed\/|scripts\/seed\/|scripts\/db\/)/;
export const NS_CARRIER_RE = /^Pre-Proc\//;

/**
 * 种子载体判定（仓库相对路径；唯一判据）。
 *
 * `.sql` 面 MUST 复用 `scripts/lib/seed-sql.ts::isSeedSqlRel`（与 `check-seed-sql` 同一真相源，
 * 覆盖 `Framework/seed` / `scripts/seed` / `scripts/db/seed-*` / `Pre-Proc/{ns}/{seed,test-data}`）；
 * `.sh` 面 = `Pre-Proc/{ns}/seed/` 下的种子脚本与 `scripts/db/seed-*.sh`（heredoc 载荷；`isSeedSqlRel` 只认 `.sql`）。
 */
export function isSeedCarrierRel(rel: string): boolean {
  if (isSeedSqlRel(rel)) return true;
  if (/^Pre-Proc\/[^/]+\/seed\/[^/]*seed[^/]*\.sh$/.test(rel)) return true;
  return /^scripts\/db\/seed-[^/]*\.sh$/.test(rel);
}

/**
 * 种子行键唯一判据的载体面 = **种子面**（`isSeedCarrierRel`）**扣除测试夹具**
 * （`Pre-Proc/{ns}/test-data/**`、`scripts/seed/*-test-data.sql`）：测试夹具是 e2e/集成测试的
 * 一次性数据，不是重放入库的种子；其同名人物/单据不构成种子唯一性违规。
 * 叶表判据（`check-seed-leaf-targets`）仍用全载体面。
 */
export function isSeedKeyCarrierRel(rel: string): boolean {
  if (!isSeedCarrierRel(rel)) return false;
  if (/(^|\/)test-data\//.test(rel)) return false;
  return !/-test-data\.sql$/.test(rel);
}

/** 种子载体文件全集（按臂过滤；排序保证确定性）。 */
export function seedCarrierFiles(root: string, arm: SeedArm = "both"): string[] {
  const out: string[] = [];
  const dirs: string[] = [];
  if (arm !== "ns") {
    dirs.push(join(root, "Framework/seed"), join(root, "scripts/seed"), join(root, "scripts/db"));
  }
  if (arm !== "platform") {
    const nsRoot = join(root, "Pre-Proc");
    if (existsSync(nsRoot)) {
      for (const ns of readdirSync(nsRoot)) {
        for (const sub of ["seed", "test-data"]) {
          const d = join(nsRoot, ns, sub);
          if (existsSync(d)) dirs.push(d);
        }
      }
    }
  }
  for (const d of dirs) {
    if (!existsSync(d)) continue;
    for (const e of readdirSync(d)) {
      const abs = join(d, e);
      const rel = relative(root, abs).split(sep).join("/");
      if (isSeedCarrierRel(rel)) out.push(abs);
    }
  }
  return out.sort();
}

/**
 * 暂存区种子载体（仓库相对路径 → 绝对路径）。
 * 按臂的前缀过滤由调用方提供的 `arm` 决定；工作区已被并行会话删除的路径跳过（竞态防护）。
 */
/** 唯一性判据的载体全集（种子面扣测试夹具；按臂过滤）。 */
export function seedKeyCarrierFiles(root: string, arm: SeedArm = "both"): string[] {
  return seedCarrierFiles(root, arm).filter((abs) =>
    isSeedKeyCarrierRel(relative(root, abs).split(sep).join("/")),
  );
}

export function stagedSeedCarrierFiles(
  root: string,
  staged: readonly string[],
  arm: SeedArm = "both",
): string[] {
  const out: string[] = [];
  for (const rel of staged.map((x) => x.trim()).filter(Boolean)) {
    if (arm === "platform" ? !PLATFORM_CARRIER_RE.test(rel) : arm === "ns" ? !NS_CARRIER_RE.test(rel) : false)
      continue;
    const abs = join(root, rel);
    if (!existsSync(abs)) continue;
    if (!isSeedCarrierRel(rel)) continue;
    out.push(abs);
  }
  return out.sort();
}

/** .sh heredoc SQL 提取（词法状态机：行首定界符匹配，非正则解析）。 */
export function extractHeredocSql(sh: string): string[] {
  const blocks: string[] = [];
  const lines = sh.split("\n");
  let i = 0;
  while (i < lines.length) {
    const line = lines[i]!;
    const m =
      /<<-?\s*(?:'([A-Za-z_][A-Za-z0-9_]*)'|"([A-Za-z_][A-Za-z0-9_]*)"|([A-Za-z_][A-Za-z0-9_]*))/.exec(
        line,
      );
    if (!m) {
      i++;
      continue;
    }
    const tag = (m[1] ?? m[2] ?? m[3])!;
    const buf: string[] = [];
    i++;
    while (i < lines.length && lines[i]!.trim() !== tag) {
      buf.push(lines[i]!);
      i++;
    }
    if (i < lines.length) blocks.push(buf.join("\n"));
    i++;
  }
  return blocks;
}

/** 文件 → 待解析 SQL 段（.sql 全文；.sh heredoc 块）。 */
export function sqlSegments(file: string): string[] {
  const src = readFileSync(file, "utf8");
  if (file.endsWith(".sh")) return extractHeredocSql(src);
  return [src];
}

/**
 * psql 变量占位 → 等价字面量（NULL）预处理。
 * 词法状态机（与 sql-split 同构）：单引号/双引号/行注释/块注释/美元引用内不替换；
 * `::type` 类型转换（'::' 成对）与 ':=' 不触及。
 */
export function substitutePsqlVars(sql: string): string {
  const VAR = /^:'[^'\n]*'|^:"[^"\n]*"|^:[A-Za-z_][A-Za-z0-9_]*/;
  const out: string[] = [];
  let i = 0;
  const n = sql.length;
  let state: "normal" | "sq" | "dq" | "line" | "block" | "dollar" = "normal";
  let dollarTag = "";
  while (i < n) {
    const c = sql[i]!;
    const next = sql[i + 1];
    if (state === "normal") {
      if (c === ":" && next === ":") {
        out.push("::");
        i += 2;
        continue;
      }
      if (c === ":") {
        const m = VAR.exec(sql.slice(i));
        if (m) {
          out.push("NULL");
          i += m[0].length;
          continue;
        }
      }
      if (c === "'") state = "sq";
      else if (c === '"') state = "dq";
      else if (c === "-" && next === "-") state = "line";
      else if (c === "/" && next === "*") state = "block";
      else if (c === "$") {
        let j = i + 1;
        while (j < n && /[A-Za-z0-9_]/.test(sql[j]!)) j++;
        if (j < n && sql[j] === "$") {
          dollarTag = sql.slice(i, j + 1);
          state = "dollar";
        }
      }
    } else if (state === "sq") {
      if (c === "'") {
        if (next === "'") {
          out.push(c, c);
          i += 2;
          continue;
        }
        state = "normal";
      }
    } else if (state === "dq") {
      if (c === '"') {
        if (next === '"') {
          out.push(c, c);
          i += 2;
          continue;
        }
        state = "normal";
      }
    } else if (state === "line") {
      if (c === "\n") state = "normal";
    } else if (state === "block") {
      if (c === "*" && next === "/") {
        out.push(c, "/");
        i += 2;
        state = "normal";
        continue;
      }
    } else if (state === "dollar") {
      if (sql.startsWith(dollarTag, i)) {
        out.push(dollarTag);
        i += dollarTag.length;
        state = "normal";
        continue;
      }
    }
    out.push(c);
    i++;
  }
  return out.join("");
}

/** 字面量取值：`string` = 字面量；`null` = SQL NULL；`undefined` = 非字面量表达式（不可静态判定）。 */
export type SeedValue = string | null | undefined;

interface ConstNode {
  A_Const?: {
    isnull?: boolean;
    sval?: { sval?: string };
    ival?: { ival?: number | string };
    fval?: { fval?: string };
  };
  TypeCast?: { arg?: ConstNode };
}
interface ListItem {
  List?: { items?: ConstNode[] };
}
interface ColRefNode {
  ColumnRef?: { fields?: Array<{ String?: { sval?: string } }> };
}
interface AExprNode {
  A_Expr?: { name?: Array<{ String?: { sval?: string } }>; lexpr?: ColRefNode; rexpr?: ColRefNode };
  BoolExpr?: { args?: AExprNode[] };
  SubLink?: { subselect?: { SelectStmt?: { whereClause?: AExprNode } } };
}
interface AliasNode {
  /** libpg_query 的 RangeSubselect.alias 直接是 {aliasname, colnames}（部分版本包一层 `Alias`） */
  colnames?: Array<{ String?: { sval?: string } }>;
  Alias?: { colnames?: Array<{ String?: { sval?: string } }> };
}
interface RangeSubselectNode {
  subquery?: { SelectStmt?: SelectNode };
  alias?: AliasNode;
}
interface SelectNode {
  valuesLists?: ListItem[];
  targetList?: Array<{ ResTarget?: { val?: ConstNode } }>;
  fromClause?: Array<{ RangeSubselect?: RangeSubselectNode; RangeVar?: unknown }>;
  whereClause?: unknown;
  groupClause?: unknown;
  havingClause?: unknown;
  limitCount?: unknown;
}
interface InsertNode {
  relation?: { schemaname?: string; relname?: string };
  cols?: Array<{ ResTarget?: { name?: string } }>;
  selectStmt?: { SelectStmt?: SelectNode } & SelectNode;
}
interface StmtNode {
  stmt?: { InsertStmt?: InsertNode };
}
interface ParseTree {
  stmts?: StmtNode[];
}

/** 字面量取值（含 bigint 的 `fval` 形态与 `::type` 强转内层）。 */
export function constLiteral(node: ConstNode | undefined): SeedValue {
  if (!node) return undefined;
  if (node.A_Const) {
    if (node.A_Const.isnull) return null;
    const s = node.A_Const.sval?.sval;
    if (typeof s === "string") return s;
    const iv = node.A_Const.ival?.ival;
    if (typeof iv === "number" || typeof iv === "string") return String(iv);
    const fv = node.A_Const.fval?.fval;
    if (typeof fv === "string") return fv;
    return undefined;
  }
  if (node.TypeCast?.arg) return constLiteral(node.TypeCast.arg);
  return undefined;
}

/** 一条 INSERT 的静态可判形态（值行按列序对齐；`undefined` = 非字面量）。 */
export interface SeedInsert {
  schema?: string;
  table: string;
  columns: string[];
  rows: SeedValue[][];
  /**
   * `WHERE NOT EXISTS (<列> = …)` 守卫覆盖的列：该列上的重复**不会**发生（守卫按该列查既有行），
   * 其余列（如守卫按 `code` 时的 `notice`）仍会撞名 ⇒ 判据按此收窄，不整条跳过。
   */
  guardedFields?: string[];
}

/** 解析结论：`inserts` = 静态可判 INSERT；`unjudgeable` = 计数面（盲区显式报告，不静默跳过）。 */
export interface SeedSqlParse {
  inserts: SeedInsert[];
  /** 无列清单（全列 dump 形态）/ 带 FROM 的 INSERT … SELECT / psql 控制流段 */
  unjudgeable: string[];
  parseError?: string;
}

/**
 * 提取 `WHERE NOT EXISTS (… <col> = <col> …)` 守卫覆盖的列名（纯结构读取，不做 SQL 文本解析）。
 * 守卫按某列查既有行 ⇒ 该列上的重复被守卫拦截；其他列上的同名（如 notice）仍会入库。
 */
function guardFields(where: unknown): string[] {
  const names = new Set<string>();
  /** 递归收集 `NOT EXISTS (… <col> = <col> [AND …])` 内的比较列（`NOT` 由 BoolExpr 包裹）。 */
  const walk = (node: AExprNode | undefined, insideExists: boolean): void => {
    if (!node) return;
    if (node.BoolExpr?.args) {
      for (const a of node.BoolExpr.args) walk(a, insideExists);
      return;
    }
    if (node.SubLink?.subselect?.SelectStmt?.whereClause) {
      walk(node.SubLink.subselect.SelectStmt.whereClause, true);
      return;
    }
    const e = node.A_Expr;
    if (insideExists && e) {
      for (const side of [e.lexpr, e.rexpr]) {
        // ColumnRef 可能是 `c.code` / `v.code` ⇒ 取最后一段列名
        const sval = side?.ColumnRef?.fields?.at(-1)?.String?.sval;
        if (typeof sval === "string") names.add(sval);
      }
    }
  };
  walk(where as AExprNode | undefined, false);
  return [...names];
}

/** libpg_query 真解析（分块重建 WASM 实例）；返回 INSERT 的列清单与值行。 */
export async function parseSeedInserts(sql: string): Promise<SeedSqlParse> {
  const inserts: SeedInsert[] = [];
  const unjudgeable: string[] = [];
  const chunks = splitStatements(substitutePsqlVars(sql));
  const batches: string[] = [];
  let buf: string[] = [];
  let bytes = 0;
  for (const c of chunks) {
    const cb = Buffer.byteLength(c.text, "utf8");
    if (buf.length >= 80 || (buf.length > 0 && bytes + cb > 24 * 1024)) {
      batches.push(buf.join(""));
      buf = [];
      bytes = 0;
    }
    buf.push(c.text);
    bytes += cb;
  }
  if (buf.length) batches.push(buf.join(""));
  for (const b of batches) {
    const pg = await new Module();
    const parsed = pg.parse(b);
    if (parsed.error) {
      return {
        inserts,
        unjudgeable,
        parseError: String(
          parsed.error.message ?? JSON.stringify(parsed.error),
        ),
      };
    }
    // libpg_query WASM 无类型声明：收窄到本模块消费的最小形状
    const tree = parsed.parse_tree as ParseTree | undefined;
    for (const s of tree?.stmts ?? []) {
      const ins = s.stmt?.InsertStmt;
      if (!ins?.relation?.relname) continue;
      const table = ins.relation.relname;
      const cols = (ins.cols ?? [])
        .map((c) => c.ResTarget?.name)
        .filter((n): n is string => typeof n === "string");
      if (cols.length === 0) {
        // 目标面仍可判（叶表判定要看它）⇒ 保留 INSERT，值面标不可判
        inserts.push({ schema: ins.relation.schemaname, table, columns: [], rows: [] });
        unjudgeable.push(`${table}：无列清单（全列 dump 形态）`);
        continue;
      }
      const select = ins.selectStmt?.SelectStmt ?? ins.selectStmt;
      const values = select?.valuesLists;
      if (values) {
        inserts.push({
          schema: ins.relation.schemaname,
          table,
          columns: cols,
          rows: values.map((l) =>
            (l.List?.items ?? []).map((n) => constLiteral(n)),
          ),
        });
        continue;
      }
      const targetList = select?.targetList;
      const from = select?.fromClause ?? [];
      // 形态 ①：`INSERT … SELECT … FROM (VALUES (…), (…)) v(cols)`——notice/code 等取值是元组内
      // 字面量，`WHERE NOT EXISTS(code=…)` 守卫只保 code 唯一、**不保 notice 唯一** ⇒ 照常判重。
      const sub = from.length === 1 ? from[0]?.RangeSubselect : undefined;
      const aliasCols = (sub?.alias?.colnames ?? sub?.alias?.Alias?.colnames ?? [])
        .map((c) => c.String?.sval)
        .filter((n): n is string => typeof n === "string");
      const innerValues = sub?.subquery?.SelectStmt?.valuesLists;
      if (sub && aliasCols.length > 0 && innerValues && innerValues.length > 0) {
        inserts.push({
          schema: ins.relation.schemaname,
          table,
          columns: aliasCols,
          rows: innerValues.map((l) => (l.List?.items ?? []).map((n) => constLiteral(n))),
          guardedFields: guardFields(select?.whereClause),
        });
        continue;
      }
      const guarded =
        from.length > 0 ||
        select?.whereClause !== undefined ||
        select?.groupClause !== undefined ||
        select?.havingClause !== undefined ||
        select?.limitCount !== undefined;
      if (targetList && !guarded) {
        inserts.push({
          schema: ins.relation.schemaname,
          table,
          columns: cols,
          rows: [targetList.map((t) => constLiteral(t.ResTarget?.val))],
        });
        continue;
      }
      // 动态取值：目标面可判、值面不可判（保留 INSERT 供目标面消费）
      inserts.push({ schema: ins.relation.schemaname, table, columns: cols, rows: [] });
      unjudgeable.push(`${table}：INSERT … SELECT（动态取值/非 VALUES 源）`);
    }
  }
  return { inserts, unjudgeable };
}

/** 臂取值（`--arm` 的闭合集合校验；非法 ⇒ null，调用方 fail-closed）。 */
export function readSeedArm(value: string | undefined): SeedArm | null {
  const raw = (value ?? "both").trim();
  return (SEED_ARMS as readonly string[]).includes(raw)
    ? (raw as SeedArm)
    : null;
}
