/**
 * 页内边界感知路径解析器——唯一实现（源码字符串形态）。
 *
 * 背景：scripts/visual-verify.ts 的 element 复核要把解析器嵌进 ego heredoc 页面脚本；
 * heredoc 模板 → js() 模板两级 cooking 会吞掉反斜杠与反引号 ⇒ 该解析器源码
 * MUST NOT 含 `\`、反引号、`${`（不变量由 inpage-resolver.test.ts 锁定）。
 * 本模块把源码以字符串常量单源持有：visual-verify 经
 * scripts/visual-verify-element-probe.ts 嵌入页面；等价测试在 jsdom 中 eval 本源码，
 * 与 capture.ts 的 resolvePathInDocument 在同一语料上必须同判（边界编码契约见 capture.ts 头注）。
 *
 * 格式契约：` >>> ` → shadowRoot / ` |> ` → 同源 iframe contentDocument 逐级下降，
 * 末段 querySelectorAll 计数；非末段（边界宿主）必须唯一命中，否则整条路径不可下降。
 * hop 切分用 indexOf 而非正则（无反斜杠约束）；选择器语义与 core 一致。
 */

/** 页内解析结果（el 为页面内活引用，不跨 safeJs 边界序列化）。 */
export interface InpageResolveResult {
  el: Element | null;
  matches: number;
  selectorError: string | null;
  boundaryBroken: boolean;
  boundaryMatches: number | null;
}

export const INPAGE_RESOLVER_SOURCE = `
function resolveBoundaryPathInPage(P) {
  const sels = []; const kinds = [];
  let rest = P;
  for (;;) {
    const iS = rest.indexOf('>>>'); const iF = rest.indexOf('|>');
    let idx = -1; let kind = null;
    if (iS >= 0 && (iF < 0 || iS < iF)) { idx = iS; kind = 'shadow' } else if (iF >= 0) { idx = iF; kind = 'frame' }
    if (idx < 0) { sels.push(rest.trim()); kinds.push(null); break }
    sels.push(rest.slice(0, idx).trim()); kinds.push(kind);
    rest = rest.slice(idx + (kind === 'shadow' ? 3 : 2))
  }
  let root = document; let el = null; let matches = 0; let selectorError = null; let boundaryBroken = false; let boundaryMatches = null;
  for (let i = 0; i < sels.length; i++) {
    if (!root) { boundaryBroken = true; boundaryMatches = 0; break }
    let list;
    try { list = root.querySelectorAll(sels[i]) } catch (e) { selectorError = String(e && e.message || e); break }
    if (i === sels.length - 1) { matches = list.length; el = list[0] || null; break }
    if (list.length !== 1) { boundaryBroken = true; boundaryMatches = list.length; break }
    const host = list[0];
    if (kinds[i] === 'shadow') { root = host.shadowRoot || null } else { try { root = host.contentDocument || null } catch (e) { root = null } }
  }
  return { el: el, matches: matches, selectorError: selectorError, boundaryBroken: boundaryBroken, boundaryMatches: boundaryMatches }
}
`;
