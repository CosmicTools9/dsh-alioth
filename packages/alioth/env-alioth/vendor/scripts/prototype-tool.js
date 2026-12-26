#!/usr/bin/env bun
import { readFileSync, writeFileSync, existsSync, mkdirSync, renameSync, statSync, readdirSync, openSync, closeSync, writeSync, unlinkSync } from 'fs';
import { join, resolve, dirname, relative, sep, isAbsolute } from 'path';
import { argv, exit } from 'process';
import { createHash } from 'node:crypto';
import { createRequire } from 'module';
import { globSync } from 'fs';
import { execSync } from 'child_process';
import { js } from './lib/parsers.ts';
import { readJsonBigIntSafe, writeJsonBigIntSafe } from './lib/json-bigint-safe.ts';
import { feedbackOptionsSource } from './lib/feedback-overlay-snippet.ts';
import { resolveDesignTarget, loadHostProfiles } from './lib/design-target.ts';
const _require = createRequire(import.meta.url);

/* ───────────────────────────────────────────
   大整数（id）安全 JSON 读写

   Alioth 维度行 id 为 17 位（>2^53），`JSON.parse→stringify` 往返会静默舍入
   （ID_JSON_PRECISION 类缺陷；production-order 块评审 P1 即此）。读写一律走这两个
   choke point——禁止绕过它们直接 JSON.parse / JSON.stringify 读写
   block.json / module.json / app.json（哨兵全局唯一，写盘路径与读取路径不同名也可还原）。
   ─────────────────────────────────────────── */
/** 读 JSON（大整数以哨兵保护） */
function readJson(path) {
  return readJsonBigIntSafe(path);
}
/** 写 JSON（2 空格缩进 + 尾换行，与既有写法一致；自动还原大整数） */
function writeJson(path, value) {
  writeJsonBigIntSafe(path, value);
}

/* ───────────────────────────────────────────
   Parser-based extraction helpers
   Replace regex-based structural parsing with proper AST/parser tools.
   Requires: css-tree, cheerio, acorn (installed in pnpm workspace)
   ─────────────────────────────────────────── */

function postAuditHtml(filePath) {
  // Post-hoc CSS framework audit + prototype-reference evaluator for generated prototype HTML
  try {
    var r = execSync('bun scripts/check/audit-css-framework.mjs ' + JSON.stringify(filePath), {
      encoding: 'utf-8',
      timeout: 15000,
    });
    if (r.indexOf('错误:') >= 0 && r.indexOf('错误: 0') < 0) {
      console.warn('\n⚠️ CSS 框架审计未通过。请修复后重新构建。');
    }
  } catch (e) {
    // Non-blocking: pre-commit .husky 门禁会在提交时捕获
  }
  try {
    var er = execSync(
      'bun scripts/eval/evaluate-prototype-reference.ts ' + JSON.stringify(filePath),
      {
        encoding: 'utf-8',
        timeout: 30000,
      },
    );
    console.log('\n' + er);
  } catch (e) {
    // Evaluator output already printed; keep build non-blocking here
    console.warn(
      '\n⚠️ 静态评分未通过。运行 `bun scripts/prototype-tool.js eval ' + filePath + '` 查看详情。',
    );
  }
}

var acorn = _require('acorn');

/** Strip import-style React destructuring assignments.
 *  Removes: var { x, y } = React; / const { x, y } = React;
 *  Also removes: var h = React.createElement; / const SvgIcon = window.SvgIcon;
 */
function stripReactImport(code) {
  var ast;
  try {
    ast = acorn.parse(code, { ecmaVersion: 'latest', sourceType: 'module' });
  } catch (e) {
    return code;
  }
  var removes = [];
  ast.body.forEach(function (node) {
    if (node.type === 'VariableDeclaration' && node.declarations && node.declarations[0]) {
      var d = node.declarations[0];
      if (d.init && d.init.type === 'Identifier' && d.init.name === 'React') removes.push(node);
      if (
        d.init &&
        d.init.type === 'MemberExpression' &&
        d.init.object &&
        d.init.object.name === 'React'
      )
        removes.push(node);
      if (
        d.init &&
        d.init.type === 'MemberExpression' &&
        d.init.object &&
        d.init.object.name === 'window'
      )
        removes.push(node);
    }
  });
  removes.sort(function (a, b) {
    return b.start - a.start;
  });
  removes.forEach(function (n) {
    code = code.substring(0, n.start) + code.substring(n.end);
  });
  return code;
}

/** Convert h( call expressions to React.createElement(. */
function convertHCalls(code) {
  var ast;
  try {
    ast = acorn.parse(code, { ecmaVersion: 'latest', sourceType: 'module' });
  } catch (e) {
    return code;
  }
  var targets = [];
  (function walk(node) {
    if (!node || typeof node !== 'object') return;
    if (Array.isArray(node)) {
      node.forEach(walk);
      return;
    }
    if (
      node.type === 'CallExpression' &&
      node.callee &&
      node.callee.type === 'Identifier' &&
      node.callee.name === 'h'
    )
      targets.push(node.callee);
    for (var k in node) if (k !== 'parent') walk(node[k]);
  })(ast);
  if (!targets.length) return code;
  targets.sort(function (a, b) {
    return b.start - a.start;
  });
  targets.forEach(function (n) {
    code = code.substring(0, n.start) + 'React.createElement' + code.substring(n.end);
  });
  return code;
}

/** Normalize ICONS.Xxx -> window.ICONS.xxx (lowercase first letter). */
function normalizeICONS(code) {
  var ast;
  try {
    ast = acorn.parse(code, { ecmaVersion: 'latest', sourceType: 'module' });
  } catch (e) {
    return code;
  }
  var targets = [];
  (function walk(node) {
    if (!node || typeof node !== 'object') return;
    if (Array.isArray(node)) {
      node.forEach(walk);
      return;
    }
    if (
      node.type === 'MemberExpression' &&
      node.object &&
      node.object.type === 'Identifier' &&
      node.object.name === 'ICONS' &&
      node.property &&
      node.property.type === 'Identifier'
    )
      targets.push(node);
    for (var k in node) if (k !== 'parent') walk(node[k]);
  })(ast);
  if (!targets.length) return code;
  targets.sort(function (a, b) {
    return b.property.start - a.property.start;
  });
  targets.forEach(function (n) {
    var name = code.substring(n.property.start, n.property.end);
    var lower = name.charAt(0).toLowerCase() + name.slice(1);
    code =
      code.substring(0, n.object.start) + 'window.ICONS.' + lower + code.substring(n.property.end);
  });
  return code;
}

/** Strip T_ICONS block: const T_ICONS = {...}; ... window.ICONS = T_ICONS; */
function stripTIconBlocks(code) {
  var ast;
  try {
    ast = acorn.parse(code, { ecmaVersion: 'latest', sourceType: 'module' });
  } catch (e) {
    return code;
  }
  var removes = [];
  for (var i = 0; i < ast.body.length; i++) {
    var node = ast.body[i];
    if (
      node.type === 'VariableDeclaration' &&
      node.declarations[0] &&
      node.declarations[0].id &&
      node.declarations[0].id.type === 'Identifier' &&
      node.declarations[0].id.name === 'T_ICONS'
    )
      removes.push(node);
    if (
      node.type === 'ExpressionStatement' &&
      node.expression.type === 'AssignmentExpression' &&
      node.expression.left.type === 'MemberExpression' &&
      node.expression.left.object.type === 'Identifier' &&
      node.expression.left.object.name === 'window' &&
      node.expression.left.property.type === 'Identifier' &&
      node.expression.left.property.name === 'ICONS'
    )
      removes.push(node);
  }
  removes.sort(function (a, b) {
    return b.start - a.start;
  });
  removes.forEach(function (n) {
    code = code.substring(0, n.start) + code.substring(n.end);
  });
  return code;
}

/** Resolve t('key') calls to actual string values at build time.
 *  Uses acorn to find t() call expressions, looks up keys in i18nDict,
 *  and replaces them with string literals.
 *  @param {string} code - JS/TS source code with t() calls
 *  @param {Object} i18nDict - dict with key→value mapping (e.g. {'key.name': '中文'})
 *  @returns {string} code with t() calls resolved
 */
function resolveI18nCalls(code, i18nDict) {
  if (!i18nDict || Object.keys(i18nDict).length === 0) return code;
  var ast;
  try {
    ast = acorn.parse(code, { ecmaVersion: 'latest', sourceType: 'module' });
  } catch (e) {
    return code;
  }
  var targets = [];
  (function walk(node) {
    if (!node || typeof node !== 'object') return;
    if (Array.isArray(node)) {
      node.forEach(walk);
      return;
    }
    if (
      node.type === 'CallExpression' &&
      node.callee &&
      node.callee.type === 'Identifier' &&
      node.callee.name === 't' &&
      node.arguments &&
      node.arguments.length >= 1 &&
      node.arguments[0].type === 'Literal' &&
      typeof node.arguments[0].value === 'string'
    ) {
      var key = node.arguments[0].value;
      if (i18nDict[key] !== undefined) {
        // Replace the entire CallExpression with the resolved string
        targets.push({ start: node.start, end: node.end, value: i18nDict[key] });
      }
    }
    for (var k in node) if (k !== 'parent') walk(node[k]);
  })(ast);
  if (!targets.length) return code;
  // Sort descending by start position
  targets.sort(function (a, b) {
    return b.start - a.start;
  });
  targets.forEach(function (t) {
    // Escape special characters for JS string literal
    var escaped = t.value
      .replace(/\\/g, '\\\\')
      .replace(/'/g, "\\'")
      .replace(/\n/g, '\\n')
      .replace(/\r/g, '\\r');
    code = code.substring(0, t.start) + "'" + escaped + "'" + code.substring(t.end);
  });
  return code;
}

/** Fix dangerouslySetInnerHTML references from window.ICONS.xxx to window.ICONS_SVG.xxx.
 *  The icon pool exposes raw SVG path data in window.ICONS (for SvgIcon component)
 *  and full SVG markup in window.ICONS_SVG (for dangerouslySetInnerHTML).
 *  Scene code using window.ICONS inside dangerouslySetInnerHTML needs the full SVG.
 */
function fixSVGRefs(code) {
  var ast;
  try {
    ast = acorn.parse(code, { ecmaVersion: 'latest', sourceType: 'module' });
  } catch (e) {
    return code;
  }
  var targets = [];
  (function walk(node) {
    if (!node || typeof node !== 'object') return;
    if (Array.isArray(node)) {
      node.forEach(walk);
      return;
    }
    // Look for Property nodes where key is 'dangerouslySetInnerHTML'
    if (
      node.type === 'Property' &&
      node.key &&
      node.key.type === 'Identifier' &&
      node.key.name === 'dangerouslySetInnerHTML' &&
      node.value &&
      node.value.type === 'ObjectExpression'
    ) {
      node.value.properties.forEach(function (prop) {
        if (
          prop.key &&
          prop.key.type === 'Identifier' &&
          prop.key.name === '__html' &&
          prop.value &&
          prop.value.type === 'MemberExpression' &&
          prop.value.object &&
          prop.value.object.type === 'MemberExpression' &&
          prop.value.object.object &&
          prop.value.object.object.type === 'Identifier' &&
          prop.value.object.object.name === 'window' &&
          prop.value.object.property &&
          prop.value.object.property.type === 'Identifier' &&
          prop.value.object.property.name === 'ICONS'
        ) {
          targets.push(prop.value.object.property);
        }
      });
    }
    for (var k in node) if (k !== 'parent') walk(node[k]);
  })(ast);
  if (!targets.length) return code;
  targets.sort(function (a, b) {
    return b.start - a.start;
  });
  targets.forEach(function (n) {
    code = code.substring(0, n.start) + 'ICONS_SVG' + code.substring(n.end);
  });
  return code;
}

// 项目根：默认 = 本脚本所在仓根。`ALIOTH_PROTOTYPE_ROOT` 仅作**测试接缝**
// （集成测试把构建工具指向临时仓根，避免写真实 checkout）；未设置时行为不变。
// `ALIOTH_SUBSTRATE_ROOT` = 调用方仓根覆写（frontend-doctor / atwk 隔离 worktree 注入，
// 使 ns 仓经 scripts 软链调用时判定/写入当前 worktree 而非平台/主检出）。
const ROOT = process.env.ALIOTH_PROTOTYPE_ROOT
  ? resolve(process.env.ALIOTH_PROTOTYPE_ROOT)
  : process.env.ALIOTH_SUBSTRATE_ROOT
    ? resolve(process.env.ALIOTH_SUBSTRATE_ROOT)
    : resolve(import.meta.dirname, '..');

// esbuild 可执行面：优先**本脚本所在仓**的 node_modules/.bin（测试用 ALIOTH_PROTOTYPE_ROOT
// 指向临时夹具时夹具无依赖；`bun scripts/prototype-tool.js` 直跑时 PATH 也常无 pnpm 注入的 .bin），
// 缺省回退 PATH 上的 esbuild。2026-12-09 实测：宿主元数据测试因 `/bin/sh: esbuild: command not found` 假红。
const ESBUILD_BIN = (() => {
  const local = join(resolve(import.meta.dirname, '..'), 'node_modules', '.bin', 'esbuild');
  return existsSync(local) ? local : 'esbuild';
})();

// Sources 全量镜像（add-wz-external-open-activity D6）：Gateway 单元 = Sources/Apps/*，
// 未迁移 namespace 回退扁平 Sources——解析优先 Apps。
function sourcesKindDir(ns, kind) {
  var sources = join(ROOT, 'Pre-Proc', ns, 'Sources');
  var apps = join(sources, 'Apps');
  return join(existsSync(apps) ? apps : sources, kind);
}
const UTILITIES_JSON = join(ROOT, 'Framework/frontend/components/utilities.json');
const REFERENCES_DIR = join(ROOT, '.agents/skills/alioth-design/references');
function rootPathFor(htmlPath) {
  return relative(dirname(htmlPath), ROOT).split(sep).join('/') + '/';
}

// ── DesignTarget / Host Profile 分派（Task 5）────────────────────────────
// 唯一映射来源 = .agents/skills/alioth-design/references/host-profiles.json
// （经 Task 1 resolveDesignTarget/loadHostProfiles 消费；本文件不复制宿主表）。
const DESIGN_METADATA_MARKER = '<!-- design-target: ';
const DEFAULT_HOST_PROFILES = loadHostProfiles(ROOT);
const SHELL_TEMPLATES = {
  app: join(REFERENCES_DIR, 'shells', 'app-shell.tsx'),
  module: join(REFERENCES_DIR, 'shells', 'module-shell.tsx'),
  block: join(REFERENCES_DIR, 'shells', 'block-shell.tsx'),
};
const PRECHECK_PROFILES = {
  gateway: 'gateway',
  openactivity: 'openactivity',
  'dubhe-agent': 'dubhe',
  'dubhe-command': 'dubhe',
  android: 'native',
  ios: 'native',
};

/** 目标指纹：宿主/平台/Profile/壳资产指针的稳定摘要（宿主或壳变化即失效）。 */
export function designTargetFingerprint(target, profiles = DEFAULT_HOST_PROFILES) {
  var profile = profiles[target.executionProfile];
  if (!profile) throw new Error('未知 executionProfile: ' + target.executionProfile);
  var canonical = JSON.stringify([
    'design-target-v1',
    target.level,
    target.runtime,
    target.appWebHost,
    target.executionProfile,
    profile.evidenceProfile,
    profile.prototypeAdapter,
    profile.productionShell,
  ]);
  return createHash('sha256').update(canonical).digest('hex').slice(0, 16);
}

export function selectPrototypeAssembly(target, profiles = DEFAULT_HOST_PROFILES) {
  var profile = profiles[target.executionProfile];
  if (!profile)
    throw new Error('Host Profile 缺失 executionProfile=' + target.executionProfile);
  var shellKey = target.level === 'module' || target.level === 'block' ? target.level : 'app';
  var shim =
    target.executionProfile === 'gateway'
      ? join(REFERENCES_DIR, 'vendor', 'gateway-shell.shim.mjs')
      : target.executionProfile === 'dubhe-agent' || target.executionProfile === 'dubhe-command'
        ? isAbsolute(profile.prototypeAdapter)
          ? profile.prototypeAdapter
          : join(ROOT, profile.prototypeAdapter)
        : null;
  return {
    precheckProfile: PRECHECK_PROFILES[target.executionProfile],
    shellTemplate: SHELL_TEMPLATES[shellKey],
    shim: shim,
    metadata: {
      host: target.appWebHost,
      platform: target.runtime,
      profile: target.executionProfile,
      evidence_kind: 'design',
      targetFingerprint: designTargetFingerprint(target, profiles),
    },
  };
}

/** Dubhe 壳变体 define：command/standard 由构建期 Profile 决定（适配器不猜宿主）。 */
export function dubheCommandDefine(assembly) {
  if (assembly.precheckProfile !== 'dubhe') return '';
  return (
    ' --define:__ALIOTH_DUBHE_COMMAND__=' +
    (assembly.metadata.profile === 'dubhe-command' ? 'true' : 'false')
  );
}

/**
 * 生产前端同源构建（DC-9.1）的资源与环境 define 标志。
 * 生产组件直接引用位图/短视频（`.webp?inline`、`.mp4` 等）与 `import.meta.env`（`.DEV` / `.PROD` / `.VITE_*`）：
 * - 媒体走 dataurl loader 内联进 bundle，维持单文件自包含（`file://` 离线不破）。
 * - esbuild IIFE 下 `import.meta` 退化为 `{}`，`import.meta.env.DEV` 或
 *   `import.meta.env.VITE_API_BASE_URL` 会读 `undefined.*` 抛 TypeError ⇒
 *   编译期把 `import.meta.env` 整对象内联为 `{DEV:false,PROD:true}`（未列键回退 undefined），
 *   兼容 `.DEV` / `.PROD` 以及所有 `VITE_*` 读取。不得再单独传 DEV/PROD 前缀 define（同路径冲突）。
 */
export const PROTOTYPE_ESBUILD_PRODUCTION_ASSET_FLAGS =
  ' --define:import.meta.env=\'{"DEV":false,"PROD":true}\'' +
  ' --loader:.webp=dataurl --loader:.png=dataurl --loader:.jpg=dataurl --loader:.jpeg=dataurl' +
  ' --loader:.gif=dataurl --loader:.mp4=dataurl --loader:.webm=dataurl --loader:.svg=dataurl';

export function designMetadataComment(metadata) {
  return (
    DESIGN_METADATA_MARKER +
    JSON.stringify({
      host: metadata.host,
      platform: metadata.platform,
      profile: metadata.profile,
      evidence_kind: metadata.evidence_kind,
      targetFingerprint: metadata.targetFingerprint,
    }) +
    ' -->'
  );
}

function assertDesignMetadataShape(value, profiles) {
  if (!value || typeof value !== 'object' || Array.isArray(value))
    throw new Error('design-target 元数据必须是对象');
  var keys = Object.keys(value).sort();
  var expected = ['evidence_kind', 'host', 'platform', 'profile', 'targetFingerprint'];
  if (keys.length !== expected.length || keys.some(function (key, i) { return key !== expected[i]; }))
    throw new Error('design-target 元数据字段集非法: ' + keys.join(','));
  if (!['gateway', 'openactivity', 'dubhe-agent', 'none'].includes(value.host))
    throw new Error('design-target 元数据 host 非法: ' + String(value.host));
  if (!['web', 'android', 'ios'].includes(value.platform))
    throw new Error('design-target 元数据 platform 非法: ' + String(value.platform));
  if (!Object.hasOwn(profiles, value.profile))
    throw new Error('design-target 元数据 profile 非法: ' + String(value.profile));
  if (value.evidence_kind !== 'design')
    throw new Error('design-target 元数据 evidence_kind 必须为 design: ' + String(value.evidence_kind));
  if (typeof value.targetFingerprint !== 'string' || !/^[0-9a-f]{16}$/.test(value.targetFingerprint))
    throw new Error('design-target 元数据 targetFingerprint 非法');
  var webHostByProfile = {
    gateway: 'gateway',
    openactivity: 'openactivity',
    'dubhe-agent': 'dubhe-agent',
    'dubhe-command': 'dubhe-agent',
  };
  if (value.platform === 'web') {
    if (value.host === 'none')
      throw new Error('design-target 元数据非法：Web 平台不得使用 host=none');
    if (!Object.hasOwn(webHostByProfile, value.profile))
      throw new Error('design-target 元数据非法：Web 平台 profile=' + String(value.profile));
    if (webHostByProfile[value.profile] !== value.host)
      throw new Error(
        'design-target 元数据非法：profile=' + value.profile + ' 与 host=' + value.host + ' 不匹配',
      );
  } else if (value.profile !== value.platform) {
    throw new Error(
      'design-target 元数据非法：native profile=' + value.profile + ' 与 platform=' + value.platform + ' 不匹配',
    );
  }
}

/** 读取 HTML 中的设计元数据；缺失返回 null（存量产物由路径/声明绑定）。 */
export function parseDesignMetadata(html, profiles = DEFAULT_HOST_PROFILES) {
  var start = html.indexOf(DESIGN_METADATA_MARKER);
  if (start < 0) return null;
  var end = html.indexOf(' -->', start + DESIGN_METADATA_MARKER.length);
  if (end < 0) throw new Error('design-target 元数据缺少结束标记');
  var raw = html.slice(start + DESIGN_METADATA_MARKER.length, end);
  var value;
  try {
    value = JSON.parse(raw);
  } catch (e) {
    throw new Error('design-target 元数据不是合法 JSON: ' + e.message);
  }
  assertDesignMetadataShape(value, profiles);
  return value;
}

/** 校验元数据与当前目标一致（宿主/壳/声明变化后旧报告必须失效）。 */
export function assertDesignMetadata(metadata, target, profiles = DEFAULT_HOST_PROFILES) {
  assertDesignMetadataShape(metadata, profiles);
  var expected = selectPrototypeAssembly(target, profiles).metadata;
  for (var field of ['host', 'platform', 'profile', 'evidence_kind', 'targetFingerprint'])
    if (metadata[field] !== expected[field])
      throw new Error(
        'design-target 元数据与当前目标冲突: ' +
          field +
          '=' +
          String(metadata[field]) +
          '（目标 ' +
          String(expected[field]) +
          '）',
      );
  return metadata;
}

/** 从源路径解析 DesignTarget；原生/宿主声明由同一 Task 1 解析器派生。 */
export function sourceRepoRoot(srcFile) {
  var marker = '/Pre-Proc/';
  var index = srcFile.indexOf(marker);
  return index >= 0 ? srcFile.slice(0, index) : ROOT;
}

export function loadSourceProfiles(srcFile) {
  return loadHostProfiles(sourceRepoRoot(srcFile));
}

export function resolveSourceTarget(srcFile, options = {}) {
  return resolveDesignTarget({
    repoRoot: sourceRepoRoot(srcFile),
    path: srcFile,
    host: options.host,
    platform: options.platform,
    declaration: options.declaration,
  });
}

function webShellLeakErrors(content, profile) {
  var errors = [];
  var gatewayImports = ['gateway-shell', 'AliothGatewayShell', 'GatewayShell'];
  for (var symbol of gatewayImports)
    if (content.includes(symbol)) errors.push('宿主 ' + profile + ' MUST NOT 引入 Gateway 壳: ' + symbol);
  return errors;
}

var GATEWAY_SHELL_SOURCE_RE = /(^|\/)gateway-shell(\.mjs|\.js|\.tsx?)?$/;

/**
 * Dubhe 泄漏判据 = 直接引用 Gateway 壳包/全局，而非裸符号名。
 * `GatewayShell` 等符号若来自裸标识符 `alioth-prototype-shell`，构建期由 Host Profile
 * 别名替换为 Dubhe 适配器，不构成 Gateway 运行时依赖（模块内容的宿主中立契约）。
 */
function dubheShellLeakErrors(content) {
  var errors = [];
  var seen = {};
  var add = function (message) {
    if (seen[message]) return;
    seen[message] = true;
    errors.push(message);
  };
  var ast = parseModuleAst(content);
  if (ast) {
    walkAst(ast, function (node) {
      if (
        (node.type === 'ImportDeclaration' ||
          node.type === 'ExportNamedDeclaration' ||
          node.type === 'ExportAllDeclaration') &&
        node.source &&
        typeof node.source.value === 'string' &&
        (GATEWAY_SHELL_SOURCE_RE.test(node.source.value) ||
          node.source.value === '@alioth/gateway-shell')
      )
        add('宿主 dubhe MUST NOT 引入 Gateway 壳包: ' + node.source.value);
    });
  } else {
    if (content.includes('gateway-shell'))
      add('宿主 dubhe MUST NOT 引入 Gateway 壳: gateway-shell');
  }
  ['AliothGatewayShell', 'gateway-shell.bundle.js', 'data-shell-sidebar'].forEach(
    function (symbol) {
      if (content.includes(symbol))
        add('宿主 dubhe MUST NOT 引入 Gateway 壳: ' + symbol);
    },
  );
  return errors;
}

/** 按 Profile 选择预检规则集；Gateway 保持既有断言不变。 */
export function precheckForProfile(profile, srcFile, fileType, id, executionProfile) {
  var content = readFileSync(srcFile, 'utf-8');
  if (profile === 'gateway')
    return fileType === 'block'
      ? preCheckBlock(srcFile, id)
      : fileType === 'module'
        ? preCheckModule(srcFile)
        : preCheckApp(srcFile);
  if (fileType === 'block') {
    var blockErrors = preCheckBlock(srcFile, id);
    if (profile === 'dubhe') return blockErrors.concat(dubheShellLeakErrors(content));
    return profile === 'openactivity'
      ? blockErrors.concat(webShellLeakErrors(content, profile))
      : blockErrors;
  }
  if (profile === 'openactivity') {
    var oaErrors =
      fileType === 'module'
        ? preCheckModule(srcFile)
        : [];
    if (!content.includes('activity-shell') && !content.includes('ActivityShell'))
      oaErrors.push('OpenActivity 设计 MUST 使用 @alioth/activity-shell');
    return oaErrors.concat(webShellLeakErrors(content, profile));
  }
  if (profile === 'dubhe') {
    var dubheErrors = fileType === 'module' ? preCheckModule(srcFile) : [];
    if (fileType === 'module' && !content.includes('alioth-prototype-shell'))
      dubheErrors.push(
        'Dubhe Module MUST 经裸标识符 alioth-prototype-shell 引壳（宿主由构建期 Profile 注入）',
      );
    if (fileType === 'app') {
      if (!content.includes('Dubhe'))
        dubheErrors.push('Dubhe 设计 MUST 使用 Dubhe 壳/Dubhe 模板');
      var sourceCommand =
        content.includes('mode="command"') ||
        content.includes("mode={'command'}") ||
        content.includes('DubheCommandDock');
      if (executionProfile === 'dubhe-command' && !sourceCommand)
        dubheErrors.push('Dubhe command 声明要求源壳显式 mode="command"（adapter 不静默改写声明）');
      if (executionProfile !== 'dubhe-command' && sourceCommand)
        dubheErrors.push('Dubhe standard 声明与源壳 command 形态冲突（MUST NOT 静默改写）');
    }
    return dubheErrors.concat(dubheShellLeakErrors(content));
  }
  if (profile === 'native') {
    var nativeErrors = [];
    ['gateway-shell', 'activity-shell', 'alioth-prototype-shell', 'GatewayShell'].forEach(function (symbol) {
      if (content.includes(symbol)) nativeErrors.push('native 设计 MUST NOT 引入 Web 壳: ' + symbol);
    });
    if (!content.includes('NativeDeviceFrame'))
      nativeErrors.push('native 设计 MUST 使用 NativeDeviceFrame 设备框');
    if (!content.includes('export default'))
      nativeErrors.push('native App 源 MUST 默认导出 AppLayout');
    return nativeErrors;
  }
  return ['未知 precheckProfile: ' + profile];
}

function showHelp() {
  console.log('prototype-tool.js - AliothStudio \u539f\u578b\u6784\u5efa CLI\n');
  console.log('  bun scripts/prototype-tool.js <command> [options]\n');
  console.log('build-utility-css [files...]   \u6ce8\u5165 utility CSS');
  console.log(
    'build <file-path>               \u6784\u5efa ESM \u6e90\u6587\u4ef6\u4e3a b-/m-/a-v{N}.html',
  );
  console.log(
    'eval <html-path>               \u8fd0\u884c prototype-reference \u9759\u6001\u8bc4\u5206\u5668',
  );
  console.log(
    'check [dir]                     预检+补建缺失 block.tsx 并**真构建**（升版本/写产物/同步 Sources；非只读）',
  );
  console.log('list-utilities                \u5217\u51fa utilities.json \u4e2d\u6240\u6709\u7c7b');
  console.log(
    'generate-mocks <shell>         \u68c0\u67e5 llm-tsx/mock.json (\u5df2\u5e9f\u5f03\u4ece\u539f\u578b\u53cd\u5411\u540c\u6b65\u5230\u524d\u7aef)',
  );
  console.log(
    'sync-services <ns> <name>       \u540c\u6b65 block.json services[] \u5230 module.json serviceBindings',
  );
  console.log(
    'prepare-block-distribution <ns> <name>  Phase 2.5: scaffold blocks + output subagent plan',
  );
  console.log(
    'collect-block-results <ns> <name>       Phase 2.5: verify blocks + integrate into module',
  );
  console.log(
    'migrate-vendor-paths [dir]     \u5c06\u539f\u578b\u4e2d Meta/Framework \u8d44\u6e90\u8def\u5f84\u8fc1\u79fb\u5230 references/',
  );
  console.log(
    'scaffold <app|module|scene> <ns> <code>  \u521b\u5efa\u6700\u5c0f\u76ee\u5f55\u7ed3\u6784\u4e0e JSON/TSX \u9aa8\u67b6',
  );
  console.log(
    'render-shell <block|module|app> [ns] [id] [--out <path>]  \u6e32\u67d3\u7a7a\u58f3\u9aa8\u67b6\u4e3a *-shell.html\uff08\u8bbe\u8ba1\u5ba1\u67e5\u7528\uff09',
  );
  console.log(
    'refresh-base-css [ns|file...]  [--dry-run] [--yes]  \u5237\u65b0\u5185\u5d4c prototype-base.css \u4e3a\u5f53\u524d\u7248\u672c',
  );
  console.log(
    'refresh-overlay  [ns|file...]  [--dry-run] [--yes]  \u5237\u65b0\u5185\u5d4c feedback overlay\uff08IIFE + \u6587\u6848\uff09\u4e3a\u5f53\u524d\u7248\u672c',
  );
}
function genCSS(u) {
  var lines = ['  /* UTILITY CSS */'];
  for (var g = 0; g < u.groups.length; g++) {
    var group = u.groups[g];
    for (var name in group) {
      if (name === '$pseudo') continue;
      var props = group[name];
      var pseudo = props.$pseudo || '';
      var d = Object.entries(props)
        .filter(function (e) {
          return e[0] !== '$pseudo';
        })
        .map(function (e) {
          return e[0] + ': ' + e[1] + ';';
        })
        .join(' ');
      lines.push('  .' + name + pseudo + ' { ' + d + ' }');
    }
  }
  return lines.join('\n');
}
function injectCSS(fp, css) {
  let html = readFileSync(fp, 'utf-8');
  const ss = html.indexOf('<style>');
  const se = html.indexOf('</style>', ss);
  if (ss < 0 || se < 0) return false;
  const content = html.substring(ss + 7, se);
  if (content.indexOf('UTILITY CSS') >= 0) return false;
  html = html.substring(0, se) + '\n' + css + '\n' + html.substring(se);
  writeFileSync(fp, html, 'utf-8');
  return true;
}

function cmdBuildUtilityCSS(args) {
  const u = readJson(UTILITIES_JSON);
  const css = genCSS(u);
  let targets =
    args.length > 0
      ? args
          .map(function (f) {
            return resolve(ROOT, f);
          })
          .filter(function (f) {
            return existsSync(f);
          })
      : globSync(join(ROOT, 'Pre-Proc/Alioth/Prototypes', '**/*.html'));
  let ok = 0,
    skip = 0;
  for (const f of targets) {
    if (injectCSS(f, css)) {
      console.log('  OK: ' + f.substring(ROOT.length));
      ok++;
    } else skip++;
  }
  console.log('Updated ' + ok + ', skipped ' + skip);
}

function cmdListUtilities() {
  const u = readJson(UTILITIES_JSON);
  for (const g of Object.values(u.groups)) {
    for (const name of Object.keys(g)) {
      if (name === '$pseudo') continue;
      console.log('  .' + name);
    }
  }
}

function resolveBlockToModule(ns, blockId) {
  // block.json 的 sharing.ownerModule 已记录了所属 Module
  var sj = join(sourcesKindDir(ns, 'Blocks'), blockId, 'block.json');
  if (!existsSync(sj)) return null;
  try {
    var sc = readJson(sj);
    var owner = sc.sharing && sc.sharing.ownerModule;
    if (owner && typeof owner === 'string') {
      var parts = owner.split('/');
      if (parts.length === 2) return { ns: parts[0], moduleName: parts[1] };
    }
  } catch (e) {}
  return null;
}

function cmdGenerateMocks(args) {
  // DEPRECATED: generate-mocks no longer reverse-extracts mock data from
  // prototype HTML to frontend source. Mock data for prototypes must live in
  // llm-tsx/mock.json and is consumed via import; frontend fallback/mock data
  // is maintained separately in frontend/src/hooks/ or equivalent.
  if (args.length < 1) {
    console.error('Usage: generate-mocks <module-or-block-shell.html>');
    exit(1);
  }
  const shellPath = resolve(ROOT, args[0]);
  if (!existsSync(shellPath)) {
    console.error('Not found: ' + shellPath);
    exit(1);
  }
  // Determine prototype type and root
  let protoRoot = null;
  const blockMatch = shellPath.match(/Pre-Proc\/([^/]+)\/Prototypes\/Blocks\/([^/]+)\//);
  const moduleMatch = shellPath.match(/Pre-Proc\/([^/]+)\/Prototypes\/Modules\/([^/]+)\//);
  if (blockMatch) {
    protoRoot = join(ROOT, 'Pre-Proc', blockMatch[1], 'Prototypes', 'Blocks', blockMatch[2]);
  } else if (moduleMatch) {
    protoRoot = join(ROOT, 'Pre-Proc', moduleMatch[1], 'Prototypes', 'Modules', moduleMatch[2]);
  } else {
    console.error('Cannot parse prototype root from: ' + shellPath);
    exit(1);
  }
  const mockJsonPath = join(protoRoot, 'llm-tsx', 'mock.json');
  if (existsSync(mockJsonPath)) {
    try {
      readJson(mockJsonPath);
      console.log('✓ llm-tsx/mock.json is valid JSON');
    } catch (e) {
      console.error('✗ llm-tsx/mock.json is invalid JSON: ' + e.message);
      exit(1);
    }
  } else if (blockMatch) {
    console.log('△ llm-tsx/mock.json not found (create one if this block needs mock data)');
  } else {
    console.log('△ Module prototypes consume mock data from their Blocks');
  }
  console.log(
    'NOTE: generate-mocks is deprecated; mock data must not be reverse-synced to frontend.',
  );
}

function cmdSyncServices(args) {
  const ns = args[0];
  const name = args[1];
  if (!ns || !name) {
    console.error('Usage: sync-factors <namespace> <module>');
    exit(1);
  }
  const modPath = join(sourcesKindDir(ns, 'Modules'), name, 'module.json');
  if (!existsSync(modPath)) {
    console.error('module.json not found: ' + modPath);
    exit(1);
  }
  const mod = readJson(modPath);
  const sa = mod.blockAssembly || {};
  const scenes = sa.blocks || [];
  if (!scenes.length) {
    console.log('No scenes to check');
    return;
  }

  var bindings = {};
  for (const sc of scenes) {
    const sjPath = join(sourcesKindDir(ns, 'Blocks'), sc.id, 'block.json');
    if (!existsSync(sjPath)) {
      console.log('  Skipped (no block.json): ' + sc.id);
      continue;
    }
    const sj = readJson(sjPath);
    const factors = sj.services || [];
    for (const f of factors) {
      if (!bindings[f]) bindings[f] = { blockIds: [] };
      if (bindings[f].blockIds.indexOf(sc.id) < 0) bindings[f].blockIds.push(sc.id);
    }
  }

  const existing = sa.serviceBindings || {};
  var added = 0,
    removed = 0,
    changed = 0;
  for (const [f, v] of Object.entries(bindings)) {
    if (!existing[f]) {
      added++;
      changed++;
      continue;
    }
    var oldIds = existing[f].blockIds || [];
    var newIds = v.blockIds;
    var diff = newIds.filter(function (id) {
      return oldIds.indexOf(id) < 0;
    }).length;
    var gone = oldIds.filter(function (id) {
      return newIds.indexOf(id) < 0;
    }).length;
    if (diff > 0 || gone > 0) changed++;
  }
  for (const f of Object.keys(existing)) {
    if (!bindings[f]) {
      removed++;
      changed++;
    }
  }

  if (changed === 0) {
    console.log('All ' + scenes.length + " scenes' services are already synced.");
    return;
  }

  mod.blockAssembly.serviceBindings = bindings;
  var tmpPath = modPath + '.tmp';
  writeJson(tmpPath, mod);
  renameSync(tmpPath, modPath);
  console.log(
    'Updated serviceBindings: ' +
      added +
      ' added, ' +
      removed +
      ' removed, ' +
      changed +
      ' changed',
  );
  for (const [f, v] of Object.entries(bindings)) {
    console.log('  ' + f + ': [' + v.blockIds.join(', ') + ']');
  }
}
var ICON_POOL_CONTENT =
  '<script>\n' +
  readFileSync(join(ROOT, '.agents/skills/alioth-design/references/icon-pool.js'), 'utf-8') +
  '\n</script>';
var PROTOTYPE_BASE_CSS_CONTENT =
  '<style>\n' +
  readFileSync(join(ROOT, '.agents/skills/alioth-design/references/prototype-base.css'), 'utf-8') +
  '\n</style>';

// _shared/lifecycle.ts 模板：scaffold 时写入每个 namespace 的 Prototypes/_shared/。
// **实现单一源 = 平台共享面**（`.agents/skills/alioth-design/references/blocks/_kit/lifecycle.ts`）——
// 本模板只写**声明式共享入口**（re-export），ns 面 MUST NOT 承载实现副本
//（openspec/specs/ns-isolation :: shared-prototype-single-source；alioth-design SKILL R8）。
var SHARED_LIFECYCLE_CONTENT = [
  '/**',
  ' * lifecycle.ts — 原型共享 kit 的**声明式共享入口**（实现单一源 = 平台共享面；prototype-tool scaffold 生成）。',
  ' * 实现住在 .agents/skills/alioth-design/references/blocks/_kit/lifecycle.ts。',
  ' */',
  "export * from '../../../../.agents/skills/alioth-design/references/blocks/_kit/lifecycle';",
  '',
].join('\n');

/** 确保 namespace 的 Prototypes/_shared/lifecycle.ts 存在(scaffold 时调用) */
function ensureSharedLifecycle(ns) {
  var sharedDir = join(ROOT, 'Pre-Proc', ns, 'Prototypes', '_shared');
  var lifecyclePath = join(sharedDir, 'lifecycle.ts');
  if (!existsSync(lifecyclePath)) {
    mkdirSync(sharedDir, { recursive: true });
    writeFileSync(lifecyclePath, SHARED_LIFECYCLE_CONTENT, 'utf-8');
    console.log('    Created _shared/lifecycle.ts');
  }
  return lifecyclePath;
}

/** scaffold stub:含 lifecycle 导出(双用途) */
function writeTsx(p, componentName, ns, logicalName, params) {
  mkdirSync(dirname(p), { recursive: true });
  ensureSharedLifecycle(ns);
  var displayLine = componentName + ".displayName = '" + logicalName + "';";
  var content = [
    "import { createPrototypeLifecycle } from '../../../_shared/lifecycle';",
    '',
    'export default function ' + componentName + '(' + (params || '') + ') {',
    '  return null;',
    '}',
    displayLine,
    '',
    'export const { bootstrap, mount, unmount } = createPrototypeLifecycle({',
    "  name: '" + logicalName + "',",
    '  App: ' + componentName + ',',
    '});',
    '',
  ].join('\n');
  writeFileSync(p, content, 'utf-8');
}

function sanitizeGlobalName(id) {
  return id.replace(/-/g, '_');
}

function computeNextVersion(dir, prefix) {
  var files = globSync(join(dir, prefix + '-v*.html'));
  var max = 0;
  files.forEach(function (f) {
    var r = f.match(new RegExp(prefix + '-v(\\d+)\\.html'));
    if (r) {
      var n = parseInt(r[1], 10);
      if (n > max) max = n;
    }
  });
  return max + 1;
}

function findModulesByBlock(ns, blockId) {
  var found = [];
  var modsDir = sourcesKindDir(ns, 'Modules');
  var files = globSync(join(modsDir, '*', 'module.json'));
  files.forEach(function (fp) {
    var mod = readJson(fp);
    // blockAssembly.blocks 唯一真相源（remove-compat-degrades：legacy 顶层 blocks[] 已全仓清除）
    var blocks = (mod.blockAssembly && mod.blockAssembly.blocks) || [];
    if (
      blocks.some(function (s) {
        return s.id === blockId;
      })
    ) {
      found.push({ name: mod.id, json: mod });
    }
  });
  return found;
}

function findAppsByModule(ns, moduleName) {
  var found = [];
  var appsDir = join(ROOT, 'Pre-Proc', ns, 'Apps');
  if (!existsSync(appsDir)) return found;
  var files = globSync(join(appsDir, '*', 'app.json'));
  files.forEach(function (fp) {
    var app = readJson(fp);
    if (app.config && app.config.modules && app.config.modules.indexOf(moduleName) >= 0) {
      found.push({ code: app.code });
    }
  });
  return found;
}

// ═══ Feedback overlay 注入（dev 原型限定） ═══════════════════════
// esbuild 从 components feedback core 入口打独立临时 IIFE bundle（不进 components dist/），
// 内联进原型 HTML 并注入 namespace + prototypeRef。原型本身是 dev 产物，Deploy/生产不可见。
var FEEDBACK_CORE_ENTRY = join(
  ROOT,
  'Framework/frontend/components/src/components/feedback-annotation/core/index.ts',
);
var _feedbackIife = null;

function buildFeedbackIife() {
  if (_feedbackIife !== null) return _feedbackIife;
  if (!existsSync(FEEDBACK_CORE_ENTRY)) {
    _feedbackIife = '';
    return _feedbackIife;
  }
  var tmpOut = join(ROOT, 'node_modules', '.cache', 'alioth-feedback-overlay.js');
  mkdirSync(dirname(tmpOut), { recursive: true });
  var cmd =
    JSON.stringify(ESBUILD_BIN) + ' ' +
    JSON.stringify(FEEDBACK_CORE_ENTRY) +
    ' --bundle --minify --format=iife --global-name=AliothFeedback --outfile=' +
    JSON.stringify(tmpOut);
  execSync(cmd, { stdio: 'pipe' });
  _feedbackIife = readFileSync(tmpOut, 'utf-8');
  return _feedbackIife;
}

// 原型注入文案：术语用「意见」（用户决策 2026-08-22，评审入口面向业务方）；
// 与前端 zh-CN.json feedback.*（保留「批注」）为**有意分歧**，勿为字面一致回改任一侧。
// useT/不硬编码约束（visual-feedback §existing-package-integration）作用于 React adapter；
// 原型注入路径为 vanilla IIFE、无 i18n 运行时，文案从 label catalog 派生（术语「意见」= override）。
/** 原型文案 = label catalog 的 zh + per-label 术语 override（用户裁决：原型用「意见」）。 */
var FEEDBACK_ZH_LABELS = (function () {
  var catalogPath = join(
    ROOT,
    'Framework/frontend/components/src/components/feedback-annotation/core/labels.catalog.json',
  );
  var catalog = JSON.parse(readFileSync(catalogPath, 'utf-8'));
  var labels = {};
  Object.keys(catalog).forEach(function (id) {
    var spec = catalog[id];
    var text = spec.prototypeZh || spec.zh;
    labels[id] = spec.param
      ? (function (template) {
          return function (count) {
            return template.replace(/\{n\}/g, String(count));
          };
        })(text)
      : text;
  });
  return labels;
})();

function injectFeedbackOverlay(html, ns, htmlPath) {
  var iife = buildFeedbackIife();
  if (!iife) return html;
  var prototypeRef = relative(ROOT, htmlPath).split(sep).join('/');
  var options = feedbackOptionsSource(
    {
      namespace: ns,
      prototypeRef: prototypeRef,
      labels: FEEDBACK_ZH_LABELS,
    },
    { evidence: 'AliothFeedback.createEvidenceRecorder()' },
  );
  var snippet =
    '<script>\n' +
    iife +
    '\n</script>\n<script>\nAliothFeedback.createFeedbackOverlay(' +
    options +
    ');\n</script>\n</body>';
  // 替换串含 IIFE 压缩代码（变量名常以 `$` 开头，如 `$&&`）：
  // 直接用字符串替换会被 String.replace 把 `$&` 展开成匹配到的 `</body>`，
  // 生成裸 `<` 导致内联脚本 SyntaxError。必须用函数替换器按字面量注入。
  return html.replace('</body>', function () { return snippet; });
}

// ═══ Pre-build 契约合规检查 ═══════════════════════════════
// 在 esbuild 前先验证源文件遵守三层 ESM 集成契约。
// 违规直接退出，不构建脏产物。

// meriyah 解析模块/Block 源文件为 AST（结构化解析，非正则）
function parseModuleAst(content) {
  try {
    return js.parseModule(content, { jsx: true, next: true, ranges: true });
  } catch (_e) {
    return null;
  }
}

// 通用 AST 遍历（meriyah 节点无稳定子节点枚举，按 key 递归）
function walkAst(node, visitor) {
  if (!node || typeof node !== 'object') return;
  visitor(node);
  for (var k in node) {
    if (!Object.prototype.hasOwnProperty.call(node, k)) continue;
    var v = node[k];
    if (Array.isArray(v)) {
      for (var i = 0; i < v.length; i++) walkAst(v[i], visitor);
    } else if (v && typeof v === 'object') {
      walkAst(v, visitor);
    }
  }
}

/**
 * 声明式共享入口解析：`export { default } from '<…>.agents/skills/alioth-design/references/blocks/<unit>/block'`
 * ⇒ 返回被委托的实现文件绝对路径（找不到返回 null）。判定面 = 平台共享面限定路径，
 * 避免把任意 re-export 误当共享入口。
 */
function resolveSharedBlockTarget(srcFile, content) {
  var m = /export\s*\{\s*default\s*\}\s*from\s*['"]([^'"]+)['"]/.exec(content);
  if (!m) return null;
  if (m[1].indexOf('.agents/skills/alioth-design/references/blocks/') < 0) return null;
  var base = resolve(dirname(srcFile), m[1]);
  var candidates = [base + '.tsx', base + '.ts', base];
  for (var i = 0; i < candidates.length; i++) {
    if (existsSync(candidates[i])) return candidates[i];
  }
  return null;
}

function preCheckBlock(srcFile, blockId) {
  var content = readFileSync(srcFile, 'utf-8');
  var errors = [];
  // 声明式共享入口（re-export 平台共享面实现：`.agents/skills/alioth-design/references/blocks/<unit>/`）
  // ⇒ 契约检查落到**被委托的实现文件**上，而非入口文件。入口不承载实现（无 displayName 等），
  // 直接检查入口会误判「缺 displayName」。单源不变量见 openspec/specs/ns-isolation。
  var sharedTarget = resolveSharedBlockTarget(srcFile, content);
  if (sharedTarget) {
    srcFile = sharedTarget;
    content = readFileSync(srcFile, 'utf-8');
  }
  // 红线检测用 includes 字符串查找（参照 baseline-guard.ts），不使用正则
  if (content.includes('overflow-y-auto'))
    errors.push('Block root 含 overflow-y-auto（滚动视口应由 Module 提供）');
  if (!content.includes('.displayName'))
    errors.push("缺少 displayName（契约要求 BlockXxx.displayName = '" + blockId + "'）");
  // 默认 export 含 props 检测（meriyah AST，非正则）
  var ast = parseModuleAst(content);
  if (ast) {
    var hasProps = false;
    walkAst(ast, function (n) {
      if (
        n.type === 'ExportDefaultDeclaration' &&
        n.declaration &&
        (n.declaration.type === 'FunctionDeclaration' ||
          n.declaration.type === 'FunctionExpression') &&
        n.declaration.params &&
        n.declaration.params.length > 0
      ) {
        hasProps = true;
      }
    });
    if (hasProps) errors.push('默认 export 含 props（契约要求零 props）');
  }
  return errors;
}

function preCheckModule(srcFile) {
  var content = readFileSync(srcFile, 'utf-8');
  var errors = [];
  // 红线检测用 includes 字符串查找（参照 baseline-guard.ts），不使用正则
  // 壳族判定：gateway-shell（标准）或 activity-shell（OpenActivity 简化入口）；
  // 导航判定：显式导入 Navigation 组件，或经壳 navGroups= 属性声明侧栏导航。
  var hasShellFamily = content.includes('gateway-shell') || content.includes('activity-shell') ||
    // 共享壳外置形态(候选 2 烘焙收敛):裸标识符 alioth-prototype-shell 经 alias 到全局垫片
    content.includes('alioth-prototype-shell');
  var hasNavSidebar = content.includes('Navigation') || content.includes('navGroups=');
  if (!hasShellFamily || !hasNavSidebar)
    errors.push('未导入 Navigation 组件（契约要求 Module 拥有 NavSidebar）');
  // activeId 默认 id 检查：容忍字面 `useState(DEFAULT_ID)` 与常量间接引用
  // （LLM 常输出 `useState(__APPAGENT_MODULE_DEFAULT_ID)` ——语义等价，
  // 字面匹配误杀 → gate 5 次重试耗尽 → 链路断；2026-08-22 实测）。
  var hasDefaultIdState = false;
  var astForState = parseModuleAst(content);
  if (astForState) {
    walkAst(astForState, function (n) {
      if (
        !hasDefaultIdState &&
        n.type === 'CallExpression' &&
        n.callee &&
        n.callee.type === 'Identifier' &&
        n.callee.name === 'useState' &&
        n.arguments &&
        n.arguments.length >= 1
      ) {
        var a = n.arguments[0];
        var name =
          a.type === 'Identifier'
            ? a.name
            : a.type === 'MemberExpression' && a.property
              ? a.property.name || ''
              : '';
        if (name.indexOf('DEFAULT_ID') >= 0) hasDefaultIdState = true;
      }
    });
  } else {
    // TS 模块（meriyah 无法解析 `import type` 等）：宽松判定——
    // useState( 调用 + DEFAULT 标识符即视为满足（语义等价防误杀）
    hasDefaultIdState =
      content.indexOf('useState(') >= 0 &&
      content.indexOf('DEFAULT') >= 0 &&
      (content.indexOf('DEFAULT_ID') >= 0 || content.indexOf('DEFAULT_') >= 0);
  }
  if (
    !content.includes('useState(DEFAULT') &&
    !content.includes('useState( DEFAULT') &&
    !hasDefaultIdState
  )
    errors.push('activeId 应由内部 useState(DEFAULT_ID) 管理');
  // meriyah 定位 embedded 分支（结构化解析，非正则）
  var embeddedBody = '';
  var ast = parseModuleAst(content);
  if (ast) {
    walkAst(ast, function (n) {
      if (
        n.type === 'IfStatement' &&
        n.test &&
        n.test.type === 'Identifier' &&
        n.test.name === 'embedded'
      ) {
        var c = n.consequent;
        embeddedBody = content.slice(c.start, c.end);
      }
    });
  }
  if (!content.includes('embedded')) errors.push('未定义 embedded 分支');
  if (embeddedBody) {
    // embedded 分支只允许页面直返（导航由 App 壳承载）
    if (!embeddedBody.includes('return page'))
      errors.push('embedded 分支 MUST 只返回页面内容（return page；导航由 App 壳承载）');
    ['NavPills', 'IconRail', 'SecondaryNavColumn', '<Navigation', '<Footer'].forEach(function (sym) {
      if (embeddedBody.includes(sym))
        errors.push('embedded 分支含 ' + sym + '（契约禁止：导航/页脚归壳，Module 只出页面）');
    });
  }
  return errors;
}

// 契约（revise-app-prototype-nav-hosting，2026-10-05 用户裁决）：
//   App 级原型的导航由 **App 自身的壳**承载（与生产同构：Gateway 壳渲染模块推送的导航槽）：
//   App 持 navGroups/activeId/onSelect 交给 GatewayShell；MUST NOT 用 hideNavigation 关闭壳导航；
//   被承载 Module 以 embedded 模式只渲染页面内容（导航组件归壳）。
function preCheckApp(srcFile) {
  var content = readFileSync(srcFile, 'utf-8');
  var errors = [];
  // 红线检测用 includes 字符串查找（参照 baseline-guard.ts），不使用正则
  if (!content.includes('navGroups='))
    errors.push('App 未把 navGroups 交给 GatewayShell（契约要求由 App 壳承载导航，与生产同构）');
  if (content.includes('hideNavigation'))
    errors.push('App 传了 hideNavigation（契约要求壳渲染导航，MUST NOT 关闭壳导航）');
  if (!content.includes('embedded={true}') && !content.includes('embedded=true'))
    errors.push('ModuleLayout 未以 embedded 模式渲染');
  return errors;
}

function runPreChecks(srcFile, fileType, id, errors) {
  if (errors.length === 0) return;
  console.error('\n  ❌ 契约检查失败 — ' + id);
  errors.forEach(function (e) {
    console.error('     ' + e);
  });
  console.error('  请修复后重新构建\n');
  process.exit(1);
}
// ── data-testid 自动注入 ────────────────────────────────────
// 为 block.tsx 中无 data-testid 的 <Button> 自动补充
// 映射表：按钮文本前缀 → data-testid 动作值
var TESTID_ACTIONS = {
  新: 'create',
  添: 'create',
  创: 'create',
  编: 'edit',
  修: 'edit',
  保: 'save',
  删: 'delete',
  作: 'delete',
  取: 'cancel',
  搜: 'search',
  查: 'search',
  筛: 'search',
  重: 'reset',
  清: 'reset',
  导: 'export',
  关: 'close',
  详: 'view',
  提: 'submit',
  确: 'submit',
};

function injectBlockTestIds(code, entity) {
  // 只处理 <Button ...>文本</Button> 模式，跳过已有 data-testid 的
  // 用简单的字符串扫描而非正则/解析器，因为模式固定、范围明确
  var result = '';
  var i = 0;
  while (i < code.length) {
    var btnStart = code.indexOf('<Button', i);
    if (btnStart < 0) {
      result += code.slice(i);
      break;
    }
    result += code.slice(i, btnStart);
    var tagEnd = code.indexOf('>', btnStart);
    if (tagEnd < 0) {
      result += code.slice(btnStart);
      break;
    }
    var tagContent = code.slice(btnStart, tagEnd + 1);
    // 已有 data-testid → 跳过
    if (/data-testid\s*=/.test(tagContent)) {
      result += tagContent;
      i = tagEnd + 1;
      continue;
    }
    // 查找对应闭合标签
    var closeTag = '</Button>';
    var closeIdx = code.indexOf(closeTag, tagEnd + 1);
    if (closeIdx < 0) {
      result += tagContent;
      i = tagEnd + 1;
      continue;
    }
    var textContent = code.slice(tagEnd + 1, closeIdx).trim();
    // 根据文本前缀推断动作
    var action = '';
    for (var prefix in TESTID_ACTIONS) {
      if (textContent.indexOf(prefix) === 0) {
        action = TESTID_ACTIONS[prefix];
        break;
      }
    }
    if (!action) {
      result += tagContent;
      i = tagEnd + 1;
      continue;
    }
    // 注入 data-testid
    var insertPos = tagContent.length - 1; // 在 > 之前
    var newTag =
      tagContent.slice(0, insertPos) +
      ' data-testid="' +
      action +
      '-' +
      entity +
      '-button"' +
      tagContent.slice(insertPos);
    result += newTag;
    i = closeIdx + closeTag.length;
  }
  return result;
}
// ════════════════════════════════════════════════════════════

async function buildBlock(blockDir, blockId, ns, ver) {
  var srcFile = join(blockDir, 'llm-tsx', 'block.tsx');
  if (!existsSync(srcFile)) {
    console.error('  No block.tsx in ' + blockDir);
    return;
  }
  var assembly = selectPrototypeAssembly(
    resolveSourceTarget(srcFile, buildOptions),
    loadSourceProfiles(srcFile),
  );
  runPreChecks(srcFile, 'block', blockId, precheckForProfile(assembly.precheckProfile, srcFile, 'block', blockId, assembly.metadata.profile));

  // auto-inject data-testid into block.tsx (idempotent, dry-run by default)
  try {
    var blockJson = readJson(join(blockDir, 'block.json'));
    var entity = (blockJson.services || []).join('-').replace(/[^a-z0-9-]/g, '');
    if (!entity) entity = blockId.replace(/[^a-z0-9-]/g, '');
    var tsx = readFileSync(srcFile, 'utf-8');
    var modified = injectBlockTestIds(tsx, entity);
    if (modified !== tsx) {
      var apply = process.argv.indexOf('--apply-testids') >= 0;
      if (apply) {
        writeFileSync(srcFile, modified, 'utf-8');
        console.log('  data-testid: injected for entity="' + entity + '"');
      } else {
        // dry-run: show what would change (first 3 injected)
        var count = 0;
        for (var k = 0; k < modified.length && count < 3; k++) {
          if (modified[k] !== tsx[k]) {
            // find the data-testid=" range
            var dtStart = modified.indexOf('data-testid="', k);
            if (dtStart >= 0 && dtStart - k < 100) {
              var dtEnd = modified.indexOf('"', dtStart + 13);
              console.log(
                '  [dry-run] inject ' + modified.slice(dtStart, dtEnd + 1) + ' into <Button>',
              );
              count++;
              k = dtEnd + 1;
            }
          }
        }
        if (count > 0)
          console.log(
            '  [dry-run] ' +
              count +
              '+ injections for entity="' +
              entity +
              '" (pass --apply-testids to apply)',
          );
      }
    }
  } catch (e) {
    if (e.message) console.warn('  data-testid: skip (' + e.message.slice(0, 80) + ')');
  }

  var globalName = 'Block__' + sanitizeGlobalName(blockId);
  var bundleFile = 'b-v' + ver + '.bundle.js';
  var bundlePath = join(blockDir, bundleFile);
  var htmlFile = 'b-v' + ver + '.html';
  var htmlPath = join(blockDir, htmlFile);

  // 候选 2 烘焙收敛:源码以裸标识符 alioth-prototype-shell 导入共享壳 ⇒
  // esbuild alias 到全局垫片(运行时读 AliothGatewayShell),壳不再烘焙进 bundle
  // alias 无条件传(esbuild 惰性:仅当传递图内有人 import 裸标识符才解析)——App/Block
  // 会经相对路径导入 Modules,入口自身检测覆盖不了传递面(2026-10-12 mall-erp App 实测:
  // order 模块改裸标识符后 App 构建报 Could not resolve)
  var shellAlias = assembly.shim
    ? ' --alias:alioth-prototype-shell=' + JSON.stringify(assembly.shim)
    : '';
  var dubheDefine = dubheCommandDefine(assembly);
  var cmd =
    JSON.stringify(ESBUILD_BIN) + ' ' +
    JSON.stringify(srcFile) +
    ' --bundle --format=iife --global-name=' +
    globalName +
    ' --jsx=automatic --external:react --external:react-dom' +
    shellAlias +
    dubheDefine +
    // 字体 asset loader（prototype-base.css @font-face 引用 vendor/fonts/*.woff2）——
    // 缺省 esbuild 对未知扩展报 "No loader is configured"，Block/Module/App 构建
    // 全部失败（2026-08-22 实测 AppAgent Block gate 5 次重试耗尽）
    ' --loader:.woff2=file --loader:.woff=file --loader:.ttf=file --loader:.otf=file' +
    PROTOTYPE_ESBUILD_PRODUCTION_ASSET_FLAGS +
    ' --asset-names=assets/[name]-[hash]' +
    ' --outfile=' +
    JSON.stringify(bundlePath);
  console.log('  esbuild: ' + cmd.substring(0, 120) + '...');
  execSync(cmd, { stdio: 'pipe' });
  console.log('  Bundle: ' + bundleFile);

  var shellPath = join(ROOT, '.agents/skills/alioth-design/references/shells/block-shell.tsx');
  var shellMod = await import(shellPath);
  var html = shellMod.renderBlockShell({
    title: blockId + ' \u00b7 ' + ns,
    rootPath: rootPathFor(htmlPath),
    bundleJs: bundleFile,
    blockId: blockId,
    globalName: globalName,
    name: blockId,
    tokensCss: PROTOTYPE_BASE_CSS_CONTENT,
    iconPool: ICON_POOL_CONTENT,
    sharedShell: readFileSync(bundlePath, 'utf8').includes('AliothGatewayShell'),
    design: assembly.metadata,
  });
  var gitSha = '';
  try {
    gitSha = execSync('git rev-parse --short HEAD', { encoding: 'utf-8' }).trim();
  } catch (e) {}
  var vc = '<!-- Block b-v' + ver + ' | Source: git-sha-' + gitSha + ' -->';
  html = vc + '\n' + designMetadataComment(assembly.metadata) + '\n' + html;
  // Final HTML emitted; postAuditHtml then runs CSS + prototype-reference evaluator on this file
  html = injectFeedbackOverlay(html, ns, htmlPath);
  writeFileSync(htmlPath, html, 'utf-8');
  console.log('  HTML: ' + htmlFile);
  postAuditHtml(htmlPath);
  // prototypeVersion 回写（生成器治理：骨架 v1 占位随构建迭代更新，防悬空引用）
  try {
    var pvPath = join(blockDir, 'block.json');
    if (!existsSync(pvPath)) {
      // Prototypes 目录无 block.json——回写 Sources 侧（block.json 唯一真相源在 Sources/Blocks/{id}/）。
      // 层级感知（布局契约 preproc-layout.mjs）：Gateway = Sources/Apps、OpenActivity = Sources/Open。
      var isOpenTierB = blockDir.indexOf(join('Prototypes', 'Open')) >= 0;
      var appsPvB = join(sourcesKindDir(ns, 'Blocks'), blockId, 'block.json');
      var openPvB = join(ROOT, 'Pre-Proc', ns, 'Sources', 'Open', 'Blocks', blockId, 'block.json');
      var candidatesB = isOpenTierB ? [openPvB, appsPvB] : [appsPvB, openPvB];
      var srcPv = candidatesB.find(function (p) {
        return existsSync(p);
      });
      if (srcPv) pvPath = srcPv;
    }
    if (existsSync(pvPath)) {
      var pvJson = readJson(pvPath);
      if (pvJson.prototypeVersion !== 'b-v' + ver) {
        pvJson.prototypeVersion = 'b-v' + ver;
        writeJson(pvPath, pvJson);
        console.log('  prototypeVersion -> b-v' + ver);
      }
    }
  } catch (e) {
    console.warn('  ⚠ prototypeVersion 回写失败: ' + (e.message || e));
  }
  // Auto-sync prototype to Sources/ directory for Vite middleware serving
  try {
    var syncScript = join(ROOT, 'scripts', 'sync-prototype.sh');
    if (existsSync(syncScript)) {
      execSync('bash ' + JSON.stringify(syncScript) + ' ' + JSON.stringify(htmlPath), { stdio: 'pipe', env: { ...process.env, ALIOTH_PROTOTYPE_ROOT: sourceRepoRoot(srcFile) } });
      console.log('  ✓ Synced to Sources/');
    }
  } catch (e) {
    console.warn('  ⚠ Auto-sync failed: ' + (e.message || e));
  }
}


// ── 共享壳 bundle 重出(候选 2「烘焙」收敛试点)────────────────────────────
// gateway-shell.tsx → vendor/gateway-shell.bundle.js(IIFE 全局 AliothGatewayShell;
// externals 与模块 bundle 同口径:react 家族走 html 的 UMD+require shim)。
// 壳修复只需重出本文件,全部外置引用的原型即时生效(m-v*.bundle 不再冻结烘焙壳)。
//
// 并发安全（多会话同时 build 时会交错重写同一产物）：本函数是**全仓唯一**写该产物的地方 ⇒
//   ① 进程间锁（`.tmp/prototype-shell.lock`，`wx` 独占 + 持有者进程已死/超时即夺取）串行化 esbuild 调用
//      —— 锁落 `.tmp/`（`.gitignore:221` 覆盖）：被 SIGKILL 时残留不会以 `??` 污染**共享 checkout** 的
//      `git status`（vendor 目录只忽略 `*.bundle.js`，`.lock` 不在其列）；
//   ② esbuild 先写**同目录**临时文件（`--asset-names=assets/…` 相对 outfile 目录解析，MUST 同目录），
//      完成后 `rename` 原子替换——读者只见旧版或新版完整文件；临时名以 `.bundle.js` 结尾 ⇒ 被既有
//      `vendor/*.bundle.js` 忽略规则覆盖，异常退出也不产生未跟踪噪声。
function sleepMs(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

/** 锁文件里记录的 pid 是否仍存活（EPERM = 活着但不属于本用户）。 */
function pidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e && e.code === 'EPERM';
  }
}

function withBuildLock(lockPath, timeoutMs, fn) {
  var start = Date.now();
  mkdirSync(dirname(lockPath), { recursive: true });
  for (;;) {
    try {
      var fd = openSync(lockPath, 'wx');
      try {
        writeSync(fd, String(process.pid));
      } finally {
        closeSync(fd);
      }
      break;
    } catch (e) {
      if (e.code !== 'EEXIST') throw e;
      // 陈旧锁夺取：持有者已退出（pid 不存活）即时夺取；pid 不可读/无该信息时按 mtime 兜底
      try {
        var raw = readFileSync(lockPath, 'utf8').trim();
        var holder = Number.parseInt(raw, 10);
        var stale =
          Number.isNaN(holder) || !pidAlive(holder)
            ? holder !== process.pid &&
              (!Number.isNaN(holder) || Date.now() - statSync(lockPath).mtimeMs > 120000)
            : false;
        if (stale) {
          unlinkSync(lockPath);
          continue;
        }
      } catch {}
      if (Date.now() - start > timeoutMs) {
        throw new Error('等待共享壳 bundle 构建锁超时: ' + lockPath);
      }
      sleepMs(50);
    }
  }
  try {
    return fn();
  } finally {
    try {
      unlinkSync(lockPath);
    } catch {}
  }
}

function refreshSharedShell() {
  var shellSrc = join(ROOT, '.agents/skills/alioth-design/references/gateway-shell.tsx');
  var outFile = join(ROOT, '.agents/skills/alioth-design/references/vendor/gateway-shell.bundle.js');
  var lockPath = join(ROOT, '.tmp', 'prototype-shell.lock');
  // 临时产物：同目录（assets 相对解析）+ `.bundle.js` 结尾（命中 vendor/*.bundle.js 忽略规则）
  var tmpOut = join(
    dirname(outFile),
    'gateway-shell.tmp-' + process.pid + '.bundle.js',
  );
  var baseCmd =
    JSON.stringify(ESBUILD_BIN) + ' ' + JSON.stringify(shellSrc) +
    ' --bundle --format=iife --global-name=AliothGatewayShell' +
    ' --jsx=automatic --external:react --external:react-dom --external:react-dom/client --external:react/jsx-runtime' +
    ' --loader:.woff2=file --loader:.woff=file --loader:.ttf=file --loader:.otf=file' +
    PROTOTYPE_ESBUILD_PRODUCTION_ASSET_FLAGS +
    ' --asset-names=assets/[name]-[hash]';
  withBuildLock(lockPath, 120000, function () {
    try {
      execSync(baseCmd + ' --outfile=' + JSON.stringify(tmpOut), { stdio: 'pipe' });
      renameSync(tmpOut, outFile);
    } finally {
      try {
        unlinkSync(tmpOut);
      } catch {}
    }
  });
  console.log('  Shared shell bundle -> ' + relative(ROOT, outFile));
}

async function buildModule(moduleDir, moduleName, ns, sceneRefs) {
  var srcFile = join(moduleDir, 'llm-tsx', 'module.tsx');
  if (!existsSync(srcFile)) {
    console.error('  No module.tsx in ' + moduleDir);
    return;
  }
  var assembly = selectPrototypeAssembly(
    resolveSourceTarget(srcFile, buildOptions),
    loadSourceProfiles(srcFile),
  );
  runPreChecks(srcFile, 'module', moduleName, precheckForProfile(assembly.precheckProfile, srcFile, 'module', moduleName, assembly.metadata.profile));
  // 共享壳是运行时全局（shim 从 AliothGatewayShell 取值）；vendor bundle 是生成物，
  // 不得假设工作树已有（2026-10-20 实测 merge 后缺失 ⇒ Module/App 全部 Script error）。
  refreshSharedShell();

  var globalName = 'Module__' + sanitizeGlobalName(moduleName);
  var ver = computeNextVersion(moduleDir, 'm');
  var bundleFile = 'm-v' + ver + '.bundle.js';
  var bundlePath = join(moduleDir, bundleFile);
  var htmlPath = join(moduleDir, 'm-v' + ver + '.html');

  // 候选 2 烘焙收敛:源码以裸标识符 alioth-prototype-shell 导入共享壳 ⇒
  // esbuild alias 到全局垫片(运行时读 AliothGatewayShell),壳不再烘焙进 bundle
  // alias 无条件传(esbuild 惰性:仅当传递图内有人 import 裸标识符才解析)——App/Block
  // 会经相对路径导入 Modules,入口自身检测覆盖不了传递面(2026-10-12 mall-erp App 实测:
  // order 模块改裸标识符后 App 构建报 Could not resolve)
  var shellAlias = assembly.shim
    ? ' --alias:alioth-prototype-shell=' + JSON.stringify(assembly.shim)
    : '';
  var dubheDefine = dubheCommandDefine(assembly);
  var cmd =
    JSON.stringify(ESBUILD_BIN) + ' ' +
    JSON.stringify(srcFile) +
    ' --bundle --format=iife --global-name=' +
    globalName +
    ' --jsx=automatic --external:react --external:react-dom' +
    shellAlias +
    dubheDefine +
    // 字体 asset loader（prototype-base.css @font-face 引用 vendor/fonts/*.woff2）——
    // 缺省 esbuild 对未知扩展报 "No loader is configured"，Block/Module/App 构建
    // 全部失败（2026-08-22 实测 AppAgent Block gate 5 次重试耗尽）
    ' --loader:.woff2=file --loader:.woff=file --loader:.ttf=file --loader:.otf=file' +
    PROTOTYPE_ESBUILD_PRODUCTION_ASSET_FLAGS +
    ' --asset-names=assets/[name]-[hash]' +
    ' --outfile=' +
    JSON.stringify(bundlePath);
  console.log('  esbuild: ' + cmd.substring(0, 120) + '...');
  execSync(cmd, { stdio: 'pipe' });

  var shellPath = join(ROOT, '.agents/skills/alioth-design/references/shells/module-shell.tsx');
  var shellMod = await import(shellPath);
  var html = shellMod.renderModuleShell({
    title: moduleName + ' \u00b7 ' + ns,
    rootPath: rootPathFor(htmlPath),
    bundleJs: bundleFile,
    bodyClass: moduleName,
    globalName: globalName,
    name: moduleName,
    tokensCss: PROTOTYPE_BASE_CSS_CONTENT,
    iconPool: ICON_POOL_CONTENT,
    sharedShell: readFileSync(bundlePath, 'utf8').includes('AliothGatewayShell'),
    design: assembly.metadata,
  });
  var gitSha = '';
  try {
    gitSha = execSync('git rev-parse --short HEAD', { encoding: 'utf-8' }).trim();
  } catch (e) {}
  var vc =
    '<!-- Module m-v' +
    ver +
    ' | scenes: ' +
    (sceneRefs || '?') +
    ' | Source: git-sha-' +
    gitSha +
    ' -->';
  html = vc + '\n' + designMetadataComment(assembly.metadata) + '\n' + html;
  // Final HTML emitted; postAuditHtml then runs CSS + prototype-reference evaluator on this file
  html = injectFeedbackOverlay(html, ns, htmlPath);
  writeFileSync(htmlPath, html, 'utf-8');
  console.log('  Module: m-v' + ver + '.html (' + bundleFile + ')');
  postAuditHtml(htmlPath);
  // prototypeVersion 回写（生成器治理：骨架 v1 占位随构建迭代更新）
  try {
    var pvPath = join(moduleDir, 'module.json');
    if (!existsSync(pvPath)) {
      // Prototypes 目录无 module.json——回写 Sources 侧（module.json 唯一真相源在 Sources/Modules/{id}/）。
      // 层级感知（布局契约 preproc-layout.mjs）：Gateway = Sources/Apps、OpenActivity = Sources/Open；
      // 按**原型自身所在层级**优先匹配，避免 Open 单元被写到 Apps 侧（或反之）。
      var isOpenTier = moduleDir.indexOf(join('Prototypes', 'Open')) >= 0;
      var appsPv = join(sourcesKindDir(ns, 'Modules'), moduleName, 'module.json');
      var openPv = join(ROOT, 'Pre-Proc', ns, 'Sources', 'Open', 'Modules', moduleName, 'module.json');
      var candidates = isOpenTier ? [openPv, appsPv] : [appsPv, openPv];
      var srcPv = candidates.find(function (p) {
        return existsSync(p);
      });
      if (srcPv) pvPath = srcPv;
    }
    if (existsSync(pvPath)) {
      var pvJson = readJson(pvPath);
      if (pvJson.prototypeVersion !== 'm-v' + ver) {
        pvJson.prototypeVersion = 'm-v' + ver;
        writeJson(pvPath, pvJson);
        console.log('  prototypeVersion -> m-v' + ver);
      }
    }
  } catch (e) {
    console.warn('  ⚠ prototypeVersion 回写失败: ' + (e.message || e));
  }
  // Auto-sync prototype to Sources/ directory for Vite middleware serving
  try {
    var syncScript = join(ROOT, 'scripts', 'sync-prototype.sh');
    if (existsSync(syncScript)) {
      execSync('bash ' + JSON.stringify(syncScript) + ' ' + JSON.stringify(htmlPath), { stdio: 'pipe', env: { ...process.env, ALIOTH_PROTOTYPE_ROOT: sourceRepoRoot(srcFile) } });
      console.log('  ✓ Synced to Sources/');
    }
  } catch (e) {
    console.warn('  ⚠ Auto-sync failed: ' + (e.message || e));
  }
}

async function buildApp(appDir, appCode, ns, moduleRefs) {
  var srcFile = join(appDir, 'llm-tsx', 'app.tsx');
  if (!existsSync(srcFile)) {
    console.error('  No app.tsx in ' + appDir);
    return;
  }
  var assembly = selectPrototypeAssembly(
    resolveSourceTarget(srcFile, buildOptions),
    loadSourceProfiles(srcFile),
  );
  runPreChecks(srcFile, 'app', appCode, precheckForProfile(assembly.precheckProfile, srcFile, 'app', appCode, assembly.metadata.profile));
  // 同 buildModule：共享壳 vendor bundle 为生成物，构建前幂等重出。
  refreshSharedShell();
  var globalName = 'App__' + sanitizeGlobalName(appCode);
  // 输出落源文件旁（与 buildModule 一致）：Gateway App = Prototypes/Apps/{code}，
  // OpenActivity App = Prototypes/Open/Apps/{code}——不再按约定路径硬编码。
  var protoDir = appDir;
  var ver = computeNextVersion(protoDir, 'a');
  var bundleFile = 'a-v' + ver + '.bundle.js';
  var bundlePath = join(protoDir, bundleFile);
  var htmlPath = join(protoDir, 'a-v' + ver + '.html');

  // 候选 2 烘焙收敛:源码以裸标识符 alioth-prototype-shell 导入共享壳 ⇒
  // esbuild alias 到全局垫片(运行时读 AliothGatewayShell),壳不再烘焙进 bundle
  // alias 无条件传(esbuild 惰性:仅当传递图内有人 import 裸标识符才解析)——App/Block
  // 会经相对路径导入 Modules,入口自身检测覆盖不了传递面(2026-10-12 mall-erp App 实测:
  // order 模块改裸标识符后 App 构建报 Could not resolve)
  var shellAlias = assembly.shim
    ? ' --alias:alioth-prototype-shell=' + JSON.stringify(assembly.shim)
    : '';
  var dubheDefine = dubheCommandDefine(assembly);
  var cmd =
    JSON.stringify(ESBUILD_BIN) + ' ' +
    JSON.stringify(srcFile) +
    ' --bundle --format=iife --global-name=' +
    globalName +
    ' --jsx=automatic --external:react --external:react-dom' +
    shellAlias +
    dubheDefine +
    // 字体 asset loader（prototype-base.css @font-face 引用 vendor/fonts/*.woff2）——
    // 缺省 esbuild 对未知扩展报 "No loader is configured"，Block/Module/App 构建
    // 全部失败（2026-08-22 实测 AppAgent Block gate 5 次重试耗尽）
    ' --loader:.woff2=file --loader:.woff=file --loader:.ttf=file --loader:.otf=file' +
    PROTOTYPE_ESBUILD_PRODUCTION_ASSET_FLAGS +
    ' --asset-names=assets/[name]-[hash]' +
    ' --outfile=' +
    JSON.stringify(bundlePath);
  console.log('  esbuild: ' + cmd.substring(0, 120) + '...');
  execSync(cmd, { stdio: 'pipe' });

  var shellPath = join(ROOT, '.agents/skills/alioth-design/references/shells/app-shell.tsx');
  var shellMod = await import(shellPath);
  var html = shellMod.renderAppShell({
    title: appCode + ' \u00b7 ' + ns,
    rootPath: rootPathFor(htmlPath),
    bundleJs: bundleFile,
    globalName: globalName,
    name: appCode,
    tokensCss: PROTOTYPE_BASE_CSS_CONTENT,
    iconPool: ICON_POOL_CONTENT,
    sharedShell: readFileSync(bundlePath, 'utf8').includes('AliothGatewayShell'),
    design: assembly.metadata,
  });
  var gitSha = '';
  try {
    gitSha = execSync('git rev-parse --short HEAD', { encoding: 'utf-8' }).trim();
  } catch (e) {}
  var vc =
    '<!-- App a-v' +
    ver +
    ' | modules: ' +
    (moduleRefs || '?') +
    ' | Source: git-sha-' +
    gitSha +
    ' -->';
  html = vc + '\n' + designMetadataComment(assembly.metadata) + '\n' + html;
  // Final HTML emitted; postAuditHtml then runs CSS + prototype-reference evaluator on this file
  html = injectFeedbackOverlay(html, ns, htmlPath);
  writeFileSync(htmlPath, html, 'utf-8');
  console.log('  App: a-v' + ver + '.html (' + bundleFile + ')');
  postAuditHtml(htmlPath);

  // Auto-sync prototype to Sources/ directory for Vite middleware serving
  try {
    var syncScript = join(ROOT, 'scripts', 'sync-prototype.sh');
    if (existsSync(syncScript)) {
      execSync('bash ' + JSON.stringify(syncScript) + ' ' + JSON.stringify(htmlPath), { stdio: 'pipe', env: { ...process.env, ALIOTH_PROTOTYPE_ROOT: sourceRepoRoot(srcFile) } });
      console.log('  ✓ Synced to Sources/');
    }
  } catch (e) {
    console.warn('  ⚠ Auto-sync failed: ' + (e.message || e));
  }
}

function cmdPrepareBlockDistribution(args) {
  const ns = args[0];
  const name = args[1];
  if (!ns || !name) {
    console.error('Usage: prepare-block-distribution <namespace> <module> [--briefs <json>]');
    exit(1);
  }
  var briefsFile = null;
  if (args[2] === '--briefs' && args[3]) {
    briefsFile = resolve(ROOT, args[3]);
  }
  const modJsonPath = join(sourcesKindDir(ns, 'Modules'), name, 'module.json');
  if (!existsSync(modJsonPath)) {
    console.error('module.json not found: ' + modJsonPath);
    exit(1);
  }
  const mod = readJson(modJsonPath);
  var sceneAssembly = (mod.blockAssembly && mod.blockAssembly.blocks) || [];
  if (sceneAssembly.length === 0) {
    console.error('No scenes in module.json');
    exit(1);
  }
  const modDir = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Modules', name);
  const mode = 'esm';
  console.log('  Mode: ' + mode + ' (llm-tsx/module.tsx ESM pipeline)');
  var briefs = {};
  if (briefsFile) {
    briefs = readJson(briefsFile);
    console.log('  Scene briefs loaded: ' + Object.keys(briefs).length);
  }
  const scenes = [];
  var needsSubagent = 0,
    needsScaffold = 0;
  for (const entry of sceneAssembly) {
    const sid = entry.id;
    const srcDir = join(sourcesKindDir(ns, 'Blocks'), sid);
    const protoDir = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Blocks', sid);
    const blockJsonPath = join(srcDir, 'block.json');
    const briefPath = join(srcDir, 'block-brief.json');
    const hasProto = existsSync(join(protoDir, 'llm-tsx', 'block.tsx'));
    const hasBrief = existsSync(briefPath);
    if (briefs[sid]) {
      mkdirSync(srcDir, { recursive: true });
      writeJson(briefPath + '.tmp', briefs[sid]);
      renameSync(briefPath + '.tmp', briefPath);
    }
    if (!existsSync(blockJsonPath) || !hasProto) {
      needsScaffold++;
      mkdirSync(srcDir, { recursive: true });
      mkdirSync(protoDir, { recursive: true });
      if (!existsSync(blockJsonPath)) {
        const scJson = {
          id: sid,
          name: entry.name || sid,
          namespace: ns,
          // aliothVersion 是 block.json 的 REQUIRED 键（BLOCK_SCHEMA §1，check-block-json R2）——
          // 取值口径与 scripts/ontology/auto-fix-versions.ts 一致：MODEL_VERSION env，默认 10.0.0
          aliothVersion: process.env.MODEL_VERSION || '10.0.0',
          factors: [],
          flows: [{ id: sid + '-browse', name: entry.name || sid, steps: 1 }],
          workbenchPosts: [],
          version: '0.1.0',
          sharing: { mode: 'single', ownerModule: ns + '/' + name, consumers: [] },
        };
        writeJson(blockJsonPath + '.tmp', scJson);
        renameSync(blockJsonPath + '.tmp', blockJsonPath);
        console.log('  ✓ block.json: ' + blockJsonPath);
      }
      if (!hasProto) {
        // Create llm-tsx/block.tsx stub for ESM pipeline
        mkdirSync(join(protoDir, 'llm-tsx'), { recursive: true });
        var stub =
          "import { useState, useEffect, useRef } from 'react';\n\n" +
          '/* Mock data */\nvar MOCK = [];\n\n' +
          '/* Main component */\n' +
          'export default function Block() {\n' +
          "  return React.createElement('div', { className: 'p-6' },\n" +
          "    React.createElement('h2', null, '" +
          sid +
          "'),\n" +
          '  );\n' +
          '}\n';
        writeFileSync(join(protoDir, 'llm-tsx', 'block.tsx'), stub, 'utf-8');
        console.log('  \u2713 llm-tsx/block.tsx: ' + join(protoDir, 'llm-tsx', 'block.tsx'));
      }
      scenes.push({ id: sid, name: entry.name || sid, status: 'scaffolded' });
    } else if (!hasBrief && Object.keys(briefs).length === 0) {
      needsSubagent++;
      scenes.push({ id: sid, name: entry.name || sid, status: 'needs-content' });
    } else {
      scenes.push({ id: sid, name: entry.name || sid, status: 'ready' });
    }
  }
  // Write distribution state
  const distPath = join(sourcesKindDir(ns, 'Modules'), name,
  '.distribution-state.json',);
  const state = {
    ns: ns,
    module: name,
    preparedAt: new Date().toISOString(),
    mode: mode,
    scenes: Object.fromEntries(scenes.map((s) => [s.id, { status: s.status, name: s.name }])),
    allReady: needsSubagent === 0 && needsScaffold === 0,
  };
  writeJson(distPath + '.tmp', state);
  renameSync(distPath + '.tmp', distPath);
  // Output summary
  console.log('\n═══ Distribution Status ═══');
  console.log(
    '  Module: ' + ns + '/' + name + ' (' + sceneAssembly.length + ' scenes, mode: ' + mode + ')',
  );
  for (const s of scenes) {
    const icon = s.status === 'ready' ? '✅' : s.status === 'scaffolded' ? '🔧' : '⏳';
    console.log('  ' + icon + ' [' + s.status + '] ' + s.id);
  }
  var ready = scenes.filter((s) => s.status === 'ready').length;
  console.log(
    '  Ready: ' + ready + ' | Needs content: ' + needsSubagent + ' | Scaffolded: ' + needsScaffold,
  );
  if (needsSubagent > 0) {
    console.log('\n═══ Subagent Plan ═══');
    console.log('Blocks needing LLM content:');
    for (const s of scenes) {
      if (s.status === 'needs-content') {
        var bp = relative(ROOT, join(sourcesKindDir(ns, 'Blocks'), s.id, 'block-brief.json'));
        var target = 'llm-tsx/block.tsx';
        console.log('  → ' + s.id + ' (' + s.name + ')');
        console.log('    Brief:   ' + bp + ' (write first, then re-run prepare)');
        console.log(
          '    Subagent: skill://alioth-block Track 1 → create ' +
            target +
            ' in ' +
            join('Pre-Proc', ns, 'Prototypes', 'Blocks', s.id),
        );
      }
    }
    console.log('\nAfter subagents complete, run:');
    console.log('  bun scripts/prototype-tool.js collect-block-results ' + ns + ' ' + name);
  }
}

async function cmdCollectBlockResults(args) {
  const ns = args[0],
    name = args[1];
  if (!ns || !name) {
    console.error('Usage: collect-block-results <namespace> <module>');
    exit(1);
  }
  const distPath = join(sourcesKindDir(ns, 'Modules'), name,
  '.distribution-state.json',);
  const modJsonPath = join(sourcesKindDir(ns, 'Modules'), name, 'module.json');
  if (!existsSync(modJsonPath)) {
    console.error('module.json not found.');
    exit(1);
  }

  // ESM-only mode (traditional babel pipeline removed)
  var mode = 'esm';
  var state = {};
  if (existsSync(distPath)) {
    state = readJson(distPath);
  }

  const mod = readJson(modJsonPath);
  var sceneAssembly = (mod.blockAssembly && mod.blockAssembly.blocks) || [];
  var failures = 0,
    success = 0;

  // ESM mode: validate llm-tsx/block.tsx for each scene, then build --all
  for (const entry of sceneAssembly) {
    const sid = entry.id;
    const tsxFile = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Blocks', sid, 'llm-tsx', 'block.tsx');
    if (!existsSync(tsxFile)) {
      console.error('  \u274c No llm-tsx/block.tsx: ' + sid);
      failures++;
      continue;
    }
    const pc = readFileSync(tsxFile, 'utf-8');
    if (pc.indexOf('export default function') < 0 && pc.indexOf('export default ') < 0) {
      console.error('  \u274c No export default in: ' + sid + ' (' + tsxFile + ')');
      failures++;
      continue;
    }
    console.log('  \u2705 ' + sid + ' (llm-tsx/block.tsx)');
    success++;
  }
  console.log('\n\u2550\u2550\u2550 Result: ' + success + '/' + (success + failures) + ' valid');
  if (failures > 0) {
    console.error('  \u274c Fix ' + failures + ' scene(s) and re-run.');
    exit(1);
  }
  console.log('\nBuilding all scenes + module via esbuild...');
  await buildAll(join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Modules', name));
  console.log('\n\u2705 ESM distribution complete (m-v{N}.html built from tsx chain).');
  // Update state
  state.collectedAt = new Date().toISOString();
  state.allReady = true;
  state.mode = mode;
  writeJson(distPath + '.tmp', state);
  renameSync(distPath + '.tmp', distPath);
}

var buildOptions = {};

async function cmdBuild(args) {
  if (args.length < 1) {
    console.error('Usage: build <file-path> [--all]');
    exit(1);
  }
  console.log(
    'check [dir]  预检+补建缺失 block.tsx 并**真构建**（升版本/写产物/同步 Sources；非只读校验）',
  );

  // --all mode: build all scenes + module from module.json
  if (args[0] === '--all') {
    if (args.length < 2) {
      console.error('Usage: build --all <module-path>');
      exit(1);
    }
    return await buildAll(args[1]);
  }

  buildOptions = {};
  for (var optionIndex = 1; optionIndex < args.length; optionIndex++) {
    if (
      args[optionIndex] === '--host' ||
      args[optionIndex] === '--platform' ||
      args[optionIndex] === '--declaration'
    )
      buildOptions[args[optionIndex].slice(2)] = args[optionIndex + 1];
  }
  var srcPath = resolve(ROOT, args[0]);
  if (!existsSync(srcPath)) {
    console.error('Not found: ' + srcPath);
    exit(1);
  }

  var isScene = srcPath.indexOf('/Blocks/') >= 0 && srcPath.indexOf('/llm-tsx/') >= 0;
  var isModule = srcPath.indexOf('/Modules/') >= 0 && srcPath.indexOf('/llm-tsx/module.tsx') >= 0;
  var isApp = srcPath.indexOf('/Apps/') >= 0 && srcPath.indexOf('/llm-tsx/') >= 0;

  if (!isScene && !isModule && !isApp) {
    console.error('Cannot determine layer from path: ' + srcPath);
    exit(1);
  }

  var pp = srcPath.indexOf('/Pre-Proc/');
  if (pp < 0) {
    console.error('Path not under Pre-Proc/');
    exit(1);
  }
  var rest = srcPath.substring(pp + 10);
  var ns = rest.substring(0, rest.indexOf('/'));

  try {
    if (isScene) {
      var blockDir = dirname(dirname(srcPath));
      var blockId = blockDir.substring(blockDir.lastIndexOf('/') + 1);
      var ver = computeNextVersion(blockDir, 'b');
      console.log('Build Block: ' + blockId + ' (v' + ver + ')');
      await buildBlock(blockDir, blockId, ns, ver);
      var modules = findModulesByBlock(ns, blockId);
      for (const m of modules) {
        var mDir = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Modules', m.name);
        if (existsSync(join(mDir, 'llm-tsx', 'module.tsx'))) {
          console.log('  Cascade to Module: ' + m.name);
          await buildModule(mDir, m.name, ns, blockId + '(b-v' + ver + ')');
          var apps = findAppsByModule(ns, m.name);
          for (const a of apps) {
            // 权威 App 源在 Prototypes/Apps/（见 module 级联注释）
            var appProto = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Apps', a.code);
            var appDir = existsSync(join(appProto, 'llm-tsx', 'app.tsx'))
              ? appProto
              : join(ROOT, 'Pre-Proc', ns, 'Apps', a.code);
            if (existsSync(join(appDir, 'llm-tsx', 'app.tsx'))) {
              console.log('    Cascade to App: ' + a.code);
              await buildApp(appDir, a.code, ns, m.name + '(m-v?)');
            }
          }
        }
      }
    } else if (isModule) {
      var modDir = dirname(dirname(srcPath));
      var moduleName = modDir.substring(modDir.lastIndexOf('/') + 1);
      var modVer = computeNextVersion(modDir, 'm');
      console.log('Build Module: ' + moduleName + ' (m-v' + modVer + ')');
      // Resolve sceneRefs from module.json so the HTML comment lists real blocks
      // module.json 定位：ns Sources 优先；**Open 门户模块**（`Prototypes/Open/Modules/{name}`）的契约
      // 在 `Pre-Proc/{ns}/Open/Apps/{app}/Modules/{name}/module.json`（Sources 侧无镜像）——
      // 缺失时 scenes 元数据解析为 `?`，Build Metadata 评分降级（2026-09-25 实证）。
      // Open 层不存在（已迁移到 Sources/Apps 的 ns，如 SE/Alioth）时 fs.globSync 在
      // Bun 下对不存在的 base 直接抛 ENOENT ⇒ 先判目录存在（与 findAppsByModule 同口径）。
      var openAppsDir = join(ROOT, 'Pre-Proc', ns, 'Open', 'Apps');
      var modJsonCandidates = [
        join(sourcesKindDir(ns, 'Modules'), moduleName, 'module.json'),
        ...(existsSync(openAppsDir)
          ? globSync(join(openAppsDir, '*', 'Modules', moduleName, 'module.json'))
          : []),
      ];
      var modSceneRefs = '';
      for (const modJsonPath of modJsonCandidates) {
        try {
          var modJson = readJson(modJsonPath);
          var modBlocks =
            (modJson.blockAssembly && modJson.blockAssembly.blocks) || [];
          modSceneRefs = modBlocks
            .map(function (b) {
              return b.id;
            })
            .join(',');
          if (modSceneRefs) break;
        } catch (e) {
          // 候选不存在/不可解析 → 试下一个
        }
      }
      await buildModule(modDir, moduleName, ns, modSceneRefs || '');
      var apps = findAppsByModule(ns, moduleName);
      for (const a of apps) {
        // 权威 App 源在 Prototypes/Apps/{code}/llm-tsx/app.tsx；Pre-Proc/{ns}/Apps/
        // 下残留的 scaffold 默认 llm-tsx（相对深度错误 + lifecycle 幽灵导入）不得
        // 被级联构建（2026-09-09 实证：module 构建尾段 App 集成 5 个解析错误）
        var appProto = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Apps', a.code);
        var appDir = existsSync(join(appProto, 'llm-tsx', 'app.tsx'))
          ? appProto
          : join(ROOT, 'Pre-Proc', ns, 'Apps', a.code);
        if (existsSync(join(appDir, 'llm-tsx', 'app.tsx'))) {
          console.log('  Cascade to App: ' + a.code);
          await buildApp(appDir, a.code, ns, moduleName + '(m-v' + modVer + ')');
        }
      }
    } else if (isApp) {
      var appDir = dirname(dirname(srcPath));
      var appCode = appDir.substring(appDir.lastIndexOf('/') + 1);
      var appVer = computeNextVersion(appDir, 'a');
      console.log('Build App: ' + appCode + ' (a-v' + appVer + ')');
      await buildApp(appDir, appCode, ns, '');
    }
  } catch (e) {
    console.error('Build failed:', e.message);
    exit(1);
  }
}

async function cmdEval(args) {
  if (args.length < 1) {
    console.error('Usage: eval \u003chtml-path\u003e');
    exit(1);
  }
  var htmlPath = resolve(ROOT, args[0]);
  if (!existsSync(htmlPath)) {
    console.error('Not found: ' + htmlPath);
    exit(1);
  }
  console.log('Running prototype-reference evaluator on ' + htmlPath);
  try {
    execSync('bun scripts/eval/evaluate-prototype-reference.ts ' + JSON.stringify(htmlPath), {
      stdio: 'inherit',
      timeout: 30000,
    });
  } catch (e) {
    console.error('\u274c Evaluator failed');
    exit(e.status || 1);
  }
}

async function buildAll(modPath) {
  modPath = resolve(ROOT, modPath);
  var pp = modPath.indexOf('/Pre-Proc/');
  if (pp < 0) {
    console.error('Path not under Pre-Proc/');
    exit(1);
  }
  var rest = modPath.substring(pp + 10);
  var ns = rest.substring(0, rest.indexOf('/'));
  var modName = rest.match(/Modules\/([^/]+)/)?.[1];
  if (!modName) {
    console.error('Cannot extract module name');
    exit(1);
  }
  var modJsonPath = join(sourcesKindDir(ns, 'Modules'), modName, 'module.json');
  if (!existsSync(modJsonPath)) {
    console.error('module.json not found');
    exit(1);
  }
  var modJson = readJson(modJsonPath);
  // blockAssembly.blocks[] 单一真相源（legacy 顶层 blocks[] 已全仓清除，remove-compat-degrades）
  var scenes = (modJson.blockAssembly && modJson.blockAssembly.blocks) || [];
  console.log('\\nBuilding all ' + scenes.length + ' scenes for ' + modName);
  for (const s of scenes) {
    var blockDir = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Blocks', s.id);
    var blockFile = join(blockDir, 'llm-tsx', 'block.tsx');
    if (existsSync(blockFile)) {
      console.log('\\n  Block: ' + s.id);
      var ver = computeNextVersion(blockDir, 'b');
      await buildBlock(blockDir, s.id, ns, ver);
      var mods = findModulesByBlock(ns, s.id);
      for (const m of mods) {
        var md = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Modules', m.name);
        if (existsSync(join(md, 'llm-tsx', 'module.tsx'))) {
          await buildModule(md, m.name, ns, s.id + '(b-v' + ver + ')');
        }
      }
    } else {
      console.log('  [CREATE] ' + s.id);
      var meta = {};
      mkdirSync(join(blockDir, 'llm-tsx'), { recursive: true });
      var stub =
        "import { useState, useEffect, useRef } from 'react';\n\n" +
        '/* Mock data */\n' +
        'var MOCK = [];\n\n' +
        '/* Main component */\n' +
        'export default function ' +
        s.id.replace(/-/g, '_') +
        '() {\n' +
        "  return React.createElement('div', { className: 'p-6' },\n" +
        "    React.createElement('h2', null, '" +
        s.id +
        "'),\n" +
        '  );\n' +
        '}\n';
      writeFileSync(blockFile, stub, 'utf-8');
    }
  }
  // Final module rebuild to have consistent version
  var modDir = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Modules', modName);
  var modTsx = join(modDir, 'llm-tsx', 'module.tsx');
  if (existsSync(modTsx)) {
    var modVer = computeNextVersion(modDir, 'm');
    console.log('\\n  Module: ' + modName + ' (m-v' + modVer + ')');
    await buildModule(
      modDir,
      modName,
      ns,
      scenes
        .map(function (s) {
          return s.id;
        })
        .join(','),
    );
  }
}

var blockNameVariants = {
  'block-license-mgmt': 'LicensePage',
  'block-exchange-rate': 'ExchangeRatePage',
  'block-environment': 'EnvironmentPage',
  'block-theme': 'ThemePage',
  'block-language': 'LanguagePage',
  'block-unit-system': 'UnitSystemPage',
};

function extractBlockFromModule(ns, modName, blockId) {
  // Find the latest v{N}.html in the module prototype directory
  var modDir = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Modules', modName);
  var protoFiles = globSync(join(modDir, 'v*.html')).sort();
  if (protoFiles.length === 0) {
    console.error('  No module prototype v{N}.html found');
    return null;
  }
  var protoPath = protoFiles[protoFiles.length - 1];
  var html = readFileSync(protoPath, 'utf-8');

  // Component function name from block ID: block-unit-system → UnitSystemPage
  var parts = blockId.split('-');
  var compName =
    parts
      .map(function (p, i) {
        return i === 0
          ? p.charAt(0).toUpperCase() + p.slice(1)
          : p.charAt(0).toUpperCase() + p.slice(1);
      })
      .join('') + 'Page';
  // Also try CamelCase after scene- prefix
  var baseName = blockId
    .replace(/^scene-/, '')
    .split('-')
    .map(function (p) {
      return p.charAt(0).toUpperCase() + p.slice(1);
    })
    .join('');
  var altName = baseName + 'Page';
  var baseOnly =
    blockId
      .split('-')
      .map(function (p) {
        return p.charAt(0).toUpperCase() + p.slice(1);
      })
      .join('') + 'Page';
  var shortName = blockNameVariants[blockId] || '';

  // Try both names
  var names = [compName, altName, baseOnly, shortName];
  var funcIdx = -1;
  for (var ni = 0; ni < names.length; ni++) {
    if (names[ni]) {
      funcIdx = html.indexOf('function ' + names[ni] + '(');
      if (funcIdx >= 0) {
        compName = names[ni];
        break;
      }
    }
  }
  if (funcIdx < 0) {
    console.error('  Component function not found in prototype: ' + names.join('/'));
    return null;
  }

  // Extract the function
  var funcStart = funcIdx;
  var brace = 0,
    i;
  for (i = funcStart; i < html.length; i++) {
    if (html[i] === '{') brace++;
    else if (html[i] === '}') {
      brace--;
      if (brace === 0) break;
    }
  }
  if (brace !== 0) {
    console.error('  Could not find end of function');
    return null;
  }
  var funcCode = html.substring(funcStart, i + 1);

  // Extract MOCK data (closest preceding var MOCK = {...})
  var mockIdx = html.lastIndexOf('var MOCK = {', funcStart);
  var mockCode = '';
  if (mockIdx >= 0) {
    var brace = 0,
      j;
    for (j = mockIdx; j < html.length; j++) {
      if (html[j] === '{') brace++;
      else if (html[j] === '}') {
        brace--;
        if (brace === 0) {
          mockCode = html.substring(mockIdx, j + 1);
          break;
        }
      }
    }
  }

  funcCode = convertHCalls(funcCode);
  funcCode = normalizeICONS(funcCode);
  funcCode = stripReactImport(funcCode);
  funcCode = fixSVGRefs(funcCode);
  // Extract I18N dict from module prototype
  var i18nData = '';
  var i18nStart = html.indexOf("I18N.dict['zh-CN']");
  if (i18nStart >= 0) {
    var brace = 0,
      j;
    for (j = i18nStart; j < html.length; j++) {
      if (html[j] === '{') brace++;
      else if (html[j] === '}') {
        brace--;
        if (brace === 0) {
          i18nData = html.substring(i18nStart, j + 1);
          break;
        }
      }
    }
  }

  // Flatten the nested I18N dict into flat key→value pairs for build-time resolution
  var flatDict = {};
  if (i18nData) {
    var eqIdx = i18nData.indexOf('=');
    if (eqIdx >= 0) {
      var jsonStr = i18nData.substring(eqIdx + 1).trim();
      // Remove trailing semicolon if present
      if (jsonStr.charAt(jsonStr.length - 1) === ';')
        jsonStr = jsonStr.substring(0, jsonStr.length - 1);
      try {
        var parsed = JSON.parse(jsonStr);
        (function flatten(obj, prefix) {
          for (var k in obj) {
            if (obj.hasOwnProperty(k)) {
              var fullKey = prefix ? prefix + '.' + k : k;
              if (typeof obj[k] === 'string') flatDict[fullKey] = obj[k];
              else if (typeof obj[k] === 'object') flatten(obj[k], fullKey);
            }
          }
        })(parsed, '');
      } catch (e) {
        // If JSON parse fails, fall back to runtime resolution
        console.log('  [warn] Could not parse i18n dict for build-time resolution');
      }
    }
  }

  // Resolve t() calls at build time
  funcCode = resolveI18nCalls(funcCode, flatDict);
  var helperCode = '';
  var imports = "import { useState, useEffect, useRef, Fragment } from 'react';\n\n";
  var i18nStr = i18nData
    ? 'if(typeof I18N==="undefined"){var I18N={};I18N.dict={\'zh-CN\':{}};}' +
      i18nData.replace(/^I18N\.dict/, 'I18N.dict') +
      "\n\nfunction t(key) { return I18N.dict['zh-CN'][key] || key; }\n\n"
    : 'function t(key) { return key; }\n\n';
  var mock = mockCode ? mockCode + '\n\n' : '';

  // Extract helper functions used by the scene component
  var helpers = '';
  var helperNames = [
    'useLoadingState',
    'useFocusTrap',
    'function ConfirmDialog',
    'function statusTag',
    'function fmtMult',
    'function Skeleton',
    'function ErrorBanner',
    'var DIM_COLORS = {',
  ];
  helperNames.forEach(function (h) {
    // Find the function in html
    var idx = html.indexOf(h);
    if (idx >= 0) {
      // Find the function start (backwards to find 'function')
      var fnStart = html.lastIndexOf('function ', idx);
      if (fnStart < 0) {
        fnStart = idx;
      }
      // Find the closing brace
      var brace = 0;
      var fnEnd = fnStart;
      var foundOpen = false;
      while (fnEnd < html.length) {
        if (html[fnEnd] === '{') {
          brace++;
          foundOpen = true;
        } else if (html[fnEnd] === '}') {
          brace--;
          if (foundOpen && brace === 0) {
            fnEnd++;
            break;
          }
        }
        fnEnd++;
      }
      var code = html.substring(fnStart, fnEnd);
      code = convertHCalls(code);
      code = normalizeICONS(code);
      code = fixSVGRefs(code);
      code = resolveI18nCalls(code, flatDict);
    }
  });

  var comp = funcCode
    .replace('function ' + compName + '(', 'export default function ' + compName + '(')
    .replace('function ' + altName + '(', 'export default function ' + altName + '(');

  return imports + i18nStr + helperCode + mock + comp;
}
async function cmdCheck(args) {
  if (args.length < 1) {
    console.error('Usage: check <module-path>  （会补建缺失 block.tsx 并真构建，非只读校验）');
    exit(1);
  }
  var modPath = resolve(ROOT, args[0]);
  var pp = modPath.indexOf('/Pre-Proc/');
  if (pp < 0) {
    console.error('Path not under Pre-Proc/');
    exit(1);
  }
  var rest = modPath.substring(pp + 10);
  var ns = rest.substring(0, rest.indexOf('/'));
  var modName = rest.match(/Modules\/([^/]+)/)?.[1];
  if (!modName) {
    console.error('Cannot extract module name');
    exit(1);
  }

  var modJsonPath = join(sourcesKindDir(ns, 'Modules'), modName, 'module.json');
  if (!existsSync(modJsonPath)) {
    console.error('module.json not found: ' + modJsonPath);
    exit(1);
  }
  var modJson = readJson(modJsonPath);
  // blockAssembly.blocks 单一真相源（legacy 顶层 blocks[] 已全仓清除，remove-compat-degrades）
  var scenes = (modJson.blockAssembly && modJson.blockAssembly.blocks) || [];
  var assembly = modJson.blockAssembly || {};
  var blockMeta = {};
  (assembly.blocks || []).forEach(function (s) {
    blockMeta[s.id] = s;
  });

  var missing = [],
    present = [];
  scenes.forEach(function (s) {
    var blockFile = join(
      ROOT,
      'Pre-Proc',
      ns,
      'Prototypes',
      'Blocks',
      s.id,
      'llm-tsx',
      'block.tsx',
    );
    if (existsSync(blockFile)) {
      present.push(s.id);
    } else {
      missing.push(s.id);
    }
  });

  console.log('\\nModule: ' + modName + ' (' + ns + ')');
  console.log(
    '  Blocks: ' + scenes.length + ', Built: ' + present.length + ', Missing: ' + missing.length,
  );

  // Auto-create missing scenes
  if (missing.length > 0) {
    console.log('\\n  Creating ' + missing.length + ' missing scenes...');
    missing.forEach(function (id) {
      var blockDir = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Blocks', id, 'llm-tsx');
      mkdirSync(blockDir, { recursive: true });
      var blockFile = join(blockDir, 'block.tsx');
      // Try to extract from module prototype first
      var extracted = extractBlockFromModule(ns, modName, id);
      if (extracted) {
        writeFileSync(blockFile, extracted, 'utf-8');
        console.log('    Extracted: ' + id + ' from ' + modName + ' prototype');
      } else {
        // Fallback: create stub
        var meta = blockMeta[id] || { name: id, icon: 'layout' };
        var stub =
          "import { useState, useEffect, useRef } from 'react';\n\n" +
          '/* Mock data */\n' +
          'var MOCK = [];\n\n' +
          '/* Main component */\n' +
          'export default function ' +
          id.replace(/-/g, '_') +
          '() {\n' +
          "  return React.createElement('div', { className: 'p-6' },\n" +
          "    React.createElement('h2', null, '" +
          (meta.name || id) +
          "'),\n" +
          '  );\n' +
          '}\n';
        writeFileSync(blockFile, stub, 'utf-8');
        console.log('    Created stub: ' + id + '');
      }
    });
  }

  // Build all scenes
  console.log('\\n  Building all ' + scenes.length + ' scenes...');
  for (const s of scenes) {
    var blockFile = join(
      ROOT,
      'Pre-Proc',
      ns,
      'Prototypes',
      'Blocks',
      s.id,
      'llm-tsx',
      'block.tsx',
    );
    if (existsSync(blockFile)) {
      var blockDir = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Blocks', s.id);
      var ver = computeNextVersion(blockDir, 'b');
      console.log('    Block: ' + s.id + ' (b-v' + ver + ')');
      await buildBlock(blockDir, s.id, ns, ver);
    }
  }
  // Build module — auto-create module.tsx if missing
  var modDir = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Modules', modName);
  var modTsx = join(modDir, 'llm-tsx', 'module.tsx');
  if (!existsSync(modTsx)) {
    mkdirSync(join(modDir, 'llm-tsx'), { recursive: true });
    var moduleLines = ["import { useState, useEffect, useRef } from 'react';", ''];
    var navGroups = {};
    var registryEntries = [];
    scenes.forEach(function (s) {
      var sid = s.id;
      var blockName = sid
        .replace('scene-', '')
        .split('-')
        .map(function (p) {
          return p.charAt(0).toUpperCase() + p.slice(1);
        })
        .join('');
      moduleLines.push(
        'import { default as ' + blockName + " } from '../../../Blocks/" + sid + "/llm-tsx/block';",
      );
      registryEntries.push("  '" + sid + "': " + blockName);
      var group = s.group || '其他';
      if (!navGroups[group]) navGroups[group] = [];
      var assembly = modJson.blockAssembly || {};
      var as =
        (assembly.blocks || []).filter(function (a) {
          return a.id === sid;
        })[0] || {};
      var navLabel = as.name || blockName;
      var navIcon = (as.icon || 'layout').charAt(0).toLowerCase() + (as.icon || 'layout').slice(1);
      navGroups[group].push(
        "{ id: '" + sid + "', label: '" + navLabel + "', icon: '" + navIcon + "' }",
      );
    });
    moduleLines.push('');
    moduleLines.push('var NAV_GROUPS = [');
    for (var g in navGroups) {
      moduleLines.push("  { label: '" + g + "', items: [" + navGroups[g].join(', ') + '] },');
    }
    moduleLines.push('];');
    moduleLines.push('');
    moduleLines.push('var BLOCK_REGISTRY = {');
    moduleLines = moduleLines.concat(
      registryEntries.map(function (e) {
        return e + ',';
      }),
    );
    moduleLines.push('};');
    moduleLines.push('');
    moduleLines.push('var ModuleLayout = function({ embedded }) {');
    moduleLines.push(
      "  return React.createElement('div', null, 'Module stub — implement Gateway Shell');",
    );
    moduleLines.push('}');
    moduleLines.push('export const { bootstrap, mount, unmount } = createPrototypeLifecycle({');
    moduleLines.push("  name: '" + modName + "',");
    moduleLines.push('  App: ModuleLayout,');
    moduleLines.push('});');
    ensureSharedLifecycle(ns);
    writeFileSync(modTsx, moduleLines.join('\n'), 'utf-8');
    console.log('    Created module.tsx stub');
  }
  var modVer = computeNextVersion(modDir, 'm');
  console.log('    Module: ' + modName + ' (m-v' + modVer + ')');
  await buildModule(
    modDir,
    modName,
    ns,
    scenes
      .map(function (s) {
        return s.id;
      })
      .join(','),
  );
  console.log('\\n  Done.');
}

function cmdScaffold(args) {
  var level = args[0];
  var ns = args[1];
  var code = args[2];

  if (!level || !ns || !code) {
    console.error(
      'Usage: scaffold <app|module|scene> <namespace> <code|name|id> [--modules m1,m2] [--scenes s1,s2]',
    );
    exit(1);
  }

  if (!/^[A-Z][a-zA-Z0-9-]*$/.test(ns)) {
    console.error('namespace 格式错误: 必须以大写字母开头，仅含字母数字横线');
    exit(1);
  }

  var extras = {};
  for (var i = 3; i < args.length; i += 2) {
    var key = args[i];
    var val = args[i + 1];
    if (key === '--modules' || key === '--scenes') {
      extras[key] = val
        ? val
            .split(',')
            .map(function (s) {
              return s.trim();
            })
            .filter(Boolean)
        : [];
    }
  }

  function writeJson(p, obj) {
    mkdirSync(dirname(p), { recursive: true });
    writeJsonBigIntSafe(p, obj);
  }

  if (level === 'app') {
    var appJsonPath = join(ROOT, 'Pre-Proc', ns, 'Apps', code, 'app.json');
    var appTsxPath = join(ROOT, 'Pre-Proc', ns, 'Prototypes', 'Apps', code, 'llm-tsx', 'app.tsx');
    writeJson(appJsonPath, {
      namespace: ns,
      code: code,
      config: {
        modules: extras['--modules'] || [],
      },
    });
    writeTsx(appTsxPath, 'AppLayout', ns, code);
    console.log('Scaffolded App: ' + ns + '/' + code);
    console.log('  ' + appJsonPath);
    console.log('  ' + appTsxPath);
    return;
  }

  if (level === 'module') {
    var moduleJsonPath = join(sourcesKindDir(ns, 'Modules'), code, 'module.json');
    var moduleTsxPath = join(
      ROOT,
      'Pre-Proc',
      ns,
      'Prototypes',
      'Modules',
      code,
      'llm-tsx',
      'module.tsx',
    );
    var scenes = (extras['--scenes'] || []).map(function (sid) {
      return { id: sid, name: sid };
    });
    writeJson(moduleJsonPath, {
      namespace: ns,
      name: code,
      version: '0.0.1',
      blockAssembly: {
        blocks: scenes,
      },
    });
    writeTsx(moduleTsxPath, 'ModuleLayout', ns, code, '{ embedded = false }');
    console.log('Scaffolded Module: ' + ns + '/' + code);
    console.log('  ' + moduleJsonPath);
    console.log('  ' + moduleTsxPath);
    return;
  }

  if (level === 'scene' || level === 'block') {
    var blockJsonPath = join(sourcesKindDir(ns, 'Blocks'), code, 'block.json');
    var blockTsxPath = join(
      ROOT,
      'Pre-Proc',
      ns,
      'Prototypes',
      'Blocks',
      code,
      'llm-tsx',
      'block.tsx',
    );
    writeJson(blockJsonPath, {
      id: code,
      namespace: ns,
      name: code,
      version: '0.0.1',
    });
    writeTsx(blockTsxPath, 'Block', ns, code);
    console.log('Scaffolded Block: ' + ns + '/' + code);
    console.log('  ' + blockJsonPath);
    console.log('  ' + blockTsxPath);
    return;
  }

  console.error('Unknown level: ' + level + ' (expected app|module|scene)');
  exit(1);
}

// ns 原型 HTML 枚举（原型工具共用的默认扫描面）
// `Pre-Proc/{ns}` 是指向各 ns 仓的符号链接，而 node:fs.globSync 不下降符号链接目录：
// 实测（2026-10-29）从 Pre-Proc 起的两种递归通配（ns 层用单星或双星）命中均为 0，
// 逐 ns 以**字面路径**为 glob 根则命中 866 ⇒ 刷新命令曾经的「0 stale」是空跑，不是「无陈旧产物」。
// 故先 readdir 取 ns 名，再以字面根 glob（前缀符号链接可跟随），范围锁 Prototypes/
// （避开 Sources 下 frontend/node_modules 里的 html）。
function nsPrototypeHtml() {
  var root = join(ROOT, 'Pre-Proc');
  var out = [];
  var names;
  try {
    names = readdirSync(root);
  } catch (e) {
    return out;
  }
  for (var name of names) {
    var nsDir = join(root, name);
    var st;
    try {
      st = statSync(nsDir);
    } catch (e) {
      continue;
    }
    if (!st.isDirectory()) continue;
    out = out.concat(globSync(join(nsDir, 'Prototypes', '**', '*.html')));
  }
  if (out.length === 0) {
    // 空扫描曾经被读成「0 stale = 无陈旧产物」（2026-10-29 假绿）；空结果必须自曝
    console.error(
      '[prototype-tool] 原型扫描为空：Pre-Proc 下未找到 Prototypes 产物（ns 符号链接未挂载？）',
    );
  }
  return out;
}

/**
 * cmdRefreshBaseCss — Refresh embedded prototype-base.css in HTML prototypes.
 *
 * Scans all Pre-Proc/[ns]/Prototypes/*.html recursively
 * and replaces stale embedded base CSS with the current prototype-base.css.
 *
 * Usage: prototype-tool.js refresh-base-css [ns|file...] [--dry-run] [--yes]
 *   e.g. prototype-tool.js refresh-base-css                     # 需 --yes（跨 ns 写，先 --dry-run）
 *        prototype-tool.js refresh-base-css AVIC-CAASEC          # one namespace
 *        prototype-tool.js refresh-base-css Pre-Proc/Alioth/Prototypes/Blocks/block-theme/b-v1.html  # one file
 *        prototype-tool.js refresh-base-css --dry-run            # report only, no changes
 *        prototype-tool.js refresh-base-css --yes                # 确认跨 ns 改写全部命中
 */
function cmdRefreshBaseCss(args) {
  // PROTOTYPE_BASE_CSS_CONTENT is '<style>\n...\n</style>' with wrapper
  // extract-styles returns only the CSS content, so strip the wrapper for comparison
  const BASE_CSS_RAW = readFileSync(
    join(ROOT, '.agents/skills/alioth-design/references/prototype-base.css'),
    'utf-8',
  );
  const MARKER = 'generate-prototype-base-css.mjs';
  const PARSER = join(ROOT, 'scripts/parser-utils.mjs');
  const dryRun = args.indexOf('--dry-run') >= 0;
  if (dryRun)
    args = args.filter(function (a) {
      return a !== '--dry-run';
    });
  // 缺省扫描面现在真的能扫到（符号链接），写路径因此变成「一次跨 ns 改写数百个产物」——
  // 未显式指定 ns/file 时必须 --yes 确认（--dry-run 只读，不受限）。
  const allowAll = args.indexOf('--yes') >= 0;
  if (allowAll)
    args = args.filter(function (a) {
      return a !== '--yes';
    });

  var targets;
  if (args.length > 0) {
    // Check if first arg is a namespace name or a file path
    var first = args[0];
    var nsDir = join(ROOT, 'Pre-Proc', first);
    if (
      existsSync(nsDir) &&
      statSync(nsDir).isDirectory() &&
      first.indexOf('/') < 0 &&
      first.indexOf('\\') < 0
    ) {
      targets = globSync(join(nsDir, 'Prototypes', '**', '*.html'));
    } else {
      targets = args
        .map(function (f) {
          return resolve(ROOT, f);
        })
        .filter(function (f) {
          return existsSync(f) && f.endsWith('.html');
        });
    }
  } else {
    targets = nsPrototypeHtml();
    // 缺省扫描面现在真能扫到（符号链接），无参写形式会一次跨 ns 改写数百个产物 ⇒ 须 --yes 确认。
    // `--dry-run` 只读不阻断；显式 ns/file 是刻意定位，也不阻断。
    if (!dryRun && !allowAll && targets.length > 0) {
      console.error(
        '[prototype-tool] 缺省扫描面命中 ' +
          targets.length +
          ' 个原型（分布在各 ns 仓，内容需在 ns 仓提交）：请先 --dry-run 看清单，' +
          '或显式指定 ns/file，或加 --yes 确认跨 ns 改写',
      );
      exit(2);
    }
  }

  var changed = 0,
    ok = 0,
    skip = 0,
    fail = 0;
  for (var file of targets) {
    var r;
    try {
      r = execSync('bun ' + JSON.stringify(PARSER) + ' extract-styles ' + JSON.stringify(file), {
        encoding: 'utf-8',
        timeout: 20000,
        maxBuffer: 16 * 1024 * 1024,
      });
    } catch (e) {
      fail++;
      continue;
    }
    var blocks;
    try {
      blocks = JSON.parse(r.trim());
    } catch (e) {
      fail++;
      continue;
    }
    if (!Array.isArray(blocks)) {
      fail++;
      continue;
    }

    var idx = -1;
    for (var i = 0; i < blocks.length; i++) {
      if (blocks[i] && blocks[i].indexOf(MARKER) >= 0) {
        idx = i;
        break;
      }
    }
    if (idx < 0) {
      skip++;
      continue;
    }

    var oldBlock = blocks[idx];
    // The inner content of the <style> block — extract the CSS between <style> and </style>
    // extract-styles returns just the CSS content without <style> tags
    var oldTrimmed = oldBlock.trim();
    var newTrimmed = BASE_CSS_RAW.trim();
    if (oldTrimmed === newTrimmed) {
      ok++;
      continue;
    }

    if (dryRun) {
      console.log(
        'STALE ' +
          relative(ROOT, file).split(sep).join('/') +
          ' (' +
          oldTrimmed.length +
          ' -> ' +
          newTrimmed.length +
          ' bytes)',
      );
      // dry-run 亦须计数：末行汇总打印的正是 `stale`（与 overlay 刷新分支同款），
      // 否则 `--dry-run` 恒报 `0 stale` 而逐行输出全为 STALE——判据自相矛盾。
      changed++;
      continue;
    }

    var html = readFileSync(file, 'utf-8');
    var pos = html.indexOf(oldBlock);
    if (pos < 0) {
      // Fallback: search from first <style> tag for trimmed content
      var ss = html.indexOf('<style>');
      if (ss < 0) {
        fail++;
        continue;
      }
      pos = html.indexOf(oldTrimmed, ss);
      if (pos < 0) {
        fail++;
        continue;
      }
    }
    // Replace old CSS content with current base CSS
    var oldLen = pos >= 0 ? oldBlock.length : oldTrimmed.length;
    var next = html.slice(0, pos) + '\n' + newTrimmed + '\n' + html.slice(pos + oldLen);
    writeFileSync(file, next, 'utf-8');
    console.log(
      'UPD ' +
        relative(ROOT, file).split(sep).join('/') +
        ' (style#' +
        idx +
        ' refreshed: ' +
        oldTrimmed.length +
        ' -> ' +
        newTrimmed.length +
        ' bytes)',
    );
    changed++;
  }

  if (dryRun) {
    console.log(
      '\n' + changed + ' stale, ' + ok + ' current, ' + skip + ' no-embed, ' + fail + ' failed',
    );
  } else {
    console.log(
      '\n' +
        changed +
        ' refreshed, ' +
        ok +
        ' already current, ' +
        skip +
        ' skipped (no embedded base), ' +
        fail +
        ' failed',
    );
  }
  return changed;
}

/** 注入 options 解析：优先 JSON（当前生成形态），回落 JS AST（早期 prettier 多行 + 单引号
 *  字面量变体——实证 9 个 Alioth `Pre-Proc/Alioth/Sources/Apps/**` 原型）。只取 namespace /
 *  prototypeRef：labels 一律用当前文案表覆盖，故无需完整还原老式 labels。 */
function overlayOptionsFromAst(payload) {
  var ast;
  try {
    ast = js.parse('(' + payload + ')');
  } catch (e) {
    return null;
  }
  var obj = null;
  walkAst(ast, function (node) {
    if (!obj && node.type === 'ObjectExpression') obj = node;
  });
  if (!obj) return null;
  var out = {};
  var props = obj.properties || [];
  for (var i = 0; i < props.length; i++) {
    var p = props[i];
    if (!p || p.type !== 'Property' || !p.key) continue;
    var k =
      p.key.type === 'Identifier'
        ? p.key.name
        : p.key.type === 'Literal'
          ? String(p.key.value)
          : null;
    if (k && p.value && p.value.type === 'Literal') out[k] = p.value.value;
  }
  return out;
}

/* ═══ refresh-overlay：刷新已构建原型内嵌的 feedback overlay ═══
   原型产物内联的是**构建期**的 overlay IIFE 快照 + 文案表（FEEDBACK_ZH_LABELS）；
   core 逻辑或文案变更后旧产物不跟随（2026-09-11 实证：683 个已构建产物仍带修复前的
   失败分类逻辑，blocked 场景误报「请先启动 server」）。本命令按标记定位注入对
   （IIFE <script> + 紧随其后的 options <script>）原地替换正文——不重序列化 HTML、
   不读 llm-tsx 源、不触发版本号增长，故不会混入未构建的源改动。
   用法：refresh-overlay [ns|file...] [--dry-run] [--yes]
   —— 缺省扫描面跨各 ns 仓（实测 866 个原型，其中 855 陈旧），无参写形式 MUST 带 `--yes`；
   `--dry-run` 只列清单；显式 ns/file 是刻意定位，无需确认。 */
function cmdRefreshOverlay(args) {
  const MARKER = 'AliothFeedback.createFeedbackOverlay(';
  const PARSER = join(ROOT, 'scripts/parser-utils.mjs');
  const dryRun = args.indexOf('--dry-run') >= 0;
  if (dryRun)
    args = args.filter(function (a) {
      return a !== '--dry-run';
    });
  // 缺省扫描面现在真的能扫到（符号链接），写路径因此变成「一次跨 ns 改写数百个产物」——
  // 未显式指定 ns/file 时必须 --yes 确认（--dry-run 只读，不受限）。
  const allowAll = args.indexOf('--yes') >= 0;
  if (allowAll)
    args = args.filter(function (a) {
      return a !== '--yes';
    });

  var targets;
  if (args.length > 0) {
    var first = args[0];
    var nsDir = join(ROOT, 'Pre-Proc', first);
    if (
      existsSync(nsDir) &&
      statSync(nsDir).isDirectory() &&
      first.indexOf('/') < 0 &&
      first.indexOf('\\') < 0
    ) {
      targets = globSync(join(nsDir, '**', '*.html'));
    } else {
      targets = args
        .map(function (f) {
          return resolve(ROOT, f);
        })
        .filter(function (f) {
          return existsSync(f) && f.endsWith('.html');
        });
    }
  } else {
    targets = nsPrototypeHtml();
    // 缺省扫描面现在真能扫到（符号链接），无参写形式会一次跨 ns 改写数百个产物 ⇒ 须 --yes 确认。
    // `--dry-run` 只读不阻断；显式 ns/file 是刻意定位，也不阻断。
    if (!dryRun && !allowAll && targets.length > 0) {
      console.error(
        '[prototype-tool] 缺省扫描面命中 ' +
          targets.length +
          ' 个原型（分布在各 ns 仓，内容需在 ns 仓提交）：请先 --dry-run 看清单，' +
          '或显式指定 ns/file，或加 --yes 确认跨 ns 改写',
      );
      exit(2);
    }
  }

  var iife = buildFeedbackIife();
  if (!iife) {
    console.error('overlay IIFE 构建失败（core 入口缺失或 esbuild 不可用）');
    exit(1);
  }
  var newIife = '\n' + iife + '\n';

  var changed = 0,
    ok = 0,
    skip = 0,
    fail = 0;
  for (var file of targets) {
    var raw;
    try {
      raw = execSync('bun ' + JSON.stringify(PARSER) + ' extract-all-scripts ' + JSON.stringify(file), {
        encoding: 'utf-8',
        timeout: 20000,
        maxBuffer: 32 * 1024 * 1024,
      });
    } catch (e) {
      fail++;
      continue;
    }
    var blocks;
    try {
      blocks = JSON.parse(raw.trim());
    } catch (e) {
      fail++;
      continue;
    }
    if (!Array.isArray(blocks)) {
      fail++;
      continue;
    }

    var optIdx = -1;
    for (var i = 0; i < blocks.length; i++) {
      if (typeof blocks[i] === 'string' && blocks[i].indexOf(MARKER) >= 0) {
        optIdx = i;
        break;
      }
    }
    if (optIdx <= 0) {
      skip++; // 无注入，或注入块不在 IIFE 之后
      continue;
    }
    var oldOpt = blocks[optIdx];
    var oldIife = blocks[optIdx - 1];
    if (oldIife.indexOf('AliothFeedback') < 0) {
      skip++; // 前置块不是 overlay IIFE——拒绝改写未知结构
      continue;
    }
    var jsonStart = oldOpt.indexOf(MARKER) + MARKER.length;
    var jsonEnd = oldOpt.lastIndexOf(')');
    if (jsonEnd <= jsonStart) {
      fail++;
      continue;
    }
    var opts = null;
    try {
      opts = JSON.parse(oldOpt.slice(jsonStart, jsonEnd));
    } catch (e) {
      opts = overlayOptionsFromAst(oldOpt.slice(jsonStart, jsonEnd));
    }
    if (!opts || typeof opts !== 'object' || !opts.namespace) {
      fail++;
      continue;
    }
    var newOpt =
      '\n' +
      MARKER +
      feedbackOptionsSource(
        {
          namespace: opts.namespace,
          prototypeRef: opts.prototypeRef,
          labels: FEEDBACK_ZH_LABELS,
        },
        { evidence: 'AliothFeedback.createEvidenceRecorder()' },
      ) +
      ');\n';
    if (oldOpt === newOpt && oldIife === newIife) {
      ok++;
      continue;
    }

    var rel = relative(ROOT, file).split(sep).join('/');
    if (dryRun) {
      console.log(
        'STALE ' +
          rel +
          ' (iife ' +
          oldIife.length +
          '->' +
          newIife.length +
          ' bytes, labels ' +
          Object.keys(opts.labels || {}).length +
          '->' +
          Object.keys(FEEDBACK_ZH_LABELS).length +
          ')',
      );
      changed++;
      continue;
    }

    var html = readFileSync(file, 'utf-8');
    var p1 = html.indexOf(oldIife);
    if (p1 < 0) {
      fail++;
      continue;
    }
    var next = html.slice(0, p1) + newIife + html.slice(p1 + oldIife.length);
    var p2 = next.indexOf(oldOpt);
    if (p2 < 0) {
      fail++;
      continue;
    }
    next = next.slice(0, p2) + newOpt + next.slice(p2 + oldOpt.length);
    writeFileSync(file, next, 'utf-8');
    console.log('UPD ' + rel);
    changed++;
  }

  console.log(
    '\n' +
      changed +
      (dryRun ? ' stale' : ' refreshed') +
      ', ' +
      ok +
      ' current, ' +
      skip +
      ' no-overlay, ' +
      fail +
      ' failed',
  );
  if (fail > 0) exit(1);
}

async function cmdRenderShell(args) {
  // render-shell <block|module|app> [ns] [id] [--out <path>]
  //             [--host gateway|openactivity|dubhe-agent] [--platform web|android|ios]
  //             [--screen <id>:<title>]...
  // 渲染空壳骨架为 *-shell.html(仅 boot-skeleton + CSS,不含 bundle/mountScript)
  var flagValue = function (name) {
    var at = args.indexOf(name);
    return at >= 0 && args[at + 1] ? args[at + 1] : undefined;
  };
  var positionals = [];
  for (var argIndex = 0; argIndex < args.length; argIndex++) {
    if (['--out', '--host', '--platform', '--screen'].includes(args[argIndex])) {
      argIndex++;
      continue;
    }
    positionals.push(args[argIndex]);
  }
  var kind = positionals[0];
  var ns = positionals[1] || 'Alioth';
  var id = positionals[2] || 'preview';
  var outPath = flagValue('--out');
  if (!kind || !['block', 'module', 'app'].includes(kind)) {
    console.error('用法: render-shell <block|module|app> [ns] [id] [--out <path>] [--host <host>] [--platform web|android|ios] [--screen id:title]');
    console.error('  渲染空壳骨架为 *-shell.html(仅 boot-skeleton + CSS,供设计审查壳布局)');
    exit(1);
  }
  var requestedHost = flagValue('--host');
  var requestedPlatform = flagValue('--platform');
  // OpenActivity 不能由 app.json#host 或 --host 直接声明；壳预览也必须经
  // canonical OA 原型路径派生（解析器是宿主真值唯一来源）。
  var oaPreview = requestedHost === 'openactivity';
  var designTarget = resolveDesignTarget({
    repoRoot: ROOT,
    requirement: kind,
    path: oaPreview ? join('Pre-Proc', ns, 'Prototypes', 'Open', 'Apps', id) : undefined,
    host: oaPreview ? undefined : requestedHost,
    platform: requestedPlatform,
  });
  var sourceProfiles = loadHostProfiles(ROOT);
  var assembly = selectPrototypeAssembly(designTarget, sourceProfiles);
  var nativeScreens = [];
  for (var screenIndex = 0; screenIndex < args.length; screenIndex++) {
    if (args[screenIndex] !== '--screen') continue;
    var screenValue = args[screenIndex + 1] || '';
    var splitAt = screenValue.indexOf(':');
    var screenId = splitAt >= 0 ? screenValue.slice(0, splitAt) : screenValue;
    var screenTitle = splitAt >= 0 ? screenValue.slice(splitAt + 1) : screenId;
    if (screenId) nativeScreens.push({ id: screenId, title: screenTitle || screenId });
  }
  if (assembly.metadata.platform !== 'web' && nativeScreens.length === 0)
    nativeScreens.push({ id: 'home', title: id });
  var shellName = kind + '-shell.tsx';
  var shellPath = join(ROOT, '.agents/skills/alioth-design/references/shells', shellName);
  var shellMod = await import(shellPath);
  var defaultOut = join(
    ROOT,
    '.agents/skills/alioth-design/references/shells',
    kind + '-shell.html',
  );
  var htmlPath = outPath ? resolve(outPath) : defaultOut;
  var rootPath = rootPathFor(htmlPath);
  var html;
  if (kind === 'block') {
    html = shellMod.renderBlockShell({
      title: id + ' shell preview \u00b7 ' + ns,
      rootPath: rootPath,
      bundleJs: 'placeholder.bundle.js',
      blockId: id,
      globalName: 'Block__' + sanitizeGlobalName(id),
      tokensCss: PROTOTYPE_BASE_CSS_CONTENT,
      iconPool: ICON_POOL_CONTENT,
      previewMode: true,
      design: assembly.metadata,
      nativeScreens: nativeScreens,
    });
  } else if (kind === 'module') {
    html = shellMod.renderModuleShell({
      title: id + ' shell preview \u00b7 ' + ns,
      rootPath: rootPath,
      bundleJs: 'placeholder.bundle.js',
      bodyClass: id,
      globalName: 'Module__' + sanitizeGlobalName(id),
      name: id,
      tokensCss: PROTOTYPE_BASE_CSS_CONTENT,
      iconPool: ICON_POOL_CONTENT,
      previewMode: true,
      design: assembly.metadata,
      nativeScreens: nativeScreens,
    });
  } else {
    html = shellMod.renderAppShell({
      title: id + ' shell preview \u00b7 ' + ns,
      rootPath: rootPath,
      bundleJs: 'placeholder.bundle.js',
      globalName: 'App__' + sanitizeGlobalName(id),
      name: id,
      tokensCss: PROTOTYPE_BASE_CSS_CONTENT,
      iconPool: ICON_POOL_CONTENT,
      previewMode: true,
      design: assembly.metadata,
      nativeScreens: nativeScreens,
    });
  }
  html = designMetadataComment(assembly.metadata) + '\n' + html;
  writeFileSync(htmlPath, html, 'utf-8');
  console.log('Rendered shell preview: ' + htmlPath);
}

/** design-tokens.css 的 `<link>` 标签删除（2026-07-07 并入 tailwind-utilities.css）。
 *  标签边界用索引扫描定位——禁正则解析 HTML 标签（gate: no-regex-staged）。
 *  返回 { html, removed }：未落在标签上下文（start/end 缺失）时保持原样，不误删。 */
function stripDesignTokenLinks(html) {
  var NEEDLE = 'href="design-tokens.css"';
  var out = html;
  var removed = 0;
  var at;
  while ((at = out.indexOf(NEEDLE)) !== -1) {
    var start = out.lastIndexOf('<link', at);
    var end = out.indexOf('>', at);
    if (start === -1 || end === -1) break;
    out = out.slice(0, start) + out.slice(end + 1);
    removed++;
  }
  return { html: out, removed: removed };
}

function cmdMigrateVendorPaths(args) {
  var dryRun = args.indexOf('--dry') >= 0;
  var scanDir = args[0] && args[0] !== '--dry' ? join(ROOT, args[0]) : null;
  // 缺省扫描面 = ns 原型（同 nsPrototypeHtml 的符号链接处置）；显式目录参数保持原语义
  var targets = scanDir ? globSync(join(scanDir, '**/*.html')) : nsPrototypeHtml();
  // gate-layout.css was deprecated 2026-07-07 (prototype-side). The regex below handles historical
  // migration but won't match anything new. Keep for idempotence.
  // No new prototypes should reference it. For new prototypes, use only tailwind-utilities.css.
  var oldSrcHref =
    /((?:\.\.\/)+)(Meta\/frontend\/public\/vendor\/|Framework\/frontend\/components\/src\/gate-layout\.css)/g;
  var oldComment = /Meta\/frontend\/public\/vendor\//g;
  var needsMigration =
    /Meta\/frontend\/public\/vendor|Framework\/frontend\/components\/src\/gate-layout\.css|href="design-tokens\.css"/;
  var fileCount = 0,
    matchCount = 0;
  for (var i = 0; i < targets.length; i++) {
    var f = targets[i];
    var html = readFileSync(f, 'utf-8');
    if (!needsMigration.test(html)) continue;
    oldSrcHref.lastIndex = 0;
    oldComment.lastIndex = 0;
    var prefix = relative(dirname(f), REFERENCES_DIR).split(sep).join('/') + '/';
    // design-tokens.css no longer exists (merged into tailwind-utilities.css 2026-07-07).
    // Migration: delete the <link> tag rather than rewrite its path.
    var stripped = stripDesignTokenLinks(html);
    var next = stripped.html
      .replace(oldSrcHref, prefix + '$2')
      .replace(oldComment, '.agents/skills/alioth-design/references/vendor/');
    if (next !== html) {
      var diffs = 0;
      oldSrcHref.lastIndex = 0;
      oldComment.lastIndex = 0;
      var m;
      while ((m = oldSrcHref.exec(html)) !== null) diffs++;
      oldComment.lastIndex = 0;
      while ((m = oldComment.exec(html)) !== null) diffs++;
      diffs += stripped.removed;
      fileCount++;
      matchCount += diffs;
      if (!dryRun) {
        var tmp = f + '.tmp';
        writeFileSync(tmp, next, 'utf-8');
        renameSync(tmp, f);
      }
    }
  }
  console.log(
    (dryRun ? '[DRY RUN] ' : '') +
      'Migrated ' +
      matchCount +
      ' paths across ' +
      fileCount +
      ' files',
  );
}

async function main() {
  const cmd = argv[2];
  if (!cmd || cmd === 'help' || cmd === '--help') {
    showHelp();
    return;
  }
  const map = {
    'build-utility-css': cmdBuildUtilityCSS,
    build: cmdBuild,
    eval: cmdEval,
    check: cmdCheck,
    'list-utilities': cmdListUtilities,
    'generate-mocks': cmdGenerateMocks,
    'sync-services': cmdSyncServices,
    'prepare-block-distribution': cmdPrepareBlockDistribution,
    'collect-block-results': cmdCollectBlockResults,
    'migrate-vendor-paths': cmdMigrateVendorPaths,
    scaffold: cmdScaffold,
    'render-shell': cmdRenderShell,
    'refresh-shell': refreshSharedShell,
    'refresh-base-css': cmdRefreshBaseCss,
    'refresh-overlay': cmdRefreshOverlay,
  };
  if (map[cmd]) await map[cmd](argv.slice(3));
  else {
    console.error('Unknown: ' + cmd);
    showHelp();
    exit(1);
  }
}
if (import.meta.main) {
  main().catch(function (e) {
    console.error(e);
    exit(1);
  });
}
