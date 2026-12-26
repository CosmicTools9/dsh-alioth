/// <reference types="bun" />
// 提交仓域收窄单测（change `decouple-ns-profile-from-platform-verdicts` D2「收紧判据域」）。
//
// 布局 = 平台检出（模块位置派生的 `ctx.root`）+ 经符号链接挂载的 ns 仓（`Pre-Proc/{ns}` 实为独立仓）：
// 断言「ns 仓提交时 ctx.walk 只保留归属 ns 仓的路径」（平台面内容不进判定面），
// 以及「平台档 / 未注入提交仓（手工直调）⇒ 零行为变化」。
import { describe, expect, it } from "bun:test";
import {
  mkdirSync,
  mkdtempSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  assertExitStatus,
  commitRepoScopedRels,
  fileDomain,
  substrateRoot,
  walkRepo,
} from "./check-interface";
import { testGitEnv } from "../../lib/test-git-env";

/** 平台检出 + 挂载的 ns 仓（各含 `.git` ⇒ 归属判定可分）。 */
function mountedNsLayout(): {
  base: string;
  platform: string;
  nsRepo: string;
  nsRepo2: string;
} {
  const base = mkdtempSync(join(tmpdir(), "ns-scope-"));
  const platform = join(base, "AliothMeta");
  const nsRepo = join(base, "Alioth-NS-WZ");
  mkdirSync(join(platform, ".git"), { recursive: true });
  mkdirSync(join(platform, "Framework"), { recursive: true });
  writeFileSync(join(platform, "Framework", "platform.rs"), "// platform\n");
  mkdirSync(join(platform, "Pre-Proc"), { recursive: true });
  mkdirSync(join(nsRepo, ".git"), { recursive: true });
  mkdirSync(join(nsRepo, "Pre-Proc", "WZ"), { recursive: true });
  writeFileSync(join(nsRepo, "Pre-Proc", "WZ", "ns.rs"), "// ns\n");
  symlinkSync(join(nsRepo, "Pre-Proc", "WZ"), join(platform, "Pre-Proc", "WZ"));
  // 第二个 ns 仓（用于「按提交仓收窄任意路径集」断言）
  const nsRepo2 = join(base, "Alioth-NS-Alioth");
  mkdirSync(join(nsRepo2, ".git"), { recursive: true });
  mkdirSync(join(nsRepo2, "Pre-Proc", "Alioth"), { recursive: true });
  writeFileSync(join(nsRepo2, "Pre-Proc", "Alioth", "other.rs"), "// ns2\n");
  symlinkSync(
    join(nsRepo2, "Pre-Proc", "Alioth"),
    join(platform, "Pre-Proc", "Alioth"),
  );
  return { base, platform, nsRepo, nsRepo2 };
}

describe("substrateRoot", () => {
  it("ALIOTH_SUBSTRATE_ROOT 覆写判定根；未设置回落脚本位置根", () => {
    const prev = process.env["ALIOTH_SUBSTRATE_ROOT"];
    try {
      process.env["ALIOTH_SUBSTRATE_ROOT"] = "/tmp/atwk-worktree-root";
      expect(substrateRoot()).toBe("/tmp/atwk-worktree-root");
      delete process.env["ALIOTH_SUBSTRATE_ROOT"];
      expect(substrateRoot()).toBe(resolve(import.meta.dirname, "..", "..", ".."));
    } finally {
      if (prev === undefined) delete process.env["ALIOTH_SUBSTRATE_ROOT"];
      else process.env["ALIOTH_SUBSTRATE_ROOT"] = prev;
    }
  });
});

describe("commitRepoScopedRels", () => {
  it("ns 仓提交：只保留归属提交仓的路径；平台档与未注入形态零行为变化", () => {
    const { base, platform, nsRepo, nsRepo2 } = mountedNsLayout();
    try {
      const all = walkRepo(platform, ["rs"]);
      // 防断言空转：全树确实同时含平台面与 ns 面（walkRepo 跟随符号链接）
      expect(all).toContain("Framework/platform.rs");
      expect(all).toContain("Pre-Proc/WZ/ns.rs");

      // ns 档（提交仓 = ns 仓）：平台面路径被排除
      expect(commitRepoScopedRels(platform, all, nsRepo)).toEqual([
        "Pre-Proc/WZ/ns.rs",
      ]);
      // 平台档（提交仓 = 本 root）：原样
      expect(commitRepoScopedRels(platform, all, platform)).toEqual(all);
      // 手工直调（未注入提交仓）：原样（与 fileDomain 的既有契约一致）
      expect(commitRepoScopedRels(platform, all, "")).toEqual(all);
      // 提交仓路径不可解析：原样（不静默清空判定面）
      expect(
        commitRepoScopedRels(platform, all, join(base, "does-not-exist")),
      ).toEqual(all);

      // 按提交仓收窄**任意路径集**（非遍历面：ns 目录名等）——ns 档只留本 ns 仓
      const nsDirs = ["Pre-Proc/WZ", "Pre-Proc/Alioth"];
      expect(commitRepoScopedRels(platform, nsDirs, nsRepo)).toEqual([
        "Pre-Proc/WZ",
      ]);
      expect(commitRepoScopedRels(platform, nsDirs, nsRepo2)).toEqual([
        "Pre-Proc/Alioth",
      ]);
      // 平台档（提交仓 = 本 root）原样
      expect(commitRepoScopedRels(platform, nsDirs, platform)).toEqual(nsDirs);

      // 平台档（提交仓 = 平台）⇒ 排除挂载面 ns 源码（= 不穿透挂载的旧自有遍历集合，平台档零行为变化）。
      expect(commitRepoScopedRels(platform, all, platform, "own-only")).toEqual(
        ["Framework/platform.rs"],
      );
      // 未注入提交仓 ⇒ 以 root 为提交仓（直调确定性）。
      expect(commitRepoScopedRels(platform, all, "", "own-only")).toEqual([
        "Framework/platform.rs",
      ]);
      // ns 档（提交仓 = ns 仓）⇒ 只保留本 ns 仓自有。
      expect(commitRepoScopedRels(platform, all, nsRepo, "own-only")).toEqual([
        "Pre-Proc/WZ/ns.rs",
      ]);
    } finally {
      rmSync(base, { recursive: true, force: true });
    }
  });
});

describe("assertExitStatus（退出状态 = 闭集 0|1|2，2026-10-17 收窄）", () => {
  it("接受 0（通过）/ 1（违规）/ 2（判据面失效）/ void", () => {
    for (const ok of [0, 1, 2, undefined]) {
      expect(() => assertExitStatus(ok, "t")).not.toThrow();
    }
  });

  it("拒绝数组（本线事故形态：return cases 被静默当 0）", () => {
    expect(() => assertExitStatus([], "t")).toThrow(/MUST 为 0\|1/);
  });

  it("拒绝 NaN / 小数 / 负数 / 大整数（number 的「宽度」不该被当状态码容器）", () => {
    for (const bad of [Number.NaN, 1.5, -1, 3, 2 ** 53 + 1]) {
      expect(() => assertExitStatus(bad, "t")).toThrow(/MUST 为 0\|1/);
    }
  });

  it("拒绝布尔/字符串（typeof 不是 number）", () => {
    for (const bad of [true, "0"] as unknown[]) {
      expect(() => assertExitStatus(bad, "t")).toThrow(/MUST 为 0\|1/);
    }
  });
});

// 取域 root 的回归（`git commit` 期间 hook 继承 `GIT_INDEX_FILE` 的实测缺陷）：
// 判定 MUST 读**提交仓**索引；读脚本所在仓（平台检出）会把外仓索引解析进平台对象库
// ⇒ 或退 128（fail-closed 误阻断 ns 提交），或把整文件当新增（假红）。
describe("fileDomain 的取域 root", () => {
  it("存在 ALIOTH_GATE_ROOT ⇒ 读提交仓索引；未注入 ⇒ 读传入 root", () => {
    const base = mkdtempSync(join(tmpdir(), "gate-root-"));
    const platform = join(base, "platform");
    const ns = join(base, "ns");
    const git = (repo: string, args: string[]) => {
      const r = Bun.spawnSync({
        cmd: ["git", "-C", repo, ...args],
        env: testGitEnv(),
      });
      if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")} 失败`);
    };
    for (const repo of [platform, ns]) {
      mkdirSync(repo, { recursive: true });
      git(repo, ["init", "-q"]);
      git(repo, ["config", "user.email", "t@example.com"]);
      git(repo, ["config", "user.name", "t"]);
    }
    writeFileSync(join(platform, "platform.rs"), "// p\n");
    git(platform, ["add", "platform.rs"]);
    writeFileSync(join(ns, "ns-only.rs"), "// n\n");
    git(ns, ["add", "ns-only.rs"]);

    const saved = process.env["ALIOTH_GATE_ROOT"];
    try {
      process.env["ALIOTH_GATE_ROOT"] = ns;
      // 防断言空转：两仓各有独立的暂存集，且提交仓 ≠ 模块派生的 root
      expect(fileDomain(platform, { staged: true, diff: null })).toEqual([
        "ns-only.rs",
      ]);
      delete process.env["ALIOTH_GATE_ROOT"];
      expect(fileDomain(platform, { staged: true, diff: null })).toEqual([
        "platform.rs",
      ]);
    } finally {
      if (saved === undefined) delete process.env["ALIOTH_GATE_ROOT"];
      else process.env["ALIOTH_GATE_ROOT"] = saved;
      rmSync(base, { recursive: true, force: true });
    }
  });
});
