import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { ownerNs } from "./baseline-store";

/** 造一个只含 `Pre-Proc/<ns>/Sources/x.ts` 索引项的临时仓。 */
function makeRepo(ns: string): string {
  const dir = mkdtempSync(join(tmpdir(), `owner-ns-${ns}-`));
  mkdirSync(join(dir, "Pre-Proc", ns, "Sources"), { recursive: true });
  writeFileSync(join(dir, "Pre-Proc", ns, "Sources", "x.ts"), "export {};\n");
  for (const args of [
    ["init", "-q"],
    ["add", "-A"],
  ]) {
    const r = spawnSync("git", args, {
      cwd: dir,
      encoding: "utf8",
      env: Object.fromEntries(
        Object.entries(process.env).filter(([k]) => !k.startsWith("GIT_")),
      ),
    });
    expect(r.status).toBe(0);
  }
  return dir;
}

describe("ownerNs 归属判定", () => {
  test("git 环境注入（ns pre-commit 场景）不改变归属结果", () => {
    const own = makeRepo("NS-A");
    const foreign = makeRepo("NS-B");
    const saved = Object.fromEntries(
      ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"].map((k) => [
        k,
        process.env[k],
      ]),
    );
    try {
      // 模拟 ns 仓 hook 继承的 git 环境：指向**另一个**仓的索引
      process.env["GIT_DIR"] = join(foreign, ".git");
      process.env["GIT_INDEX_FILE"] = join(foreign, ".git", "index");
      process.env["GIT_WORK_TREE"] = foreign;
      // 修复前：这里读到提交仓索引 ⇒ 返回 NS-B（基线按外 ns 过滤 ⇒ 误报）
      expect(ownerNs(resolve(own))).toBe("NS-A");
      expect(ownerNs(resolve(foreign))).toBe("NS-B");
    } finally {
      for (const [k, v] of Object.entries(saved)) {
        if (v === undefined) delete process.env[k];
        else process.env[k] = v;
      }
      rmSync(own, { recursive: true, force: true });
      rmSync(foreign, { recursive: true, force: true });
    }
  });

  test("平台形态（跨多 ns 的仓）返回 null", () => {
    const platform = mkdtempSync(join(tmpdir(), "owner-ns-platform-"));
    try {
      for (const ns of ["NS-A", "NS-B"]) {
        mkdirSync(join(platform, "Pre-Proc", ns, "Sources"), {
          recursive: true,
        });
        writeFileSync(join(platform, "Pre-Proc", ns, "Sources", "x.ts"), "");
      }
      spawnSync("git", ["init", "-q"], { cwd: platform });
      spawnSync("git", ["add", "-A"], { cwd: platform });
      expect(ownerNs(resolve(platform))).toBeNull();
    } finally {
      rmSync(platform, { recursive: true, force: true });
    }
  });
});
