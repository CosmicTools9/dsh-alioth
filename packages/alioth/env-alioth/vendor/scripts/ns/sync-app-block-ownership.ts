#!/usr/bin/env bun
/**
 * sync-app-block-ownership.ts — 按**声明模块的 `module.json#blockAssembly.blocks[]`**（归属真相源）同步 App 的 `config.blocks`
 *
 * 为什么存在（ADR D-047 第 5 条 / change replace-ns-overlay-with-framework-extension-seams）：
 * 「App 隔离特征」由前端配置文件（`app.json` 的 `config.modules` / `config.blocks`）计算。
 * Block 的**归属真相源** = **声明该块的模块**（`module.json#blockAssembly.blocks[]`）；
 * 该模块所属 App = 在 `app.json::config.modules` 中声明该模块的 App。
 * `block.json#sharing.ownerModule` 降为**一致性判据**（owner 模块须属于「声明该块的模块集」，否则记归属不可解析）。
 * 历史遗留 Block 前端存在
 * 于磁盘但未在任一 App 的 `config.blocks` 声明 ⇒ 隔离特征不可计算（门禁 `check-app-frontend-isolation`
 * 点名）。本脚本把归属**机械同步**回 app.json，消除人工清单。
 *
 * 用法：
 *   bun scripts/ns/sync-app-block-ownership.ts [NS] [--repo-root <dir>] [--check] [--write] [--json]
 *     --check        只报告待写入项（rc=1 表示有差异；rc=0 表示已同步）
 *     --write        幂等写回 app.json 的 config.blocks（只追加缺失项；字段级替换保持既有缩进风格）
 *     --json         机器可读
 *     --repo-root    显式目标仓（缺省 = 调用方所在仓；MUST NOT 以模块位置推断）
 *   NS 缺省 = 本仓 ns（ns 仓）/ 全部已挂载 ns（平台仓）；ns 仓内 `--write` 指向他 ns ⇒ rc=2 且零写入
 *
 * 判据（2026-10-07 切换）：归属真相源 = **声明模块的 `module.json#blockAssembly.blocks[]`**；多重登记（同块被多模块
 * 声明）合法——`sharing.ownerModule` 只需属于「声明该块的模块集」，否则记「归属不可解析」（rc=3，非 write 档）。
 * 旧判据「块目录含 `frontend/`」在本 ns 布局（块前端已归并进模块 `frontend`）下恒空转，已在同一提交改为本判据。
 *
 * 现状与纪律：切换后 Cosmic-Tools 待声明 0；**他 ns 暴露 150 项**（per-app：Alioth/alioth-biz 39 ·
 * WZ/wz-transit-ops 40 · WZ/wz-tms 26 · SE/se-budget 32 · AVIC-CAASEC/ai-98ab565fc9610cfd 10 ·
 * WZ/wz-biz-analysis 2 · WZ/wz-finance 1）——属各 ns 归属方裁决项；逐块 id 清单可经 `--json` 复现。本工具**未挂门禁**（无 CI 影响）；agent MUST NOT 对他 ns 跑
 * `--write`（跨仓写越界，需该 ns 归属方在自身仓内决定）。`--check` 在有差异时 rc=1（未来若挂门禁须先归线）。

 * 退出码：0 无差异/已写入；1 --check 且有差异；2 前置缺失；3 归属不可解析（ownerModule 缺失或模块不在任何 App）
 *
 * 不变量：只写 ns 仓的 app.json（ns 领地）；MUST NOT 触碰平台面路径。
 * 读面一律经类型守卫（禁内联断言取成员）。
 */
import fs from 'node:fs';
import path from 'node:path';

import { nsRepoOf, resolveToolScope } from '../lib/ns-mounts';

/** 模块所在仓根（仅作非 git 环境兜底；目标仓 MUST 由 `resolveToolScope` 取调用方仓）。 */
const MODULE_ROOT = path.resolve(import.meta.dirname, '..', '..');
const args = process.argv.slice(2);
let repoRootArg: string | null = null;
const positionals: string[] = [];
for (let i = 0; i < args.length; i += 1) {
  const a = args[i]!;
  if (a === '--repo-root') {
    repoRootArg = args[i + 1] ?? null;
    i += 1;
    continue;
  }
  if (a.startsWith('--')) continue;
  positionals.push(a);
}
const nsArg = positionals[0] ?? null;
const checkOnly = args.includes('--check');
const writeMode = args.includes('--write');
const jsonOut = args.includes('--json');

const SCOPE = resolveToolScope({
  moduleRoot: MODULE_ROOT,
  explicitRoot: repoRootArg,
  explicitNs: nsArg,
});
const root = SCOPE.root;
if (!fs.existsSync(root)) {
  console.error(`[block-ownership] 目标仓不存在：${root}（--repo-root）`);
  process.exit(2);
}
if (SCOPE.nsList.length === 0) {
  console.error(
    '[block-ownership] 作用面为空（本仓 ns 名不唯一）⇒ 按前置缺失处置（MUST NOT 猜；用位置参数显式指定 ns）',
  );
  process.exit(2);
}
// 写越界守卫（规约 shared-tool-invocation-must-parametrize-target-repo）：ns 仓内写模式 MUST 只作用本 ns。
if (writeMode && SCOPE.role === 'ns') {
  const foreign = SCOPE.nsList.filter((n) => n !== SCOPE.ownNs);
  if (foreign.length > 0) {
    console.error(
      `[block-ownership] 拒绝跨仓写：本仓 = ${SCOPE.ownNs ?? '(不可判定)'}，指定了 ${foreign.join(', ')}（ns 仓写模式 MUST 只作用本 ns）`,
    );
    process.exit(2);
  }
}

/** 读取 block.json 的 ownerModule（sharing.ownerModule 优先，顶层 ownerModule 兜底）。 */
function readOwnerModule(v: unknown): string {
  if (typeof v !== 'object' || v === null) return '';
  if ('sharing' in v) {
    const sharing = v.sharing;
    if (typeof sharing === 'object' && sharing !== null && 'ownerModule' in sharing) {
      const owner = sharing.ownerModule;
      if (typeof owner === 'string') return owner;
    }
  }
  if ('ownerModule' in v) {
    const owner = v.ownerModule;
    if (typeof owner === 'string') return owner;
  }
  return '';
}

/** 读取 app.json 的 config 子树（只取本脚本消费的两个字段）。 */
function readConfig(v: unknown): { modules: string[]; blocks: string[] } {
  if (typeof v !== 'object' || v === null || !('config' in v)) return { modules: [], blocks: [] };
  const cfg = v.config;
  if (typeof cfg !== 'object' || cfg === null) return { modules: [], blocks: [] };
  const rawModules = 'modules' in cfg ? cfg.modules : undefined;
  const rawBlocks = 'blocks' in cfg ? cfg.blocks : undefined;
  return {
    modules: Array.isArray(rawModules) ? rawModules.filter((m): m is string => typeof m === 'string') : [],
    blocks: Array.isArray(rawBlocks) ? rawBlocks.filter((b): b is string => typeof b === 'string') : [],
  };
}

function readJson(file: string): unknown {
  return JSON.parse(fs.readFileSync(file, 'utf8'));
}

type Pending = { ns: string; app: string; file: string; blocks: string[]; unresolved: string[] };
const pendings: Pending[] = [];
const skipped: string[] = [];

/** 模块声明块 id 集（归属真相源 = module.json#blockAssembly.blocks[]；兼容字符串数组形态）。 */
function readAssemblyBlockIds(v: unknown): string[] {
  if (typeof v !== 'object' || v === null || !('blockAssembly' in v)) return [];
  const a = (v as { blockAssembly?: unknown }).blockAssembly;
  if (typeof a !== 'object' || a === null || !('blocks' in a)) return [];
  const blocks = (a as { blocks?: unknown }).blocks;
  if (!Array.isArray(blocks)) return [];
  return blocks
    .map((b) =>
      typeof b === 'string' ? b : typeof b === 'object' && b !== null && 'id' in b ? (b as { id?: unknown }).id : null,
    )
    .filter((b): b is string => typeof b === 'string' && b.length > 0);
}

for (const ns of SCOPE.nsList) {
  // ns 仓根 = 挂载形态解析（`<nsRepo>/Pre-Proc/<ns>`）——MUST NOT 以目录命名约定（`../Alioth-NS-{ns}`）推断。
  let nsRepo: string;
  try {
    nsRepo = nsRepoOf(path.join(root, 'Pre-Proc', ns));
  } catch {
    skipped.push(`${ns}（Pre-Proc 未按 <nsRepo>/Pre-Proc/<ns> 挂载）`);
    continue;
  }
  const srcBlocks = path.join(nsRepo, 'Pre-Proc', ns, 'Sources', 'Apps', 'Blocks');
  const srcModules = path.join(nsRepo, 'Pre-Proc', ns, 'Sources', 'Apps', 'Modules');
  const appsDir = path.join(root, 'Pre-Proc', ns, 'Apps');
  if (!fs.existsSync(srcBlocks) || !fs.existsSync(appsDir)) {
    skipped.push(`${ns}（缺 ${!fs.existsSync(srcBlocks) ? 'Sources/Apps/Blocks' : 'Pre-Proc 挂载'}）`);
    continue;
  }

  const appModules = new Map<string, Set<string>>();
  const appFiles = new Map<string, string>();
  for (const e of fs.readdirSync(appsDir, { withFileTypes: true })) {
    if (!e.isDirectory()) continue;
    const f = path.join(appsDir, e.name, 'app.json');
    if (!fs.existsSync(f)) continue;
    const { modules } = readConfig(readJson(f));
    appModules.set(e.name, new Set(modules));
    appFiles.set(e.name, f);
  }

  // 归属真相源 = **声明模块的 module.json#blockAssembly.blocks[]**
  // （旧判据「块目录含 `frontend/`」在本 ns 布局下恒空转：块前端已归并进模块 frontend，块目录无该子目录 ⇒ 恒 0 项）。
  const perApp = new Map<string, Set<string>>();
  const unresolved: string[] = [];
  let scannedBlocks = 0;
  for (const [app, mods] of appModules) {
    // 块 → 声明它的模块集（**允许多重登记**：同块被多模块声明是既有模式，ownerModule 只需属于该集合）
    const declaring = new Map<string, Set<string>>();
    for (const m of mods) {
      const mj = path.join(srcModules, m, 'module.json');
      if (!fs.existsSync(mj)) {
        unresolved.push(`${app}: 模块 ${m} 缺 module.json`);
        continue;
      }
      for (const b of readAssemblyBlockIds(readJson(mj))) {
        scannedBlocks++;
        if (!declaring.has(b)) declaring.set(b, new Set());
        declaring.get(b)!.add(m);
      }
    }
    for (const [b, declModules] of declaring) {
      const bj = path.join(srcBlocks, b, 'block.json');
      if (!fs.existsSync(bj)) {
        unresolved.push(`${app}: 块 ${b}（模块 ${[...declModules].join('/')}）缺 block.json`);
        continue;
      }
      const owner = readOwnerModule(readJson(bj));
      const ownerMod = owner.includes('/') ? owner.split('/')[1] : owner;
      if (ownerMod && !declModules.has(ownerMod)) {
        unresolved.push(
          `${app}: 块 ${b} 的 sharing.ownerModule=${owner} 不在声明模块集 [${[...declModules].sort().join(', ')}]`,
        );
      }
    }
    perApp.set(app, new Set(declaring.keys()));
  }
  if (scannedBlocks === 0) {
    skipped.push(`${ns}（模块声明块集为空：模块缺 \`blockAssembly.blocks[]\` 或模块目录缺失）`);
    continue;
  }

  for (const [app, expected] of perApp) {
    const f = appFiles.get(app)!;
    const cur = new Set(readConfig(readJson(f)).blocks);
    const missing = [...expected].filter((b) => !cur.has(b)).sort();
    if (missing.length > 0 || unresolved.length > 0)
      pendings.push({ ns, app, file: path.relative(root, f), blocks: missing, unresolved });
  }
}

if (jsonOut) console.log(JSON.stringify({ pendings, skipped }, null, 2));

if (skipped.length > 0 && !jsonOut && !writeMode) {
  for (const s of skipped) console.warn(`  ⚠ 跳过 ${s}`);
}
if (pendings.length === 0 && skipped.length > 0) {
  console.error('[block-ownership] 扫描面为空（全部 ns 被跳过）⇒ 按前置缺失处置（MUST NOT 静默判通过）');
  process.exit(2);
}

if (writeMode) {
  for (const p of pendings) {
    if (p.blocks.length === 0) continue;
    const abs = path.join(root, p.file);
    const blocksJson = JSON.stringify(p.blocks);
    // 结构化 JSON 一律经 jq（仓内规约）：字段缺失即补、既有项合并去重排序、键序保持
    const jq = Bun.spawnSync(
      ['jq', '--indent', '2', '--arg', 'add', blocksJson, '.config.blocks = (((.config.blocks // []) + ($add | fromjson)) | unique)'],
      { stdin: Bun.file(abs), stdout: 'pipe' },
    );
    if (jq.exitCode !== 0) {
      console.error(`[block-ownership] jq 失败：${p.file}（${new TextDecoder().decode(jq.stderr).trim()}）`);
      process.exit(2);
    }
    fs.writeFileSync(abs, new TextDecoder().decode(jq.stdout));
    console.log(`[block-ownership] ${p.file}: +${p.blocks.length} Block`);
  }
}

const pendingCount = pendings.reduce((n, p) => n + p.blocks.length, 0);
const unresolvedAll = pendings.flatMap((p) => p.unresolved.map((u) => `${p.ns}: ${u}`));
if (!jsonOut && !writeMode) {
  for (const p of pendings) if (p.blocks.length > 0) console.log(`  ${p.ns} / ${p.app}: 待声明 ${p.blocks.length} 项`);
  console.log(`[block-ownership] 待声明 ${pendingCount} 项 / 归属不可解析 ${unresolvedAll.length} 项`);
  for (const u of unresolvedAll.slice(0, 20)) console.log(`  ⚠ ${u}`);
}
if (unresolvedAll.length > 0 && !writeMode) process.exit(3);
if (checkOnly && pendingCount > 0) process.exit(1);
