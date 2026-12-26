/**
 * theme-targets.ts — 平台 theming targets 枚举与开放/封闭轴政策（Astryx theming targets 对应物）。
 *
 * 判据正本：openspec capability theme-targets-contract（change add-theme-targets-contract）。
 * 真源 = `Framework/frontend/components/src/theme-base.css`（css-tree AST 提取，经
 * scripts/lib/parsers 单源门面）；政策单源 = 本文件 AXIS_POLICY（数据即政策：改政策 ⇒
 * `check-theme-targets.ts --write` 再生成清单 + 规约 change）。
 *
 * 开放/封闭轴（Astryx 原则「视觉轴可扩展、结构/行为轴封闭」的 Alioth 投影）：
 *   · open   = channel——:root/.dark 的 HSL 通道调色板（模块辨识色机制的授权重涂面）
 *   · closed = mapping（@theme --color-* 映射层：模块须改通道变量，不动映射）
 *            + scale（--radius/--space/--shadow/--ease/--duration 族：Foundation 尺度不变量；
 *              动效族 = DESIGN_MOTION_SPEC 的缓动与时长，change upgrade-design-token-substrate）
 *            + layout（--topbar-height/--sidebar-*：壳结构不变量）
 *            + typography（--font-display/--font-mono：字体面，Astryx "sets font tokens, never loads fonts" 同构）
 *            + chart（--pele-*：图表主题，平台级）
 *
 * 消费方：check-theme-targets.ts（清单 drift 门禁）、check-module-theme-content.ts（X5 封闭轴越界，
 * 从 theme-base.css **实时派生**封闭名集——不依赖生成物在场，解析失败 fail-loud）、
 * lib/design-tokens.ts（DTCG 导出：复用 collectDeclarations 取带取值的声明）。
 */
import { css } from "./parsers";

export type TargetLayer =
  | "channel"
  | "mapping"
  | "scale"
  | "layout"
  | "typography"
  | "chart";

export type TargetAxis = "open" | "closed";

/** 政策单源（layer → axis）；变更 MUST 同批再生成清单并走规约 change。 */
export const AXIS_POLICY: Readonly<Record<TargetLayer, TargetAxis>> = {
  channel: "open",
  mapping: "closed",
  scale: "closed",
  layout: "closed",
  typography: "closed",
  chart: "closed",
};

export interface ThemeTarget {
  name: string;
  layer: TargetLayer;
  axis: TargetAxis;
  /** 声明所在选择器（去空白；多作用域同名 target 合并排序，如 [":root", ".dark"]）。 */
  scopes: string[];
}

export interface ThemeTargetsManifest {
  schema: 1;
  truthSource: string;
  targets: ThemeTarget[];
}

export const THEME_BASE_REL =
  "Framework/frontend/components/src/theme-base.css";
export const THEME_TARGETS_PATH =
  "Framework/frontend/components/theme-targets.json";
export const THEME_TARGETS_REGEN =
  "bun scripts/check/check-theme-targets.ts --write";

/** 变量名 → layer（前缀归类；政策附着点）。 */
export function classifyTarget(name: string): TargetLayer {
  if (name.startsWith("--color-")) return "mapping";
  if (
    name.startsWith("--radius") ||
    name.startsWith("--space-") ||
    name.startsWith("--shadow-") ||
    name.startsWith("--ease-") ||
    name.startsWith("--duration-")
  )
    return "scale";
  if (
    name === "--topbar-height" ||
    name === "--branding-height" ||
    name === "--sidebar-width" ||
    name === "--sidebar-collapsed-width"
  )
    return "layout";
  if (name.startsWith("--font-")) return "typography";
  if (name.startsWith("--pele-")) return "chart";
  return "channel";
}

/** 自定义属性声明（scope = 声明所在位置：外层 at-rule 以 ` > ` 串接到选择器文本；顶层 `@theme` 块内为 `@theme`）。 */
export interface ThemeDecl {
  name: string;
  /** 声明值文本（css-tree 生成，空白折叠）。 */
  value: string;
  scope: string;
}

/**
 * css-tree AST 遍历：收集全部 custom property 声明及其取值文本（List 容器无 .type）。
 * scope 保留外层 at-rule（如 `@media (...) > :root`）：被条件规则包住的声明不等同于无条件声明，
 * 判据方按 scope 全等匹配时自然排除，条件壳不能冒充真源声明。
 */
export function collectDeclarations(source: string): ThemeDecl[] {
  const ast = css.parse(source, { positions: false });
  const out: ThemeDecl[] = [];
  const text = (node: unknown): string => {
    try {
      return css.generate(node as never).replace(/\s+/g, " ").trim();
    } catch {
      return "";
    }
  };
  const visit = (node: unknown, scope: string): void => {
    if (node === null || typeof node !== "object") return;
    const n = node as Record<string, unknown>;
    // css-tree List（children 容器）：无 type，带 forEach
    if (typeof n["type"] !== "string") {
      if (typeof n["forEach"] === "function")
        (n as unknown as { forEach(fn: (c: unknown) => void): void }).forEach((c) => visit(c, scope));
      return;
    }
    switch (n["type"]) {
      case "Rule": {
        const sel = text(n["prelude"]);
        visit(n["block"], scope === "" ? sel : `${scope} > ${sel}`);
        return;
      }
      case "Atrule": {
        const name = String(n["name"] ?? "");
        const prelude =
          n["prelude"] === undefined || n["prelude"] === null ? "" : ` ${text(n["prelude"])}`;
        const own = `@${name}${prelude}`;
        visit(n["block"], scope === "" ? own : `${scope} > ${own}`);
        return;
      }
      case "Declaration": {
        const prop = String(n["property"] ?? "");
        if (prop.startsWith("--")) out.push({ name: prop, value: text(n["value"]), scope });
        return;
      }
      case "Block":
      case "StyleSheet":
        visit(n["children"], scope);
        return;
      default:
        return; // Raw / 其余节点不承载 custom property 声明
    }
  };
  visit(ast, "");
  return out;
}

/** theme-base.css 源 → targets manifest（确定性：targets 按 name 排序，scopes 排序去重）。 */
export function extractThemeTargets(themeBaseCss: string): ThemeTargetsManifest {
  const byName = new Map<string, { layer: TargetLayer; scopes: Set<string> }>();
  for (const d of collectDeclarations(themeBaseCss)) {
    // @theme 块只强制 --color-* 归 mapping（Tailwind 运行时映射层）；块内其余变量（尺度/字体）
    // 本就住 @theme，按前缀归类——layer 语义不随声明位置漂移。
    const layer = classifyTarget(d.name);
    const hit = byName.get(d.name) ?? { layer, scopes: new Set<string>() };
    hit.scopes.add(d.scope);
    byName.set(d.name, hit);
  }
  const targets: ThemeTarget[] = [...byName.entries()]
    .map(([name, { layer, scopes }]) => ({
      name,
      layer,
      axis: AXIS_POLICY[layer],
      scopes: [...scopes].sort(),
    }))
    .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  return { schema: 1, truthSource: "src/theme-base.css", targets };
}

/** manifest → 确定性 JSON 文本。 */
export function renderThemeTargetsJson(manifest: ThemeTargetsManifest): string {
  return `${JSON.stringify(manifest, null, 2)}\n`;
}

/** 封闭轴名集（X5 判定输入；从 theme-base.css 实时派生）。 */
export function closedThemeTargetNames(themeBaseCss: string): Set<string> {
  const m = extractThemeTargets(themeBaseCss);
  return new Set(m.targets.filter((t) => t.axis === "closed").map((t) => t.name));
}

/** 模块 theme.css 声明的 custom property 名集（css-tree，非 regex）。 */
export function declaredCustomProps(moduleThemeCss: string): Set<string> {
  const names = new Set<string>();
  for (const d of collectDeclarations(moduleThemeCss)) names.add(d.name);
  return names;
}
