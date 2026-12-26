/**
 * version-compare.ts — 模型版本字符串比较的**唯一实现**（TS 侧）。
 *
 * 为什么单独成模块：比较器原本内联在 `scripts/model-service/protocol.ts`（CLI 协议内核），
 * 而消费它的一方现在还包括 `scripts/lib/model-version.ts`（六个 DB 派生产物生成器的共同入口）。
 * 让 lib 反向依赖 CLI 模块会引入「库 → 命令行」的层间边；把比较器下沉到 lib 后，
 * protocol 只做再导出（对外 API 不变），MUST NOT 在别处另抄一份。
 *
 * 口径：去 `v` 前缀；以 `.`/`-` 分段；数字段按数值、其余按字典序；缺段视为更小。
 */

export function compareVersions(a: string, b: string): number {
  const norm = (v: string) => v.trim().replace(/^v/, "").split(/[.-]/);
  const x = norm(a);
  const y = norm(b);
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const p = x[i];
    const q = y[i];
    if (p === undefined) return -1;
    if (q === undefined) return 1;
    if (/^\d+$/.test(p) && /^\d+$/.test(q)) {
      const d = Number(p) - Number(q);
      if (d !== 0) return d < 0 ? -1 : 1;
    } else if (p !== q) {
      return p < q ? -1 : 1;
    }
  }
  return 0;
}
