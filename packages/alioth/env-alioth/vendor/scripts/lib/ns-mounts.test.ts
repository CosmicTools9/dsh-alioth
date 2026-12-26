/// <reference types="bun" />
import { afterAll, describe, expect, test } from "bun:test";
import {
  mkdirSync,
  mkdtempSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";

import { mountedNs, ownNsOf, resolveToolScope } from "./ns-mounts";
import { testGitEnv } from "./test-git-env";

/**
 * 作用域解析的行为边界（规约 `shared-capability-single-source ::
 * shared-tool-invocation-must-parametrize-target-repo`）。
 *
 * 夹具 = 全合成目录（git init 仅用于让 `git rev-parse --show-toplevel` 可用），不读写真实仓。
 */
const ROOT = mkdtempSync(join(tmpdir(), "ns-tool-scope-"));

function gitInit(dir: string): string {
  mkdirSync(dir, { recursive: true });
  const r = spawnSync("git", ["init", "-q", dir], {
    encoding: "utf8",
    env: testGitEnv(),
  });
  if (r.status !== 0) throw new Error(`git init 失败：${r.stderr}`);
  return dir;
}

function nsFace(root: string, ns: string): void {
  const dir = join(root, "Pre-Proc", ns);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "Cargo.toml"), "[workspace]\n");
}

/** 平台仓夹具：Pre-Proc 下两个挂载 ns（含 MAT）。 */
const PLATFORM = (() => {
  const dir = gitInit(join(ROOT, "platform"));
  nsFace(dir, "WZ");
  nsFace(dir, "MAT");
  return dir;
})();

/** ns 仓夹具：marker + 自有 Pre-Proc/WZ。 */
const NS_REPO = (() => {
  const dir = gitInit(join(ROOT, "Alioth-NS-WZ"));
  mkdirSync(join(dir, ".alioth"), { recursive: true });
  writeFileSync(
    join(dir, ".alioth", "platform.conf"),
    "META_DIR=../AliothMeta\n",
  );
  nsFace(dir, "WZ");
  return dir;
})();

/** ns 仓夹具：Pre-Proc 多候选 ⇒ ns 名不可唯一判定。 */
const NS_REPO_AMBIGUOUS = (() => {
  const dir = gitInit(join(ROOT, "Alioth-NS-ambiguous"));
  mkdirSync(join(dir, ".alioth"), { recursive: true });
  writeFileSync(
    join(dir, ".alioth", "platform.conf"),
    "META_DIR=../AliothMeta\n",
  );
  nsFace(dir, "WZ");
  nsFace(dir, "MAT");
  return dir;
})();

const NON_GIT = (() => {
  const dir = join(ROOT, "plain");
  mkdirSync(dir, { recursive: true });
  return dir;
})();

/** git 仓但无 `Pre-Proc/`（如 Meta 子仓）⇒ 与 caller-root 同口径回落模块根。 */
const GIT_NO_PREPROC = gitInit(join(ROOT, "meta-subrepo"));

afterAll(() => {
  rmSync(ROOT, { recursive: true, force: true });
});

describe("mountedNs / ownNsOf", () => {
  test("平台仓枚举已挂载 ns（新增 MAT 自动覆盖，无需改脚本）", () => {
    expect(mountedNs(PLATFORM).map((d) => d.split("/").pop())).toEqual([
      "MAT",
      "WZ",
    ]);
  });

  test("ns 仓自有 ns = Pre-Proc 唯一面", () => {
    expect(ownNsOf(NS_REPO)).toBe("WZ");
  });

  test("ns 名多候选 ⇒ null（MUST NOT 猜）", () => {
    expect(ownNsOf(NS_REPO_AMBIGUOUS)).toBeNull();
  });
});

describe("resolveToolScope（目标仓来源优先级）", () => {
  test("显式 --repo-root 优先于调用方 cwd", () => {
    const s = resolveToolScope({
      moduleRoot: PLATFORM,
      cwd: NS_REPO,
      explicitRoot: PLATFORM,
    });
    expect(realpathSync(s.root)).toBe(realpathSync(PLATFORM));
    expect(s.role).toBe("platform");
    expect(s.nsList).toEqual(["MAT", "WZ"]);
  });

  test("ns 仓缺省只作用本 ns（模块位置不得当目标仓）", () => {
    const s = resolveToolScope({ moduleRoot: PLATFORM, cwd: NS_REPO });
    expect(realpathSync(s.root)).toBe(realpathSync(NS_REPO));
    expect(s.role).toBe("ns");
    expect(s.ownNs).toBe("WZ");
    expect(s.nsList).toEqual(["WZ"]);
  });

  test("平台仓缺省遍历全部已挂载 ns", () => {
    const s = resolveToolScope({ moduleRoot: NS_REPO, cwd: PLATFORM });
    expect(s.role).toBe("platform");
    expect(s.nsList).toEqual(["MAT", "WZ"]);
  });

  test("显式 --ns 覆盖缺省作用面", () => {
    const s = resolveToolScope({
      moduleRoot: PLATFORM,
      cwd: NS_REPO,
      explicitNs: "Cosmic-Tools",
    });
    expect(s.nsList).toEqual(["Cosmic-Tools"]);
  });

  test("ns 名不唯一 ⇒ 空集（调用方 fail-loud）", () => {
    const s = resolveToolScope({
      moduleRoot: PLATFORM,
      cwd: NS_REPO_AMBIGUOUS,
    });
    expect(s.ownNs).toBeNull();
    expect(s.nsList).toEqual([]);
  });

  test("非 git 调用方 ⇒ 模块位置兜底（不中断既有自检）", () => {
    const s = resolveToolScope({ moduleRoot: PLATFORM, cwd: NON_GIT });
    expect(realpathSync(s.root)).toBe(realpathSync(PLATFORM));
    expect(s.nsList).toEqual(["MAT", "WZ"]);
  });

  test("git 仓但无 Pre-Proc ⇒ 与 caller-root 同口径回落模块根", () => {
    const s = resolveToolScope({ moduleRoot: PLATFORM, cwd: GIT_NO_PREPROC });
    expect(realpathSync(s.root)).toBe(realpathSync(PLATFORM));
    expect(s.role).toBe("platform");
  });
});
