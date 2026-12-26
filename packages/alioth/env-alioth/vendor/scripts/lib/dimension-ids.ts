/**
 * dimension-ids.ts — 维度字典 `code → id` 取值的**规则单源**（多个消费者共用）。
 *
 * 规则（与 `Pre-Proc/{ns}/seed/seed-dict-code-convergence.sql` 的收敛规则同源）：
 * 同一 `code` 存在多行活跃字典行时，取**最小 id**——确定性判据，不依赖：
 *   · 无 `ORDER BY` 的 `LIMIT 1`（堆序，未定义）；
 *   · `Map` 后行覆盖（结果随查询返回序漂移）。
 *
 * 为什么必须写死：2026-11-11 实测 `avic_caasec` 出现同 code 双活行（字典种子多管道重放），
 * `ns/realign-block-coordinates.ts`（后行覆盖）与 `check/check-block-json.ts` R5b（`LIMIT 1`）
 * 随之指向不同 id ⇒ 回写工具与门禁互相打脸，「刚回写完就判红」。三处消费者
 * （realign / check-block-json / check/audit-block-coordinates）MUST 经本模块取值。
 *
 * id 是 ZUID（>2^53）：MUST 以十进制**文本**传递、以 BigInt 比较；MUST NOT 经 `Number`。
 */

/** `[code, id文本]` 行序列（消费者各自负责从 DB 取 `id::text`）。 */
export type DimensionPair = readonly [code: string, id: string];

/**
 * 按 `code` 归并，同 code 取最小 id（bigint 语义）。
 *
 * 非数字 id（DB 异常）不参与大小比较：仅在该 code 尚无值时占位，避免异常行覆盖正常行。
 */
export function minIdPerCode(
  pairs: readonly DimensionPair[],
): Map<string, string> {
  const out = new Map<string, string>();
  for (const [code, id] of pairs) {
    if (code === "" || id === "") continue;
    const prev = out.get(code);
    if (!/^\d+$/.test(id)) {
      if (prev === undefined) out.set(code, id);
      continue;
    }
    if (
      prev === undefined ||
      !/^\d+$/.test(prev) ||
      BigInt(id) < BigInt(prev)
    ) {
      out.set(code, id);
    }
  }
  return out;
}
