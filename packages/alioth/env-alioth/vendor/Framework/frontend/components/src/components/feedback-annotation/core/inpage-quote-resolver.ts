/**
 * 页内文本引文匹配器——唯一实现（源码字符串形态，与 inpage-resolver.ts 同约束）。
 *
 * 背景：scripts/visual-verify.ts 的 quote 复核要把匹配器嵌进 ego heredoc 页面脚本；
 * heredoc 模板 → js() 模板两级 cooking 会吞掉反斜杠与反引号 ⇒ 本源码
 * MUST NOT 含 `\`、反引号、`${`（不变量由 inpage-quote-resolver.test.ts 锁定）。
 * 空白规范化因此用 charCodeAt 判集（tab=9..CR=13、空格=32、NBSP=160）而非 `\s` 正则。
 *
 * 算法（Hypothesis fuzzy anchoring 的分级简化版——先精确后消歧，匹配不到诚实报 0）：
 * 1. TreeWalker 收集顶层 document 可见文本（跳过 script/style/noscript/template），
 *    跨节点拼接规范化全文并记录每个文本节点的规范化区间（span）；
 * 2. 分级窗口匹配（首个有命中的级别胜出，matches = 该级命中数，歧义如实报数不静默取首）：
 *    prefix+exact+suffix 连续窗口 → prefix+exact → exact+suffix → exact。
 *    上下文归一化用保边变体（alNormCtx：折叠连续空白但保留首尾边界空格）——
 *    采集端 prefix/suffix 是规范化文本的连续切片，边界空格参与定位（trim 会错位，
 *    2026-11-12 实证）；分级兜底保证手工输入的 trim 形态仍能以纯 exact 救回；
 * 3. 锚定 = 胜出窗口起点 + 前缀长度所在文本节点的父元素（最近元素祖先）。
 *
 * 边界（v1 声明）：仅顶层 document（不下降 shadow root / 同源 iframe）——
 * 结构两腿（elementPath/stableSelector）已覆盖边界域，第三腿是顶层文档的救回腿。
 */

/** 页内引文匹配结果（el 为页面内活引用，不跨 safeJs 边界序列化）。 */
export interface InpageQuoteResolveResult {
  el: Element | null;
  matches: number;
  /** exact 规范化后短于 2 字符（采集端不应产出，防御面） */
  tooShort: boolean;
}

export const INPAGE_QUOTE_RESOLVER_SOURCE = `
function alWsChar(c) {
  const n = c.charCodeAt(0)
  return n === 32 || (n >= 9 && n <= 13) || n === 160
}
function alNormText(s) {
  let out = ''
  let pending = false
  for (let i = 0; i < s.length; i++) {
    const ch = s.charAt(i)
    if (alWsChar(ch)) { pending = true; continue }
    if (pending && out.length > 0) { out += ' ' }
    out += ch
    pending = false
  }
  return out
}
function alNormCtx(s) {
  let out = ''
  let pending = false
  let started = false
  for (let i = 0; i < s.length; i++) {
    const ch = s.charAt(i)
    if (alWsChar(ch)) { pending = true; continue }
    if (pending && started) { out += ' ' }
    out += ch
    started = true
    pending = false
  }
  if (pending && started) { out += ' ' }
  return out
}
function alQuoteFind(Q) {
  const exact = alNormText(String((Q && Q.exact) || ''))
  if (exact.length < 2) { return { found: false, matches: 0, tooShort: true, el: null } }
  const prefix = Q && Q.prefix ? alNormCtx(String(Q.prefix)) : null
  const suffix = Q && Q.suffix ? alNormCtx(String(Q.suffix)) : null
  const SKIP = { SCRIPT: 1, STYLE: 1, NOSCRIPT: 1, TEMPLATE: 1 }
  const root = document.body || document
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, null)
  let full = ''
  let pending = false
  const spans = []
  let count = 0
  let node
  while ((node = walker.nextNode())) {
    count++
    if (count > 30000) { break }
    const parent = node.parentElement
    if (!parent) { continue }
    const tag = parent.tagName
    if (tag && SKIP[tag]) { continue }
    const raw = node.nodeValue || ''
    const start = full.length
    for (let i = 0; i < raw.length; i++) {
      const ch = raw.charAt(i)
      if (alWsChar(ch)) { pending = true; continue }
      if (pending && full.length > 0) { full += ' ' }
      full += ch
      pending = false
    }
    if (full.length > start) { spans.push({ s: start, e: full.length, el: parent }) }
  }
  function hitsOf(needle) {
    const out = []
    let idx = full.indexOf(needle)
    while (idx >= 0) {
      out.push(idx)
      idx = full.indexOf(needle, idx + Math.max(1, needle.length))
    }
    return out
  }
  const levels = []
  const lead = prefix !== null ? prefix.length : 0
  if (prefix !== null && suffix !== null) { levels.push({ w: prefix + exact + suffix, lead: lead }) }
  if (prefix !== null) { levels.push({ w: prefix + exact, lead: lead }) }
  if (suffix !== null) { levels.push({ w: exact + suffix, lead: 0 }) }
  levels.push({ w: exact, lead: 0 })
  let best = null
  for (const level of levels) {
    const hs = hitsOf(level.w)
    if (hs.length > 0) { best = hs.map(function (h) { return h + level.lead }); break }
  }
  if (!best) { return { found: false, matches: 0, tooShort: false, el: null } }
  const at = best[0]
  let anchor = null
  for (const span of spans) {
    if (span.s <= at && at < span.e) { anchor = span.el; break }
  }
  if (!anchor) { return { found: false, matches: 0, tooShort: false, el: null } }
  return { found: true, matches: best.length, tooShort: false, el: anchor }
}
`;
