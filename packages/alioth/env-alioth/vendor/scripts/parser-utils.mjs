#!/usr/bin/env bun
/**
 * ═══════════════════════════════════════════════════════════════════════════════
 * parser-utils.mjs — 结构化格式解析的 **CLI 入口**(_run_parser 面唯一)
 * ═══════════════════════════════════════════════════════════════════════════════
 *
 * ⚠️  HARD RULE ⚠️
 * 项目规约 docs/specs/NO_REGEX_FOR_PARSING.md 禁止用正则模拟解析器。
 *
 *
 * 处理任何结构化数据（CSS / HTML / JS / JSX / JSON / SQL / YAML / URL）时：
 *   1. 先查下面的命令列表——大概率已有对应命令。
 *   2. 如果没有，扩展本文件加入它（用对应的标准解析器：cheerio/css-tree/meriyah/pglast）。
 *   3. 业务脚本中只能通过 _run_parser('命令', 文件路径) 调用本入口。
 *
 * 禁止在业务脚本(.agents/skills/scripts/*.py, scripts/*.py 等)中
 * 直接 import re + re.search/findall/finditer 解析 CSS/HTML/JS/JSON/SQL。
 * 违反 = 回滚。
 *
 * Uses: 经 scripts/lib/parsers.ts 共享门面(import 面单一实现;本文件是其 CLI 投影,
 *       两面同源——2026-10-11 前两文件各自直引解析库且互称「唯一入口」)
 * ═══════════════════════════════════════════════════════════════════════════════
 *
 * Usage:
 *   bun run scripts/parser-utils.mjs <command> <file> [options]
 *
 * Commands:
 *   extract-babel-scripts  <file>                     — Extract <script type="text/babel"> block contents
 *   extract-styles         <file>                     — Extract <style> block contents
 *   extract-area-a         <file>                     — Extract content between edit area A markers
 *   extract-area-icons     <file>                     — Extract const ICONS = {...} JS code
 *   find-registrations     <file>                     — Find window.aliothBlockComponents['xxx'] = {...}
 *   find-functions         <file>                     — Find function/const arrow declarations in babel scripts
 *   find-nav-configs       <file>                     — Find nav config arrays (navGroups, navTop, navItems, etc)
 *   find-mock-data         <file>                     — Find const/let mock* = [...] declarations
 *   find-drawer-fields     <file>                     — Find const drawerFields = {...}
 *   parse-css              <file>                     — Parse <style> blocks with css-tree, return declarations
 *   parse-css-rules        <file>                     — Parse <style> blocks with css-tree, return rules w/selectors
 *   check-svg-icon         <file>                     — Check SvgIcon function signature supports dual mode
 *   has-boot-skeleton      <file>                     — Check if boot-skeleton exists
 *   count-elements         <file> <selector>          — Count elements matching CSS selector
 *   find-css-selectors     <file> <selector-substr>   — Find CSS rules matching a selector substring (css-tree)
 *   find-css-vars          <file> [var-name]           — Find all var(--X) references in CSS text (css-tree)
 *   extract-form-fields    <file>                     — Extract labels+controls from HTML forms (cheerio)
 *   extract-tsx-fields     <file> [--locales <dir>]       — Extract labels+controls from TSX/JSX source (meriyah)；
 *                                                          --locales 解析 <label>{t('key')}</label>（zh-CN.json → en.json）
 *   extract-all-scripts    <file>                     — Extract ALL <script> block contents (cheerio)
 *   check-inline-scripts   <file>                     — 校验内联 classic <script>（无 src；无 type 或 text/javascript）的 JS 语法（cheerio + esbuild）
 *   extract-all-refs      <file>                     — Extract ALL [src] and [href] values from HTML (cheerio)
 *   find-t-usage           <file>                     — Analyze JS/TS for t() function usage (meriyah)
 *   find-js-var            <file> <var-name>           — Find JS variable/const declaration (meriyah)
 *   find-funcs-in-text     <file> [name-pattern]      — Find function defs from source text (meriyah)
 *   extract-ts-exports     <file>                     — Extract TS export declarations (meriyah)
 *   find-page-roots        <file> [--component <Name>] — 页面返回 JSX 根节点 + import 映射 + 对象字面量引用（内容根契约门禁基座，meriyah）
 *   find-one-screen-facts  <file> [--component <Name>] — 页面根 + 全部 JSX 元素的滚动属主/页面 chrome/溢出类事实（一屏化静态门禁基座，meriyah）
 *   find-classname-literals <file>                    — 定位 className/cn() 类字符串字面量(meriyah,只读;改写方按 value 游标定位自行拼接)
 *   parse-css-file         <file.css>                 — Parse a plain .css file (css-tree) → rules[{selector, declarations}]
 *   fix-css-vars-text      <text>                     — Fix bare var(--X), hsl(var(--color-X)) in CSS text
 *   find-root-vars        <file>                     — Find all :root CSS variable declarations (css-tree)
 *
 * Input: file path. Output: JSON to stdout. Exit code: 0 = success.
 */
import { existsSync, readFileSync } from 'fs';
import { join, resolve } from 'path';
import * as esbuild from 'esbuild';
// 解析单源(2026-10-11 双入口合并):cheerio/css-tree/meriyah 的解析入口经
// scripts/lib/parsers.ts 共享门面(import 面唯一实现);本文件 = 其 CLI 面。
import { html, css, js } from './lib/parsers.ts';
import { argv, exit } from 'process';

// Safe JSON: strip control characters (except \n, \t) from strings before serialization
function safeStringify(val) {
  return JSON.stringify(val, (key, v) => {
    if (typeof v === 'string') {
      return v.replace(/[\x00-\x08\x0B\x0C\x0E-\x1F]/g, '');
    }
    return v;
  });
}

// ── HTML helpers (cheerio) ──

function loadHTML(file) {
  const text = readFileSync(file, 'utf-8');
  return { $: html.load(text), html: text };
}

function extractBabelScripts(file) {
  const { $ } = loadHTML(file);
  const results = [];
  $('script[type="text/babel"]').each((i, el) => {
    results.push($(el).text() || '');
  });
  return results;
}

function extractStyles(file) {
  const { $ } = loadHTML(file);
  const results = [];
  $('style').each((i, el) => {
    results.push($(el).text() || '');
  });
  return results;
}

function extractStylesWithLines(file) {
  const raw = readFileSync(file, 'utf-8');
  const results = [];
  let pos = 0;
  const openTag = '<style';
  const closeTag = '</style>';
  while (true) {
    const oi = raw.indexOf(openTag, pos);
    if (oi < 0) break;
    const gt = raw.indexOf('>', oi);
    if (gt < 0) break;
    const ci = raw.indexOf(closeTag, gt);
    if (ci < 0) break;
    const line = raw.substring(0, oi).split('\n').length;
    results.push({ content: raw.substring(gt + 1, ci), line });
    pos = ci + closeTag.length;
  }
  return results;
}

function extractAreaA(file) {
  const raw = readFileSync(file, 'utf-8');
  const aStart = '⭐ 编辑区域 A：Scene 组件注册';
  const aEnd = '⭐ 编辑区域 B：Shell 配置 + 渲染';
  const sIdx = raw.indexOf(aStart);
  if (sIdx < 0) return { error: 'Area A start marker not found' };
  const eIdx = raw.indexOf(aEnd, sIdx);
  if (eIdx < 0) return { error: 'Area A end marker not found' };
  const closeEnd = raw.indexOf('-->', sIdx);
  if (closeEnd < 0) return { error: 'Area A start comment not closed' };
  const content = raw.substring(closeEnd + 3, eIdx).trim();
  return { content };
}

function extractAreaIcons(file) {
  const raw = readFileSync(file, 'utf-8');
  const iconStart = '1. SVG 图标池';
  const scriptTag = '<script type="text/babel">';
  const sIdx = raw.indexOf(iconStart);
  if (sIdx < 0) return { error: 'Icon section not found' };
  const closeEnd = raw.indexOf('-->', sIdx);
  if (closeEnd < 0) return { error: 'Icon comment not closed' };
  const afterComment = raw.substring(closeEnd + 3);
  const scriptIdx = afterComment.indexOf(scriptTag);
  if (scriptIdx < 0) return { error: 'No script block after icon section' };
  const scriptEnd = afterComment.indexOf('</script>', scriptIdx);
  if (scriptEnd < 0) return { error: 'Script block not closed' };
  const jsCode = afterComment.substring(scriptIdx + scriptTag.length, scriptEnd).trim();
  return { content: jsCode };
}

// ── Meriyah AST walk helper ──

function walkAST(node, visit) {
  if (!node || typeof node !== 'object') return;
  visit(node);
  for (const key of Object.keys(node)) {
    if (key === 'parent') continue;
    const val = node[key];
    if (Array.isArray(val)) {
      for (const item of val) {
        if (item && typeof item === 'object' && item.type) walkAST(item, visit);
      }
    } else if (val && typeof val === 'object' && val.type) {
      walkAST(val, visit);
    }
  }
}

// ── AST-based JS analyzers (was regex) ──

function findRegistrations(file) {
  const blocks = extractBabelScripts(file);
  const results = [];
  for (const code of blocks) {
    try {
      const ast = js.parse(code, { jsx: true });
      walkAST(ast, (node) => {
        if (
          node.type === 'ExpressionStatement' &&
          node.expression?.type === 'AssignmentExpression'
        ) {
          const lhs = node.expression.left;
          if (
            lhs.type === 'MemberExpression' &&
            lhs.object?.type === 'MemberExpression' &&
            lhs.object.object?.type === 'Identifier' &&
            lhs.object.object.name === 'window' &&
            lhs.object.property?.type === 'Identifier' &&
            lhs.object.property.name === 'aliothBlockComponents'
          ) {
            const prop = lhs.property;
            let blockId = '';
            if (prop.type === 'Literal' || prop.type === 'StringLiteral')
              blockId = String(prop.value);
            const rhs = node.expression.right;
            results.push({ blockId, code: code.substring(rhs.start, rhs.end) });
          }
        }
      });
    } catch (_) {}
  }
  return results;
}

function findFunctions(file) {
  const blocks = extractBabelScripts(file);
  const funcs = [];
  for (const code of blocks) {
    try {
      const ast = js.parse(code, { jsx: true });
      walkAST(ast, (node) => {
        if (node.type === 'FunctionDeclaration' && node.id) funcs.push(node.id.name);
        if (node.type === 'VariableDeclaration') {
          for (const decl of node.declarations || []) {
            if (
              decl.id?.type === 'Identifier' &&
              decl.init &&
              (decl.init.type === 'ArrowFunctionExpression' ||
                decl.init.type === 'FunctionExpression')
            ) {
              funcs.push(decl.id.name);
            }
          }
        }
      });
    } catch (_) {}
  }
  return funcs;
}

function findNavConfigs(file) {
  const blocks = extractBabelScripts(file);
  const configs = [];
  const navNames = [
    'navConfig',
    'navGroups',
    'navTop',
    'navBottom',
    'navItems',
    'navEntries',
    'NAV_GROUPS',
  ];
  for (const code of blocks) {
    try {
      const ast = js.parse(code, { jsx: true });
      walkAST(ast, (node) => {
        if (node.type === 'VariableDeclaration') {
          for (const decl of node.declarations || []) {
            if (
              decl.id?.type === 'Identifier' &&
              navNames.includes(decl.id.name) &&
              decl.init?.type === 'ArrayExpression'
            ) {
              configs.push({
                name: decl.id.name,
                code: code.substring(decl.init.start, decl.init.end),
              });
            }
          }
        }
      });
    } catch (_) {}
  }
  return configs;
}

function findMockData(file) {
  const blocks = extractBabelScripts(file);
  const mocks = [];
  for (const code of blocks) {
    try {
      const ast = js.parse(code, { jsx: true });
      walkAST(ast, (node) => {
        if (node.type === 'VariableDeclaration') {
          for (const decl of node.declarations || []) {
            if (
              decl.id?.type === 'Identifier' &&
              decl.id.name.startsWith('mock') &&
              decl.init?.type === 'ArrayExpression'
            ) {
              mocks.push({
                name: decl.id.name,
                code: code.substring(decl.init.start, decl.init.end),
              });
            }
          }
        }
      });
    } catch (_) {}
  }
  return mocks;
}

function findDrawerFields(file) {
  const blocks = extractBabelScripts(file);
  const drawers = [];
  for (const code of blocks) {
    try {
      const ast = js.parse(code, { jsx: true });
      walkAST(ast, (node) => {
        if (node.type === 'VariableDeclaration') {
          for (const decl of node.declarations || []) {
            if (
              decl.id?.type === 'Identifier' &&
              decl.id.name === 'drawerFields' &&
              decl.init?.type === 'ObjectExpression'
            ) {
              drawers.push(code.substring(decl.init.start, decl.init.end));
            }
          }
        }
      });
    } catch (_) {}
  }
  return drawers;
}

function checkSvgIcon(file) {
  const blocks = extractBabelScripts(file);
  let hasSvgIcon = false;
  let hasDualMode = false;
  for (const code of blocks) {
    try {
      const ast = js.parse(code, { jsx: true });
      walkAST(ast, (node) => {
        if (node.type === 'FunctionDeclaration' && node.id?.name === 'SvgIcon') hasSvgIcon = true;
      });
    } catch (_) {}
    if (code.includes("icon.startsWith('<svg") || code.includes('icon.startsWith("<svg')) {
      hasDualMode = true;
    }
  }
  return { exists: hasSvgIcon, dualMode: hasDualMode };
}

// ── CSS helpers (css-tree) ──

function parseCSSBlocks(file) {
  const styleContents = extractStyles(file);
  const results = [];
  for (const cssText of styleContents) {
    try {
      const ast = css.parse(cssText);
      const decls = [];
      css.walk(ast, function (node) {
        if (node.type === 'Declaration') {
          decls.push({
            property: node.property,
            value: css.generate(node.value),
            important: node.important || false,
          });
        }
      });
      results.push({ declarations: decls });
    } catch (e) {
      results.push({ error: e.message, css: cssText.substring(0, 200) });
    }
  }
  return results;
}

function parseCSSRules(file) {
  const styleContents = extractStyles(file);
  const results = [];
  for (const cssText of styleContents) {
    try {
      const ast = css.parse(cssText);
      const rules = [];
      css.walk(ast, {
        visit: 'Rule',
        enter(node) {
          const selector = css.generate(node.prelude);
          const decls = [];
          css.walk(node.block, {
            visit: 'Declaration',
            enter(decl) {
              decls.push({
                property: decl.property,
                value: css.generate(decl.value),
                important: !!decl.important,
              });
            },
          });
          rules.push({ selector, declarations: decls });
        },
      });
      results.push({ rules });
    } catch (e) {
      results.push({ error: e.message, css: cssText.substring(0, 200) });
    }
  }
  return results;
}

/** Find all :root variable declarations from HTML <style> blocks using css-tree */
function findRootVars(file) {
  const styleContents = extractStyles(file);
  const vars = [];
  for (const styleCss of styleContents) {
    try {
      const ast = css.parse(styleCss);
      css.walk(ast, {
        visit: 'Rule',
        enter(node) {
          const selector = css.generate(node.prelude);
          if (selector === ':root') {
            css.walk(node.block, {
              visit: 'Declaration',
              enter(decl) {
                if (decl.property.startsWith('--')) {
                  vars.push({ property: decl.property, value: css.generate(decl.value) });
                }
              },
            });
          }
        },
      });
    } catch (_) {}
  }
  return vars;
}

// ── HTML helpers (cheerio) ──

function hasBootSkeleton(file) {
  const raw = readFileSync(file, 'utf-8');
  const { $ } = loadHTML(file);
  const hasClassBootSkel = raw.includes('.boot-skeleton{') || raw.includes('.boot-skeleton {');
  const hasClassBootLoader = raw.includes('.boot-loader{') || raw.includes('.boot-loader {');
  return {
    hasId: $('#boot-skeleton').length > 0,
    hasClass: hasClassBootSkel,
    hasLoader: hasClassBootLoader,
  };
}

function countElements(file, selector) {
  const { $ } = loadHTML(file);
  return $(selector).length;
}

// ── Read source: file path or stdin via '-' ──

function readSource(source) {
  if (source === '-') {
    return readFileSync(0, 'utf-8');
  }
  return readFileSync(source, 'utf-8');
}

// ── New AST-based commands for downstream script fixes ──

/** Extract form fields from HTML using cheerio */
function extractFormFields(file) {
  let $;
  if (file === '-') {
    $ = html.load(readSource('-'));
  } else {
    const { $: loaded } = loadHTML(file);
    $ = loaded;
  }
  const fields = [];
  $('label').each((i, el) => {
    const $el = $(el);
    const labelClasses = ($el.attr('class') || '').split(' ');
    const required = labelClasses.includes('required');
    const rawLabel = $el.text().trim();
    let control = '';
    let nameHint = '';
    const nextEl = $el.next();
    const childInput = $el.find('input, textarea, select').first();
    if (childInput.length) {
      const tag = childInput.get(0).tagName.toLowerCase();
      control = tag;
      nameHint = childInput.attr('placeholder') || childInput.attr('value') || '';
    } else if (nextEl.length) {
      const tag = nextEl.get(0).tagName.toLowerCase();
      if (['input', 'textarea', 'select'].includes(tag)) {
        control = tag;
        nameHint = nextEl.attr('placeholder') || nextEl.attr('value') || '';
      }
    }
    fields.push({ label: rawLabel, control, nameHint, required });
  });
  return fields;
}

/** Extract form fields from TSX/JSX using meriyah */
/** i18n 标签解析缓存：locales 目录 → 字典（zh-CN 优先，回退 en）。 */
const LOCALE_DICT_CACHE = new Map();

/** 按点分键取值：扁平点分键（`{"a.b.c": "文案"}`）优先，回退嵌套对象（`{a:{b:{c:"文案"}}}`）。
 *  兼容两种布局（当前各 ns 均为扁平），非字符串一律返回空串。 */
function lookupLocaleKey(dict, key) {
  if (!dict || typeof dict !== 'object') return '';
  const flat = dict[key];
  if (typeof flat === 'string') return flat;
  let cur = dict;
  for (const part of String(key).split('.')) {
    if (!cur || typeof cur !== 'object' || !(part in cur)) return '';
    cur = cur[part];
  }
  return typeof cur === 'string' ? cur : '';
}

/** 解析 <label>{t('key')}</label> 的文案：前端规约禁止硬编码文案，静态 JSXText 恒为空，
 *  不解析 key 会让所有合规实现单元被判为「0 个字段」。 */
function resolveLocaleKey(localesDir, key) {
  if (!localesDir || !key) return '';
  if (!LOCALE_DICT_CACHE.has(localesDir)) {
    let dict = null;
    for (const name of ['zh-CN.json', 'en.json']) {
      const candidate = join(localesDir, name);
      if (!existsSync(candidate)) continue;
      try {
        dict = JSON.parse(readFileSync(candidate, 'utf8'));
      } catch {
        dict = null;
      }
      if (dict) break;
    }
    LOCALE_DICT_CACHE.set(localesDir, dict);
  }
  const dict = LOCALE_DICT_CACHE.get(localesDir);
  return dict ? lookupLocaleKey(dict, key) : '';
}

/** 控件 JSX 标签（小写比较，兼容 Input/Select/Textarea 组件式写法）。 */
const CONTROL_TAGS = ['input', 'textarea', 'select'];

function jsxTagName(node) {
  const name = node?.openingElement?.name;
  return name?.type === 'JSXIdentifier' ? name.name : '';
}

/** 取 JSX 属性字面量值（`a="x"` / `a={'x'}`）；属性不存在返回 null。 */
function jsxAttr(node, attrName) {
  for (const attr of node?.openingElement?.attributes || []) {
    if (attr.type !== 'JSXAttribute' || attr.name?.type !== 'JSXIdentifier') continue;
    if (attr.name.name !== attrName) continue;
    if (attr.value?.type === 'Literal') return String(attr.value.value);
    const expr = attr.value?.expression;
    if (attr.value?.type === 'JSXExpressionContainer' && expr?.type === 'Literal')
      return String(expr.value);
    return '';
  }
  return null;
}

/** 收集顶层简单字符串常量（`const PK = 'outgo-wz.financeApply'`）——模板字面量 i18n 键回填。 */
function collectStringConsts(ast) {
  const consts = new Map();
  for (const stmt of ast?.body || []) {
    if (stmt.type !== 'VariableDeclaration') continue;
    for (const decl of stmt.declarations || []) {
      if (
        decl.id?.type === 'Identifier' &&
        decl.init?.type === 'Literal' &&
        typeof decl.init.value === 'string'
      ) {
        consts.set(decl.id.name, decl.init.value);
      }
    }
  }
  return consts;
}

/** i18n 调用键：字符串字面量直取；模板字面量（`` `${PK}.field.x` ``）经已知顶层常量拼接，不可静态求值返回空。 */
function i18nKeyOf(arg, consts) {
  if (!arg) return '';
  if (arg.type === 'Literal' && typeof arg.value === 'string') return arg.value;
  if (arg.type === 'TemplateLiteral') {
    let out = '';
    const quasis = arg.quasis || [];
    const exprs = arg.expressions || [];
    for (let i = 0; i < quasis.length; i += 1) {
      out += quasis[i]?.value?.cooked ?? '';
      const expr = exprs[i];
      if (!expr) continue;
      if (expr.type === 'Identifier' && consts.has(expr.name)) out += consts.get(expr.name);
      else return '';
    }
    return out;
  }
  return '';
}

/** `t('key')` / `i18n.t('key')` / `translate('key')` → 键。 */
function i18nCallKey(node, consts) {
  if (node?.type !== 'CallExpression') return '';
  const callee = node.callee;
  const name =
    callee?.type === 'Identifier'
      ? callee.name
      : callee?.type === 'MemberExpression'
        ? callee.property?.name
        : '';
  if (name !== 't' && name !== 'translate') return '';
  return i18nKeyOf(node.arguments?.[0], consts);
}

/** <label> 文案/键：按文档序取子树上首个「实质」文本（跳过 `*` 等必填记号）或 i18n 键。
 *  `span.field-lbl` 包裹、`t(\`${PK}.field.x\`)` 模板键等真实写法都要走到。 */
function scanLabelContent(nodes, consts, acc) {
  for (const node of nodes || []) {
    if (acc.done) return;
    if (node.type === 'JSXText') {
      const text = String(node.value).replace(/\s+/g, ' ').trim();
      if (text && !/^[*·•]+$/.test(text)) {
        acc.text = text;
        acc.done = true;
      }
      continue;
    }
    if (node.type === 'JSXExpressionContainer') {
      const key = i18nCallKey(node.expression, consts);
      if (key) {
        acc.key = key;
        acc.done = true;
      }
      continue;
    }
    if (node.type === 'JSXElement') scanLabelContent(node.children, consts, acc);
  }
}

/** required：label 自身/子树内元素 className 含 required，或子树带 `*` 记号。 */
function hasRequiredMarker(el) {
  let marked = `${jsxAttr(el, 'className') ?? jsxAttr(el, 'class') ?? ''}`.includes('required');
  const walk = (nodes) => {
    for (const node of nodes || []) {
      if (node.type === 'JSXElement') {
        const cls = `${jsxAttr(node, 'className') ?? jsxAttr(node, 'class') ?? ''}`;
        if (cls.includes('required')) marked = true;
        walk(node.children);
      } else if (node.type === 'JSXText' && String(node.value).includes('*')) {
        marked = true;
      }
    }
  };
  walk(el.children);
  return marked;
}

/** label 子树内的直接控件（`<label>…<select>…</select></label>`）。 */
function findInnerControl(labelNode) {
  for (const child of labelNode.children || []) {
    if (child.type !== 'JSXElement') continue;
    const tag = jsxTagName(child).toLowerCase();
    if (CONTROL_TAGS.includes(tag))
      return { control: tag, placeholder: jsxAttr(child, 'placeholder') ?? '' };
  }
  return null;
}

/** TS/TSX 去类型、保留 JSX 结构：meriyah 解析不了 `import type` / 类型注解，
 *  直接喂 .tsx 会静默解析失败（→ 前端字段恒为空）。esbuild `jsx: 'preserve'` 只去类型不动 JSX。
 *  纯 JS/JSX 输入时去类型是恒等变换。 */
function stripTypesPreserveJsx(source) {
  return esbuild.transformSync(source, { loader: 'tsx', jsx: 'preserve' }).code;
}

/** 解析 JSX 源码 AST：module goal 优先（`import` 需要），回退 script goal。 */
function parseJsxAst(source) {
  try {
    return js.parseModule(source, { jsx: true, loc: true });
  } catch (_) {
    return js.parse(source, { jsx: true, loc: true });
  }
}

function extractTsxFields(file, localesDir = null) {
  const raw = readSource(file);
  const fields = [];
  try {
    const ast = parseJsxAst(stripTypesPreserveJsx(raw));
    const consts = collectStringConsts(ast);
    // 控件索引：`<input id>` 常写在 label 之外（`<label htmlFor="x">…</label><input id="x">`）
    const controlsById = new Map();
    walkAST(ast, (node) => {
      if (node.type !== 'JSXElement') return;
      const tag = jsxTagName(node).toLowerCase();
      if (!CONTROL_TAGS.includes(tag)) return;
      const id = jsxAttr(node, 'id');
      if (id)
        controlsById.set(id, { control: tag, placeholder: jsxAttr(node, 'placeholder') ?? '' });
    });
    walkAST(ast, (node) => {
      if (node.type !== 'JSXElement' || jsxTagName(node) !== 'label') return;
      const acc = { text: '', key: '', done: false };
      scanLabelContent(node.children, consts, acc);
      const labelKey = acc.key;
      const labelText = acc.text || resolveLocaleKey(localesDir, labelKey);
      const associatedId = jsxAttr(node, 'htmlFor') ?? jsxAttr(node, 'for') ?? '';
      const picked =
        findInnerControl(node) ?? (associatedId ? controlsById.get(associatedId) : null) ?? null;
      fields.push({
        label: labelText,
        ...(labelKey ? { labelKey } : {}),
        control: picked?.control ?? '',
        nameHint: picked?.placeholder ?? '',
        required: hasRequiredMarker(node),
      });
    });
  } catch (_) {}
  return fields;
}

/** Extract ALL <script> blocks from HTML using cheerio (not just babel) */
function extractAllScripts(file) {
  const text = readSource(file);
  const $ = html.load(text);
  const scripts = [];
  $('script').each((i, el) => {
    scripts.push($(el).text() || '');
  });
  return scripts;
}

/** 校验内联 classic <script>（无 src；无 type 或 type=text/javascript）的 JS 语法（cheerio 抽取 + esbuild 解析）。
 *  只报语法错误（errors），不报 warnings；非 classic 脚本（module / json / 模板 / 外链）不在检查面。 */
function checkInlineScripts(file) {
  const { $ } = loadHTML(file);
  const blocks = [];
  $('script').each((i, el) => {
    const $el = $(el);
    if ($el.attr('src')) return;
    const type = ($el.attr('type') ?? '').trim().toLowerCase();
    if (type && type !== 'text/javascript') return;
    const code = $el.text() || '';
    if (!code.trim()) return;
    blocks.push(code);
  });
  const errors = [];
  blocks.forEach((code, index) => {
    let found = [];
    try {
      found = esbuild.transformSync(code, { loader: 'js' }).errors ?? [];
    } catch (e) {
      found =
        Array.isArray(e?.errors) && e.errors.length > 0
          ? e.errors
          : [{ text: String(e?.message ?? e), location: null }];
    }
    for (const err of found) {
      errors.push({
        scriptIndex: index,
        text: err.text,
        line: err.location?.line ?? null,
        column: err.location?.column ?? null,
      });
    }
  });
  return { scripts: blocks.length, errors };
}

/** Extract ALL [src] and [href] attribute values from HTML using cheerio (not regex) */
function extractAllRefs(file) {
  const text = readSource(file);
  const $ = html.load(text);
  const refs = [];
  $('[src]').each((i, el) => {
    const val = $(el).attr('src');
    if (val) refs.push({ attr: 'src', value: val, tag: el.name });
  });
  $('[href]').each((i, el) => {
    const val = $(el).attr('href');
    if (val) refs.push({ attr: 'href', value: val, tag: el.name });
  });
  return refs;
}
/** Extract JS object keys/props from JS source text using meriyah */
function extractJsKeys(sourceText) {
  const objKeys = new Set();
  const propAccess = new Set();
  const columnsKeys = new Set();
  const formFields = new Set();
  const NOISE = new Set([
    'map',
    'filter',
    'reduce',
    'forEach',
    'find',
    'some',
    'every',
    'includes',
    'indexOf',
    'length',
    'toString',
    'valueOf',
    'keys',
    'values',
    'entries',
    'concat',
    'slice',
    'splice',
    'join',
    'split',
    'trim',
    'replace',
    'match',
    'search',
    'charAt',
    'charCodeAt',
    'toUpperCase',
    'toLowerCase',
    'push',
    'pop',
    'shift',
    'unshift',
    'sort',
    'reverse',
    'then',
    'catch',
    'finally',
    'bind',
    'call',
    'apply',
    'preventDefault',
    'stopPropagation',
    'addEventListener',
    'removeEventListener',
    'classList',
    'style',
    'dataset',
    'currentTarget',
    'target',
    'children',
    'parentElement',
    'className',
    'id',
    'type',
    'value',
    'checked',
    'disabled',
    'selected',
    'placeholder',
    'title',
    'alt',
    'src',
    'href',
    'rel',
    'download',
    'key',
    'ref',
  ]);
  try {
    const ast = js.parse(sourceText, { jsx: true });
    walkAST(ast, (node) => {
      // Object property keys in object literals
      if (node.type === 'Property' && node.key) {
        if (node.key.type === 'Identifier' && !NOISE.has(node.key.name)) objKeys.add(node.key.name);
        else if (node.key.type === 'Literal' && typeof node.key.value === 'string')
          objKeys.add(node.key.value);
      }
      // Property access: expr.prop
      if (
        node.type === 'MemberExpression' &&
        !node.computed &&
        node.property?.type === 'Identifier'
      ) {
        if (!NOISE.has(node.property.name)) propAccess.add(node.property.name);
      }
      // JSX attributes: key/value patterns for columns
      if (node.type === 'JSXAttribute' && node.name?.type === 'JSXIdentifier') {
        const attrName = node.name.name;
        if (
          ['key', 'dataIndex', 'field', 'accessor', 'property'].includes(attrName) &&
          node.value?.type === 'Literal'
        ) {
          columnsKeys.add(String(node.value.value));
        }
        if (
          ['formField', 'fieldName', 'inputName'].includes(attrName) &&
          node.value?.type === 'Literal'
        ) {
          formFields.add(String(node.value.value));
        }
      }
    });
  } catch (_) {}
  return {
    objKeys: [...objKeys].sort(),
    propAccess: [...propAccess].sort(),
    columnsKeys: [...columnsKeys].sort(),
    formFields: [...formFields].sort(),
  };
}

/** Find CSS selectors matching a substring pattern using css-tree */
function findCssSelectors(file, selectorSubstr) {
  const source = readSource(file);
  const results = [];
  try {
    const ast = css.parse(source);
    css.walk(ast, {
      visit: 'Rule',
      enter(node) {
        const selector = css.generate(node.prelude);
        const line = source.substring(0, node.prelude.start).split('\n').length;
        if (selector.includes(selectorSubstr)) {
          const decls = {};
          css.walk(node.block, {
            visit: 'Declaration',
            enter(decl) {
              decls[decl.property] = css.generate(decl.value);
            },
          });
          results.push({ selector, line, declarations: decls });
        }
      },
    });
  } catch (e) {
    return { error: e.message, results: [] };
  }
  return { results };
}

/** Find all var(--X) references in CSS text using css-tree, with line numbers */
function findCssVars(file, varName) {
  const source = readSource(file);
  const results = [];
  try {
    const ast = css.parse(source, { positions: true });
    css.walk(ast, (node) => {
      if (node.type === 'Function' && node.name === 'var') {
        const firstArg = node.children.first;
        if (firstArg && firstArg.type === 'Identifier') {
          const name = firstArg.name;
          if (!varName || name === varName || name.startsWith(varName)) {
            const line = source.substring(0, node.loc.startOffset).split('\n').length;
            results.push({ var: name, line, full: css.generate(node) });
          }
        }
      }
    });
  } catch (_) {}
  return results;
}

/**
 * Fix CSS variable wrapping issues in text:
 * 1. bare var(--non-color-X) → hsl(var(--non-color-X))
 * 2. hsl(var(--color-X)) → var(--color-X)
 * 3. var(---X)/var(----X) → var(--X)
 */
function fixCssVarsText(css) {
  let result = css;
  // Protect already-correct hsl(var(--))
  result = result.replace(/hsl\(var\(--/g, 'HSL_PROTECTED(--');
  // Bare var(--non-color-X) → hsl(var(--non-color-X))
  result = result.replace(/\bvar\(--(?!color)([a-z][a-z0-9-]*)\)/g, 'hsl(var(--$1))');
  // Restore protected
  result = result.replace(/HSL_PROTECTED\(--/g, 'hsl(var(--');
  // hsl(var(--color-X)) → var(--color-X)
  result = result.replace(/hsl\(var\(--color/g, 'VAR_COLOR(--color');
  result = result.replace(/VAR_COLOR\(--color([a-z0-9-]+)\)\)/g, 'var(--color$1)');
  // Triple/quadruple dash fix
  result = result.replace(/var\(----([a-z0-9-]+)\)/g, 'var(--$1)');
  result = result.replace(/var\(---([a-z0-9-]+)\)/g, 'var(--$1)');
  return result;
}

/** Parse a CSS value (e.g. hsl component) using css-tree */
function parseCssValue(valueStr) {
  try {
    const ast = css.parse(valueStr, { context: 'value' });
    const result = {};
    css.walk(ast, (node) => {
      if (node.type === 'Function') {
        result.function = node.name;
        result.args = css.generate(node);
      }
      if (node.type === 'Number' || node.type === 'Dimension') {
        if (!result.numbers) result.numbers = [];
        result.numbers.push(
          node.type === 'Number' ? node.value : { value: node.value, unit: node.unit },
        );
      }
    });
    return result;
  } catch (e) {
    return { error: e.message };
  }
}

/** Analyze JS/TS source for t() function usage patterns using meriyah */
function findTUsage(file) {
  const source = readSource(file);
  const result = {
    hasUseT: source.includes('useT()'),
    hasTParam: false,
    hasDynamicT: false,
  };
  try {
    const ast = js.parse(source, { jsx: true, loc: true });
    walkAST(ast, (node) => {
      if (
        (node.type === 'FunctionDeclaration' ||
          node.type === 'ArrowFunctionExpression' ||
          node.type === 'FunctionExpression') &&
        node.params
      ) {
        for (const param of node.params) {
          if (param.type === 'Identifier' && param.name === 't') result.hasTParam = true;
        }
      }
      if (
        node.type === 'CallExpression' &&
        node.callee?.type === 'Identifier' &&
        node.callee.name === 't'
      ) {
        const arg = node.arguments[0];
        if (
          arg &&
          arg.type !== 'Literal' &&
          arg.type !== 'StringLiteral' &&
          arg.type !== 'TemplateLiteral'
        ) {
          result.hasDynamicT = true;
        }
      }
    });
  } catch (_) {}
  return result;
}

/** Find JS variable/const declaration by name using meriyah */
function findJsVar(file, varName) {
  const source = readSource(file);
  const results = [];
  try {
    const ast = js.parse(source, { jsx: true });
    walkAST(ast, (node) => {
      if (node.type === 'VariableDeclaration') {
        for (const decl of node.declarations || []) {
          if (decl.id?.type === 'Identifier' && decl.id.name === varName && decl.init) {
            results.push({
              name: varName,
              initType: decl.init.type,
              start: decl.init.start,
              end: decl.init.end,
            });
          }
        }
      }
    });
  } catch (_) {}
  return results;
}

/** Find function definitions from source text using meriyah */
function findFuncsInText(sourceText, namePattern) {
  const funcs = [];
  const regex = namePattern ? new RegExp(namePattern) : null;
  try {
    const ast = js.parse(sourceText, { jsx: true });
    walkAST(ast, (node) => {
      if (node.type === 'FunctionDeclaration' && node.id) {
        if (!regex || regex.test(node.id.name)) funcs.push(node.id.name);
      }
      if (node.type === 'VariableDeclaration') {
        for (const decl of node.declarations || []) {
          if (
            decl.id?.type === 'Identifier' &&
            decl.init &&
            (decl.init.type === 'ArrowFunctionExpression' ||
              decl.init.type === 'FunctionExpression')
          ) {
            if (!regex || regex.test(decl.id.name)) funcs.push(decl.id.name);
          }
        }
      }
    });
  } catch (_) {}
  return funcs;
}

/** Extract TS export declarations using meriyah */
function extractTsExports(file) {
  const source = readSource(file);
  const exports = [];
  try {
    const ast = js.parseModule(source, { jsx: true });
    walkAST(ast, (node) => {
      if (node.type === 'ExportNamedDeclaration' && node.specifiers) {
        for (const spec of node.specifiers) {
          const name = spec.local?.name || spec.exported?.name || '';
          if (name) {
            exports.push({
              local: spec.local?.name || '',
              exported: spec.exported?.name || spec.local?.name || '',
              source: node.source?.value || '',
            });
          }
        }
      }
      if (node.type === 'ExportAllDeclaration' && node.exported) {
        exports.push({
          local: '*',
          exported: node.exported.name,
          source: node.source?.value || '',
        });
      }
    });
  } catch (_) {}
  return exports;
}

// ── JS helpers ──

function findBalanced(str, start, open, close) {
  let depth = 1,
    i = start + 1;
  let inSingle = false,
    inDouble = false,
    inTmpl = false,
    inRegex = false;
  while (i < str.length && depth > 0) {
    const c = str[i],
      pc = i > 0 ? str[i - 1] : '';
    if (inSingle) {
      if (c === "'" && pc !== '\\') inSingle = false;
    } else if (inDouble) {
      if (c === '"' && pc !== '\\') inDouble = false;
    } else if (inTmpl) {
      if (c === '`' && pc !== '\\') inTmpl = false;
    } else if (inRegex) {
      if (c === '/' && pc !== '\\') inRegex = false;
    } else {
      if (c === "'" && pc !== '\\') inSingle = true;
      else if (c === '"' && pc !== '\\') inDouble = true;
      else if (c === '`' && pc !== '\\') inTmpl = true;
      else if (c === '/' && pc !== '\\' && /[(\[{=!:&|,;]/.test(pc)) inRegex = true;
      else if (c === open) depth++;
      else if (c === close) depth--;
    }
    i++;
  }
  return depth === 0 ? i - 1 : -1;
}

// ── 内容根契约门禁基座：页面返回 JSX 根节点发现（meriyah）──
//
// 用途：判定「模块页面的返回 JSX 根节点是否携带唯一内容根类（平台 `.page`）」
// 与「App.tsx 的 blockComponents / pageRoutes 引用哪些页面组件」（断言集合 = 声明源，
// 不是 pages/ 目录全量——目录里混有抽屉，抽屉根是遮罩层，不应带 page）。
//
// 断言集合的解析链：App.tsx 的 blockComponents/pageRoutes 值 → import 映射 → 目标文件
// → 该组件的返回根节点（含早期 return 分支）→ className token。取声明源而非目录全量扫描：
// pages/ 目录内的抽屉等非页面组件不在声明引用链上，天然不进入断言集合。

/** 遍历 AST 子节点（跳过 parent/loc/range 元数据键）。 */
function eachChildNode(node, cb) {
  for (const key of Object.keys(node)) {
    if (key === 'parent' || key === 'loc' || key === 'range' || key === 'start' || key === 'end')
      continue;
    const val = node[key];
    if (Array.isArray(val)) {
      for (const item of val) if (item && typeof item === 'object' && item.type) cb(item);
    } else if (val && typeof val === 'object' && val.type) {
      cb(val);
    }
  }
}

function isFunctionNode(n) {
  return (
    !!n &&
    (n.type === 'FunctionDeclaration' ||
      n.type === 'FunctionExpression' ||
      n.type === 'ArrowFunctionExpression')
  );
}

/** 以 className 字面量为锚点在**原始源文本**里定位行号。
 *  AST 来自 esbuild 去类型后的代码（meriyah 解析不了 TS），其 loc 行号与源文件**不一致**，
 *  故行号一律用本函数回原文件反查；表达式形式的 className 取不到时返回 null。
 *  `fromIndex` 支持同一字面量出现多次时按顺序递增定位（早返回与主 return 同款 class 的场景）。 */
function findSourceLine(source, literal, fromIndex = 0) {
  if (!source) return null;
  for (const needle of [`className="${literal}"`, `className='${literal}'`]) {
    const idx = source.indexOf(needle, fromIndex);
    if (idx >= 0) return { line: source.slice(0, idx).split('\n').length, index: idx };
  }
  return null;
}

/** className 表达式 → token 数组；不可静态求值返回 null（调用方按「无法判定」处理）。 */
function classNameTokens(node, consts, depth = 0) {
  if (!node || depth > 6) return null;
  switch (node.type) {
    case 'Literal':
      return typeof node.value === 'string' ? node.value.split(/\s+/).filter(Boolean) : [];
    case 'TemplateLiteral': {
      if ((node.expressions || []).length > 0) return null;
      return (node.quasis || [])
        .map((q) => q.value?.cooked ?? q.value?.raw ?? '')
        .join('')
        .split(/\s+/)
        .filter(Boolean);
    }
    case 'Identifier':
      return consts.has(node.name)
        ? String(consts.get(node.name)).split(/\s+/).filter(Boolean)
        : null;
    case 'CallExpression':
    case 'ArrayExpression': {
      const list = node.type === 'CallExpression' ? node.arguments || [] : node.elements || [];
      const out = [];
      for (const item of list) {
        const t = classNameTokens(item, consts, depth + 1);
        if (t) out.push(...t);
      }
      return out;
    }
    case 'ConditionalExpression':
    case 'LogicalExpression':
    case 'BinaryExpression': {
      const pairs =
        node.type === 'ConditionalExpression'
          ? [node.consequent, node.alternate]
          : [node.left, node.right];
      const out = [];
      let complete = true;
      for (const p of pairs) {
        const t = classNameTokens(p, consts, depth + 1);
        if (t === null) complete = false;
        else out.push(...t);
      }
      return complete ? out : null;
    }
    default:
      return null;
  }
}

function jsxClassNameRaw(el, consts) {
  for (const attr of el?.openingElement?.attributes || []) {
    if (attr.type !== 'JSXAttribute' || attr.name?.type !== 'JSXIdentifier') continue;
    if (attr.name.name !== 'className') continue;
    if (attr.value?.type === 'Literal')
      return { tokens: String(attr.value.value).split(/\s+/).filter(Boolean), resolvable: true };
    if (attr.value?.type === 'JSXExpressionContainer') {
      const tokens = classNameTokens(attr.value.expression, consts);
      return { tokens, resolvable: tokens !== null };
    }
    return { tokens: [], resolvable: true };
  }
  return null; // 无 className 属性
}

/** 把一个 return / JSX 表达式节点展开为 JSX 根元素集合（条件分支、Fragment、局部 JSX 常量）。 */
function expandJsxRoots(node, localJsx, out, depth = 0) {
  if (!node || depth > 8) return;
  switch (node.type) {
    case 'JSXElement':
      out.push(node);
      break;
    case 'JSXFragment':
      for (const child of node.children || []) if (child.type === 'JSXElement') out.push(child);
      break;
    case 'ConditionalExpression':
      expandJsxRoots(node.consequent, localJsx, out, depth + 1);
      expandJsxRoots(node.alternate, localJsx, out, depth + 1);
      break;
    case 'LogicalExpression':
      expandJsxRoots(node.left, localJsx, out, depth + 1);
      expandJsxRoots(node.right, localJsx, out, depth + 1);
      break;
    case 'Identifier':
      if (localJsx.has(node.name))
        expandJsxRoots(localJsx.get(node.name), localJsx, out, depth + 1);
      break;
    case 'CallExpression':
      for (const arg of node.arguments || []) expandJsxRoots(arg, localJsx, out, depth + 1);
      break;
    default:
      break;
  }
}

/** 组件体内的返回根 + 引用的 JSX 标签（下钻 Routes 包装用）。不下钻嵌套函数体。
 *  seeds = 函数节点的 body/params；非函数节点（如 JSX 常量）直接作为唯一种子。 */
function collectComponentShape(fnNode, fileConsts, originalSource = '') {
  const seeds = [];
  if (isFunctionNode(fnNode)) {
    if (fnNode.body) seeds.push(fnNode.body);
    for (const p of fnNode.params || []) seeds.push(p);
  } else if (fnNode) {
    seeds.push(fnNode);
  }

  const localJsx = new Map(); // 组件内 `const x = <jsx/>`
  const localStrings = new Map(); // 组件内 `const x = 'a b'`
  const returns = [];
  const jsxTags = new Set();

  const walk = (node) => {
    if (!node || typeof node !== 'object') return;
    if (node.type === 'VariableDeclarator' && node.id?.type === 'Identifier' && node.init) {
      const init = node.init;
      if (
        init.type === 'JSXElement' ||
        init.type === 'JSXFragment' ||
        init.type === 'ConditionalExpression'
      ) {
        localJsx.set(node.id.name, init);
      } else if (init.type === 'Literal' && typeof init.value === 'string') {
        localStrings.set(node.id.name, init.value);
      }
    }
    if (node.type === 'JSXElement') {
      const tag = jsxTagName(node);
      if (tag) jsxTags.add(tag);
    }
    if (node.type === 'ReturnStatement') {
      returns.push(node.argument);
      return; // 返回语句内部不再找返回
    }
    eachChildNode(node, (child) => {
      if (isFunctionNode(child)) return; // 嵌套函数体（内部组件）不下钻
      walk(child);
    });
  };
  for (const seed of seeds) walk(seed);

  const consts = new Map([...(fileConsts || new Map()), ...localStrings]);
  const expanded = [];
  for (const r of returns) expandJsxRoots(r, localJsx, expanded);
  const seen = new Set();
  const roots = [];
  const searchCursor = new Map(); // 同一 className 字面量多次出现 → 逐次向后定位
  for (const el of expanded) {
    if (seen.has(el)) continue;
    seen.add(el);
    const cls = jsxClassNameRaw(el, consts);
    const literal = cls && cls.resolvable && cls.tokens.length > 0 ? cls.tokens.join(' ') : null;
    const hit = literal
      ? findSourceLine(originalSource, literal, searchCursor.get(literal) ?? 0)
      : null;
    if (hit) searchCursor.set(literal, hit.index + 1);
    roots.push({
      tag: jsxTagName(el),
      // 行号取**原始源文本**（AST 来自去类型后的代码，行号会漂移）：
      // 以 className 字面量为锚点在原文件里定位；表达式形式取不到时为 null。
      line: hit?.line ?? null,
      hasClassName: cls !== null,
      classNameResolvable: cls ? cls.resolvable : true,
      classNameRaw: literal,
      tokens: cls?.tokens ?? [],
    });
  }
  const refs = [...jsxTags].filter((t) => /^[A-Z]/.test(t));
  return { roots, tags: [...jsxTags], refs };
}

/** 对象字面量 / 数组字面量的值引用（Identifier / JSX 标签含嵌套 / 包装调用参数）。 */
function literalRefs(node, out) {
  if (!node) return;
  switch (node.type) {
    case 'Identifier':
      out.add(node.name);
      break;
    case 'JSXElement': {
      // `element={<X view="create" />}`：连同属性内的 JSX 一起收（Route 包装的下钻）
      walkAST(node, (n) => {
        if (n.type !== 'JSXElement') return;
        const tag = jsxTagName(n);
        if (tag) out.add(tag);
      });
      break;
    }
    case 'CallExpression':
      for (const arg of node.arguments || []) literalRefs(arg, out);
      break;
    case 'ArrayExpression':
      for (const el of node.elements || []) literalRefs(el, out);
      break;
    case 'ObjectExpression':
      for (const p of node.properties || []) literalRefs(p.value, out);
      break;
    case 'ConditionalExpression':
      literalRefs(node.consequent, out);
      literalRefs(node.alternate, out);
      break;
    default:
      break;
  }
}

function findPageRoots(file, componentFilter = null) {
  const raw = readSource(file);
  const ast = parseJsxAst(stripTypesPreserveJsx(raw));
  const fileConsts = collectStringConsts(ast);

  // import 映射：本地标识符 → { source, imported }
  const imports = [];
  for (const stmt of ast.body || []) {
    if (stmt.type !== 'ImportDeclaration') continue;
    const source = String(stmt.source?.value ?? '');
    for (const spec of stmt.specifiers || []) {
      imports.push({
        local: spec.local?.name ?? '',
        source,
        imported:
          spec.type === 'ImportDefaultSpecifier'
            ? 'default'
            : spec.type === 'ImportSpecifier'
              ? (spec.imported?.name ?? spec.imported?.value ?? '')
              : '*',
      });
    }
  }

  const components = [];
  const objectRefs = [];

  const recordDeclarator = (name, init) => {
    if (!name || !init) return;
    if (isFunctionNode(init)) {
      if (!componentFilter || name === componentFilter) {
        const shape = collectComponentShape(init, fileConsts, raw);
        components.push({ name, roots: shape.roots, refs: shape.refs });
      }
      return;
    }
    if (init.type !== 'ObjectExpression' && init.type !== 'ArrayExpression') return;
    const entries =
      init.type === 'ObjectExpression'
        ? (init.properties || []).map((p) => ({
            key: p.key ? String(p.key.name ?? p.key.value ?? '') : null,
            value: p.value,
          }))
        : (init.elements || []).map((value) => ({ key: null, value }));
    for (const entry of entries) {
      const refs = new Set();
      literalRefs(entry.value, refs);
      objectRefs.push({ var: name, key: entry.key, refs: [...refs].filter(Boolean) });
    }
  };

  for (const stmt of ast.body || []) {
    const decl =
      stmt.type === 'ExportNamedDeclaration' || stmt.type === 'ExportDefaultDeclaration'
        ? stmt.declaration
        : stmt;
    if (!decl) continue;
    if (decl.type === 'FunctionDeclaration') {
      const name = decl.id?.name ?? (stmt.type === 'ExportDefaultDeclaration' ? 'default' : null);
      if (name && (!componentFilter || name === componentFilter)) {
        components.push({ name, ...collectComponentShape(decl, fileConsts, raw) });
      }
      continue;
    }
    if (decl.type === 'VariableDeclaration') {
      for (const d of decl.declarations || []) {
        if (d.id?.type !== 'Identifier') continue;
        recordDeclarator(d.id.name, d.init);
      }
    }
  }
  return { file, imports, components, objectRefs };
}

/** 一屏化静态质检 facts：页面根 + 全部 JSX 元素的 className/滚动属主/chrome 事实。
 *  与 `find-page-roots` 共享同一组件根口径（`components` 字段原样透传）。 */
function findOneScreenFacts(file, componentFilter = null) {
  const raw = readSource(file);
  const ast = parseJsxAst(stripTypesPreserveJsx(raw));
  const fileConsts = collectStringConsts(ast);
  const base = findPageRoots(file, componentFilter);
  const elements = [];
  let ownerCursor = 0;
  const classCursor = new Map();

  const subtreeHasChrome = (node) => {
    let found = false;
    const visit = (n) => {
      if (found || !n || typeof n !== 'object') return;
      if (n.type === 'JSXElement') {
        const tag = jsxTagName(n).toLowerCase();
        if (tag === 'h1' || tag === 'header') {
          found = true;
          return;
        }
        const cls = jsxClassNameRaw(n, fileConsts);
        if (
          cls &&
          cls.resolvable &&
          (cls.tokens.includes('page-header') ||
            cls.tokens.includes('page-title'))
        ) {
          found = true;
          return;
        }
      }
      for (const key of Object.keys(n)) {
        if (key === 'parent') continue;
        const val = n[key];
        if (Array.isArray(val)) {
          for (const it of val) if (it && typeof it === 'object') visit(it);
        } else if (val && typeof val === 'object' && val.type) {
          visit(val);
        }
      }
    };
    for (const kid of node.children || []) visit(kid);
    return found;
  };

  // DataTable 族自带内部滚动体（[data-table-scroll] / data-scroll-owner="data"）；
  // 调用方外层包裹层若同时带 .data-table 却缺 flex 列/overflow-hidden，会抢走滚动属主（DS-11/OS7）。
  const DATATABLE_COMPONENT_TAGS = new Set([
    'DataTable',
    'InlineEditTable',
    'DataSurface',
    'ListSurface',
  ]);
  const subtreeHasDataTableComponent = (node) => {
    let found = false;
    const visit = (n) => {
      if (found || !n || typeof n !== 'object') return;
      if (n.type === 'JSXElement' && DATATABLE_COMPONENT_TAGS.has(jsxTagName(n))) {
        found = true;
        return;
      }
      for (const key of Object.keys(n)) {
        if (key === 'parent') continue;
        const val = n[key];
        if (Array.isArray(val)) {
          for (const it of val) if (it && typeof it === 'object') visit(it);
        } else if (val && typeof val === 'object' && val.type) {
          visit(val);
        }
      }
    };
    for (const kid of node.children || []) visit(kid);
    return found;
  };

  const walk = (node, ancestors) => {
    if (!node || typeof node !== 'object') return;
    if (node.type === 'JSXElement') {
      const cls = jsxClassNameRaw(node, fileConsts);
      const tokens = cls && cls.resolvable ? cls.tokens : [];
      let owner = null;
      for (const attr of node.openingElement?.attributes || []) {
        if (attr.type !== 'JSXAttribute') continue;
        if ((attr.name?.name ?? '') !== 'data-scroll-owner') continue;
        const idx = raw.indexOf('data-scroll-owner', ownerCursor);
        let line = node.loc?.start?.line ?? null;
        if (idx >= 0) {
          ownerCursor = idx + 'data-scroll-owner'.length;
          line = raw.slice(0, idx).split('\n').length;
        }
        const value = attr.value;
        if (value === null) {
          owner = { valueKind: 'boolean', value: null, line };
        } else if (
          value.type === 'StringLiteral' ||
          value.type === 'Literal'
        ) {
          owner = { valueKind: 'string', value: String(value.value ?? ''), line };
        } else if (
          value.type === 'JSXExpressionContainer' &&
          value.expression &&
          (value.expression.type === 'StringLiteral' ||
            value.expression.type === 'Literal') &&
          typeof value.expression.value === 'string'
        ) {
          owner = { valueKind: 'string', value: value.expression.value, line };
        } else {
          owner = { valueKind: 'expression', value: null, line };
        }
      }
      const literal = tokens.length > 0 ? tokens.join(' ') : null;
      let line = owner?.line ?? null;
      if (line === null && literal) {
        const hit = findSourceLine(raw, literal, classCursor.get(literal) ?? 0);
        if (hit) {
          classCursor.set(literal, hit.index + 1);
          line = hit.line;
        }
      }
      if (line === null) line = node.loc?.start?.line ?? null;
      elements.push({
        tag: jsxTagName(node),
        line,
        classNameRaw: cls && cls.resolvable ? literal : null,
        classNameResolvable: cls ? cls.resolvable : true,
        tokens,
        insideMain: ancestors.includes('main'),
        hasPageChromeDescendant: subtreeHasChrome(node),
        hasDataTableComponentDescendant: subtreeHasDataTableComponent(node),
        scrollOwner: owner,
      });
      ancestors = [...ancestors, jsxTagName(node).toLowerCase()];
    }
    for (const key of Object.keys(node)) {
      if (key === 'parent') continue;
      const val = node[key];
      if (Array.isArray(val)) {
        for (const it of val) if (it && typeof it === 'object') walk(it, ancestors);
      } else if (val && typeof val === 'object' && val.type) {
        walk(val, ancestors);
      }
    }
  };
  walk(ast, []);
  return { ...base, elements };
}

/** 全文件 JSX 元素扫描：按 className token 过滤（原型内容视口等**嵌套**元素判定用——
 *  返回根节点不足以覆盖壳内的滚动视口）。 */
function findJsxElements(file, tokenFilter = null) {
  const raw = readSource(file);
  const ast = parseJsxAst(stripTypesPreserveJsx(raw));
  const fileConsts = collectStringConsts(ast);
  const elements = [];
  const cursor = new Map();
  walkAST(ast, (node) => {
    if (node.type !== 'JSXElement') return;
    const cls = jsxClassNameRaw(node, fileConsts);
    if (cls === null || !cls.resolvable) return;
    if (tokenFilter && !cls.tokens.includes(tokenFilter)) return;
    const literal = cls.tokens.length > 0 ? cls.tokens.join(' ') : null;
    const hit = literal ? findSourceLine(raw, literal, cursor.get(literal) ?? 0) : null;
    if (hit) cursor.set(literal, hit.index + 1);
    elements.push({
      tag: jsxTagName(node),
      line: hit?.line ?? null,
      classNameRaw: literal,
      tokens: cls.tokens,
    });
  });
  return { file, elements };
}

/** 定位类名字符串字面量(JSX className 属性 + cn/clsx/cva/twMerge 参数),只读不改写。
 *  类型剥离会使 AST 偏移失效,故只输出 value+line+context;改写方须按 value 在原文中游标定位后拼接。
 *  context: 'jsx-attr'(className 属性内) | 'class-fn'(cn/clsx/cva/twMerge 调用内) | 'other' */
function findClassnameLiterals(file) {
  const raw = readSource(file);
  const ast = parseJsxAst(stripTypesPreserveJsx(raw));
  const CLASS_FNS = new Set(['cn', 'clsx', 'cva', 'twMerge']);
  const literals = [];
  const walk = (node, ctx) => {
    if (!node || typeof node !== 'object') return;
    let nextCtx = ctx;
    if (node.type === 'JSXAttribute' && node.name?.name === 'className') nextCtx = 'jsx-attr';
    else if (node.type === 'CallExpression') {
      const name = node.callee?.type === 'Identifier' ? node.callee.name : null;
      if (name && CLASS_FNS.has(name)) nextCtx = 'class-fn';
      else if (ctx !== 'jsx-attr') nextCtx = 'other';
    }
    if ((node.type === 'StringLiteral' || node.type === 'Literal') && typeof node.value === 'string') {
      literals.push({ line: node.loc?.start?.line ?? null, value: node.value, context: ctx });
    }
    for (const key of Object.keys(node)) {
      if (key === 'parent') continue;
      const val = node[key];
      if (Array.isArray(val)) {
        for (const it of val) if (it && typeof it === 'object' && it.type) walk(it, nextCtx);
      } else if (val && typeof val === 'object' && val.type) {
        walk(val, nextCtx);
      }
    }
  };
  walk(ast, 'other');
  return { file, literals };
}

/** Parse a plain .css file with css-tree → rules[{selector, declarations}] */
function parseCssFile(file) {
  const src = readSource(file);
  // positions: true —— 否则 css-tree 不挂 loc，行号恒为 null（门禁报告要能定位）
  const ast = css.parse(src, { positions: true });
  const rules = [];
  css.walk(ast, {
    visit: 'Rule',
    enter(node) {
      const declarations = [];
      css.walk(node.block, {
        visit: 'Declaration',
        enter(decl) {
          declarations.push({
            property: decl.property,
            value: css.generate(decl.value),
            important: !!decl.important,
            line: decl.loc?.start?.line ?? null,
          });
        },
      });
      rules.push({
        selector: css.generate(node.prelude),
        // 结构化判定「选择器恰为单个类选择器」（`.ct-app` → 'ct-app'）——调用方据此对页面根类做判据，
        // 不经正则匹配选择器文本（NO_REGEX_FOR_PARSING）。
        singleClass: singleClassSelector(node.prelude),
        declarations,
        line: node.loc?.start?.line ?? null,
      });
    },
  });
  return { rules };
}

/** 选择器恰为单个类选择器时返回类名（`.foo` → 'foo'），否则 null。
 *  css-tree AST 中 `.foo` 即 `ClassSelector` 节点（`name` 为字符串），不是 `TypeSelector` 的子节点。 */
function singleClassSelector(prelude) {
  if (!prelude || prelude.type !== 'SelectorList' || (prelude.children?.size ?? 0) !== 1) return null;
  const selector = prelude.children.first;
  if (!selector || selector.type !== 'Selector' || (selector.children?.size ?? 0) !== 1) return null;
  const first = selector.children.first;
  if (!first || first.type !== 'ClassSelector' || typeof first.name !== 'string') return null;
  return first.name;
}

// ── Main dispatcher ──

function main() {
  const args = argv.slice(2);
  // 可选 --locales <dir>：extract-tsx-fields 用它解析 <label>{t('key')}</label>
  const localesFlagIdx = args.indexOf('--locales');
  const localesDir =
    localesFlagIdx >= 0 && args[localesFlagIdx + 1]
      ? resolve(process.cwd(), args[localesFlagIdx + 1])
      : null;
  // 可选 --component <Name>：find-page-roots 只解析指定组件（默认全文件）
  const componentFlagIdx = args.indexOf('--component');
  const componentFlag = componentFlagIdx >= 0 ? (args[componentFlagIdx + 1] ?? null) : null;
  // 可选 --token <class>：find-jsx-elements 只返回 className 含该 token 的元素
  const tokenFlagIdx = args.indexOf('--token');
  const tokenFlag = tokenFlagIdx >= 0 ? (args[tokenFlagIdx + 1] ?? null) : null;
  const consumed = new Set();
  for (const idx of [localesFlagIdx, componentFlagIdx, tokenFlagIdx]) {
    if (idx < 0) continue;
    consumed.add(idx);
    consumed.add(idx + 1);
  }
  const positional = args.filter((_, i) => !consumed.has(i));
  if (positional.length < 1) {
    console.error('Usage: parser-utils.mjs <command> <file> [options]');
    console.error('See source for full command list.');
    exit(1);
  }
  const cmd = positional[0];
  const file = positional[1] === '-' ? '-' : resolve(process.cwd(), positional[1]);
  let result;

  try {
    switch (cmd) {
      case 'extract-babel-scripts':
        result = extractBabelScripts(file);
        break;
      case 'extract-styles':
        result = extractStyles(file);
        break;
      case 'extract-styles-with-lines':
        result = extractStylesWithLines(file);
        break;
      case 'extract-area-a':
        result = extractAreaA(file);
        break;
      case 'extract-area-icons':
        result = extractAreaIcons(file);
        break;
      case 'extract-form-fields':
        result = extractFormFields(file);
        break;
      case 'extract-tsx-fields':
        result = extractTsxFields(file, localesDir);
        break;
      case 'extract-all-scripts':
        result = extractAllScripts(file);
        break;
      case 'check-inline-scripts':
        result = checkInlineScripts(file);
        break;
      case 'extract-all-refs':
        result = extractAllRefs(file);
        break;
      case 'extract-js-keys':
        result = extractJsKeys(readSource(file));
        break;
      case 'extract-ts-exports':
        result = extractTsExports(file);
        break;
      case 'find-page-roots':
        result = findPageRoots(file, componentFlag);
        break;
      case 'find-one-screen-facts':
        result = findOneScreenFacts(file, componentFlag);
        break;
      case 'find-jsx-elements':
        result = findJsxElements(file, tokenFlag);
        break;
      case 'parse-css-file':
        result = parseCssFile(file);
        break;
      case 'find-registrations':
        result = findRegistrations(file);
        break;
      case 'find-functions':
        result = findFunctions(file);
        break;
      case 'find-nav-configs':
        result = findNavConfigs(file);
        break;
      case 'find-mock-data':
        result = findMockData(file);
        break;
      case 'find-drawer-fields':
        result = findDrawerFields(file);
        break;
      case 'find-css-selectors':
        result = findCssSelectors(file, args[2]);
        break;
      case 'find-css-vars':
        result = findCssVars(file, args[2] || '');
        break;
      case 'find-t-usage':
        result = findTUsage(file);
        break;
      case 'find-js-var':
        result = findJsVar(file, args[2]);
        break;
      case 'find-funcs-in-text':
        result = findFuncsInText(readSource(file), args[2] || '');
        break;
      case 'parse-css':
        result = parseCSSBlocks(file);
        break;
      case 'parse-css-rules':
        result = parseCSSRules(file);
        break;
      case 'find-root-vars':
        result = findRootVars(file);
        break;
      case 'parse-css-value':
        result = parseCssValue(args[1]);
        break;
      case 'check-svg-icon':
        result = checkSvgIcon(file);
        break;
      case 'has-boot-skeleton':
        result = hasBootSkeleton(file);
        break;
      case 'count-elements':
        result = { count: countElements(file, args[2]) };
        break;
      case 'fix-css-vars-text':
        result = { result: fixCssVarsText(readSource(file)) };
        break;
      case 'find-classname-literals':
        result = findClassnameLiterals(file);
        break;
      default:
        console.error(`Unknown command: ${cmd}`);
        exit(1);
    }
    console.log(safeStringify(result));
  } catch (e) {
    console.error(`Error: ${e.message}`);
    exit(1);
  }
}

main();
