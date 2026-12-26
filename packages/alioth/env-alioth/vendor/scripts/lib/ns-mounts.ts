/**
 * ns-mounts.ts — ns 面挂载的**单一实现**（symlink-aware 枚举 + 面形态判据）
 *
 * 规约来源：openspec/specs/shared-capability-single-source
 *   （capability `shared-capability-single-source`：共享面判定必须单一实现，禁各门禁各写一份）
 *
 * 背景：`Pre-Proc/{ns}` 是指向 ns 仓的符号链接 ⇒ `Dirent.isDirectory()` 对其返回 false
 * （lstat 语义）——2026-09-26 实测：按 isDirectory 枚举会让 ns 面门禁「静默空转」。
 * 本模块提供两个判据供各门禁复用：
 *   · `mountedNs(root)`：平台仓档位下枚举挂载的 ns 目录（含符号链接）；
 *   · `nsRepoOf(nsDir)`：面目录 → ns 仓根（要求形态 = `<nsRepo>/Pre-Proc/<ns>`）。
 */
import { existsSync, readdirSync, readFileSync, realpathSync } from 'node:fs';
import { basename, dirname, join, resolve } from 'node:path';

// 显式 `.ts` 扩展名：本文件经 `ns-frontend-intake.ts` 被 Vite config（`configLoader: 'native'` /
// 未来默认）以 Node 原生 ESM 加载，原生解析器不补全相对导入扩展名。
import { callerRepoRootOf } from './caller-root.ts';
import { repoRoleOf, type RepoRole } from './repo-role.ts';

/**
 * `.alioth/platform.conf` 键值读取——**TS 侧唯一实现**（bash 侧正本 = scripts/lib/ns-ports.sh /
 * ns-sso-mode.sh）。此前各消费点（portsTableRoot 的 META_DIR、instantiate-ns-host 的 SSO_MODE、
 * check-sso-mode-conf 的声明面比对）各持一份键值行切分，语义放宽不会同步（2026-10-11 双线收敛）。
 * 键值行逐字符 indexOf 切分（NO_REGEX_FOR_PARSING：bash 键值面无标准解析器）。
 * 返回 null = 文件缺失/未声明该键（调用方 MUST fail-loud，不猜默认）。
 */
export function platformConfValue(confPath: string, key: string): string | null {
  if (!existsSync(confPath)) return null;
  for (const raw of readFileSync(confPath, 'utf8').split('\n')) {
    const s = raw.trim();
    if (s === '' || s.startsWith('#')) continue;
    const eq = s.indexOf('=');
    if (eq > 0 && s.slice(0, eq) === key) return s.slice(eq + 1).trim();
  }
  return null;
}

/**
 * `Deploy/ports.conf`（ns 清单 / 端口槽位唯一事实源）所在根——**双档位单一实现**。
 *
 *   · 平台仓档位：`<root>/Deploy/ports.conf` 存在 ⇒ `root`；
 *   · ns 仓档位：ns 仓不持有该表（`Deploy/{ns}` 是包目录）⇒ 经 `.alioth/platform.conf` 的
 *     `META_DIR`（平台仓相对位置）解析平台仓根；缺该声明时回落 `scripts` 符号链接 realpath 的父目录。
 * 均不可达 ⇒ `null`（调用方 MUST fail-loud，MUST NOT 静默判通过）。
 */
export function portsTableRoot(root: string): string | null {
  if (existsSync(join(root, 'Deploy', 'ports.conf'))) return root;
  const candidates: string[] = [];
  const confPath = join(root, '.alioth', 'platform.conf');
  const metaDir = platformConfValue(confPath, 'META_DIR');
  if (metaDir) candidates.push(resolve(root, metaDir));
  const scriptsLink = join(root, 'scripts');
  if (existsSync(scriptsLink)) {
    try {
      candidates.push(resolve(realpathSync(scriptsLink), '..'));
    } catch {
      /* 断链：忽略该候选 */
    }
  }
  for (const c of candidates) if (existsSync(join(c, 'Deploy', 'ports.conf'))) return c;
  return null;
}

/** ns 面目录形态（`Pre-Proc/<name>` 含 `Cargo.toml` 或 `gateway-host`；symlink 亦算）。 */
function isNsFace(dir: string, name: string): boolean {
  if (name.startsWith('.')) return false;
  return (
    existsSync(join(dir, name, 'Cargo.toml')) ||
    existsSync(join(dir, name, 'gateway-host'))
  );
}

/** 挂载的 ns 面目录（Platform 档位；ns 档位调用方用 `join(ROOT,'Pre-Proc',own)`）。 */
export function mountedNs(root: string): string[] {
  const dir = join(root, 'Pre-Proc');
  if (!existsSync(dir)) return [];
  return readdirSync(dir, { withFileTypes: true })
    .filter((e) => (e.isDirectory() || e.isSymbolicLink()) && isNsFace(dir, e.name))
    .map((e) => join(dir, e.name))
    .sort();
}

/**
 * 本仓自有的 ns（ns 仓档位）——`Pre-Proc/` 唯一 ns 面；回退 `Deploy/<ns>/.env`。
 *
 * 与 shell 侧 `repo-role.sh::repo_ns_name` **同口径**：零/多候选 ⇒ `null`（MUST NOT 猜）。
 */
export function ownNsOf(root: string): string | null {
  const preproc = join(root, 'Pre-Proc');
  const names: string[] = [];
  if (existsSync(preproc)) {
    for (const e of readdirSync(preproc, { withFileTypes: true })) {
      if ((e.isDirectory() || e.isSymbolicLink()) && isNsFace(preproc, e.name)) {
        names.push(e.name);
      }
    }
  }
  if (names.length === 1) return names[0]!;
  if (names.length > 1) return null;
  const deploy = join(root, 'Deploy');
  const cands: string[] = [];
  if (existsSync(deploy)) {
    for (const e of readdirSync(deploy, { withFileTypes: true })) {
      if (e.name.startsWith('.')) continue;
      if (!(e.isDirectory() || e.isSymbolicLink())) continue;
      if (existsSync(join(deploy, e.name, '.env'))) cands.push(e.name);
    }
  }
  return cands.length === 1 ? cands[0]! : null;
}

/** 共用脚本的作用域（目标仓 + 作用 ns 集）。 */
export interface ToolScope {
  /** 目标仓根（显式 `--repo-root` > 调用方仓根 > 模块位置兜底）。 */
  root: string;
  /** 目标仓角色。 */
  role: RepoRole;
  /** 本次作用的 ns（显式 `--ns` > 本仓 ns > 已挂载 ns）；空集 = 无法唯一判定，调用方 MUST fail-loud。 */
  nsList: string[];
  /** ns 仓自有 ns（平台仓 ⇒ `null`）。 */
  ownNs: string | null;
}

/**
 * 共用脚本的作用域解析——**唯一实现**（规约 `shared-capability-single-source ::
 * shared-tool-invocation-must-parametrize-target-repo`）。
 *
 * 为什么不能在工具内各写一份：ns 仓经 `scripts` 符号链接消费平台脚本，`import.meta.dirname` 物理化后
 * 是**平台检出** ⇒ 工具若以模块位置当目标仓，从 ns 仓执行就会遍历/写入兄弟 ns（2026-10-21 实测）。
 * 目标仓 MUST 取**调用方仓**（显式参数或 cwd）；模块位置只作非 git 环境兜底。
 */
export function resolveToolScope(opts: {
  /** 模块所在仓根（仅在调用方不在任何 git 仓时兜底）。 */
  moduleRoot: string;
  /** 调用方目录（缺省 `process.cwd()`）。 */
  cwd?: string;
  /** 显式 `--repo-root`。 */
  explicitRoot?: string | null;
  /** 显式 `--ns`。 */
  explicitNs?: string | null;
}): ToolScope {
  const explicitRoot = (opts.explicitRoot ?? '').trim();
  const explicitNs = (opts.explicitNs ?? '').trim();
  const root = resolve(
    explicitRoot !== ''
      ? explicitRoot
      : callerRepoRootOf(opts.moduleRoot, opts.cwd ?? process.cwd()),
  );
  const role = repoRoleOf(root);
  const ownNs = role === 'ns' ? ownNsOf(root) : null;
  const nsList =
    explicitNs !== ''
      ? [explicitNs]
      : role === 'ns'
        ? ownNs === null
          ? []
          : [ownNs]
        : mountedNs(root).map((d) => basename(d));
  return { root, role, nsList, ownNs };
}

/** 面目录 → ns 仓根；形态不符（非 `<nsRepo>/Pre-Proc/<ns>`）即抛错（调用方 fail-loud）。 */
export function nsRepoOf(nsDir: string): string {
  const real = realpathSync(nsDir);
  const parts = real.split('/');
  if (parts[parts.length - 2] !== 'Pre-Proc') {
    throw new Error(`ns 面未按契约挂载（应为符号链接 → <nsRepo>/Pre-Proc/{ns}）：${nsDir} → ${real}`);
  }
  return dirname(dirname(real));
}

/** ns 面三元组（ns 名 / 面目录 / ns 仓根）。 */
export interface NsFace {
  /** ns 名（`Pre-Proc/<ns>` 段）。 */
  ns: string;
  /** 面目录（`<root>/Pre-Proc/<ns>`，symlink 未解析）。 */
  dir: string;
  /** ns 仓根（`nsRepoOf` 解析；形态不符 = null——成员资格不受影响，成员判据 = `isNsFace`）。 */
  repoRoot: string | null;
}

/**
 * ns 面枚举**单源**（2026-10-25 G 收敛；openspec/specs/precommit-execution ::
 * ns-face-membership-single-source）：成员判据 = `mountedNs`（symlink 感知 +
 * 面形态 `Cargo.toml` | `gateway-host`），仓根 = `nsRepoOf`。
 *
 * 消费者（`gate-kit.nsScopes`、`run-gates` T1 展开、原型治理工具）MUST 经本函数，
 * MUST NOT 各自 `readdir(Pre-Proc)` 另立成员判据——历史四套判据分叉实测：
 * `nsScopes` 28 面（含 22 个 `AppAgentUt-*` 暂存目录）vs `mountedNs` 6 面。
 */
export function faces(root: string): NsFace[] {
  return mountedNs(root).map((dir) => {
    let repoRoot: string | null = null;
    try {
      repoRoot = nsRepoOf(dir);
    } catch {
      repoRoot = null;
    }
    return { ns: basename(dir), dir, repoRoot };
  });
}
