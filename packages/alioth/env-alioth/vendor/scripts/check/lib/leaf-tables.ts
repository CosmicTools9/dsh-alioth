import { spawnSync } from 'node:child_process';
import { callerRepoRoot } from '../../lib/caller-root';
import { resolveReadonlyDbUrl, UNRESOLVED_DSN } from '../../lib/repo-role';

/**
 * leaf-tables.ts — 叶表判决的**单一实现**（唯一继承载体 + 唯一判决）
 *
 * 规约:
 *   - docs/specs/ENVIRONMENT_SPEC.md §11.5（继承体系基础设施：继承链遍历 MUST 优先复用既有设施）
 *   - openspec/specs/reuse-first-spec：命中 `isahl.gf_query_leafs` MUST 直接复用，
 *     MUST NOT 手写 `pg_inherits` 递归 CTE
 *   - openspec/specs/model-publish / ontology-coordinates：行层级声明（`row_layer`）已移除；
 *     INSERT MUST 落叶表，非叶父表直写即违规，无声明豁免
 *
 * 消费方（MUST 同源，MUST NOT 各自内省继承结构）:
 *   - scripts/check/check-leaf-insert.ts        （源文件面：.rs/.sql/.sh 全仓 walk / 暂存区）
 *   - scripts/check/check-seed-leaf-targets.ts  （种子面：种子载体 + libpg_query）
 *   - scripts/check/check-ontology-coords.ts    （规则 B：非叶表直写）
 *   - scripts/check/check-seed-key-uniqueness.ts（叶表范围）
 *
 * 判决（唯一）:
 *   有子表（非叶） ⇒ 违规
 *   无子表（叶）   ⇒ 合规
 *
 * 降级/容忍:
 *   - `leafTables()` 返回 null（DB 不可达 / isahl 继承设施缺失）⇒ 各消费方打印明确 warn + exit 0
 */
/** 只读通道（单一实现 = `lib/repo-role.ts::resolveReadonlyDbUrl`）：env > ns 仓本 ns 库 > 平台仓只读缺省 */
const DEFAULT_DATABASE_URL = resolveReadonlyDbUrl(callerRepoRoot()).url ?? UNRESOLVED_DSN;

export interface LeafFacts {
  /** 继承父表集合（有子表 ⇒ 非叶）——isahl.devv_inherits_view */
  nonLeaf: Set<string>;
}

export interface LeafDbOpts {
  databaseUrl?: string;
  timeoutMs?: number;
}

/**
 * 继承事实的**唯一查询**（单次 psql 取回，避免逐表 spawn）。
 * 输出行：`P|<表>` = 继承父表。载体唯一 = `isahl.devv_inherits_view`（ENVIRONMENT_SPEC §11.5）。
 */
const LEAF_FACTS_SQL = `SELECT 'P', parent::text FROM isahl.devv_inherits_view WHERE parent IS NOT NULL`;

/** lifecycle 子树根（坐标写入契约 §6.12 的判定对象面）。 */
export const LIFECYCLE_ROOT = 'zc_id_lifecycle';

/** 子树叶表查询（唯一形态）：复用设施 `isahl.gf_query_leafs`，MUST NOT 自建递归 CTE。 */
function leafsSql(root: string): string {
  return `SELECT unnest(isahl.gf_query_leafs('${root.replace(/'/g, "''")}'::name))`;
}

function psqlLines(sql: string, opts: LeafDbOpts): string[] | null {
  const r = spawnSync('psql', [opts.databaseUrl ?? process.env.DATABASE_URL ?? DEFAULT_DATABASE_URL, '-tA', '-F', '|', '-c', sql], {
    encoding: 'utf-8',
    timeout: opts.timeoutMs ?? 120000,
  });
  if (r.status !== 0) return null;
  return (r.stdout ?? '').split('\n').map((l) => l.replace(/\r$/, '')).filter((l) => l !== '');
}

/** 解析 `leafTables()` 的原始输出（纯函数，自测覆盖）。 */
export function parseLeafFactsRows(lines: readonly string[]): LeafFacts {
  const facts: LeafFacts = { nonLeaf: new Set() };
  for (const line of lines) {
    if (line.slice(0, 1) !== 'P') continue;
    const rest = line.slice(2);
    if (rest) facts.nonLeaf.add(rest);
  }
  return facts;
}

/**
 * 模型侧判定面（只读 DB）——父/叶结构，单次取回。
 * DB 不可用 / isahl 继承设施缺失 ⇒ 返回 null（消费方打印明确 warn 后降级 exit 0）。
 */
export function leafTables(opts: LeafDbOpts = {}): LeafFacts | null {
  const lines = psqlLines(LEAF_FACTS_SQL, opts);
  if (lines === null) return null;
  return parseLeafFactsRows(lines);
}

/** 子树**叶表**集合（设施复用：`gf_query_leafs`）；DB 不可用 ⇒ null（消费方降级）。 */
export function leafDescendantsOf(root: string = LIFECYCLE_ROOT, opts: LeafDbOpts = {}): Set<string> | null {
  const lines = psqlLines(leafsSql(root), opts);
  if (lines === null) return null;
  return new Set(lines);
}

export type LeafVerdict =
  | { kind: 'ok'; reason: string }
  | { kind: 'violation'; reason: string };

/** 叶表规则的**唯一判决**（消费方 MUST 只经此函数给出叶表结论）。 */
export function leafVerdict(facts: LeafFacts, table: string): LeafVerdict {
  if (!facts.nonLeaf.has(table)) return { kind: 'ok', reason: '叶表（无子表）' };
  return {
    kind: 'violation',
    reason: '继承父表（有子表）——INSERT MUST 落叶表，非叶表禁直写',
  };
}

// ── 自测（纯逻辑：不读 DB / 不读文件系统）──────────────────

interface SelfTestCase {
  name: string;
  run: () => boolean;
  detail: () => string;
}

function factsOf(nonLeaf: string[]): LeafFacts {
  return { nonLeaf: new Set(nonLeaf) };
}

function expectVerdict(facts: LeafFacts, table: string, want: string): boolean {
  const v = leafVerdict(facts, table);
  return (v.kind === 'violation' ? 'violation' : 'ok') === want;
}

function selfTestCases(): SelfTestCase[] {
  return [
    {
      name: '负例：非叶表 ⇒ 违规（无声明豁免）',
      run: () => expectVerdict(factsOf(['parent_t']), 'parent_t', 'violation'),
      detail: () => '"parent_t" 应为 violation',
    },
    {
      name: '正例：叶表 ⇒ 合规',
      run: () => expectVerdict(factsOf(['other_parent']), 'leaf_t', 'ok'),
      detail: () => '"leaf_t" 应为 ok',
    },
    {
      name: '解析：P 行 → nonLeaf',
      run: () => {
        const f = parseLeafFactsRows(['P|p1', 'P|p1', 'P|p2', '', 'L|ignored|carry']);
        return f.nonLeaf.size === 2 && f.nonLeaf.has('p1') && f.nonLeaf.has('p2');
      },
      detail: () => '期望 nonLeaf={p1,p2}，L 行被忽略',
    },
    {
      name: '载体唯一：facts 查询只读 devv_inherits_view',
      run: () =>
        LEAF_FACTS_SQL.includes('isahl.devv_inherits_view') &&
        !LEAF_FACTS_SQL.includes('pg_inherits') &&
        !LEAF_FACTS_SQL.includes('gf_model_declarations'),
      detail: () => 'LEAF_FACTS_SQL MUST 只读 devv_inherits_view',
    },
    {
      name: '设施复用：子树叶表经 gf_query_leafs 且不含 pg_inherits',
      run: () => leafsSql(LIFECYCLE_ROOT).includes('isahl.gf_query_leafs') && !leafsSql(LIFECYCLE_ROOT).includes('pg_inherits'),
      detail: () => 'leafDescendantsOf MUST 复用 gf_query_leafs',
    },
  ];
}

/** `--self-test` 唯一执行器（含负例；rc=0=全过）。 */
export function runLeafSelfTest(label = 'leaf-tables'): number {
  let failed = 0;
  const cases = selfTestCases();
  for (const c of cases) {
    let ok = false;
    try {
      ok = c.run();
    } catch {
      ok = false;
    }
    if (!ok) failed++;
    console.log(`${ok ? '✔' : '✘'} self-test ${c.name}${ok ? '' : ` —— ${c.detail()}`}`);
  }
  const rc = failed === 0 ? 0 : 1;
  console.log(
    rc === 0
      ? `✅ ${label} --self-test 通过（${cases.length} 例，含负例：非叶必拒）`
      : `❌ ${label} --self-test 失败 ${failed}/${cases.length}`,
  );
  return rc;
}
