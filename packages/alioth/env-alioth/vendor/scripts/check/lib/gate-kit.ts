#!/usr/bin/env bun
/**
 * gate-kit.ts — 检查门禁的共享**纯工具面**（不含 argv / IO / import 期副作用）。
 *
 * 本模块只承载跨检查复用的**纯判据与纯函数**：
 *   · `EXCLUDE_DIRS` / `isExcludedDirName` / `isExcludedPath`（「哪些目录不被判定」的唯一属主）
 *   · `Violation`（违规条目类型）
 *   · `nsScopes` / `portsTableRoot`（ns 面双档位的单一实现）
 *   · `isCommentOnlyLine` / `slotLiteralShapes`（行判据与端口字面量形态的单一实现）
 *
 * **仓库根 / 文件域 / 遍历 / 行读取 / 报告 / 基线 IO 一律经检查基座**——`scripts/check/lib/check-interface.ts`
 * 的 `ctx`（`ctx.root` / `ctx.files` / `ctx.fileDomainMode` / `ctx.walk` / `ctx.readText`）与报告缝，以及
 * `scripts/check/lib/baseline-store.ts`。本模块 MUST NOT 再导出 argv 派生值或 IO 助手：import 期读
 * `process.argv` 会让凡导入它的检查都无法在不伪造 argv 的情况下被完整测试。
 * 判据 = `openspec/specs/precommit-execution` :: 检查的 IO 与根 MUST 经唯一基座。
 */
import { existsSync, readdirSync, realpathSync } from "node:fs";
import type { Dirent } from "node:fs";
import { dirname, join } from "node:path";
import { repoRootOf, sameRepoRoot } from "../../lib/repo-role";
import { faces } from "../../lib/ns-mounts";

/**
 * 顶层排除目录（与 check-sqlx-test-forbidden.ts 口径一致 + 部署/产物面）。
 *
 * **单一属主**：「哪些目录不被判定」只在此声明；检查脚本 MUST NOT 在本地再声明一份
 * （`check-exclude-dirs-single-source.ts` 以 AST 判据阻断副本）。各门禁**特有**的附加过滤
 * （如 `vendor/build/Prototypes/.planning/openspec`）以 `{ ...EXCLUDE_DIRS, <extra>: true }` 组合，
 * 不从本集合里增删。判据消费入口 = `isExcludedDirName` / `isExcludedPath` / 基座 `ctx.walk`。
 *
 * `.parallel/` = parallel 战役的 agent 基础设施（worktree 与平台克隆；`.git/info/exclude` 覆盖、不入库）。
 * 不排除会把克隆体当仓库内容扫（实测 2026-09-25：cors-single-source 在 ns 仓扫到
 * `.parallel/worktrees/{AliothMeta,wt-1..4}/Framework/.../cors.rs` 5 处伪违规 ⇒ push 档被阻断）。
 *
 * `.tmp/` = 本地执行态临时面（`.gitignore:207` 覆盖）：脚本/门禁/画像的间歇产物与 harness 生成的
 * 会话索引（如 `.tmp/omp-index-plat`）。同类风险实测 2026-10-14：browser-tool-unification 把
 * `.tmp/omp-index-plat` 内**历史记录行**（2026-07-20 / 07-31 的 webbridge 条目）当仓库内容判定 ⇒
 * 2 处伪违规，并被冻结入 check-all 基线后**永不能清**（判据面 ≠ 仓库面）。
 *
 * `.worktrees/` = 平行/自动化 lane 的 git worktree 落点（`.gitignore` 覆盖、不入库）：worktree 是
 * **同一仓库的副本**，其同名文件不是第二实现。实测 2026-10-29：lane worktree 副本令
 * visibility-single-source / browser-tool-unification 全仓伪违规 ⇒ 所有车道提交被阻断（跨会话噪声）。
 */
export const EXCLUDE_DIRS: Record<string, true> = {
  node_modules: true,
  target: true,
  dist: true,
  ".git": true,
  ".codegraph": true,
  Deploy: true,
  Release: true,
  Backup: true,
  ".parallel": true,
  ".worktrees": true,
  ".tmp": true,
  // evo-replay 冷启动沙箱（`local/evo-replay/coldstart-*`，`.gitignore:402` 覆盖）是**整仓副本**：
  // 不入判定面——否则 policy-invariants / fk-single-select / browser-tool-unification 把副本
  // 当第二实现扫（2026-11-15 实测：副本内 Framework/ngac-host/input.rs 的 RIGHTS_* 与副本内
  // scripts/check 自身被报 37 处伪违规 ⇒ push 档被阻断）。
  "evo-replay": true,
};

/**
 * 目录名判据（**单一实现**）：`excludeDirs` 成员或名称含 `node_modules` 的变体（如 `.pnpm` 内的嵌套名）。
 * 缺省集合 = `EXCLUDE_DIRS`；各门禁的特有附加过滤经 `{ ...EXCLUDE_DIRS, ... }` 组合后传入。
 */
export function isExcludedDirName(
  name: string,
  excludeDirs: Record<string, true> = EXCLUDE_DIRS,
): boolean {
  return excludeDirs[name] === true || name.includes("node_modules");
}

/**
 * 仓库相对路径判据（**单一实现**，posix 分隔）：任一路径段命中 `isExcludedDirName` 即排除。
 * 供 `include` 过滤器 / git 清单过滤 / 行级扫描器等「按相对路径跳过」的调用方使用。
 */
export function isExcludedPath(
  rel: string,
  excludeDirs: Record<string, true> = EXCLUDE_DIRS,
): boolean {
  return rel.split("/").some((seg) => isExcludedDirName(seg, excludeDirs));
}

export interface Violation {
  file: string; // 仓库相对路径
  line: number;
  text: string; // 命中行摘要（≤120 字符）
}

/**
 * 当前仓可见的 ns 面（ns 名 + ns 仓根）——**双档位单一实现**。
 *
 * 判据 = `<root>/Pre-Proc/*` 目录/符号链接的 realpath 形态为 `<nsRepo>/Pre-Proc/<ns>`：
 *   · 平台仓档位 ⇒ 全部挂载的 ns；
 *   · ns 仓档位 ⇒ 本仓唯一 ns。
 * 形态不符（`Pre-Proc` 不在 realpath 倒数第二段）⇒ 跳过（非 ns 仓布局）；无 `Pre-Proc/` ⇒ 空。
 */
/**
 * **当前调用方是否在某个 ns 仓内**（跨 ns 门禁解耦的判据）。
 *
 * 实现：以 **cwd 的 git toplevel** 为准；其 `Pre-Proc/` 下**真实目录**（非符号链接）
 * 即「本仓自有 ns」。平台仓（AliothMeta）的 `Pre-Proc/{ns}` 全是符号链接挂载 ⇒ 返回 null
 * （平台 push/T1 仍全 ns 审计）。
 *
 * 为什么需要：ns 仓里跑门禁时，模块位置派生的 `root` 是平台检出 ⇒ 枚举会把兄弟 ns
 * 拉进判定面，导致本仓被他人漂移误红（2026-10-22 CT 实测：MAT/WZ 的 openapi 漂移把
 * CT 的合法提交判红）。用户裁决：**跨 ns 门禁只关心本 ns**。
 */
export function ownNsRepo(): { ns: string; repoRoot: string } | null {
  // 仓身份判定 MUST 复用单一实现（`scripts/lib/repo-role.ts`）——门禁
  // check-repo-root-single-source 禁本模块自持 git 调用（2026-10-22 回归修复）
  const top = repoRootOf();
  if (top === null || top === "") return null;
  let real: string;
  try {
    real = realpathSync(top);
  } catch {
    return null;
  }
  const pre = join(real, "Pre-Proc");
  if (!existsSync(pre)) return null;
  // 显式 Dirent[]：`ReturnType<typeof readdirSync>` 会解析到 Buffer 重载（NonSharedBuffer[]），
  // 与 `{ withFileTypes: true }` 的实际返回不符（TS2339/TS2322，2026-10-22 他线提交回归）
  let entries: Dirent[];
  try {
    entries = readdirSync(pre, { withFileTypes: true });
  } catch {
    return null;
  }
  const own: Array<{ ns: string; repoRoot: string }> = [];
  for (const e of entries) {
    if (e.name.startsWith(".")) continue;
    if (!e.isDirectory()) continue; // 符号链接挂载 ⇒ 不是本仓自有 ns
    own.push({ ns: e.name, repoRoot: real });
  }
  return own.length === 1 ? own[0]! : null;
}

export function nsScopes(
  root: string,
): Array<{ ns: string; repoRoot: string }> {
  // root 可能是**脚本所在目录**而非仓根（`substrateRoot()` 对符号链接/相对路径的解析
  // 实测可落到 `<repo>/scripts`）⇒ 挂载面判定 MUST 先归一化到「含 Pre-Proc 的仓根」。
  // 此前直接 `join(root,"Pre-Proc")` 不存在就返回 []，导致 commit 档把「判定面为 0」
  // 误报成判据面失效（2026-10-22 实测：`ALIOTH_VERDICT_FACE=commit` 下 service.json
  // 提交恒红，而同命令不带该变量为 rc=0）。
  let base = root;
  let dir = join(base, "Pre-Proc");
  for (let i = 0; i < 5 && !existsSync(dir); i += 1) {
    const up = dirname(base);
    if (up === base) break;
    base = up;
    dir = join(base, "Pre-Proc");
  }
  if (!existsSync(dir)) return [];
  // 成员判据单源 = `ns-mounts.faces`（2026-10-25 G 收敛：原本地 readdir + realpath
  // `parts[-2] === "Pre-Proc"` 判据会把 `AppAgentUt-*` 暂存目录误判为 ns——实测 28 vs 6）
  const out = faces(base).flatMap((f) =>
    f.repoRoot === null ? [] : [{ ns: f.ns, repoRoot: f.repoRoot }],
  );
  // 执行面 MUST 以**提交仓**为 ns 判定上下文：ns 仓经平台 `scripts/` 符号链接执行时，
  // 模块位置派生的 `root` 是平台检出 ⇒ 直接枚举会把兄弟 ns 拉进本仓判定（实测 NS push 判 6 ns
  // 并被兄弟 ns 漂移误红）。提交仓由执行器经 `ALIOTH_GATE_ROOT` 注入：命中某个 ns 仓 ⇒ 只判该 ns
  // （commit/push 同判）；平台根不命中任何 ns 仓 ⇒ 落到下方原逻辑（平台 push/T1 仍全 ns 审计）。
  // ① 调用方就在某个 ns 仓内 ⇒ 只判该 ns（跨 ns 门禁解耦；平台仓不受影响）
  const own = ownNsRepo();
  if (own !== null) {
    const narrowed = out.filter((s) => {
      return s.ns === own.ns && sameRepoRoot(s.repoRoot, own.repoRoot);
    });
    if (narrowed.length > 0)
      return narrowed.sort((a, b) => a.ns.localeCompare(b.ns));
  }
  const commit = (process.env["ALIOTH_GATE_ROOT"] ?? "").trim();
  if (commit !== "") {
    try {
      const ownReal = realpathSync(commit);
      const rootReal = realpathSync(root);
      // 仅当提交仓 ≠ 枚举根（ns 仓消费平台脚本）才收窄；平台自身的 Pre-Proc 夹具目录
      // 也以平台为 repoRoot，若一并匹配会把真实 ns 链接挤掉（实测平台档误判 0 ns）。
      if (ownReal !== rootReal) {
        const own = out.filter((s) => sameRepoRoot(s.repoRoot, ownReal));
        if (own.length > 0) return own.sort((a, b) => a.ns.localeCompare(b.ns));
      }
    } catch {
      /* 提交仓不可解析 ⇒ 由下方原逻辑处理 */
    }
  }
  // 提交结论归属收窄（change `scope-commit-verdicts-to-commit-repo`）：commit 档下 ns 枚举只保留
  // **提交仓自有**的 ns——平台提交不再枚举/读取 `Pre-Proc/{ns}`（判定归各 ns 仓自己的 commit）。
  // 环境判定内联（避免 gate-kit ↔ check-interface 循环依赖）；push 档与 T1 审计不设该变量 ⇒ 原样。
  const scoped = (process.env["ALIOTH_VERDICT_FACE"] ?? "").trim() === "commit";
  if (scoped && commit !== "") {
    let commitReal: string;
    try {
      commitReal = realpathSync(commit);
    } catch {
      return out.sort((a, b) => a.ns.localeCompare(b.ns));
    }
    return out
      .filter((s) => sameRepoRoot(s.repoRoot, commitReal))
      .sort((a, b) => a.ns.localeCompare(b.ns));
  }
  return out.sort((a, b) => a.ns.localeCompare(b.ns));
}

/**
 * 本次运行是否**收窄了 ns 面**（commit 档 + 存在外仓挂载）：供检查/基座打印「判定面已收窄」提示，
 * 避免「零单元 = 无违规」被当成全量通过（0-单元假绿）。
 */
export function nsFaceNarrowed(root = "."): boolean {
  const face = (process.env["ALIOTH_VERDICT_FACE"] ?? "").trim();
  const commit = (process.env["ALIOTH_GATE_ROOT"] ?? "").trim();
  if (commit === "") return false;
  let commitReal: string;
  try {
    commitReal = realpathSync(commit);
  } catch {
    return false;
  }
  // 新收窄路径（push/commit 同判）：提交仓是某个 ns 仓且 ≠ 枚举根 ⇒ 判定面只剩该 ns。
  try {
    if (commitReal !== realpathSync(root)) {
      if (nsScopes(root).some((s) => sameRepoRoot(s.repoRoot, commitReal))) return true;
    }
  } catch {
    /* 不可解析 ⇒ 落到下方旧判据 */
  }
  if (face !== "commit") return false;
  try {
    const dir = join(root, "Pre-Proc");
    if (!existsSync(dir)) return false;
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      if (e.name.startsWith(".")) continue;
      let real: string;
      try {
        real = realpathSync(join(dir, e.name));
      } catch {
        continue;
      }
      const parts = real.split("/");
      if (parts[parts.length - 2] !== "Pre-Proc") continue;
      const repoRoot = parts.slice(0, -2).join("/");
      if (repoRoot !== commitReal) return true;
    }
  } catch {
    /* 读不到 ⇒ 不收窄 */
  }
  return false;
}

/**
 * `Deploy/ports.conf` 所在根（双档位）——**单一实现转出**：实现落 `scripts/lib/ns-mounts.ts`
 * （库面），检查脚本经此处复用（避免 check 面再写一份解析）。
 */
export { portsTableRoot } from "../../lib/ns-mounts";

/**
 * 注释行判据（自然语言面）——**单一实现**：以 `#` / `//` / `*` / `--` / `<!--` 起头即视为注释。
 * 用于「注释可点名他 ns 槽位（防误用告警），代码行不可内联」的共同判定。
 */
export function isCommentOnlyLine(line: string): boolean {
  const t = line.trimStart();
  return (
    t.startsWith("#") ||
    t.startsWith("//") ||
    t.startsWith("*") ||
    t.startsWith("--") ||
    t.startsWith("<!--")
  );
}

/**
 * 端口字面量的「赋值 / URL / shell 缺省」形态——**单一实现**（`check-ns-slot-port-isolation`
 * 与 `check-ns-deploy-frontend-drift` 共用）：`:port`（host:port / URL）、`=port`（KEY=port）、
 * `:-port`（shell `${VAR:-port}` 缺省）。纯数字业务 id（如 JSON `"id": "9009"`）不落此形态。
 */
export function slotLiteralShapes(port: number): readonly RegExp[] {
  return [
    new RegExp(`:${port}\\b`),
    new RegExp(`=${port}\\b`),
    new RegExp(`:-${port}\\b`),
  ];
}
