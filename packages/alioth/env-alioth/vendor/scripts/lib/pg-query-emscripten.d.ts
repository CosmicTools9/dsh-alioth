/**
 * `pg-query-emscripten` 的类型垫片（该包只发 JS + WASM，**无 `.d.ts`** —— 2026-10-14 立）。
 *
 * 为什么需要：根工具面门禁 `root-tsc` 的判定面含 `scripts/`，而该包无类型 ⇒ 每个导入点都报
 * TS7016（`implicitly has an 'any' type`）。垫片只声明**仓内实际用到**的面（工厂 + `parse`）：
 * 调用方对返回 AST 一律按 `unknown` 收（如 `scripts/ts/build-seed-manifest.ts` 的 `isRecord(ast)` 窄化），
 * 故此处 MUST NOT 编造未使用的成员或假装精确类型（`NO_REGEX_FOR_PARSING.md`：SQL 结构判定 MUST 用真解析器）。
 *
 * 形态依据（实测调用点）：`await factory()`（`gen-model-dict-seed.ts` / `build-seed-manifest.ts`）、
 * `await new factory()`（`strip-seed-owner-columns.ts` / `check-comments-jsonb.ts`）、
 * `factory()` 后经 `as unknown as <本地接口>` 收窄（`check-enable-flag-seeds.ts`）。
 */
declare module "pg-query-emscripten" {
  /** 解析诊断（成功时该键缺席 / 为 null）。 */
  interface PgQueryError {
    message?: string;
    [key: string]: unknown;
  }

  /**
   * 解析结果 = libpg_query 的 JSON 顶层：`parse_tree.stmts` 是语句节点数组（**形态随语句类型变化**），
   * 故语句级按 `unknown` 收，由调用方逐层收窄（既有约定：各检查自带最小形状，见 check-model-seed-contract.ts）。
   */
  interface PgQueryResult {
    parse_tree?: { stmts?: unknown[]; [key: string]: unknown } | null;
    error?: PgQueryError | null;
  }

  /** 解析器句柄（Emscripten 模块实例）。 */
  interface PgQueryHandle {
    parse(sql: string): PgQueryResult;
    /**
     * plpgsql 体解析（`DO $$ … $$` 的函数体是 plpgsql 而非 SQL，`parse` 会语法错）。
     * 返回顶层 `plpgsql_funcs`（形态随语句变化 ⇒ 按 `unknown` 收，调用方窄化）。
     */
    parsePlpgsql(
      plpgsql: string,
    ): PgQueryResult & { plpgsql_funcs?: unknown[] };
  }

  /** Emscripten 工厂：调用与 `new` 两种既有形态都返回 Promise。 */
  interface PgQueryFactory {
    (opts?: Record<string, unknown>): Promise<PgQueryHandle>;
    new (opts?: Record<string, unknown>): Promise<PgQueryHandle>;
  }

  const factory: PgQueryFactory;
  export default factory;
}
