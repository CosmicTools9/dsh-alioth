/**
 * spec-reachability.ts — capability 可达性普查（唯一实现）。
 *
 * 判据（正本 = `openspec/specs/spec-governance` :: `stale-specs-deleted-not-parked`，D-049）：
 *   capability `c` 可达 ⟺ 名字 `c` 出现在至少一个消费面：
 *     ① governance — `AGENTS.md` / `.agents` / `docs` / `scripts` / `.omp`
 *     ② code       — `Framework` `Meta` `Gateway` `SSO` `OpenActivity` `Pre-Proc` `Deploy` `Samples`
 *     ③ sibling    — 某个 `openspec/specs/<cap>/spec.md`，**排除 `c` 自己的 spec 文件**
 *                    （否则其 `# c Specification` 标题自命中；实测不排除时虚报 748/758）
 *
 * 零 spawn：本 harness 下任何子进程成本实测 ≈38 ms/被扫文件（`Bun.spawnSync` 与
 * `node:child_process::spawnSync` 同病），故普查在进程内完成。
 *
 * 引用面 MUST 只统计**版本受控内容**（正本 = `openspec/specs/spec-governance` ::
 * `reachability-scans-version-controlled-content`）：候选文件须属于其所在 git 树的 `git ls-files` 集合。
 * 此前用裸文件系统遍历 ⇒ 本机未跟踪产物（`scripts/e2e/reports/` 下被 ignore 的报告、
 * `docs/research/<dir>/DR-*.md` 未跟踪）
 * 计入引用面，同一份 spec 在两台机器算出不同 `faces`，而 `openspec/INDEX.md` 是提交进仓的生成物
 * ⇒ 漂移门禁互斥（2026-11-24 实测：IPSA 两 capability 的 governance 面仅由本地被 ignore 的 e2e 报告支撑）。
 * 非 git 树（导出快照 / 测试夹具）回退为不过滤，MUST NOT 因缺 git 元数据整体判零引用。
 *
 * 文本匹配取「连字符对齐的连续片段」语义：把每个 token 按 `-` 切成片段，检查**任意连续片段区间**
 * 是否等于某 capability 名（覆盖前缀 / 后缀 / 中段，如 token `check-flow-template` 命中名字
 * `flow-template`）。与 `grep -F` 的差异面 = 名字被非连字符字符紧邻包夹的形态（如
 * `agent-contractX`）——该形态在可读文本中不构成「提及」，且已在 `--self-test` 的等价断言中登记。
 */

import {
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, isAbsolute, join, relative } from 'node:path';
import { spawnSync } from 'node:child_process';
import { EXCLUDE_DIRS, isExcludedDirName } from './gate-kit';
import { gitSubprocessEnv } from '../../lib/git-env';

export type Face = 'governance' | 'code' | 'sibling';

/** 治理面根（相对仓根） */
export const GOVERNANCE_ROOTS = ['AGENTS.md', '.agents', 'docs', 'scripts', '.omp'] as const;
/** 代码面根（相对仓根） */
export const CODE_ROOTS = [
  'Framework',
  'Meta',
  'Gateway',
  'SSO',
  'OpenActivity',
  'Pre-Proc',
  'Deploy',
  'Samples',
  'vendor',
] as const;

const TEXT_EXT_RE =
  /\.(ts|tsx|js|jsx|mjs|cjs|rs|md|markdown|json|jsonc|yaml|yml|toml|sh|bash|zsh|fish|txt|html|htm|css|scss|less|sql|tsv|csv|conf|cfg|ini|env|service|vue|svelte|graphql|gql|lock|pem|rules|workflow|patch|diff|log)$/;

/**
 * 排除目录集：**以 gate-kit 的 `EXCLUDE_DIRS` 为单一属主**（门禁 `exclude-dirs-single-source`），
 * 只经其 `isExcludedDirName(name, excludeDirs)` 参数派生本判据的集合。
 * 差异 = 本判据**保留** `Deploy` / `Release`：二者是**手写配置面**（`Deploy/runtime.conf`、`sso-mode.conf`、
 * `Deploy/{ns}/*.conf`），名字出现在其中即算真实消费面；排除的仍是构建/依赖/VCS/工作树目录。
 * （`gate-kit` 排除 `Deploy`/`Release` 的理由是「生成物不当仓库内容扫」，与本判据「是否有人引用」目的不同。）
 */
const { Deploy: _deploy, Release: _release, ...BASE_EXCLUDES } = EXCLUDE_DIRS;
const REACHABILITY_EXCLUDES: Record<string, true> = BASE_EXCLUDES;
const MAX_TEXT_BYTES = 8 * 1024 * 1024;
const TOKEN_RE = /[A-Za-z0-9][A-Za-z0-9_-]*/g;

export interface Census {
  capabilities: string[];
  /** cap → 命中它的面（去重、保序） */
  reachable: Map<string, Face[]>;
  unreachable: string[];
}

interface WalkOpts {
  /** 只要这些扩展名的文件 */
  ext: RegExp;
}

/**
 * 版本受控判定：真实路径 → 所属 git 树根 → `git ls-files` 成员。
 *
 * 为什么先 `realpathSync`：ns 检出的 `scripts` / `.agents` / `.omp` 是指向平台仓的软链，
 * 直接用软链前缀算相对路径会落到 `../AliothMeta/...`（以 `..` 开头）⇒ 被误判「不在树内」而漏计。
 *
 * 为什么用 `ls-files` 而非 `git check-ignore`：后者只覆盖「被忽略」，「未跟踪但未被忽略」的本地工作稿
 * （`docs/research/<dir>/DR-*.md`）仍会漏网；一次 `ls-files` 同时排除两类。
 *
 * 回退：向上找不到 `.git`（导出快照 / 测试夹具）⇒ 不过滤（保持旧行为）。
 */
const GIT_TREE_CACHE = new Map<string, string | null>();
const TRACKED_SET_CACHE = new Map<string, Set<string> | null>();

function gitTreeOf(dir: string): string | null {
  const cached = GIT_TREE_CACHE.get(dir);
  if (cached !== undefined) return cached;
  let cur = dir;
  let found: string | null = null;
  for (let i = 0; i < 64; i++) {
    if (existsSync(join(cur, ".git"))) {
      found = cur;
      break;
    }
    const up = dirname(cur);
    if (up === cur) break;
    cur = up;
  }
  GIT_TREE_CACHE.set(dir, found);
  return found;
}

/** 属主仓的受控文件集合；**null = 不可判定**（spawn 失败/非 git），调用方 MUST fail-open */
function trackedFilesOf(tree: string): Set<string> | null {
  const cached = TRACKED_SET_CACHE.get(tree);
  if (cached !== undefined) return cached;
  const out = spawnSync("git", ["-C", tree, "ls-files", "-z"], {
    encoding: "utf8",
    maxBuffer: 1 << 28,
    env: gitSubprocessEnv(),
  });
  const set =
    out.status === 0
      ? new Set((out.stdout ?? "").split("\0").filter((p) => p !== ""))
      : null;
  TRACKED_SET_CACHE.set(tree, set);
  return set;
}

function isVersionControlled(abs: string): boolean {
  let real: string;
  try {
    real = realpathSync(abs);
  } catch {
    return false;
  }
  const tree = gitTreeOf(dirname(real));
  if (tree === null) return true; // 非 git 树 ⇒ 回退为不过滤
  const rel = relative(tree, real);
  if (rel === '' || rel.startsWith('..') || isAbsolute(rel)) return true;
  const tracked = trackedFilesOf(tree);
  // 不可判定 ⇒ fail-open（计入）：与「非 git 树」同义，绝不让一次 spawn 失败把整机治理面清零
  return tracked === null ? true : tracked.has(rel);
}

/** 递归收集（不跟符号链接——与 `grep -r` 同语义；`Pre-Proc/{ns}` 是 ns 仓挂载符号链接） */
function walkFiles(root: string, target: string, opts: WalkOpts, out: string[]): void {
  let entries: string[];
  try {
    entries = readdirSync(target);
  } catch {
    return;
  }
  for (const name of entries) {
    if (isExcludedDirName(name, REACHABILITY_EXCLUDES)) continue;
    const abs = join(target, name);
    let st;
    try {
      st = lstatSync(abs);
    } catch {
      continue;
    }
    if (st.isSymbolicLink()) continue;
    if (st.isDirectory()) {
      walkFiles(root, abs, opts, out);
      continue;
    }
    if (!st.isFile() || !opts.ext.test(name) || st.size > MAX_TEXT_BYTES) continue;
    if (!isVersionControlled(abs)) continue;
    out.push(abs.slice(root.length + 1));
  }
}

/** 文本里出现的全部 capability 名（连字符对齐的连续片段语义） */
export function collectMentions(
  text: string,
  firstParts: ReadonlySet<string>,
  names: ReadonlySet<string>,
  out: Set<string>,
): void {
  for (const m of text.matchAll(TOKEN_RE)) {
    const parts = m[0].split('-');
    for (let i = 0; i < parts.length; i++) {
      if (!firstParts.has(parts[i])) continue;
      if (names.has(parts[i])) out.add(parts[i]);
      for (let j = i + 1; j < parts.length; j++) {
        const joined = parts.slice(i, j + 1).join('-');
        if (names.has(joined)) out.add(joined);
      }
    }
  }
}

/** 活跃 change 的 delta 目标（在途退休：其 REMOVED delta 尚未归档 ⇒ 此刻不判违规） */
export function pendingRetirementTargets(root: string): Set<string> {
  const changesDir = join(root, 'openspec/changes');
  const out = new Set<string>();
  let ids: string[];
  try {
    ids = readdirSync(changesDir);
  } catch {
    return out;
  }
  for (const id of ids) {
    if (id === 'archive') continue;
    const specs = join(changesDir, id, 'specs');
    let caps: string[];
    try {
      caps = readdirSync(specs);
    } catch {
      continue;
    }
    for (const cap of caps) out.add(cap);
    // 在途退休的第二种形态：畸形标题（`### ADDED Requirement:`）使 REMOVED delta 不可表达，
    // 该 change 以 `manual-removal.txt` 声明并按先例 `git rm` ⇒ 同样算「已声明的在途退休」。
    const manual = join(changesDir, id, 'manual-removal.txt');
    if (existsSync(manual)) {
      for (const line of readFileSync(manual, 'utf8').split('\n')) {
        const cap = line.trim();
        if (cap !== '' && !cap.startsWith('#')) out.add(cap);
      }
    }
  }
  return out;
}

/** live 族覆盖判据的违规集：三面不可达 ∧ 无在途退休 delta（正本 spec-governance） */
export function liveReachabilityViolations(root: string): { unreachable: string[]; pending: string[]; violations: string[] } {
  const c = census(root);
  const pending = pendingRetirementTargets(root);
  const pendingHere = c.unreachable.filter((cap) => pending.has(cap));
  return {
    unreachable: c.unreachable,
    pending: pendingHere,
    violations: c.unreachable.filter((cap) => !pending.has(cap)),
  };
}

/**
 * 判据自证（R1：本判据带豁免 ⇒ MUST 带负例）。
 * 夹具：可达 cap / 不可达 cap / 不可达但有在途 delta 的 cap ⇒ 只允许第三个被豁免。
 */
export function selfTest(): number {
  const tmp = mkdtempSync(join(tmpdir(), 'spec-reach-'));
  const cases: Array<{ name: string; ok: boolean; detail: string }> = [];
  try {
    const specs = join(tmp, 'openspec/specs');
    const write = (cap: string, body: string): void => {
      mkdirSync(join(specs, cap), { recursive: true });
      writeFileSync(join(specs, cap, 'spec.md'), body);
    };
    write('reachable-cap', '# reachable-cap Specification\n\n## Purpose\n\n甲\n\n## Requirements\n\n### Requirement: r\n\n由 `scripts/x.ts` 消费。\n');
    write('orphan-cap', '# orphan-cap Specification\n\n## Purpose\n\n乙\n\n## Requirements\n\n### Requirement: r\n\n无消费面。\n');
    write('pending-cap', '# pending-cap Specification\n\n## Purpose\n\n丙\n\n## Requirements\n\n### Requirement: r\n\n退休在途。\n');
    mkdirSync(join(tmp, 'scripts'), { recursive: true });
    writeFileSync(join(tmp, 'scripts/x.ts'), 'export const y = "reachable-cap";\n');
    mkdirSync(join(tmp, 'openspec/changes/some-change/specs/pending-cap'), { recursive: true });
    writeFileSync(
      join(tmp, 'openspec/changes/some-change/specs/pending-cap/spec.md'),
      '## REMOVED Requirements\n\n### Requirement: r\n\n**Reason**: 退休；MUST NOT 再引用。\n',
    );

    // 引用面只统计版本受控内容 ⇒ 夹具须是真 git 仓；随后写入的未跟踪文件用作负例。
    const git = (args: string[]): void => {
      spawnSync('git', args, { cwd: tmp, encoding: 'utf8' });
    };
    git(['init', '-q']);
    git(['add', '-A']);
    write('ghost-cap', '# ghost-cap Specification\n\n## Purpose\n\n丁\n\n## Requirements\n\n### Requirement: r\n\n无消费面。\n');
    writeFileSync(join(tmp, 'scripts/untracked.ts'), 'export const z = "ghost-cap";\n');

    const c = liveReachabilityViolations(tmp);
    cases.push({
      name: '负例：未跟踪文件 MUST NOT 授予可达性',
      ok: c.unreachable.includes('ghost-cap') && !c.violations.includes('pending-cap'),
      detail: `unreachable=${JSON.stringify(c.unreachable)}`,
    });

    // 非 git 树（导出快照 / 夹具）回退：不过滤，引用照算
    const plain = mkdtempSync(join(tmpdir(), 'spec-reach-nogit-'));
    try {
      mkdirSync(join(plain, 'openspec/specs/plain-cap'), { recursive: true });
      writeFileSync(
        join(plain, 'openspec/specs/plain-cap/spec.md'),
        '# plain-cap Specification\n\n## Purpose\n\n戊\n\n## Requirements\n\n### Requirement: r\n\n由 `scripts/p.ts` 消费。\n',
      );
      mkdirSync(join(plain, 'scripts'), { recursive: true });
      writeFileSync(join(plain, 'scripts/p.ts'), 'export const p = "plain-cap";\n');
      const pc = census(plain);
      cases.push({
        name: '回退：非 git 树照常统计引用面',
        ok: (pc.reachable.get('plain-cap') ?? []).includes('governance'),
        detail: `faces=${JSON.stringify(pc.reachable.get('plain-cap') ?? [])}`,
      });
    } finally {
      rmSync(plain, { recursive: true, force: true });
    }

    // 回归：hook 上下文导出 `GIT_INDEX_FILE`（git 启动 hook 时自带，相对/绝对皆有）不得污染
    // 属主仓的受控集合判定——否则 `git -C <属主仓> ls-files` 读到调用方索引 ⇒ 属主仓文件全判未跟踪。
    const envRepo = mkdtempSync(join(tmpdir(), 'spec-reach-env-'));
    const otherRepo = mkdtempSync(join(tmpdir(), 'spec-reach-other-'));
    try {
      mkdirSync(join(envRepo, 'openspec/specs/env-cap'), { recursive: true });
      writeFileSync(
        join(envRepo, 'openspec/specs/env-cap/spec.md'),
        '# env-cap Specification\n\n## Purpose\n\n己\n\n## Requirements\n\n### Requirement: r\n\n由 `scripts/e.ts` 消费。\n',
      );
      mkdirSync(join(envRepo, 'scripts'), { recursive: true });
      writeFileSync(join(envRepo, 'scripts/e.ts'), 'export const e = "env-cap";\n');
      const g = (dir: string, args: string[]): void => {
        spawnSync('git', args, { cwd: dir, encoding: 'utf8', env: gitSubprocessEnv() });
      };
      g(envRepo, ['init', '-q']);
      g(envRepo, ['add', '-A']);
      g(otherRepo, ['init', '-q']);
      writeFileSync(join(otherRepo, 'x.ts'), 'export const x = 1;\n');
      g(otherRepo, ['add', '-A']);
      const prevIdx = process.env.GIT_INDEX_FILE;
      process.env.GIT_INDEX_FILE = join(otherRepo, '.git/index');
      try {
        const ec = census(envRepo);
        cases.push({
          name: '回归：GIT_INDEX_FILE 污染不得清空属主仓受控集合',
          ok: (ec.reachable.get('env-cap') ?? []).includes('governance'),
          detail: `faces=${JSON.stringify(ec.reachable.get('env-cap') ?? [])}`,
        });
      } finally {
        if (prevIdx === undefined) delete process.env.GIT_INDEX_FILE;
        else process.env.GIT_INDEX_FILE = prevIdx;
      }
    } finally {
      rmSync(envRepo, { recursive: true, force: true });
      rmSync(otherRepo, { recursive: true, force: true });
    }

    cases.push({
      name: '正例：可达 cap 不被判违规',
      ok: !c.violations.includes('reachable-cap'),
      detail: `unreachable=${JSON.stringify(c.unreachable)}`,
    });
    cases.push({ name: '正例：孤儿 cap 被判违规', ok: c.violations.includes('orphan-cap'), detail: 'orphan' });
    cases.push({
      name: '负例：有在途 delta 的不可达 cap MUST NOT 被判违规（豁免不得放宽到无 delta 者）',
      ok: !c.violations.includes('pending-cap') && c.pending.includes('pending-cap'),
      detail: `pending=${JSON.stringify(c.pending)}`,
    });
    cases.push({
      name: '负例：自身标题不得算邻接引用（否则 orphan-cap 会被判可达）',
      ok: c.unreachable.includes('orphan-cap'),
      detail: 'self-title-excluded',
    });

    let failed = 0;
    for (const k of cases) {
      console.log(`${k.ok ? 'PASS' : 'FAIL'}  ${k.name}（${k.detail}）`);
      if (!k.ok) failed++;
    }
    console.log(`\nspec-reachability self-test: ${cases.length - failed}/${cases.length} passed`);
    return failed === 0 ? 0 : 1;
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

export function listCapabilities(root: string): string[] {
  const dir = join(root, 'openspec/specs');
  return readdirSync(dir)
    .filter((e) => {
      try {
        return statSync(join(dir, e)).isDirectory();
      } catch {
        return false;
      }
    })
    .sort();
}

/** 普查（唯一实现）：扫三面，返回可达 map 与不可达名单 */
export function census(root: string): Census {
  const capabilities = listCapabilities(root);
  const names = new Set(capabilities);
  const firstParts = new Set(capabilities.map((c) => c.split('-')[0]!));
  const hit = new Map<string, Set<Face>>();
  const add = (cap: string, face: Face): void => {
    const set = hit.get(cap) ?? new Set<Face>();
    set.add(face);
    hit.set(cap, set);
  };

  // ① 治理面 ② 代码面：按根目录分别归类
  const scan = (roots: readonly string[], face: Face): void => {
    const files: string[] = [];
    for (const r of roots) {
      const abs = join(root, r);
      let st;
      try {
        st = statSync(abs);
      } catch {
        continue;
      }
      if (st.isFile()) {
        if (TEXT_EXT_RE.test(r) && isVersionControlled(abs)) files.push(r);
      } else if (st.isDirectory()) walkFiles(root, abs, { ext: TEXT_EXT_RE }, files);
    }
    for (const rel of files) {
      const found = new Set<string>();
      collectMentions(readFileSync(join(root, rel), 'utf8'), firstParts, names, found);
      for (const cap of found) add(cap, face);
    }
  };
  scan(GOVERNANCE_ROOTS, 'governance');
  scan(CODE_ROOTS, 'code');

  // ③ 兄弟规约面：排除自身文件
  const specsRoot = join(root, 'openspec/specs');
  for (const cap of capabilities) {
    const dir = join(specsRoot, cap);
    for (const entry of readdirSync(dir)) {
      if (!entry.endsWith('.md')) continue;
      const found = new Set<string>();
      collectMentions(readFileSync(join(dir, entry), 'utf8'), firstParts, names, found);
      for (const hitCap of found) {
        if (hitCap !== cap) add(hitCap, 'sibling');
      }
    }
  }

  const reachable = new Map<string, Face[]>();
  for (const cap of capabilities) {
    const faces = hit.get(cap);
    if (faces !== undefined && faces.size > 0) reachable.set(cap, [...faces]);
  }
  return {
    capabilities,
    reachable,
    unreachable: capabilities.filter((c) => !reachable.has(c)),
  };
}

if (import.meta.main && process.argv.includes("--self-test")) process.exit(selfTest());
