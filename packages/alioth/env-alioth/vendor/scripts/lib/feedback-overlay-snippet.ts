/**
 * feedback overlay 注入片段的 options 序列化（唯一实现）。
 *
 * 为什么不是 `JSON.stringify`：count 型 labels 是函数（overlay 按实时队列条数调用），
 * `JSON.stringify` 会静默丢掉函数键 ⇒ 注入产物缺两键、overlay 回退英文默认文案。
 * 构建（`injectFeedbackOverlay`）与刷新（`cmdRefreshOverlay`）两条写径 MUST 共用本模块，
 * 否则两处产物不再逐字相等（refresh 会永远判 STALE 并把已构建产物降级）。
 */

function labelsSource(labels: Record<string, unknown>): string {
  const parts: string[] = [];
  for (const [key, value] of Object.entries(labels)) {
    if (value === undefined) continue;
    parts.push(
      `${JSON.stringify(key)}:${typeof value === "function" ? String(value) : JSON.stringify(value)}`,
    );
  }
  return `{${parts.join(",")}}`;
}

export function feedbackLabelsSource(labels: Record<string, unknown>): string {
  return labelsSource(labels);
}

/** `createFeedbackOverlay(<此输出>);` 的对象字面量源（函数 labels 取源码，其余 JSON）。 */
export function feedbackOptionsSource(
  options: Record<string, unknown>,
  rawExpressions: Record<string, string> = {},
): string {
  const parts: string[] = [];
  const keys = new Set([
    ...Object.keys(options),
    ...Object.keys(rawExpressions),
  ]);
  for (const key of keys) {
    const raw = rawExpressions[key];
    if (raw !== undefined) {
      parts.push(`${JSON.stringify(key)}:${raw}`);
      continue;
    }
    const value = options[key];
    if (value === undefined) continue;
    parts.push(
      `${JSON.stringify(key)}:${key === "labels" ? labelsSource(value as Record<string, unknown>) : JSON.stringify(value)}`,
    );
  }
  return `{${parts.join(",")}}`;
}
