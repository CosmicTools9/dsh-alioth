/// <reference types="bun" />
// 违规归属分流单测（change `scope-commit-verdicts-to-commit-repo`）。
//
// 断言打在**阻断语义**上：同一份违规集，只有「归属提交仓」的路径能阻断；
// 外仓挂载路径降级为观测；不可归属路径按本仓处理（fail-closed）；
// `verify-queue` 形态（不同 worktree、同一 git-common-dir）仍算本仓。
import { describe, expect, it } from "bun:test";
import {
  mkdirSync,
  mkdtempSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  splitForeignFace,
  verdictFaceScoped,
  type Violation,
} from "./check-interface";
import { testGitEnv } from "../../lib/test-git-env";

function v(path: string): Violation {
  return { path, message: "boom" };
}

/** 以 commit 档身份运行（与 `run-gates` 的 commit 注入一致）。 */
function asCommit<T>(fn: () => T): T {
  const saved = process.env["ALIOTH_VERDICT_FACE"];
  process.env["ALIOTH_VERDICT_FACE"] = "commit";
  try {
    return fn();
  } finally {
    if (saved === undefined) delete process.env["ALIOTH_VERDICT_FACE"];
    else process.env["ALIOTH_VERDICT_FACE"] = saved;
  }
}

/** 平台检出 + 一个经符号链接挂载的 ns 仓（各含 `.git` ⇒ 归属可分）。 */
function mountedLayout(): { base: string; platform: string; nsRepo: string } {
  const base = mkdtempSync(join(tmpdir(), "verdict-scope-"));
  const platform = join(base, "AliothMeta");
  const nsRepo = join(base, "Alioth-NS-WZ");
  mkdirSync(join(platform, ".git"), { recursive: true });
  mkdirSync(join(platform, "scripts"), { recursive: true });
  writeFileSync(join(platform, "scripts", "own.ts"), "// own\n");
  mkdirSync(join(platform, "Pre-Proc"), { recursive: true });
  mkdirSync(join(nsRepo, ".git"), { recursive: true });
  mkdirSync(join(nsRepo, "Pre-Proc", "WZ"), { recursive: true });
  writeFileSync(join(nsRepo, "Pre-Proc", "WZ", "openapi.json"), "{}\n");
  symlinkSync(join(nsRepo, "Pre-Proc", "WZ"), join(platform, "Pre-Proc", "WZ"));
  return { base, platform, nsRepo };
}

describe("splitForeignFace", () => {
  it("平台档：本仓路径阻断，ns 挂载路径只观测", () => {
    const { base, platform } = mountedLayout();
    try {
      const out = asCommit(() =>
        splitForeignFace(platform, "", [
          v("scripts/own.ts"),
          v("Pre-Proc/WZ/openapi.json"),
        ]),
      );
      expect(out.own.map((x) => x.path)).toEqual(["scripts/own.ts"]);
      expect(out.foreign.map((x) => x.path)).toEqual([
        "Pre-Proc/WZ/openapi.json",
      ]);
    } finally {
      rmSync(base, { recursive: true, force: true });
    }
  });

  it("ns 档：本 ns 路径阻断，平台面路径只观测", () => {
    const { base, platform, nsRepo } = mountedLayout();
    try {
      const out = asCommit(() =>
        splitForeignFace(platform, nsRepo, [
          v("scripts/own.ts"),
          v("Pre-Proc/WZ/openapi.json"),
        ]),
      );
      expect(out.own.map((x) => x.path)).toEqual(["Pre-Proc/WZ/openapi.json"]);
      expect(out.foreign.map((x) => x.path)).toEqual(["scripts/own.ts"]);
    } finally {
      rmSync(base, { recursive: true, force: true });
    }
  });

  it("不可解析路径（含 :行号 / 已删除文件）按本仓处理（fail-closed）", () => {
    const { base, platform } = mountedLayout();
    try {
      const out = splitForeignFace(platform, "", [
        v("scripts/deleted.ts:42"),
        v("no/such/dir/file.ts"),
      ]);
      expect(out.foreign).toEqual([]);
      expect(out.own.map((x) => x.path)).toEqual([
        "scripts/deleted.ts:42",
        "no/such/dir/file.ts",
      ]);
    } finally {
      rmSync(base, { recursive: true, force: true });
    }
  });

  it("未启用收窄（push / T1 / 手工直调）⇒ 不降级，外仓路径照常阻断", () => {
    const { base, platform } = mountedLayout();
    const saved = process.env["ALIOTH_VERDICT_FACE"];
    delete process.env["ALIOTH_VERDICT_FACE"];
    try {
      const out = splitForeignFace(platform, "", [
        v("scripts/own.ts"),
        v("Pre-Proc/WZ/openapi.json"),
      ]);
      // 原始分流函数本身保持纯净（不做环境判断）；环境判断在调用侧 `verdictFaceScoped()`。
      expect(out.foreign.map((x) => x.path)).toEqual([
        "Pre-Proc/WZ/openapi.json",
      ]);
      expect(verdictFaceScoped()).toBe(false);
      process.env["ALIOTH_VERDICT_FACE"] = "commit";
      expect(verdictFaceScoped()).toBe(true);
    } finally {
      if (saved === undefined) delete process.env["ALIOTH_VERDICT_FACE"];
      else process.env["ALIOTH_VERDICT_FACE"] = saved;
      rmSync(base, { recursive: true, force: true });
    }
  });

  it("同仓不同 worktree（verify-queue 形态）仍算本仓", () => {
    const base = mkdtempSync(join(tmpdir(), "verdict-scope-wt-"));
    const repo = join(base, "repo");
    const wt = join(base, "wt");
    const git = (cwd: string, args: string[]): number =>
      Bun.spawnSync({
        cmd: ["git", "-C", cwd, ...args],
        stdout: "pipe",
        stderr: "pipe",
        env: testGitEnv(),
      }).exitCode ?? 1;
    try {
      mkdirSync(repo, { recursive: true });
      expect(git(repo, ["init", "-q"])).toBe(0);
      writeFileSync(join(repo, "a.txt"), "a\n");
      expect(git(repo, ["add", "a.txt"])).toBe(0);
      expect(
        git(repo, [
          "-c",
          "user.email=t@t",
          "-c",
          "user.name=t",
          "commit",
          "-q",
          "-m",
          "init",
        ]),
      ).toBe(0);
      expect(git(repo, ["worktree", "add", "-q", wt, "HEAD"])).toBe(0);

      const out = asCommit(() => splitForeignFace(repo, wt, [v("a.txt")]));
      expect(out.foreign).toEqual([]);
      expect(out.own.map((x) => x.path)).toEqual(["a.txt"]);
    } finally {
      rmSync(base, { recursive: true, force: true });
    }
  });
});
