/**
 * 测试夹具的 git 子进程环境（唯一实现）。
 *
 * 事故（2026-11-08 实测，远端 `origin/main` 被覆盖 32 笔、tip 树只剩 `f.txt`）：
 * fixture 直接继承 `process.env`，一旦测试跑在带仓库定位变量的上下文里（git hook 会导出
 * `GIT_DIR`/`GIT_INDEX_FILE`；共享 checkout 车道同理），`git -C <tmp 夹具>` 实际作用在
 * **真实仓**——提交落真仓 `main`、树取 tmp 夹具目录，夹具里的 `git push origin main`
 * 直达真远端。夹具提交的身份与消息（`ut c1/c2`、`vq-test add b.txt`、`cp-test …`、
 * `repo-scope init`、`t private index commit`）与各文件代码逐条对应，本仓 `.git/config`
 * 的 `user.name=t` 亦为 `commit-index.test.ts` 的夹具身份。
 *
 * 先例（仓内既有同族处置）：`scripts/dev/ns-bootstrap-template.sh` 的 `env -u`、
 * `scripts/check/check-platform-standalone-install.ts` 的 `delete env.GIT_DIR` 等。
 */
import { realpathSync } from "node:fs";

/** 会把 git 解析从 `cwd` 劫持到别处仓库的变量。 */
const REPO_LOCATION_VARS = [
  "GIT_DIR",
  "GIT_WORK_TREE",
  "GIT_INDEX_FILE",
  "GIT_COMMON_DIR",
  "GIT_OBJECT_DIRECTORY",
  "GIT_ALTERNATE_OBJECT_DIRECTORIES",
] as const;

/**
 * 干净环境：复制当前环境后剥离仓库定位变量，再叠加 `extra`。
 * 所有派生 git 子进程的测试 MUST 经此构造 env（裸继承即本次事故形态）。
 */
export function testGitEnv(
  extra: Record<string, string | undefined> = {},
): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(process.env))
    if (v !== undefined) env[k] = v;
  for (const k of REPO_LOCATION_VARS) delete env[k];
  for (const [k, v] of Object.entries(extra)) if (v !== undefined) env[k] = v;
  return env;
}

/**
 * fail-loud：夹具仓 MUST 落在夹具根内。取 `git rev-parse --absolute-git-dir` 的结果传入；
 * 若仓库定位变量泄漏，首个 git 命令即暴露，而不是等 commit/push 落到真实仓。
 * 比较用 realpath（macOS `mkdtemp` 给 `/var/…`，而 git 解析为 `/private/var/…`）。
 */
export function assertRepoUnder(actualGitDir: string, root: string): void {
  const dir = realpathSync(actualGitDir);
  const base = realpathSync(root);
  if (dir !== base && !dir.startsWith(`${base}/`)) {
    throw new Error(
      `夹具隔离破坏：git 仓库解析为 ${dir}，不在夹具根 ${base} 内（GIT_DIR/GIT_WORK_TREE/GIT_INDEX_FILE 泄漏？）`,
    );
  }
}
