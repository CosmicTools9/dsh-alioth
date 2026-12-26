/**
 * parsers.ts — 集中导出项目已有 parser，供审计脚本引用（**import 面单一实现**；
 * CLI 面 = scripts/parser-utils.mjs——两面同源经本文件取解析入口，2026-10-11 前
 * 两处各自直引 cheerio/css-tree/meriyah 且互称「唯一入口」）。
 *
 * 用法（Bun）:
 *   import { html, css, js, cssSelector, markdown, toml } from '../lib/parsers.ts';
 *
 * 所有导出模块已在项目 node_modules 中（`toml` 例外：用 Bun 内建 TOML 解析器）。
 */
import { load } from "cheerio";
import { load as yamlLoad, loadAll as yamlLoadAll } from "js-yaml";
import * as csstree from "css-tree";
import { fromMarkdown } from "mdast-util-from-markdown";
import { gfmTableFromMarkdown } from "mdast-util-gfm-table";
import { parseModule, parseScript } from "meriyah";
import { gfmTable } from "micromark-extension-gfm-table";
import parser from "postcss-selector-parser";

/** HTML DOM 操作 — cheerio */
export const html = { load };

/** YAML 解析 — js-yaml（2026-10-11 起仓内唯一 YAML 通道;yq 子进程调用面已收敛） */
export const yaml = { load: yamlLoad, loadAll: yamlLoadAll };

/** CSS AST 解析 — css-tree */
export const css = csstree;

/** JS 源码 AST 解析 — meriyah（parse=script, parseModule=ESM） */
export const js = { parse: parseScript, parseModule };

/**
 * meriyah 的**类型命名空间**再导出（消费方以 `meriyah.ESTree.Node` 等类型位置使用）。
 *
 * 为什么在单源入口再导出：消费方（`check-avic-dead-buttons` / `check-avic-native-dialog` /
 * `check-mock-data`）只从本入口取解析器，却直接写 `meriyah.ESTree.*` 类型 ⇒ 各自再直引一次
 * 解析器包会破坏「解析器单源」。类型面再导出后，消费方 `import { js, type meriyah } from '../lib/parsers'`
 * 即可；本项为**类型专用**（`export type`，运行时零副作用）。
 *
 * 未类型化依赖的同族垫片见 `scripts/lib/pg-query-emscripten.d.ts`（该包无 .d.ts）。
 */
export type * as meriyah from "meriyah";

/** css-tree 的节点联合类型再导出（消费方 `walk` 回调需 `CssNode`；同 meriyah 的单源约定）。 */
export type { CssNode } from "css-tree";

// 注：typescript@7（原生编译器）主入口不再提供 TS5 编译器 API（createSourceFile/
// forEachChild/isXxx 谓词）。需要解析 TS/JS 时用 Bun.Transpiler 去类型 + meriyah，
// 或从 'typescript/unstable/*' 新 API 接入；此处不再导出不可用的 ts。

/** CSS 选择器解析 — postcss-selector-parser */
export const cssSelector = parser;

/** 本仓消费的 mdast 节点子集；结构化文档只经下方 markdown seam 抽取。 */
export interface MarkdownNode {
  type: string;
  depth?: number;
  value?: string;
  url?: string;
  children?: MarkdownNode[];
  position?: {
    start?: { offset?: number; line?: number };
    end?: { offset?: number; line?: number };
  };
}

export interface MarkdownTableCell {
  /** 单元格显示文本（链接取 label，不取 url）。 */
  text: string;
  /** 文本/inlineCode 叶值；链接取 url，供精确路径项匹配。 */
  values: string[];
  /** 仅 inlineCode 叶值，供反引号技能名等判据使用。 */
  codeValues: string[];
  /** 单元格起始源行；mdast position 缺失时为 null，由调用方 fail-closed。 */
  line: number | null;
}

export interface MarkdownTableRow {
  header: boolean;
  cells: MarkdownTableCell[];
}

export interface MarkdownTable {
  rows: MarkdownTableRow[];
}

export interface MarkdownSection {
  text: string;
  /** 节原文第一行在原文件中的 1-based 行号（通常为标题所在行）。 */
  startLine: number;
}

function parseMarkdown(doc: string): MarkdownNode {
  return fromMarkdown(doc, {
    extensions: [gfmTable()],
    mdastExtensions: [gfmTableFromMarkdown()],
  }) as unknown as MarkdownNode;
}

function markdownText(node: MarkdownNode): string {
  return node.value ?? (node.children ?? []).map((child) => markdownText(child)).join("");
}

function markdownValues(node: MarkdownNode): string[] {
  if (node.type === "link") return node.url === undefined ? [] : [node.url];
  const own = node.value === undefined ? [] : [node.value];
  return [...own, ...(node.children ?? []).flatMap((child) => markdownValues(child))];
}

function markdownCodeValues(node: MarkdownNode): string[] {
  const own = node.type === "inlineCode" && node.value !== undefined ? [node.value] : [];
  return [...own, ...(node.children ?? []).flatMap((child) => markdownCodeValues(child))];
}

/**
 * Markdown 文档 AST 解析 — mdast（CommonMark + GFM 表格扩展）。
 *
 * 表格属 GFM 扩展（CommonMark 不含），而「按表格抽取」是本仓库规约文档的常规判据
 * （如 REPO_LAYOUT_SPEC 条目表）——扩展集中内置于此，调用方不得各自拼装 parser，
 * 更 MUST NOT 按 `|` 拆行或用正则解析结构化文档（NO_REGEX_FOR_PARSING.md:120）。
 * `section` / `tables` 是门禁共享结构 seam；注释、代码和错误章节不会伪造标题/表格。
 */
export const markdown = {
  fromMarkdown: parseMarkdown,

  /** 精确同名二级标题节；伪标题或 position 缺失返回 null。 */
  section(text: string, heading: string): MarkdownSection | null {
    const children = parseMarkdown(text).children ?? [];
    const title = heading.startsWith("## ") ? heading.slice(3) : heading;
    const start = children.findIndex(
      (node) => node.type === "heading" && node.depth === 2 && markdownText(node).trim() === title,
    );
    if (start === -1) return null;
    const bodyStart = children[start]!.position?.end?.offset;
    const startLine = children[start]!.position?.end?.line;
    if (bodyStart === undefined || startLine === undefined) return null;
    const next = children.slice(start + 1).find(
      (node) => node.type === "heading" && (node.depth ?? 7) <= 2,
    );
    return {
      text: text.slice(bodyStart, next?.position?.start?.offset ?? text.length),
      startLine,
    };
  },

  /** 保留每张 GFM 表的边界、表头身份、单元格叶值与源行，禁止拍平后跨表串读。 */
  tables(text: string): MarkdownTable[] {
    const tables: MarkdownTable[] = [];
    const walk = (node: MarkdownNode): void => {
      if (node.type === "table") {
        const rows = (node.children ?? []).flatMap((row, index) => {
          if (row.type !== "tableRow") return [];
          return [{
            header: index === 0,
            cells: (row.children ?? []).map((cell) => ({
              text: markdownText(cell),
              values: markdownValues(cell),
              codeValues: markdownCodeValues(cell),
              line: cell.position?.start?.line ?? row.position?.start?.line ?? null,
            })),
          }];
        });
        tables.push({ rows });
        return;
      }
      for (const child of node.children ?? []) walk(child);
    };
    walk(parseMarkdown(text));
    return tables;
  },

  /** 普通显示文本；用于 AST heading 等结构节点的等值定位。 */
  text: markdownText,
};

/**
 * TOML 解析 — Bun 内建解析器（`Bun.TOML`）。
 *
 * 面向 Cargo.toml / Cargo.lock 等 TOML 结构化容器；调用方 MUST NOT 用正则或按行拆文本
 * 解析（NO_REGEX_FOR_PARSING.md）——例如从 `Cargo.lock` 取依赖版本、从根 `Cargo.toml`
 * 取 `[workspace.dependencies]` / `[patch.crates-io]` 条目。
 */
export const toml = {
  parse: (doc: string): Record<string, unknown> =>
    Bun.TOML.parse(doc) as Record<string, unknown>,
};

/**
 * PostgreSQL 默认值表达式解析 — 本仓最小实现（**手写词法 + 形态校验**，非正则）。
 *
 * 用途：从列默认值取 `gen_next_uid(<code>)` 的表码（`isahl` 面 id 生成链的唯一入口形态）。
 * 依据：`ALIOTH_ONTOLOGY_SPEC`（id 口径：高 16 位表码 + 低 48 位 `isahl.uid_seq`）与
 * `NO_REGEX_FOR_PARSING.md`（结构化数据 MUST NOT 用正则模拟解析）——故此处实现真正的词法/结构解析，
 * 且**形态不符即返回 null**（调用方据此显式报错，绝不猜）。
 *
 * 接受形态：`gen_next_uid(<int>)` / `gen_next_uid(<int>::bigint)` / `gen_next_uid((<int>)::bigint)`
 * 拒绝形态：拼算式（`gen_next_uid(1) | 5`）、多参、其他函数名、非字面量参数、括号不配 → `null`
 */

export const pgDefault = {
  /** 取 `gen_next_uid(<int>)` 的字面量参数；形态不符返回 null。 */
  genNextUidCode(expr: string): number | null {
    const toks: { k: "ident" | "int" | "punct" | "other"; v: string }[] = [];
    for (let i = 0; i < expr.length;) {
      const c = expr[i]!;
      if (c === " " || c === "\t" || c === "\n" || c === "\r") {
        i++;
        continue;
      }
      if ((c >= "a" && c <= "z") || (c >= "A" && c <= "Z") || c === "_") {
        let j = i + 1;
        while (j < expr.length) {
          const d = expr[j]!;
          if (!(
            (d >= "a" && d <= "z") ||
            (d >= "A" && d <= "Z") ||
            (d >= "0" && d <= "9") ||
            d === "_"
          ))
            break;
          j++;
        }
        toks.push({ k: "ident", v: expr.slice(i, j) });
        i = j;
        continue;
      }
      if (c >= "0" && c <= "9") {
        let j = i + 1;
        while (j < expr.length && expr[j]! >= "0" && expr[j]! <= "9") j++;
        toks.push({ k: "int", v: expr.slice(i, j) });
        i = j;
        continue;
      }
      if (c === "(" || c === ")" || c === ":" || c === ",") {
        toks.push({ k: "punct", v: c });
        i++;
        continue;
      }
      toks.push({ k: "other", v: c });
      i++;
    }

    // 语法：ident "(" [ "(" ] int [ ")" ] [ "::" ident ] ")" EOF
    let p = 0;
    const peek = () => toks[p];
    const eat = (k: string, v?: string): boolean => {
      const t = peek();
      if (!t || t.k !== k || (v !== undefined && t.v !== v)) return false;
      p++;
      return true;
    };
    if (!eat("ident", "gen_next_uid")) return null;
    if (!eat("punct", "(")) return null;
    // 参数：`(<int>)` 或 `<int>`（二选一，不可两段可选——否则会把外层收括号吃掉）
    let num: { k: string; v: string } | undefined;
    if (peek()?.k === "punct" && peek()!.v === "(") {
      p++;
      num = peek();
      if (!num || num.k !== "int") return null;
      p++;
      if (!eat("punct", ")")) return null;
    } else {
      num = peek();
      if (!num || num.k !== "int") return null;
      p++;
    }
    if (peek()?.k === "punct" && peek()!.v === ":") {
      if (!eat("punct", ":") || !eat("punct", ":") || !eat("ident"))
        return null;
    }
    if (!eat("punct", ")")) return null;
    if (p !== toks.length) return null; // 尾随记号（如 `| 5`）= 非本形态
    const n = Number(num.v);
    return Number.isSafeInteger(n) && n >= 0 ? n : null;
  },
};
