#!/usr/bin/env bun
// check-module-contract.mjs — 校验 module.tsx 满足 prototype-tool.js 契约（按宿主分派）
//
// 用法:
//   bun scripts/check/check-module-contract.mjs <module.tsx 路径>
//   bun scripts/check/check-module-contract.mjs --host <executionProfile> <module.tsx 路径>
//   bun scripts/check/check-module-contract.mjs --self-test
//
// 宿主分派（Task 7）:
//   - 缺省 auto：中性 Web Module 契约——允许 gateway/activity/Dubhe 任一单一壳族
//     （或 NAV_GROUPS 交壳）；禁止同时依赖多个宿主壳（共享业务内容不硬依赖某一宿主壳）。
//   - 裸标识符 `alioth-prototype-shell` = 宿主中立通道：构建期按 Profile 别名到对应适配器；
//     它不单独构成 Gateway 壳族，gateway/dubhe 宿主下均放行（与 preCheckModule 的
//     引用面泄漏判据同语义）。
//   - Open 层级（`Prototypes/Open/Modules/**`）自动按 openactivity 判定。
//   - --host gateway|openactivity|dubhe-agent|dubhe-command：保留 Gateway 原断言并拒绝异宿主壳。
//   - native（android/ios）对 Module 属非法目标（Task 1 resolveDesignTarget 拒绝）⇒ fail-loud。
//
// 退出码: 0 = 契约通过；1 = 不满足/宿主非法；2 = 用法错误
//
// 逻辑与 scripts/prototype-tool.js preCheckModule 保持同源语义（不复制宿主映射：
// 壳族判定来自实际 AST 导入面，宿主值域由调用方/路径派生）。

import { readFileSync } from 'node:fs';
import { js } from '../lib/parsers.ts';

const HOSTS = new Set(['auto', 'gateway', 'openactivity', 'dubhe-agent', 'dubhe-command', 'android', 'ios']);

function normalizeHost(value) {
  if (!value) return 'auto';
  if (value === 'dubhe') return 'dubhe-agent';
  if (value === 'native') return 'android';
  return value;
}

function literalOf(node) {
  return node && node.type === 'Literal' && typeof node.value === 'string' ? node.value : null;
}

/** AST 导入/标识符事实（Bun.Transpiler 去 TS 类型 → meriyah；禁正则模拟解析器）。 */
function astFacts(content) {
  const code = new Bun.Transpiler({ loader: 'tsx' }).transformSync(content);
  const ast = js.parseModule(code, { jsx: true, next: true });
  const imports = new Set();
  const ids = new Set();
  const jsxProps = new Set();
  let embeddedParam = false;
  let embeddedUsed = false;
  let embeddedBranchHasFooter = false;
  (function walk(node) {
    if (!node || typeof node !== 'object') return;
    if (Array.isArray(node)) {
      for (const child of node) walk(child);
      return;
    }
    if (typeof node.type !== 'string') return;
    if (
      (node.type === 'ImportDeclaration' ||
        node.type === 'ExportNamedDeclaration' ||
        node.type === 'ExportAllDeclaration') &&
      node.source &&
      typeof node.source.value === 'string'
    )
      imports.add(node.source.value);
    if (node.type === 'Identifier' && typeof node.name === 'string') ids.add(node.name);
    // navGroups 只认 JSX 组件调用 props（jsx*(Comp, {navGroups: …}) / createElement），
    // 不认无关对象字面量 {navGroups: []}。
    if (node.type === 'CallExpression') {
      const callee = node.callee;
      const calleeName =
        callee && callee.type === 'Identifier' && typeof callee.name === 'string'
          ? callee.name
          : null;
      const isFactory =
        typeof calleeName === 'string' &&
        (calleeName.startsWith('jsx') || calleeName === 'createElement');
      if (isFactory) {
        const props = (node.arguments ?? []).find(
          (arg) => arg && arg.type === 'ObjectExpression',
        );
        for (const prop of (props && props.properties) || []) {
          if (!prop || prop.type !== 'Property' || prop.computed) continue;
          const key =
            prop.key && typeof prop.key.name === 'string'
              ? prop.key.name
              : prop.key && typeof prop.key.value === 'string'
                ? prop.key.value
                : null;
          if (key) jsxProps.add(key);
        }
      }
    }
    if (
      (node.type === 'FunctionDeclaration' ||
        node.type === 'FunctionExpression' ||
        node.type === 'ArrowFunctionExpression') &&
      Array.isArray(node.params) &&
      node.params.some(
        (p) =>
          p &&
          p.type === 'ObjectPattern' &&
          (p.properties ?? []).some((prop) => prop.key && prop.key.name === 'embedded'),
      )
    )
      embeddedParam = true;
    if (node.type === 'Identifier' && node.name === 'embedded') embeddedUsed = true;
    for (const key of Object.keys(node)) {
      if (key === 'loc' || key === 'range' || key === 'start' || key === 'end') continue;
      const value = node[key];
      if (value && typeof value === 'object') walk(value);
    }
  })(ast);
  const hasImport = (needle) => [...imports].some((s) => s.toLowerCase().includes(needle));
  const hasId = (needle) => [...ids].some((s) => s.toLowerCase().includes(needle));
  return {
    gateway:
      hasImport('gateway-shell') ||
      [...ids].some((id) => id === 'AliothGatewayShell') ||
      hasImport('gateway-shell.shim'),
    activity: hasImport('activity-shell') || hasId('activityshell'),
    dubhe: hasImport('dubheshell') || hasId('dubheshell') || hasImport('dubhe-command-dock'),
    prototypeShell: hasImport('alioth-prototype-shell'),
    navGroups: jsxProps.has('navGroups') || ids.has('NAV_GROUPS'),
    navigation: ids.has('Navigation'),
    embeddedParam,
    embeddedUsed,
    embeddedBranchHasFooter,
  };
}

/** embedded 分支（meriyah 直解 raw TSX；TS 语法失败时返回空 = 跳过分支细化）。 */
function embeddedBody(content) {
  try {
    const ast = js.parseModule(content, { jsx: true, next: true });
    let body = '';
    (function walk(node) {
      if (!node || typeof node !== 'object') return;
      if (
        node.type === 'IfStatement' &&
        node.test &&
        node.test.type === 'Identifier' &&
        node.test.name === 'embedded'
      ) {
        const consequent = node.consequent;
        body = content.slice(consequent.start + 1, consequent.end - 1);
      }
      for (const key of Object.keys(node)) {
        if (key === 'loc' || key === 'range' || key === 'start' || key === 'end') continue;
        const value = node[key];
        if (value && typeof value === 'object') walk(value);
      }
    })(ast);
    return body;
  } catch {
    return '';
  }
}

/** activeId 默认 id 检查（容忍字面 useState(DEFAULT_ID) 与常量间接引用）。 */
function hasDefaultIdState(content, facts) {
  try {
    const ast = js.parseModule(new Bun.Transpiler({ loader: 'tsx' }).transformSync(content), {
      jsx: true,
      next: true,
    });
    let found = false;
    (function walk(node) {
      if (!node || typeof node !== 'object' || found) return;
      if (
        node.type === 'CallExpression' &&
        node.callee &&
        node.callee.type === 'Identifier' &&
        node.callee.name === 'useState' &&
        node.arguments &&
        node.arguments.length >= 1
      ) {
        const arg = node.arguments[0];
        const name =
          arg.type === 'Identifier'
            ? arg.name
            : arg.type === 'MemberExpression' && arg.property
              ? arg.property.name || ''
              : '';
        if (name.includes('DEFAULT_ID')) found = true;
      }
      for (const key of Object.keys(node)) {
        if (key === 'loc' || key === 'range' || key === 'start' || key === 'end') continue;
        const value = node[key];
        if (value && typeof value === 'object') walk(value);
      }
    })(ast);
    return found;
  } catch {
    return (
      content.includes('useState(') &&
      (content.includes('DEFAULT_ID') || content.includes('DEFAULT_')) &&
      facts.embeddedParam
    );
  }
}

/**
 * 纯判定：内容 + 宿主 ⇒ 违规清单（自测与 CLI 共用）。
 * host=auto 表示中性 Web Module；Open 路径派生在调用方完成。
 */
export function evaluateModuleContract(content, host = 'auto', options = {}) {
  const errors = [];
  if (['android', 'ios'].includes(host)) {
    return [`非法目标：Module + native（${host}）——DesignTarget MUST fail-loud（Module/Block+native 非法）`];
  }
  if (!HOSTS.has(host)) return [`未支持宿主 Profile：${host}（MUST 显式拒绝，不得静默跳过）`];

  let facts;
  try {
    facts = astFacts(content);
  } catch (error) {
    return [`module.tsx 不可解析（契约判据未执行）：${error?.message ?? error}`];
  }
  const body = embeddedBody(content);
  const families = {
    gateway: facts.gateway,
    activity: facts.activity,
    dubhe: facts.dubhe,
    prototypeShell: facts.prototypeShell,
  };
  const familyNames = Object.entries(families)
    .filter(([, on]) => on)
    .map(([name]) => name);
  const count = familyNames.length;

  if (host === 'gateway') {
    if (!facts.gateway && !facts.prototypeShell)
      errors.push('未导入 Gateway 壳/Navigation 组件（契约要求 Module 独立预览拥有 NavSidebar）');
    if (!facts.navigation && !facts.navGroups)
      errors.push('未导入 Navigation 组件或声明 navGroups（契约要求 Module 独立预览拥有 NavSidebar）');
    for (const foreign of ['activity', 'dubhe'])
      if (families[foreign]) errors.push(`Gateway Module MUST NOT 引入异宿主壳：${foreign}`);
  } else if (host === 'openactivity') {
    if (!facts.activity)
      errors.push('OpenActivity Module MUST 使用 @alioth/activity-shell（Scene 适配）');
    for (const foreign of ['gateway', 'dubhe', 'prototypeShell'])
      if (families[foreign]) errors.push(`OpenActivity Module MUST NOT 引入异宿主壳：${foreign}`);
  } else if (host === 'dubhe-agent' || host === 'dubhe-command') {
    if (!facts.dubhe && !facts.prototypeShell)
      errors.push('Dubhe Module MUST 使用 Dubhe 壳或裸标识符 alioth-prototype-shell');
    for (const foreign of ['gateway', 'activity'])
      if (families[foreign]) errors.push(`Dubhe Module MUST NOT 引入 GatewayShell/异宿主壳：${foreign}`);
  } else {
    // auto：共享 Web Module = 中性内容，仅允许单一壳族或 NAV_GROUPS
    if (count > 1)
      errors.push(`Module 同时依赖多个宿主壳（${familyNames.join(', ')}）——共享业务内容 MUST NOT 硬依赖某一宿主壳`);
    if (count === 0 && !facts.navGroups)
      errors.push('standalone 面缺导航（契约：Module 独立预览 MUST 渲染导航——壳组件或 NAV_GROUPS 交壳）');
    if (facts.gateway && !facts.navigation && !facts.navGroups)
      errors.push('Gateway 壳 Module 未导入 Navigation 组件或声明 navGroups（契约要求 NavSidebar）');
  }

  if (!hasDefaultIdState(content, facts))
    errors.push('activeId 应由内部 useState(DEFAULT_ID) 管理');
  if (body && body.includes('<Footer')) errors.push('embedded 分支含 Footer（契约禁止）');
  if (!content.includes('embedded')) errors.push('未定义 embedded 分支');
  return errors;
}

function usage(message) {
  if (message) console.error(message);
  console.error(
    'usage: bun check-module-contract.mjs [--host <auto|gateway|openactivity|dubhe-agent|dubhe-command>] <module.tsx 路径> | --self-test',
  );
  process.exit(2);
}

function selfTest() {
  const gatewayModule = `import { Navigation } from '../../../.agents/skills/alioth-design/references/gateway-shell';
import { useState } from 'react';
export default function ModuleA({ embedded }: { embedded?: boolean }) {
  const [activeId] = useState(DEFAULT_ID);
  const page = <div>ok</div>;
  if (embedded) return page;
  return <Navigation activeId={activeId}>{page}</Navigation>;
}`;
  const oaModule = gatewayModule.replace(/gateway-shell/g, 'activity-shell');
  const dubheModule = gatewayModule.replace(
    /Navigation/g,
    'DubheShell',
  ).replace(/gateway-shell/g, 'DubheShell');
  const shellNoNav = `import { GatewayShell } from '../../../.agents/skills/alioth-design/references/gateway-shell';
import { useState } from 'react';
export default function ModuleC({ embedded }: { embedded?: boolean }) {
  const [activeId] = useState(DEFAULT_ID);
  const page = <div>no-nav</div>;
  if (embedded) return page;
  return <GatewayShell activeId={activeId}>{page}</GatewayShell>;
}`;
  const navBypass = `import { GatewayShell } from '../../../.agents/skills/alioth-design/references/gateway-shell';
import { useState } from 'react';
const navigation = 1;
export default function ModuleD({ embedded }: { embedded?: boolean }) {
  const [activeId] = useState(DEFAULT_ID);
  const page = <div>{navigation}</div>;
  if (embedded) return page;
  return <GatewayShell activeId={activeId}>{page}</GatewayShell>;
}`;
  const navGroupsBypass = `import { GatewayShell } from '../../../.agents/skills/alioth-design/references/gateway-shell';
import { useState } from 'react';
const props = { navGroups: [] };
export default function ModuleE({ embedded }: { embedded?: boolean }) {
  const [activeId] = useState(DEFAULT_ID);
  const page = <div>{String(props.navGroups.length)}</div>;
  if (embedded) return page;
  return <GatewayShell activeId={activeId}>{page}</GatewayShell>;
}`;
  const navGroupsProp = `import { GatewayShell } from '../../../.agents/skills/alioth-design/references/gateway-shell';
import { useState } from 'react';
export default function ModuleF({ embedded }: { embedded?: boolean }) {
  const [activeId] = useState(DEFAULT_ID);
  const page = <div>ok</div>;
  if (embedded) return page;
  return <GatewayShell navGroups={[]} activeId={activeId}>{page}</GatewayShell>;
}`;
  const noNav = `import { useState } from 'react';
export default function ModuleB({ embedded }: { embedded?: boolean }) {
  const [activeId] = useState(DEFAULT_ID);
  const page = <div>none</div>;
  if (embedded) return page;
  return <div>{activeId}{page}</div>;
}`;
  const multi = gatewayModule.replace(
    "import { Navigation } from '../../../.agents/skills/alioth-design/references/gateway-shell';",
    "import { Navigation } from '../../../.agents/skills/alioth-design/references/gateway-shell';\nimport { ActivityShell } from '../../../.agents/skills/alioth-design/references/activity-shell';",
  );
  const neutralModule = `import { GatewayShell } from 'alioth-prototype-shell';
import { useState } from 'react';
export default function ModuleN({ embedded }: { embedded?: boolean }) {
  const [activeId] = useState(DEFAULT_ID);
  const page = <div>ok</div>;
  if (embedded) return page;
  return <GatewayShell navGroups={[]} activeId={activeId}>{page}</GatewayShell>;
}`;
  const neutralWithDirectGateway = `${neutralModule}
import { Nav } from '../../../.agents/skills/alioth-design/references/gateway-shell';`;
  const cases = [
    ['gateway 合规', gatewayModule, 'gateway', 0],
    ['gateway 缺壳', noNav, 'gateway', 1],
    ['gateway 有壳但无 Navigation/navGroups', shellNoNav, 'gateway', 1],
    ['auto 有 Gateway 壳但无 Navigation/navGroups', shellNoNav, 'auto', 1],
    ['gateway 小写 navigation 变量不得冒充 Navigation', navBypass, 'gateway', 1],
    ['gateway 无关对象 navGroups 不得冒充 props', navGroupsBypass, 'gateway', 1],
    ['gateway navGroups props 正例（无 Navigation 组件）', navGroupsProp, 'gateway', 0],
    ['auto 中性单一壳族', oaModule, 'auto', 0],
    ['auto 缺导航', noNav, 'auto', 1],
    ['auto 裸标识符中立别名', neutralModule, 'auto', 0],
    ['gateway 裸标识符中立别名', neutralModule, 'gateway', 0],
    ['Dubhe 裸标识符中立别名', neutralModule, 'dubhe-agent', 0],
    ['Dubhe 裸标识符 + 直引 gateway-shell', neutralWithDirectGateway, 'dubhe-agent', 1],
    ['OA 合规', oaModule, 'openactivity', 0],
    ['OA 引入 gateway', gatewayModule, 'openactivity', 1],
    ['Dubhe 合规', dubheModule, 'dubhe-agent', 0],
    ['Dubhe 引入 GatewayShell', gatewayModule, 'dubhe-agent', 1],
    ['auto 多壳族', multi, 'auto', 1],
    ['native Module 非法', gatewayModule, 'android', 1],
    ['未知宿主拒绝', gatewayModule, 'moon', 1],
  ];
  let failed = 0;
  for (const [name, content, host, expectErrors] of cases) {
    const errors = evaluateModuleContract(content, host);
    const ok = expectErrors === 0 ? errors.length === 0 : errors.length > 0;
    if (!ok) {
      failed += 1;
      console.error(`  ❌ module-contract self-test: ${name}（errors=${JSON.stringify(errors)}）`);
    } else console.log(`  ✓ module-contract self-test: ${name}`);
  }
  if (failed > 0) {
    console.error(`module-contract selfTest: ${cases.length - failed}/${cases.length} passed`);
    return 1;
  }
  console.log(`✅ check-module-contract --self-test：${cases.length} 项断言全过（宿主分派 + 负例）`);
  return 0;
}

const argv = process.argv.slice(2);
if (argv.includes('--self-test')) process.exit(selfTest());

let requestedHost = 'auto';
const fileArgs = [];
for (let i = 0; i < argv.length; i += 1) {
  const arg = argv[i];
  if (arg === '--host' || arg === '--profile') {
    const value = argv[i + 1];
    if (!value || value.startsWith('--')) usage(`${arg} 需要一个宿主值`);
    requestedHost = normalizeHost(value);
    i += 1;
  } else fileArgs.push(arg);
}
const srcFile = fileArgs[0];
if (!srcFile) usage();
if (fileArgs.length > 1) usage(`多余参数: ${fileArgs.slice(1).join(' ')}`);

let host = requestedHost;
if (host === 'auto' && /\/Prototypes\/Open\//.test(srcFile.replace(/\\/g, '/')))
  host = 'openactivity';

let content;
try {
  content = readFileSync(srcFile, 'utf-8');
} catch (error) {
  console.error(`❌ 无法读取 ${srcFile}：${error?.message ?? error}`);
  process.exit(2);
}

const errors = evaluateModuleContract(content, host);
if (errors.length > 0) {
  console.error(`❌ module.tsx 契约检查失败（${srcFile}；host=${host}）:`);
  for (const error of errors) console.error(`   ${error}`);
  process.exit(1);
}
console.log(`✓ module.tsx 契约通过（${srcFile}；host=${host}）`);
process.exit(0);
