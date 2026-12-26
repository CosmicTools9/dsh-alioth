/**
 * repo-role.ts — 仓角色（platform / ns）与「本 ns DSN」的 TS 侧入口
 *
 * 规约来源：`openspec/specs/deploy-per-namespace-db :: gate-dsn-resolution-by-repo-role`
 *           ＋ `precommit-execution :: 门禁档位 MUST 由仓库角色判定`
 *
 * 为什么需要：拆分后同一套门禁在两类仓运行，而 DB 判定面必须随仓角色分流。ns 仓若沿用平台共享
 * dev 库缺省值，判定面就是**别的仓的库**（错误判定，劣于诚实 skip）。判据与 DSN 解析 MUST 与
 * shell 侧同源（`scripts/lib/repo-role.sh` / `scripts/lib/db-url-resolve.sh`）——本模块**不重写**
 * 解析逻辑，只提供角色判据（marker 存在性，与 `scripts/pre/repo-profile.ts` 同锚点）与对 shell
 * 单一实现的进程内缓存包装（MUST NOT 出现第二份缺省值/第二套组件扫描）。
 */
import { spawnSync } from "node:child_process";
import { existsSync, realpathSync } from "node:fs";
import { join } from "node:path";

// 显式 `.ts` 扩展名：本文件经 `caller-root.ts` → `ns-mounts.ts` → `ns-frontend-intake.ts` 被
// Vite config（`configLoader: 'native'` / 未来默认）以 Node 原生 ESM 加载，原生解析器不补全扩展名。
import { gitSubprocessEnv } from "./git-env.ts";

/** ns 仓标记（判据唯一来源；`scripts/pre/repo-profile.ts` 同值导入）。 */
export const NS_REPO_MARKER = ".alioth/platform.conf";

export type RepoRole = "platform" | "ns";

/** 角色判据（纯函数，无 IO 缓存语义）：仓根含 marker ⇒ ns 仓。 */
export function repoRoleOf(root: string): RepoRole {
  return existsSync(join(root, NS_REPO_MARKER)) ? "ns" : "platform";
}

/**
 * 平台专属判据的判定根：治理**平台仓**骨面的判据（能力归属与基线棘轮、同名对方向与在案清单、
 * 禁令执行面声明）以受治理仓（被提交仓 / 调用方仓）调用；受治理仓为 ns 仓 ⇒ 判据不适用 ⇒ `null`
 * （形态由调用点决定：报告面跳过并打印理由，再生面拒绝）。ns 仓自己的规约治理归各 ns 仓。
 *
 * 为什么（2026-12-19 实证，change fix-platform-only-verdict-ns-scope）：ns 仓经符号链接消费平台
 * `scripts/`，提交 / 推送时受治理仓 = ns 仓。判据若照常以它为根，会把 ns 仓自己的 `<ns>-*` 能力
 * 报成「平台能力缺归属」、把 ns 仓的在途 delta 报成「禁令缺执行面」、把「没有 spec-governance
 * 能力」报成「在案清单不可读」⇒ ns 仓一切触及 openspec 骨面的提交 / 推送恒红。
 * 按仓角色（marker）判、不按「与脚本所在仓路径相等」判：平台仓的并行 worktree 提交时受治理仓
 * ≠ 主 checkout，仍须以该 worktree 为根判定。
 */
export function platformVerdictRoot(governedRoot: string): string | null {
  return repoRoleOf(governedRoot) === "ns" ? null : governedRoot;
}

/** 仓根（git toplevel）；非 git 仓 ⇒ null（调用方自行决定缺省）。 */
export function repoRootOf(start: string = process.cwd()): string | null {
  const res = spawnSync("git", ["-C", start, "rev-parse", "--show-toplevel"], {
    encoding: "utf8",
    env: gitSubprocessEnv(),
  });
  const top = (res.stdout ?? "").trim();
  return res.status === 0 && top !== "" ? top : null;
}

/**
 * 仓根的**物理**形态（符号链接被解析，= shell 侧 `repo_root_physical`）。
 *
 * ns 仓经符号链接**消费**平台面（`scripts` / `Framework` / …）、平台仓经 `Pre-Proc/{ns}` 看到
 * ns 内容 ⇒ 一切「按路径写入 / 格式化」的前置判定 MUST 用物理形态——纯字符串前缀比较会被
 * 符号链接骗过（误判「在仓内」，越界写在**对方仓**留痕且本仓 `git status` 看不见）。
 */
export function repoRootPhysical(start: string = process.cwd()): string | null {
  const top = repoRootOf(start);
  if (top === null) return null;
  try {
    return realpathSync(top);
  } catch {
    return null;
  }
}

const commonDirCache = new Map<string, string | null>();

/**
 * 仓**身份**（worktree 与主 checkout 同一仓）：`git rev-parse --git-common-dir` 的 realpath。
 * 非仓 / git 不可用 ⇒ null（调用方回退路径比较，行为与旧口径一致）。
 *
 * 与 `check-interface.ts::repoCommonDir` 同口径：linked worktree 与主检出路径不同但共享
 * 同一 git-common-dir，按纯路径比较会误判成两个仓。
 */
export function repoCommonDirOf(root: string): string | null {
  const cached = commonDirCache.get(root);
  if (cached !== undefined) return cached;
  const res = spawnSync(
    "git",
    ["-C", root, "rev-parse", "--path-format=absolute", "--git-common-dir"],
    { encoding: "utf8", env: gitSubprocessEnv() },
  );
  let out: string | null = null;
  if (res.status === 0) {
    const p = (res.stdout ?? "").trim();
    if (p !== "") {
      try {
        out = realpathSync(p);
      } catch {
        out = null;
      }
    }
  }
  commonDirCache.set(root, out);
  return out;
}

/**
 * 两个路径是否属**同一 git 仓**（含 worktree ↔ 主 checkout）。
 * 纯路径相等直接命中；否则比较 `git-common-dir`（两方可解析时才判同仓，否则 false）。
 */
export function sameRepoRoot(a: string, b: string): boolean {
  let ar: string;
  let br: string;
  try {
    ar = realpathSync(a);
    br = realpathSync(b);
  } catch {
    return false;
  }
  if (ar === br) return true;
  const ai = repoCommonDirOf(ar);
  const bi = repoCommonDirOf(br);
  return ai !== null && bi !== null && ai === bi;
}

/** 本 ns DB 解析结果（`url = null` ⇒ 本 ns env 不可得，调用方 MUST NOT 回落平台库缺省）。 */
export interface RepoDbUrl {
  url: string | null;
  source: string;
}

const cache = new Map<string, RepoDbUrl>();
/** 写通道解析缓存（键加 `component` 后缀面，与 `cache` 的 env 敏感语义区分）。 */
const componentCache = new Map<string, RepoDbUrl>();

/**
 * 解析本仓 DSN（委托 shell 单一实现 `db-url-resolve.sh`；按「仓根 + 显式 env」缓存）。
 *
 * 语义：显式 `DATABASE_URL` 环境变量 > ns 仓的本 ns env（`Deploy/{ns}/.env`）> 平台仓的组件
 * `.mise.toml [env]`（shell 侧扫描）。ns 仓解析不到 ⇒ `url = null`（不回落平台库缺省）。
 *
 * 缓存键 MUST 含显式 `DATABASE_URL`：解析结果随该变量变化，仅按 root 缓存会让「同进程内先解析
 * 一次、再设 env」的调用拿到陈旧值 ⇒ 优先级语义被缓存覆盖（2026-09-30 实测：`repo-role.test.ts`
 * 的「显式 DATABASE_URL 优先级最高」用例恒 fail，根因即缓存命中绕过 env）。
 */
export function resolveRepoDbUrl(root: string): RepoDbUrl {
  const key = `${root}\u0000${process.env.DATABASE_URL ?? ""}`;
  const hit = cache.get(key);
  if (hit !== undefined) return hit;
  const out = spawnResolve(root, process.env);
  cache.set(key, out);
  return out;
}

/**
 * 单次 shell 解析（**唯一**实现）：`bash -c` 内 source 后取两值（`url=…` / `source=…` 两行，单一
 * 实现见 `db-url-resolve.sh`）。
 *
 * env 由调用方**整包**传入：bun 的 `spawnSync` **不继承运行期对 `process.env` 的后续写入**（子进程拿
 * 进程启动快照）⇒ 省略会让子 shell 看不见调用方刚设置的 `DATABASE_URL`：① 单测「显式 env 优先级最高」
 * 恒 fail；② 真机上「解析前注入 env」的调用会静默改连本 ns env 指向的库（2026-09-30 实测定位）。
 */
function spawnResolve(root: string, env: NodeJS.ProcessEnv): RepoDbUrl {
  const lib = join(import.meta.dirname, "db-url-resolve.sh");
  const res = spawnSync(
    "bash",
    ["-c", '. "$1" && db_url_resolve_report', "bash", lib],
    {
      cwd: root,
      encoding: "utf8",
      env,
    },
  );
  let url: string | null = null;
  let source = "";
  if (res.status === 0) {
    for (const line of (res.stdout ?? "").split("\n")) {
      if (line.startsWith("url="))
        url = line.slice(4).trim() === "" ? null : line.slice(4).trim();
      else if (line.startsWith("source=")) source = line.slice(7).trim();
    }
  }
  return { url, source };
}

/** 解析不到时的哨兵 DSN：**快速失败**，MUST NOT 落到本机默认库（`psql` 空参即连本机缺省库）。 */
export const UNRESOLVED_DSN =
  "postgres://unresolved@127.0.0.1:1/aliothstudio_unresolved";

/**
 * 平台仓的**只读**缺省 DSN —— 本仓 DSN 字面量的**唯一登记处**（消费方 MUST 经本模块取值，
 * MUST NOT 各自复制；终验判据 = `grep "postgres://" scripts` 只剩本文件 / `db-url-resolve.sh` /
 * `table-code-registry.ts` 与登记的测试夹具）。
 *
 * 为什么与 `table-code-registry.ts::platformUrl` 不同值：后者走组件 `.mise.toml [env]`，
 * 其 `DATABASE_URL.default` 携带**超管**用户 = 平台**写**通道；只读面（检查 / 审计 / 报表 /
 * 反查型生成器）继承它会取得超管连接（根 `.mise.toml` 明示安全默认 = `PGUSER=alioth_readonly`）。
 */
export const PLATFORM_READONLY_DSN =
  "postgres://alioth_readonly@localhost:5432/aliothstudio_dev";

/**
 * 只读消费面（检查 / 审计 / 报表 / 反查型生成器）的 DSN：
 *   显式 `PLATFORM_DATABASE_URL` / `DATABASE_URL`（CI / 人工排障）
 *   > ns 仓：本 ns 库（`Deploy/{ns}/.env`；解析不到 ⇒ `url = null`，调用方 MUST 打印原因并
 *     skip/降级，MUST NOT 连平台库——以平台库作 ns 面判定面属错误判定）
 *   > 平台仓：`PLATFORM_READONLY_DSN`。
 *
 * `root` 缺省 `process.cwd()`：仓内脚本单跑时 cwd 即仓内（`db-url-resolve.sh` 按 `$PWD` 判仓角色）。
 */
export function resolveReadonlyDbUrl(root: string = process.cwd()): RepoDbUrl {
  const fromEnv = process.env.PLATFORM_DATABASE_URL ?? process.env.DATABASE_URL;
  if (fromEnv !== undefined && fromEnv !== "") {
    return { url: fromEnv, source: "环境变量" };
  }
  if (repoRoleOf(root) === "ns") return resolveRepoDbUrl(root);
  return { url: PLATFORM_READONLY_DSN, source: "平台仓只读缺省" };
}

/**
 * 模型面只读 DSN 候选（按优先级）：显式环境变量 > ns 仓本 ns 库 > 平台参考库只读缺省。
 *
 * 用于「读 `isahl_meta` 模型面 + 扫当前仓代码」的 cross 判据：ns 仓本地库可能尚未物化
 * `isahl_meta`（未跑 `namespace-db.sh sync`），此时不应软 skip，而应回退到平台参考库
 * （模型基准 = `aliothstudio_dev`）完成同一判定；显式 `DATABASE_URL`/`PLATFORM_DATABASE_URL`
 * 始终优先且不回退（用户指定判定面必须严格遵循）。
 */
export function modelReadonlyDbCandidates(
  root: string = process.cwd(),
): string[] {
  const primary = resolveReadonlyDbUrl(root).url ?? UNRESOLVED_DSN;
  if (process.env.PLATFORM_DATABASE_URL || process.env.DATABASE_URL)
    return [primary];
  if (repoRoleOf(root) !== "ns") return [primary];
  if (primary === PLATFORM_READONLY_DSN) return [primary];
  return [primary, PLATFORM_READONLY_DSN];
}

/**
 * 平台**组件写通道** DSN：忽略 shell 的 `DATABASE_URL` / `PLATFORM_DATABASE_URL`，只取组件
 * `.mise.toml [env]` 的声明（= `platformUrl` 去掉 env 优先级的那一半）。
 *
 * 用途：把 DSN **转交**给可能写库的子进程（门禁执行器 → cargo 集成测试 / 建临时表类检查）的
 * 调用方——既不得被调用方 shell 的外来 `DATABASE_URL` 劫持（会把平台门禁连到别的库），
 * 也不得自行复制字面量。
 */
export function resolveComponentDbUrl(root: string = process.cwd()): RepoDbUrl {
  const key = `${root}\u0000component`;
  const hit = componentCache.get(key);
  if (hit !== undefined) return hit;
  const env: NodeJS.ProcessEnv = { ...process.env };
  delete env.DATABASE_URL;
  delete env.PLATFORM_DATABASE_URL;
  const out = spawnResolve(root, env);
  componentCache.set(key, out);
  return out;
}

/**
 * **写库**消费面（provision / 回填等真正写库的脚本）的 DSN：显式实参 > `DATABASE_URL`，
 * 两者皆无 ⇒ 抛错（fail-loud）。
 *
 * 为什么**无缺省**：写面缺省一旦落到平台超管库，一次误跑即污染/破坏模型库（根 `.mise.toml`
 * 记录的历史事故：曾误 DROP 测试库）；写面 MUST 由调用方显式指库，MUST NOT 静默连超管库。
 */
export function requireWriteDbUrl(
  explicit: string | null | undefined,
  hint: string,
): string {
  const url = explicit ?? process.env.DATABASE_URL ?? "";
  if (url === "") {
    throw new Error(
      `${hint}: 未提供目标库 DSN —— 写库脚本无缺省值（MUST NOT 静默连平台超管库）。` +
        `请设 DATABASE_URL=postgres://… 或显式传 DSN 实参。`,
    );
  }
  return url;
}
