/**
 * design-tokens.ts — 主题真源 → DTCG 导出的提取、判定与渲染核（纯函数，零 IO）。
 *
 * 判据正本：openspec capability design-tokens-export / theme-motion-tokens / theme-color-variants
 * （change upgrade-design-token-substrate）。
 * 真源 = `Framework/frontend/components/src/theme-base.css`（css-tree AST，经 scripts/lib/parsers 单源门面；
 * 声明收集复用 scripts/lib/theme-targets 的 collectDeclarations——不另写遍历）；
 * 派生面 = `Framework/frontend/components/tokens.json`（W3C Design Tokens 社区组格式）。
 *
 * 导出范围（基础层白名单）：
 *   · 颜色：`:root` / `.dark` 的通道色（含透明度与 `var()` 复合式）；暗色组只收录与亮色不同的 token。
 *   · 尺度：`@theme` 的间距 / 圆角 / 布局尺寸 / 阴影（工具类刻度）与缓动，`:root` 的动效时长。
 *   · 字体族：`@theme` 的 `--font-*`。
 * 不导出：Tailwind 映射层 `--color-*`、`--elev-modal`、只存在于 `:root` / `.dark` 的阴影内部刻度、
 * 模块作用域派生规则。`--shadow-*` 在 `@theme` 与 `:root` / `.dark` 取值不同时，导出取 `@theme` 刻度，
 * 并把层叠值放进扩展元数据 `alioth.cascade`，使双取值对消费方可见。
 *
 * 消费方：check-design-tokens.ts（派生新鲜度 / 动效钉定 / 状态悬停档 / 浅底派生形态 / 第三方保留名
 * 五条规则 + `--write`）。
 */
import { css } from "./parsers";
import { THEME_BASE_REL, collectDeclarations, type ThemeDecl } from "./theme-targets";

export { THEME_BASE_REL };
export const TOKENS_EXPORT_REL = "Framework/frontend/components/tokens.json";
export const TOKENS_EXPORT_REGEN = "bun scripts/check/check-design-tokens.ts --write";

const THEME = "@theme";
const ROOT = ":root";
const DARK = ".dark";
/** 模块作用域（亮色派生规则；零特异度）。 */
const MODULE_SCOPE = ':where([class^="mod-"])';
/** 模块作用域（暗色既有规则）。 */
const DARK_MODULE_SCOPE = '.dark [class^="mod-"]';
/** Tailwind 把 `@theme` 变量内联进工具类；`var()` 消费取层叠值，同名时 `:root` / `.dark` 后声明者胜。 */
const CASCADING_SCOPES = [ROOT, DARK];

/** DTCG 文档节点：token（含 `$value`）或 group。 */
export type DtcgNode = Record<string, unknown>;
export interface DesignTokensDoc {
  tokens: DtcgNode;
}

/** css-tree 的 List 与数组统一成数组。 */
function nodesOf(children: unknown): CsNode[] {
  if (Array.isArray(children)) return children as unknown as CsNode[];
  if (children && typeof children === "object") {
    const c = children as { toArray?: () => unknown[]; forEach?: (fn: (x: unknown) => void) => void };
    if (typeof c.toArray === "function") return c.toArray() as unknown as CsNode[];
    if (typeof c.forEach === "function") {
      const out: CsNode[] = [];
      c.forEach((x) => out.push(x as CsNode));
      return out;
    }
  }
  return [];
}

// ───────────────────────── 取值形态（css-tree 结构判定，不用正则解析结构） ─────────────────────────

export interface Rgb {
  r: number;
  g: number;
  b: number;
  a: number;
}
export type Shape =
  | { kind: "hsl"; h: number; s: number; l: number; a: number }
  | { kind: "ref"; ref: string; a: number | null }
  | { kind: "duration"; ms: number }
  | { kind: "bezier"; points: number[] }
  | { kind: "fontStack"; stack: string[] }
  | { kind: "dimension"; text: string }
  | { kind: "shadow"; layers: ShadowLayer[] }
  | { kind: "other" };

export interface ShadowLayer {
  offsetX: string;
  offsetY: string;
  blur: string | null;
  spread: string | null;
  color: Rgb;
}

interface CsNode {
  type: string;
  name?: string;
  value?: string;
  unit?: string;
  children?: unknown;
}

const parseValueNodes = (value: string): CsNode[] =>
  nodesOf((css.parse(value, { context: "value" }) as { children?: unknown }).children) as CsNode[];

const num = (n: CsNode | undefined): number | null =>
  n !== undefined && n.type === "Number" ? Number(n.value) : null;
const pct = (n: CsNode | undefined): number | null =>
  n !== undefined && n.type === "Percentage" ? Number(n.value) / 100 : null;
/** 透明度取值：数值（`0.08`）或百分比（`8%`）都归一到 [0,1]。 */
const alphaOf = (n: CsNode | undefined): number | null =>
  n !== undefined && n.type === "Number" ? Number(n.value) : pct(n);
const isSlash = (n: CsNode | undefined): boolean => n !== undefined && n.type === "Operator" && n.value === "/";
const isComma = (n: CsNode | undefined): boolean => n !== undefined && n.type === "Operator" && n.value === ",";

/** `var(--x)` → 引用名；不是该形态返回 null。 */
function varRefOf(n: CsNode | undefined): { ref: string } | null {
  if (n === undefined || n.type !== "Function" || n.name !== "var") return null;
  const args = nodesOf(n.children) as CsNode[];
  if (args.length !== 1 || args[0]!.type !== "Identifier") return null;
  const name = String(args[0]!.name);
  if (!name.startsWith("--")) return null;
  return { ref: name };
}

/** `rgb(r g b / α)` 或十六进制 → 颜色（按位取分量：透明度也是 Number 节点，不可按类型筛）；其余形态返回 null。 */
function rgbOf(n: CsNode | undefined): Rgb | null {
  if (n === undefined) return null;
  if (n.type === "Hash" && n.value !== undefined) return hexToRgb(`#${n.value}`);
  if (n.type !== "Function" || n.name !== "rgb") return null;
  const args = nodesOf(n.children) as CsNode[];
  if (args.length !== 3 && args.length !== 5) return null;
  const comp = (c: CsNode | undefined): number | null =>
    c !== undefined && c.type === "Number" ? Number(c.value) : null;
  const r = comp(args[0]);
  const g = comp(args[1]);
  const b = comp(args[2]);
  if (r === null || g === null || b === null) return null;
  let a = 1;
  if (args.length === 5) {
    if (!isSlash(args[3])) return null;
    const av = comp(args[4]);
    if (av === null) return null;
    a = av;
  }
  return { r, g, b, a };
}

export function shapeOf(value: string): Shape {
  let nodes: CsNode[];
  try {
    nodes = parseValueNodes(value);
  } catch {
    return { kind: "other" };
  }
  // hsl(var(--x)) / hsl(var(--x) / α)
  if (nodes.length === 1 && nodes[0]!.type === "Function" && nodes[0]!.name === "hsl") {
    const args = nodesOf(nodes[0]!.children) as CsNode[];
    const ref = varRefOf(args[0]);
    if (ref !== null && (args.length === 1 || (args.length === 3 && isSlash(args[1])))) {
      const a = args.length === 3 ? alphaOf(args[2]) : null;
      if (a !== null || args.length === 1) return { kind: "ref", ref: ref.ref, a };
    }
  }
  // var(--x)
  if (nodes.length === 1) {
    const ref = varRefOf(nodes[0]);
    if (ref !== null) return { kind: "ref", ref: ref.ref, a: null };
  }
  // var(--x) / α
  if (nodes.length === 3) {
    const ref = varRefOf(nodes[0]);
    const a = alphaOf(nodes[2]);
    if (ref !== null && isSlash(nodes[1]) && a !== null) return { kind: "ref", ref: ref.ref, a };
  }
  // H S% L% / α
  if (nodes.length === 3 || nodes.length === 5) {
    const h = num(nodes[0]);
    const s = pct(nodes[1]);
    const l = pct(nodes[2]);
    const a = nodes.length === 5 && isSlash(nodes[3]) ? alphaOf(nodes[4]) : 1;
    if (h !== null && s !== null && l !== null && a !== null && (nodes.length === 3 || isSlash(nodes[3])))
      return { kind: "hsl", h, s, l, a };
  }
  // 时长 / 尺寸
  if (nodes.length === 1 && nodes[0]!.type === "Dimension") {
    const ms = durationMs(nodes[0]!);
    if (ms !== null) return { kind: "duration", ms };
    return { kind: "dimension", text: `${nodes[0]!.value}${nodes[0]!.unit ?? ""}` };
  }
  // cubic-bezier(a, b, c, d)
  if (nodes.length === 1 && nodes[0]!.type === "Function" && nodes[0]!.name === "cubic-bezier") {
    const args = nodesOf(nodes[0]!.children) as CsNode[];
    const points = args.filter((a) => a.type === "Number").map((a) => Number(a.value));
    if (points.length === 4 && args.length === 7) return { kind: "bezier", points };
  }
  // 字体栈
  if (nodes.length > 0 && nodes.every((n) => n.type === "Identifier" || n.type === "String" || isComma(n))) {
    const stack: string[] = [];
    for (const n of nodes) {
      if (isComma(n)) continue;
      stack.push(n.type === "String" ? String(n.value) : String(n.name));
    }
    return { kind: "fontStack", stack };
  }
  // 阴影层
  const layers = shadowLayers(nodes);
  if (layers !== null) return { kind: "shadow", layers };
  return { kind: "other" };
}

function durationMs(n: CsNode): number | null {
  if (n.type !== "Dimension") return null;
  const v = Number(n.value);
  if (n.unit === "ms") return v;
  if (n.unit === "s") return v * 1000;
  return null;
}

function shadowLayers(nodes: CsNode[]): ShadowLayer[] | null {
  const layers: CsNode[][] = [[]];
  for (const n of nodes) {
    if (isComma(n)) {
      layers.push([]);
      continue;
    }
    layers[layers.length - 1]!.push(n);
  }
  const out: ShadowLayer[] = [];
  for (const layer of layers) {
    if (layer.length === 0) return null;
    // 长度 = Dimension；无单位零（`0`）被解析为 Number，同样计入（按 CSS 单位换算补 `px`）
    const dims = layer.filter((n) => n.type === "Dimension" || n.type === "Number");
    const colorNode = layer[layer.length - 1];
    if (dims.length < 2 || dims.length > 4 || colorNode === dims[dims.length - 1]) return null;
    const color = rgbOf(colorNode);
    if (color === null) return null;
    const dim = (i: number): string | null =>
      dims[i] === undefined ? null : `${dims[i]!.value}${dims[i]!.unit ?? "px"}`;
    out.push({
      offsetX: dim(0)!,
      offsetY: dim(1)!,
      blur: dim(2),
      spread: dim(3),
      color,
    });
  }
  return out;
}

// ───────────────────────── 颜色换算 ─────────────────────────

/** CSS Color 4 的 hsl → rgb（s、l ∈ [0,1]），与浏览器 `hsl()` 一致。 */
export function hslToRgb(h: number, s: number, l: number): [number, number, number] {
  const hue = ((h % 360) + 360) % 360;
  const f = (n: number): number => {
    const k = (n + hue / 30) % 12;
    return l - s * Math.min(l, 1 - l) * Math.max(-1, Math.min(k - 3, 9 - k, 1));
  };
  return [f(0), f(8), f(4)];
}

export function hexToRgb(hex: string): Rgb | null {
  if (!hex.startsWith("#")) return null;
  let h = hex.slice(1);
  if (h.length === 3 || h.length === 4) h = h.split("").map((c) => c + c).join("");
  if (h.length !== 6 && h.length !== 8) return null;
  const n = (i: number): number => Number.parseInt(h.slice(i, i + 2), 16);
  return { r: n(0), g: n(2), b: n(4), a: h.length === 8 ? n(6) / 255 : 1 };
}

export function rgbToHex({ r, g, b, a }: Rgb): string {
  const c = (v: number): string => Math.round(v).toString(16).padStart(2, "0");
  const base = `#${c(r)}${c(g)}${c(b)}`;
  if (a >= 1) return base;
  return base + Math.round(a * 255).toString(16).padStart(2, "0");
}

// ───────────────────────── 分组与导出 ─────────────────────────

const LAYOUT_TOKENS = new Set(["--topbar-height", "--sidebar-width", "--sidebar-collapsed-width", "--branding-height"]);

interface GroupMeta {
  $type: string;
  $description: string;
}
const GROUP_META: Record<string, GroupMeta> = {
  color: { $type: "color", $description: "语义通道色（亮色档）；dark 组只收录与亮色不同的 token。模块与 ns 品牌经 `.mod-{name}` 作用域或构建期注入覆盖主色族。" },
  dimension: { $type: "dimension", $description: "间距、圆角与壳布局尺寸（4pt 基线；封闭轴，模块不可覆盖）。" },
  fontFamily: { $type: "fontFamily", $description: "字体栈（本地自托管；封闭轴）。" },
  shadow: { $type: "shadow", $description: "`@theme` 阴影刻度（Tailwind `shadow-*` 工具类内联值）。" },
  cubicBezier: { $type: "cubicBezier", $description: "过渡缓动（`@theme --ease-*`，经 `ease-*` 工具类消费；封闭轴）。" },
  duration: { $type: "duration", $description: "过渡时长（`--duration-*`，经 `duration-[var(--duration-*)]` 消费；封闭轴）。" },
};

const TOKEN_DESCRIPTIONS: Record<string, string> = {
  "--primary": "主按钮、活跃状态、强调装饰；模块辨识色载体。",
  "--primary-foreground": "主色上的文字。",
  "--primary-text": "主色作文字用的档位（`text-primary-text`）；浅主色取同色相深档。",
  "--primary-hover": "主按钮悬停。",
  "--primary-bg": "低透明度主色背景（选中行、图标容器）；由 `--primary` 派生。",
  "--primary-bg-hover": "低透明度主色背景的悬停档；由 `--primary` 派生。",
  "--background": "页面背景。",
  "--foreground": "页面文字。",
  "--card": "卡片背景。",
  "--card-foreground": "卡片文字。",
  "--popover": "浮层背景。",
  "--popover-foreground": "浮层文字。",
  "--secondary": "次级强调背景。",
  "--secondary-foreground": "次级强调背景上的文字。",
  "--muted": "弱化背景（禁用、占位、凹陷面）。",
  "--muted-foreground": "弱化文字（说明、时间戳）。",
  "--accent": "悬停 / 强调背景。",
  "--accent-foreground": "强调背景上的文字。",
  "--destructive": "危险 / 错误。",
  "--destructive-foreground": "危险色上的文字。",
  "--destructive-hover": "危险按钮悬停。",
  "--success": "成功状态。",
  "--success-foreground": "成功色上的文字。",
  "--success-hover": "成功按钮悬停。",
  "--warning": "警告状态。",
  "--warning-foreground": "警告色上的文字。",
  "--warning-hover": "警告按钮悬停。",
  "--info": "信息状态。",
  "--info-foreground": "信息色上的文字。",
  "--info-hover": "信息按钮悬停。",
  "--border": "默认边框。",
  "--input": "输入框边框。",
  "--ring": "焦点环。",
  "--shadow-color": "阴影基色（透明度由各阴影档自带）。",
  "--overlay": "模态遮罩。",
  "--font-display": "Display / Body 字体栈。",
  "--font-mono": "数据、代码、时间戳与 ID 的等宽字体栈。",
  "--ease-smooth": "默认过渡——通用、自然。",
  "--ease-decelerate": "进入动画——快起慢停。",
  "--ease-accelerate": "退出动画——慢起快走。",
  "--ease-sharp": "快速响应——微交互。",
  "--ease-spring": "弹性感——面板展开 / 抽屉。",
  "--duration-instant": "微交互：按钮按压、开关切换。",
  "--duration-quick": "状态切换：hover / focus / active。",
  "--duration-normal": "常规过渡：颜色 / 透明度 / 阴影。",
  "--duration-moderate": "布局变化：面板展开 / 折叠、侧栏切换。",
  "--duration-long": "复杂动画：页面转场。",
  "--duration-glacial": "仅极特殊场景：Landing 动画。",
};
const SUBGROUP_DESCRIPTIONS: Record<string, string> = {
  categorical: "分类色板（一色一类别，无状态语义；图表与色块用）。",
  badge: "语义徽标浅底 / 文字配对。",
  dark: "暗色档差异集：只含与亮色取值不同的 token，其余沿用亮色档。",
  chart: "审批流程图（pele）主题别名。",
  space: "间距刻度。",
  radius: "圆角刻度。",
  layout: "壳布局尺寸。",
};

type Path = string[];

/** 声明 → 导出路径；不在导出范围返回 null。 */
function pathOf(decl: ThemeDecl): Path | null {
  const n = decl.name;
  if (decl.scope === THEME) {
    if (n.startsWith("--color-")) return null;
    if (n.startsWith("--radius-")) return ["dimension", "radius", n.slice("--radius-".length)];
    if (n.startsWith("--space-")) return ["dimension", "space", n.slice("--space-".length)];
    if (LAYOUT_TOKENS.has(n)) return ["dimension", "layout", n.slice(2)];
    if (n.startsWith("--font-")) return ["fontFamily", n.slice("--font-".length)];
    if (n.startsWith("--ease-")) return ["cubicBezier", n.slice("--ease-".length)];
    if (n.startsWith("--shadow-")) return ["shadow", n.slice("--shadow-".length)];
    return null;
  }
  if (decl.scope === ROOT || decl.scope === DARK) {
    if (n === "--radius") return ["dimension", "radius", "base"];
    if (n.startsWith("--duration-")) return ["duration", n.slice("--duration-".length)];
    if (n.startsWith("--categorical-")) return ["color", "categorical", n.slice("--categorical-".length)];
    if (n.startsWith("--badge-")) return ["color", "badge", n.slice("--badge-".length)];
    if (n.startsWith("--pele-")) return ["chart", n.slice("--pele-".length)];
    // 其余按取值形态判定：阴影层不导出（`--shadow` 与 `:root` / `.dark` 的阴影内部刻度），颜色导出
    // （含同为裸分量的 `--shadow-color`——它是阴影基色，不是阴影刻度）
    const shape = shapeOf(decl.value);
    if (n === "--elev-modal" || shape.kind === "shadow") return null;
    return shape.kind === "hsl" || shape.kind === "ref" ? ["color", n.slice(2)] : null;
  }
  return null;
}

interface ResolvedToken {
  $value: unknown;
  $type?: string;
}

/** 目标路径 → DTCG 类型（别名 token 需自带类型，供无组类型的分组使用）。 */
function typeOfPath(path: Path): string {
  const g = path[0];
  if (g === "color") return "color";
  if (g === "fontFamily") return "fontFamily";
  if (g === "shadow") return "shadow";
  return "dimension";
}

/**
 * 在作用域链上解析颜色类取值：纯引用给别名路径（目标须在导出范围内），带透明度的复合式给具体色值。
 * 目标不在导出范围且可展开为颜色时给字面量；其余返回 null（不导出）。
 */
function resolveColorToken(
  decl: ThemeDecl,
  lookup: (scope: string, name: string) => ThemeDecl | undefined,
  scopeChain: string[],
): ResolvedToken | null {
  const shape = shapeOf(decl.value);
  const hslValue = (h: number, s: number, l: number, a: number): string => {
    const [r, g, b] = hslToRgb(h, s, l);
    return rgbToHex({ r: r * 255, g: g * 255, b: b * 255, a });
  };
  if (shape.kind === "hsl") return { $value: hslValue(shape.h, shape.s, shape.l, shape.a) };
  if (shape.kind !== "ref") return null;
  const refDecl = scopeChain.map((s) => lookup(s, shape.ref)).find((d) => d !== undefined);
  if (refDecl === undefined) return null;
  const refShape = shapeOf(refDecl.value);
  if (shape.a === null) {
    const target = pathOf(refDecl);
    if (target !== null) return { $value: `{${target.join(".")}}`, $type: typeOfPath(target) };
    if (refShape.kind === "hsl") return { $value: hslValue(refShape.h, refShape.s, refShape.l, refShape.a) };
    return null;
  }
  if (refShape.kind === "hsl") return { $value: hslValue(refShape.h, refShape.s, refShape.l, shape.a) };
  return null;
}

function setPath(root: DtcgNode, path: Path, leaf: DtcgNode): void {
  let cur = root;
  for (const seg of path.slice(0, -1)) {
    const next = cur[seg];
    if (next === undefined || typeof next !== "object" || "$value" in (next as DtcgNode)) {
      cur[seg] = {};
    }
    cur = cur[seg] as DtcgNode;
  }
  cur[path[path.length - 1]!] = leaf;
}

/** 递归按键名排序（元数据键 `$` 开头者在前），保证渲染确定性。 */
function sortDeep(node: DtcgNode): DtcgNode {
  const keys = Object.keys(node).sort((a, b) => {
    const ma = a.startsWith("$") ? 0 : 1;
    const mb = b.startsWith("$") ? 0 : 1;
    return ma !== mb ? ma - mb : a < b ? -1 : a > b ? 1 : 0;
  });
  const out: DtcgNode = {};
  for (const k of keys) {
    const v = node[k];
    out[k] = v !== null && typeof v === "object" && !Array.isArray(v) ? sortDeep(v as DtcgNode) : v;
  }
  return out;
}

function layerToken(l: ShadowLayer): DtcgNode {
  const out: DtcgNode = { offsetX: l.offsetX, offsetY: l.offsetY };
  if (l.blur !== null) out.blur = l.blur;
  if (l.spread !== null) out.spread = l.spread;
  out.color = rgbToHex(l.color);
  return out;
}

/** 主题真源 → DTCG 文档对象。 */
export function extractDesignTokens(themeBaseCss: string): DesignTokensDoc {
  const decls = collectDeclarations(themeBaseCss);
  // 同一 (scope, name) 多次声明时取末次（CSS 层叠：同作用域后声明者胜）
  const index = new Map<string, ThemeDecl>();
  for (const d of decls) index.set(`${d.scope}\u0000${d.name}`, d);
  const lookup = (scope: string, name: string): ThemeDecl | undefined => index.get(`${scope}\u0000${name}`);

  const tokens: DtcgNode = {};
  const pathsOf = new Map<string, Path>();

  const emit = (decl: ThemeDecl, path: Path, value: ResolvedToken, extra: DtcgNode = {}): void => {
    const leaf: DtcgNode = { ...extra, ...value };
    const desc = TOKEN_DESCRIPTIONS[decl.name];
    if (desc !== undefined && !("$description" in leaf)) leaf.$description = desc;
    leaf.$extensions = {
      ...((leaf.$extensions as DtcgNode | undefined) ?? {}),
      "alioth.cssVar": decl.name,
    };
    setPath(tokens, path, leaf);
  };

  // 1) `@theme`：尺度 / 字体 / 缓动 / 阴影
  for (const d of decls.filter((x) => x.scope === THEME)) {
    const path = pathOf(d);
    if (path === null) continue;
    const group = path[0]!;
    const shape = shapeOf(d.value);
    if (group === "fontFamily") {
      if (shape.kind !== "fontStack") continue;
      emit(d, path, { $value: shape.stack });
    } else if (group === "cubicBezier") {
      if (shape.kind !== "bezier") continue;
      emit(d, path, { $value: shape.points });
    } else if (group === "shadow") {
      if (shape.kind !== "shadow") continue;
      const cascade: DtcgNode = {};
      for (const s of CASCADING_SCOPES) {
        const c = lookup(s, d.name);
        if (c !== undefined) cascade[s === ROOT ? "light" : "dark"] = c.value;
      }
      const extra: DtcgNode = {};
      if (Object.keys(cascade).length > 0)
        extra.$description = "工具类取 `@theme` 值；`var()` 消费取 `:root` / `.dark` 的层叠值（见 alioth.cascade，两处取值不同）。";
      if (Object.keys(cascade).length > 0) extra.$extensions = { "alioth.cascade": cascade };
      const layers = shape.layers.map(layerToken);
      emit(d, path, { $value: layers.length === 1 ? layers[0] : layers }, extra);
    } else {
      if (shape.kind !== "dimension") continue;
      emit(d, path, { $value: shape.text });
    }
    pathsOf.set(d.name, path);
  }

  // 2) `:root`（亮色）：先规划全部路径再落盘——别名的目标可能在声明序之后才导出（如 `--pele-series-2` → `--success`）
  const planned: Array<{ decl: ThemeDecl; path: Path; token: ResolvedToken }> = [];
  for (const d of decls.filter((x) => x.scope === ROOT).slice().sort((a, b) => (a.name < b.name ? -1 : 1))) {
    const path = pathOf(d);
    if (path === null) continue;
    const shape = shapeOf(d.value);
    if (path[0] === "duration") {
      if (shape.kind === "duration") planned.push({ decl: d, path, token: { $value: `${shape.ms}ms` } });
      continue;
    }
    if (path[0] === "dimension") {
      if (shape.kind === "dimension") planned.push({ decl: d, path, token: { $value: shape.text } });
      continue;
    }
    const resolved = resolveColorToken(d, lookup, [ROOT, THEME]);
    if (resolved !== null) planned.push({ decl: d, path, token: resolved });
  }
  const exported = new Set<string>(
    [...pathsOf.values(), ...planned.map((p) => p.path)].map((p) => p.join(".")),
  );
  for (const { decl, path, token } of planned) {
    const v = token.$value;
    // 悬空别名（目标不在导出范围）不导出，避免消费方解析失败
    if (typeof v === "string" && v.startsWith("{") && !exported.has(v.slice(1, -1))) continue;
    emit(decl, path, token);
  }

  // 3) `.dark`：只收录与亮色不同的 token
  for (const d of decls.filter((x) => x.scope === DARK).slice().sort((a, b) => (a.name < b.name ? -1 : 1))) {
    const lightDecl = lookup(ROOT, d.name);
    if (lightDecl === undefined) continue;
    const lightPath = pathOf(lightDecl);
    if (lightPath === null) continue;
    const light = resolveColorToken(lightDecl, lookup, [ROOT, THEME]);
    const dark = resolveColorToken(d, lookup, [DARK, ROOT, THEME]);
    if (light === null || dark === null) continue;
    if (JSON.stringify(light.$value) === JSON.stringify(dark.$value)) continue;
    emit(d, [lightPath[0]!, "dark", ...lightPath.slice(1)], dark, { $extensions: { "alioth.cssVar": d.name } });
  }

  // 组元数据
  const doc: DtcgNode = {};
  for (const g of Object.keys(tokens).sort()) {
    const meta = GROUP_META[g];
    const body = tokens[g] as DtcgNode;
    for (const sub of Object.keys(SUBGROUP_DESCRIPTIONS)) {
      const node = body[sub];
      if (node !== undefined && typeof node === "object") (node as DtcgNode).$description = SUBGROUP_DESCRIPTIONS[sub]!;
    }
    doc[g] = meta === undefined ? body : { ...meta, ...body };
  }
  return { tokens: sortDeep(doc) as DtcgNode };
}

/** DTCG 文档 → 确定性 JSON 文本。 */
export function renderDesignTokensJson(doc: DesignTokensDoc): string {
  const full = {
    $schema: "https://design-tokens.github.io/community-group/format/schemas/group.json",
    name: "AliothStudio Design Tokens",
    $description: `派生物：真源 = ${THEME_BASE_REL}；再生成 = ${TOKENS_EXPORT_REGEN}；MUST NOT 手改。`,
    tokens: doc.tokens,
  };
  return `${JSON.stringify(full, null, 2)}\n`;
}

/** 暗色差异清单（名称 / 亮色值 / 暗色值），按名排序。 */
export function darkDelta(doc: DesignTokensDoc): Array<{ name: string; light: string; dark: string }> {
  const flat = (node: DtcgNode, prefix: string, out: Map<string, unknown>): void => {
    for (const [k, v] of Object.entries(node)) {
      if (k.startsWith("$")) continue;
      if (v !== null && typeof v === "object" && !Array.isArray(v)) {
        if ("$value" in (v as DtcgNode)) out.set(prefix + k, (v as DtcgNode).$value);
        else flat(v as DtcgNode, `${prefix}${k}.`, out);
      }
    }
  };
  const out: Array<{ name: string; light: string; dark: string }> = [];
  for (const [g, body] of Object.entries(doc.tokens)) {
    if (g.startsWith("$") || body === null || typeof body !== "object") continue;
    const group = body as DtcgNode;
    const darkGroup = group["dark"];
    if (darkGroup === undefined || typeof darkGroup !== "object") continue;
    const light = new Map<string, unknown>();
    flat(group, "", light);
    const dark = new Map<string, unknown>();
    flat(darkGroup as DtcgNode, "", dark);
    for (const name of [...dark.keys()].sort())
      out.push({ name: `${g}.${name}`, light: JSON.stringify(light.get(name) ?? null), dark: JSON.stringify(dark.get(name)) });
  }
  return out;
}

// ───────────────────────── 钉定与形态判据 ─────────────────────────

/** 动效缓动钉定表（正本 = DESIGN_MOTION_SPEC.md §2.2；声明位置 = `@theme`）。 */
export const EASE_TOKENS_PINNED: Readonly<Record<string, readonly number[]>> = {
  "--ease-smooth": [0.4, 0, 0.2, 1],
  "--ease-decelerate": [0, 0, 0.2, 1],
  "--ease-accelerate": [0.4, 0, 1, 1],
  "--ease-sharp": [0.4, 0, 0.6, 1],
  "--ease-spring": [0.16, 1, 0.3, 1],
};

/** 动效时长钉定表（正本 = DESIGN_MOTION_SPEC.md §3.3；声明位置 = `:root`）。 */
export const DURATION_TOKENS_PINNED: Readonly<Record<string, number>> = {
  "--duration-instant": 100,
  "--duration-quick": 150,
  "--duration-normal": 200,
  "--duration-moderate": 300,
  "--duration-long": 500,
  "--duration-glacial": 800,
};

/**
 * 第三方依赖在 `:root` 上占用的动效变量名（`@astryxdesign/core` 0.7.18 的 `astryx.css` 实测）。
 * 其声明未分层，与我方同名时会按样式加载顺序互相覆盖（我方值改写依赖的节奏，或依赖的值冒充我方 token）
 * ⇒ 主题真源 MUST NOT 声明这些名字。
 */
export const THIRD_PARTY_ROOT_VARS_RESERVED: ReadonlySet<string> = new Set([
  "--ease-standard",
  "--ease-entrance",
  "--ease-move",
  "--ease-exit",
  "--duration-exit",
  "--duration-fast",
  "--duration-fast-max",
  "--duration-fast-min",
  "--duration-medium",
  "--duration-medium-max",
  "--duration-medium-min",
  "--duration-slow",
  "--duration-slow-max",
  "--duration-slow-min",
]);

/** 状态色悬停档 → 对应基色（悬停档 MUST 同色相且更深）。 */
export const STATUS_HOVER_TOKENS: Readonly<Record<string, string>> = {
  "--success-hover": "--success",
  "--warning-hover": "--warning",
  "--info-hover": "--info",
};

/** 主色浅底档的派生式：作用域 → token → 透明度（引用恒为 `--primary`）。 */
export const PRIMARY_TINT_DERIVED: Readonly<Record<string, Readonly<Record<string, number>>>> = {
  [ROOT]: { "--primary-bg": 0.08, "--primary-bg-hover": 0.12 },
  [DARK]: { "--primary-bg": 0.15, "--primary-bg-hover": 0.2 },
  [MODULE_SCOPE]: { "--primary-bg": 0.08, "--primary-bg-hover": 0.12 },
  [DARK_MODULE_SCOPE]: { "--primary-bg": 0.15, "--primary-bg-hover": 0.22 },
};

export interface TokenIssue {
  path: string;
  message: string;
}

const eq = (a: number, b: number): boolean => Math.abs(a - b) < 1e-9;

/** 某作用域下某名字的全部声明（同一位置重复声明时逐条判定，不让靠后的覆盖逃过检查）。 */
const declsAt = (decls: ThemeDecl[], scope: string, name: string): ThemeDecl[] =>
  decls.filter((d) => d.scope === scope && d.name === name);

/** R2 动效钉定：缓动与时长 token MUST 在指定位置登记且取值与规约一致。 */
export function judgeMotionPinned(decls: ThemeDecl[]): TokenIssue[] {
  const issues: TokenIssue[] = [];
  for (const [name, points] of Object.entries(EASE_TOKENS_PINNED)) {
    const found = declsAt(decls, THEME, name);
    if (found.length === 0) {
      issues.push({ path: THEME_BASE_REL, message: `动效 token ${name} 未在 @theme 登记（DESIGN_MOTION_SPEC §2.2）` });
      continue;
    }
    for (const d of found) {
      const shape = shapeOf(d.value);
      if (shape.kind !== "bezier" || !shape.points.every((p, i) => eq(p, points[i]!)))
        issues.push({ path: THEME_BASE_REL, message: `动效 token ${name} 取值与 DESIGN_MOTION_SPEC §2.2 不一致（现值 ${d.value}）` });
    }
  }
  for (const [name, ms] of Object.entries(DURATION_TOKENS_PINNED)) {
    const found = declsAt(decls, ROOT, name);
    if (found.length === 0) {
      issues.push({ path: THEME_BASE_REL, message: `动效 token ${name} 未在 :root 登记（DESIGN_MOTION_SPEC §3.3）` });
      continue;
    }
    for (const d of found) {
      const shape = shapeOf(d.value);
      if (shape.kind !== "duration" || !eq(shape.ms, ms))
        issues.push({ path: THEME_BASE_REL, message: `动效 token ${name} 取值与 DESIGN_MOTION_SPEC §3.3 不一致（现值 ${d.value}）` });
    }
  }
  return issues;
}

/** R5 第三方保留名：主题真源 MUST NOT 声明第三方依赖在 `:root` 上占用的动效变量名。 */
export function judgeThirdPartyReserved(decls: ThemeDecl[]): TokenIssue[] {
  const issues: TokenIssue[] = [];
  for (const d of decls.filter((x) => THIRD_PARTY_ROOT_VARS_RESERVED.has(x.name)))
    issues.push({
      path: THEME_BASE_REL,
      message: `${d.name} 是 @astryxdesign/core 在 :root 上占用的变量名（作用域 ${d.scope}）——同名会被其未分层声明按加载顺序覆盖，改用未占用的名字`,
    });
  return issues;
}

/** R3 状态悬停档：MUST 为裸 HSL 分量、同色相且明度低于基色（亮 / 暗各自判定）。 */
export function judgeStatusHover(decls: ThemeDecl[]): TokenIssue[] {
  const issues: TokenIssue[] = [];
  for (const scope of [ROOT, DARK]) {
    for (const [hover, base] of Object.entries(STATUS_HOVER_TOKENS)) {
      const hovers = declsAt(decls, scope, hover);
      const baseDecl = declsAt(decls, scope, base).at(-1);
      if (hovers.length === 0 || baseDecl === undefined) {
        issues.push({ path: THEME_BASE_REL, message: `状态悬停档 ${hover} 缺失（作用域 ${scope}）` });
        continue;
      }
      const bs = shapeOf(baseDecl.value);
      if (bs.kind !== "hsl") {
        issues.push({ path: THEME_BASE_REL, message: `状态悬停档 ${hover} 的基色 ${base} 不是裸 HSL 分量（作用域 ${scope}）` });
        continue;
      }
      for (const h of hovers) {
        const hs = shapeOf(h.value);
        if (hs.kind !== "hsl") {
          issues.push({ path: THEME_BASE_REL, message: `状态悬停档 ${hover} 不是裸 HSL 分量（作用域 ${scope}）` });
          continue;
        }
        const hueGap = Math.abs(((hs.h - bs.h + 540) % 360) - 180);
        if (hueGap > 1 || Math.abs(hs.s - bs.s) > 0.05 || hs.l >= bs.l)
          issues.push({
            path: THEME_BASE_REL,
            message: `状态悬停档 ${hover} 不是 ${base} 的同色相深档（作用域 ${scope}：悬停 ${h.value}，基色 ${baseDecl.value}）`,
          });
      }
    }
  }
  return issues;
}

/** R4 浅底派生形态：`--primary-bg` 族在各作用域 MUST 是引用 `--primary` 的派生式。 */
export function judgePrimaryTint(decls: ThemeDecl[]): TokenIssue[] {
  const issues: TokenIssue[] = [];
  for (const [scope, table] of Object.entries(PRIMARY_TINT_DERIVED)) {
    for (const [name, alpha] of Object.entries(table)) {
      const found = declsAt(decls, scope, name);
      if (found.length === 0) {
        issues.push({ path: THEME_BASE_REL, message: `${name} 在作用域 ${scope} 未声明` });
        continue;
      }
      for (const d of found) {
        const shape = shapeOf(d.value);
        if (shape.kind !== "ref" || shape.ref !== "--primary" || shape.a === null || !eq(shape.a, alpha))
          issues.push({
            path: THEME_BASE_REL,
            message: `${name} 在作用域 ${scope} 不是引用 --primary 的派生式（现值 ${d.value}，应为 var(--primary) / ${alpha}）`,
          });
      }
    }
  }
  return issues;
}
