/**
 * vibe-score.ts — AppAgent 生成页面质量的静态四维评分（Astryx vibe tests 对应物）。
 *
 * 判据正本：openspec capability appagent-vibe-eval（change add-appagent-vibe-eval）。
 * 原则（对齐 Astryx vibe harness）："Same prompts, different systems, measurable outcomes"
 * ——同一题库在不同生成配置下产出的页面，用同一评分器量化可比。
 *
 * 解析路线（change design §D1）：esbuild(loader tsx, jsx: preserve) 剥类型**保留 JSX**
 * → meriyah `parseModule({ jsx: true })` AST（经 scripts/lib/parsers 单源门面取 meriyah）。
 * regex 仅作**已解析字符串字面量值**的词法谓词（hex/px/CJK），非 regex-as-parser。
 *
 * 评分公式（v1，透明可解释）：
 *   score = 40·componentShare + 20·aiCtx + 20·(hex+px==0) + 20·(cjk==0)，clamp 0..100
 * 维度事实（全部 AST 级）：
 *   · componentShare = @alioth/components 导入 specifier 数 / (同左 + 宿主 JSX 元素数)；
 *     分母 0 ⇒ null（无 UI 面不得编造分值——对齐 layout-signals「无信号给 null」）
 *   · aiCtx = pageContextModule.register( / useProvideAIContext(（两等价路径，语义同 check-page-context R1）
 *   · hexLiterals/pxLiterals = StringLiteral 值词法命中数
 *   · cjkTextNodes = JSXText 节点含 CJK 数（未走 useT 的硬编码中文）
 * 公式变更 MUST 升 SCORING_VERSION 并重校金夹具（check-vibe-eval 判别门禁）。
 */
import { transformSync } from "esbuild";
import { js } from "./parsers";

export const SCORING_VERSION = "vibe-v2.1";
export const VIBE_PASS_SCORE = 80;
export const VIBE_FAIL_CEILING = 50;

/** v2.0 采纳面：交互原始元素集（布局 div/span 中性化——Tailwind 布局为已批准正统风格）。 */
const INTERACTIVE_HOSTS = new Set(["button", "input", "select", "textarea"]);

const ALIOTH_COMPONENTS_MODULE = "@alioth/components";
const AI_CTX_CALLEES = new Set(["register", "useProvideAIContext"]);
const AI_CTX_OBJECT = "pageContextModule";
const HEX_RE = /^#[0-9a-fA-F]{3,8}$/;
const PX_RE = /\d+(?:\.\d+)?px/;
const CJK_RE = /[\u4e00-\u9fff]/;

export interface VibeMetrics {
  aliothImports: number;
  hostElements: number;
  /** v2.0：交互原始元素（button/input/select/textarea 小写 JSX）——share 分母的采纳面 */
  interactiveHosts: number;
  customElements: number;
  componentShare: number | null;
  aiContextRegistered: boolean;
  hexLiterals: number;
  pxLiterals: number;
  cjkTextNodes: number;
}

export interface VibeScore extends VibeMetrics {
  score: number;
  scoringVersion: string;
}

/**
 * 解析失败 MUST 抛错（调用方 fail-loud：不可解析的「页面」不可评分）。
 *
 * v1.1 语义（change fix-vibe-shell-aware-aictx）：aiContextRegistered = 自注册两路径
 * **或** `opts.shellCovered`——与权威门禁 check-page-context 的壳覆盖豁免（R2）对齐：
 * 壳已声明模块级上下文（createModuleLayout({ aiContext }) / useAiContext）时页面合法
 * 免自注册。v1 对存量壳覆盖页的 0 分读数是测量缺陷（131 页实测误判）。
 */
export function extractMetrics(
  source: string,
  opts: {
    shellCovered?: boolean;
    resolveLocal?: (spec: string) => string | null;
    /** v2.1 渲染树归因：返回 spec 解析文件的**传递本地导入闭包**源码列表（调用侧做有界 DFS、
     *  模块 src 限界、环守卫；建议深度 ≤3）。归因语义 = 页面渲染树是否触及设计系统。 */
    localGraph?: (spec: string) => string[];
  } = {},
): VibeMetrics {
  const transpiled = transformSync(source, {
    loader: "tsx",
    jsx: "preserve",
  }).code;
  const ast = js.parseModule(transpiled, { next: true, jsx: true, ranges: true });
  const m: VibeMetrics = {
    aliothImports: 0,
    hostElements: 0,
    customElements: 0,
    componentShare: null,
    aiContextRegistered: opts.shellCovered === true,
    hexLiterals: 0,
    pxLiterals: 0,
    cjkTextNodes: 0,
    interactiveHosts: 0,
  };
  const visit = (node: unknown): void => {
    if (Array.isArray(node)) {
      for (const n of node) visit(n);
      return;
    }
    if (node === null || typeof node !== "object") return;
    const n = node as Record<string, unknown>;
    if (typeof n["type"] !== "string") return;
    if (n["type"] === "ImportDeclaration") {
      const src = n["source"] as { value?: unknown } | null;
      if (src?.value === ALIOTH_COMPONENTS_MODULE) {
        const specs = (n["specifiers"] ?? []) as unknown[];
        m.aliothImports += specs.length;
      }
    }
    if (n["type"] === "JSXOpeningElement") {
      const name = n["name"] as Record<string, unknown> | undefined;
      const ident =
        name?.type === "JSXIdentifier"
          ? (name["name"] as string)
          : name?.type === "JSXMemberExpression"
            ? `member`
            : null;
      if (ident !== null && ident !== "member") {
        if (/^[a-z]/.test(ident) || ident.includes("-")) {
          m.hostElements += 1;
          if (INTERACTIVE_HOSTS.has(ident)) m.interactiveHosts += 1;
        } else {
          m.customElements += 1;
        }
      }
    }
    if (n["type"] === "CallExpression") {
      const callee = n["callee"] as Record<string, unknown> | undefined;
      if (callee?.type === "Identifier" && callee["name"] === "useProvideAIContext")
        m.aiContextRegistered = true;
      if (
        callee?.type === "MemberExpression" &&
        (callee["object"] as Record<string, unknown> | undefined)?.["name"] ===
          AI_CTX_OBJECT &&
        (callee["property"] as Record<string, unknown> | undefined)?.["name"] === "register"
      )
        m.aiContextRegistered = true;
    }
    if (n["type"] === "Literal" && typeof n["value"] === "string") {
      const v = n["value"] as string;
      if (HEX_RE.test(v)) m.hexLiterals += 1;
      if (PX_RE.test(v)) m.pxLiterals += 1;
    }
    if (n["type"] === "JSXText" && typeof n["value"] === "string") {
      if (CJK_RE.test(n["value"] as string)) m.cjkTextNodes += 1;
    }
    for (const key of Object.keys(n)) {
      if (key === "type" || key === "loc" || key === "range") continue;
      visit(n[key]);
    }
  };
  visit(ast.body);

  // v1.3：HTML5 color-input 域豁免——`type="color"` 的 value 被 HTML 规范强制为 #rrggbb
  // 字面量（var()/hsl() 会被浏览器重置）⇒ 含颜色选择器控件的文件，hex 通道整体不计
  // （控件域约束，同打印域；px/cjk 通道不豁免）。
  if (/type=["']color["']/.test(source)) m.hexLiterals = 0;
  // 恒中文批注域：源码内记录「恒中文（批注 …：不随界面语言切换）」= 有案的产品决策
  // ⇒ cjk 通道豁免（叠加在发光遮罩等固定中文 UI 上）。
  if (/恒中文/.test(source)) m.cjkTextNodes = 0;

  // v1.2 一级本地归因：本地导入的文件若自带平台注册 / @alioth/components 导入，归因到页面
  const localSpecs: string[] = [];
  const collectSpecs = (node: unknown): void => {
    if (Array.isArray(node)) {
      node.forEach(collectSpecs);
      return;
    }
    if (node === null || typeof node !== "object" || typeof (node as Record<string, unknown>)["type"] !== "string")
      return;
    const n = node as Record<string, unknown>;
    if (n["type"] === "ImportDeclaration") {
      const spec = String((n["source"] as { value?: unknown } | null)?.value ?? "");
      if (spec.startsWith(".") && typeof spec === "string") localSpecs.push(spec);
    }
    for (const k of Object.keys(n)) {
      if (k === "type" || k === "loc" || k === "range") continue;
      collectSpecs(n[k]);
    }
  };
  collectSpecs(ast.body);
  if (opts.resolveLocal !== undefined) {
    let attributed = 0;
    for (const spec of localSpecs) {
      const local = opts.resolveLocal(spec);
      if (local === null) continue;
      if (
        /pageContextModule\s*\.\s*register\s*\(|useProvideAIContext\s*\(/.test(local)
      )
        m.aiContextRegistered = true;
      const alioth =
        local.match(/from\s+["']@alioth\/components["']/g)?.length ?? 0;
      attributed += alioth;
    }
    if (attributed > 0) m.aliothImports += attributed;
  }
  // v2.1 渲染树归因：传递闭包内任一文件触及平台注册 / @alioth/components ⇒ 归因
  // （+1/文件，防深图通胀；页面直引计数保持独立）
  if (opts.localGraph !== undefined) {
    let graphHit = 0;
    for (const spec of localSpecs) {
      for (const src of opts.localGraph(spec)) {
        if (
          /pageContextModule\s*\.\s*register\s*\(|useProvideAIContext\s*\(/.test(src)
        )
          m.aiContextRegistered = true;
        if (/from\s+["']@alioth\/components["']/.test(src)) graphHit += 1;
      }
    }
    if (graphHit > 0) m.aliothImports += Math.min(graphHit, 3);
  }

  const denom = m.aliothImports + m.interactiveHosts;
  m.componentShare = denom === 0 ? null : m.aliothImports / denom;
  return m;
}

/** 四维 → 0..100（v1 公式；componentShare null 按 0 计入，报告面保留 null 事实）。 */
export function scoreMetrics(m: VibeMetrics): VibeScore {
  const share = m.componentShare ?? 0;
  const score = Math.max(
    0,
    Math.min(
      100,
      Math.round(
        40 * share +
          20 * (m.aiContextRegistered ? 1 : 0) +
          20 * (m.hexLiterals + m.pxLiterals === 0 ? 1 : 0) +
          20 * (m.cjkTextNodes === 0 ? 1 : 0),
      ),
    ),
  );
  return { ...m, score, scoringVersion: SCORING_VERSION };
}

export function scorePageSource(
  source: string,
  opts: {
    shellCovered?: boolean;
    resolveLocal?: (spec: string) => string | null;
    localGraph?: (spec: string) => string[];
  } = {},
): VibeScore {
  return scoreMetrics(extractMetrics(source, opts));
}

/** 题库（shape 见 test-set-default.json；expectedComponents 命中 = 从 @alioth/components 导入）。 */
export interface VibePrompt {
  id: string;
  category: string;
  complexity: number;
  prompt: string;
  expectedComponents: string[];
}

export interface VibeTestSet {
  schema: 1;
  id: string;
  prompts: VibePrompt[];
}

export function parseTestSet(text: string): VibeTestSet {
  const set = JSON.parse(text) as VibeTestSet;
  if (set.schema !== 1 || !Array.isArray(set.prompts))
    throw new Error(`vibe 题库 shape 不符（schema=${String(set.schema)}）`);
  return set;
}

/** 页面源码的 @alioth/components 导入名集（expectedComponents 命中判定）。 */
export function importedComponentNames(source: string): Set<string> {
  const transpiled = transformSync(source, {
    loader: "tsx",
    jsx: "preserve",
  }).code;
  const ast = js.parseModule(transpiled, { next: true, jsx: true, ranges: true });
  const names = new Set<string>();
  for (const node of ast.body) {
    if (node.type !== "ImportDeclaration") continue;
    if ((node.source as { value?: unknown } | null)?.value !== ALIOTH_COMPONENTS_MODULE)
      continue;
    for (const spec of node.specifiers ?? []) {
      if (spec.type !== "ImportSpecifier" || !spec.imported) continue;
      const imported = spec.imported as { type: string; name?: string; value?: string };
      names.add(
        imported.type === "Identifier"
          ? (imported.name ?? "")
          : (imported.value ?? ""),
      );
    }
  }
  return names;
}

export interface VibePageReport {
  file: string;
  score: number;
  scoringVersion: string;
  metrics: VibeMetrics;
  expectedHit?: { promptId: string; hit: string[]; miss: string[] };
}

/** 批量评分（运行器单源；题库命中面按文件名 ↔ 题 id 的映射由调用方组织）。 */
export function scorePages(
  pages: ReadonlyArray<{ file: string; source: string }>,
  testSet: VibeTestSet | null,
): VibePageReport[] {
  return pages.map(({ file, source }) => {
    const s = scorePageSource(source);
    const report: VibePageReport = {
      file,
      score: s.score,
      scoringVersion: s.scoringVersion,
      metrics: s,
    };
    if (testSet !== null) {
      const prompt = testSet.prompts.find((p) => file.includes(p.id));
      if (prompt) {
        const imported = importedComponentNames(source);
        report.expectedHit = {
          promptId: prompt.id,
          hit: prompt.expectedComponents.filter((c) => imported.has(c)),
          miss: prompt.expectedComponents.filter((c) => !imported.has(c)),
        };
      }
    }
    return report;
  });
}
