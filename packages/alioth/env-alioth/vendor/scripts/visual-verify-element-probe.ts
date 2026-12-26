/**
 * element 复核页内探针脚本构造器（纯函数，可单测）。
 *
 * 从 scripts/visual-verify.ts 的 egoElementCheck 抽出：构建「elInfo = await safeJs(...)」
 * 这一行的完整脚本文本。解析器源码单源 = Framework core 的 INPAGE_RESOLVER_SOURCE
 * （无反斜杠/反引号/`${` 约束在那里被测试锁定），本模块只负责：
 *   1. cssPath 双重 JSON 编码 + 全量反斜杠翻倍（抵消 heredoc 模板 → js() 模板两级 cooking；
 *      传输吃两层转义，JSON×2 管引号与反斜杠字形，翻倍管 cooking——见原实现注释，2026-10-15 实证）
 *   2. 解析结果（rp）→ 复核输出（found/matches/boundaryBroken/rect/inViewport）的页内收口
 * 输出文本与抽离前逐语义等价（等价面 = scripts/visual-verify-element-probe.test.ts）。
 *
 * quote 探针（2026-11-12）：同一编码与收口形态，解析器换 INPAGE_QUOTE_RESOLVER_SOURCE
 * （页内文本引文匹配），输出键与 element 探针同形（found/matches/rect/pageRect/inViewport）。
 */
import { INPAGE_RESOLVER_SOURCE } from '../Framework/frontend/components/src/components/feedback-annotation/core/inpage-resolver.ts';
import { INPAGE_QUOTE_RESOLVER_SOURCE } from '../Framework/frontend/components/src/components/feedback-annotation/core/inpage-quote-resolver.ts';

/** 双重 JSON 编码 + 反斜杠翻倍：页面侧 JSON.parse 一次还原原字符串。 */
export function encodePathForInpage(cssPath: string): string {
  return JSON.stringify(JSON.stringify(cssPath)).replace(/\\/g, '\\\\');
}

/** 任意值的双重 JSON 编码 + 反斜杠翻倍（quote 锚对象用，语义与 encodePathForInpage 同）。 */
export function encodeJsonForInpage(value: unknown): string {
  return JSON.stringify(JSON.stringify(value)).replace(/\\/g, '\\\\');
}

/** elInfo 行：解析 + scrollIntoView 居中 + 视口判定（嵌入 ego heredoc 的 safeJs 调用）。 */
export function elementResolveScript(cssPath: string): string {
  const enc = encodePathForInpage(cssPath);
  return `const elInfo = await safeJs(\`(() => { const P = JSON.parse(${enc}); ${INPAGE_RESOLVER_SOURCE}; const rp = resolveBoundaryPathInPage(P); if (rp.selectorError) return { found: false, selectorError: rp.selectorError }; if (!rp.el) return { found: false, matches: rp.matches, boundaryBroken: rp.boundaryBroken, boundaryMatches: rp.boundaryMatches }; const el = rp.el; try { el.scrollIntoView({ block: 'center', inline: 'center' }) } catch { }; const r = el.getBoundingClientRect(); const vw = window.innerWidth || 1440; const vh = window.innerHeight || 900; const inViewport = r.x >= 0 && r.y >= 0 && (r.x + r.width) <= vw && (r.y + r.height) <= vh; return { found: true, matches: rp.matches, boundaryBroken: rp.boundaryBroken, rect: { x: r.x, y: r.y, width: r.width, height: r.height }, pageRect: { x: r.x + (window.scrollX || 0), y: r.y + (window.scrollY || 0), width: r.width, height: r.height }, inViewport } })()\`)`;
}

/** 文本引文锚（与 core types.ts TextQuoteAnchor 同构的 CLI 侧形状）。 */
export interface QuoteAnchorSpec {
  exact: string;
  prefix?: string;
  suffix?: string;
}

/** elInfo 行（quote 形态）：页内引文匹配 + scrollIntoView 居中 + 视口判定。 */
export function quoteResolveScript(anchor: QuoteAnchorSpec): string {
  const enc = encodeJsonForInpage(anchor);
  return `const elInfo = await safeJs(\`(() => { const Q = JSON.parse(${enc}); ${INPAGE_QUOTE_RESOLVER_SOURCE}; const qr = alQuoteFind(Q); if (!qr || !qr.found || !qr.el) return { found: false, matches: (qr && qr.matches) || 0, tooShort: !!(qr && qr.tooShort) }; const el = qr.el; try { el.scrollIntoView({ block: 'center', inline: 'center' }) } catch { }; const r = el.getBoundingClientRect(); const vw = window.innerWidth || 1440; const vh = window.innerHeight || 900; const inViewport = r.x >= 0 && r.y >= 0 && (r.x + r.width) <= vw && (r.y + r.height) <= vh; return { found: true, matches: qr.matches, rect: { x: r.x, y: r.y, width: r.width, height: r.height }, pageRect: { x: r.x + (window.scrollX || 0), y: r.y + (window.scrollY || 0), width: r.width, height: r.height }, inViewport } })()\`)`;
}
