#!/usr/bin/env bun
/**
 * vite-config-deps.test.ts — config 依赖闭包与「受影响 config」判据
 *
 * 覆盖（判据面 = check-vite-config.sh --staged 的触发面，错判 = 盲区或每次提交都全量 build）：
 *   · 扩展名候选解析（无扩展名说明符 → `.ts`；目录 → `index.*`）；
 *   · 多层传递闭包与环；`import("./x")` / `require("./x")` / `?raw` 查询串；
 *   · 未解析候选（删除依赖后导入方落点）；
 *   · affected 选择：config 自身 / 闭包成员 / 删除依赖命中 / 无关文件不命中 / 已删除 config 跳过；
 *   · `--name-status` 行解析（含重命名拆成「新增 + 删除」）。
 *
 * 不覆盖：真实 Vite 加载（由 check-vite-config.sh 的两遍判据承担）。
 */
/// <reference types="bun" />
import { afterEach, describe, expect, it } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  affectedViteConfigs,
  parseNameStatus,
  resolveCandidates,
  viteConfigClosure,
} from "./vite-config-deps";

let roots: string[] = [];

function fixture(files: Record<string, string>): string {
  const root = mkdtempSync(join(tmpdir(), "vite-config-deps-"));
  roots.push(root);
  for (const [path, content] of Object.entries(files)) {
    mkdirSync(join(root, path, ".."), { recursive: true });
    writeFileSync(join(root, path), content);
  }
  return root;
}

afterEach(() => {
  for (const root of roots) rmSync(root, { recursive: true, force: true });
  roots = [];
});

describe("viteConfigClosure", () => {
  it("解析无扩展名说明符到 .ts，并跟多层传递", () => {
    const root = fixture({
      "vite.config.ts": 'import { a } from "./lib/a";\n',
      "lib/a.ts": 'import "./b";\nexport const a = 1;\n',
      "lib/b.ts": "export const b = 1;\n",
    });
    const closure = viteConfigClosure(join(root, "vite.config.ts"));
    expect([...closure.files].sort()).toEqual(
      [
        join(root, "vite.config.ts"),
        join(root, "lib/a.ts"),
        join(root, "lib/b.ts"),
      ].sort(),
    );
    expect(closure.unresolved.size).toBe(0);
  });

  it("解析目录说明符到 index.*，并处理 import()/require/?raw 与环", () => {
    const root = fixture({
      "vite.config.ts":
        'import { x } from "./pkg";\nconst y = await import("./dyn?raw");\nconst z = require("./cjs");\n',
      "pkg/index.ts":
        'import { back } from "../vite.config";\nexport const x = 1;\n',
      "dyn.ts": "export const dyn = 1;\n",
      "cjs.ts": 'import "./dyn";\nexport const z = 1;\n',
    });
    const closure = viteConfigClosure(join(root, "vite.config.ts"));
    expect(closure.files.has(join(root, "pkg/index.ts"))).toBe(true);
    expect(closure.files.has(join(root, "dyn.ts"))).toBe(true);
    expect(closure.files.has(join(root, "cjs.ts"))).toBe(true);
    expect(closure.unresolved.size).toBe(0);
  });

  it("解析失败的相对说明符记入未解析候选（删除依赖的回收面）", () => {
    const root = fixture({
      "vite.config.ts": 'import "./gone";\n',
    });
    const closure = viteConfigClosure(join(root, "vite.config.ts"));
    expect(closure.files.size).toBe(1);
    expect(closure.unresolved.has(join(root, "gone.ts"))).toBe(true);
    expect(closure.unresolved.has(join(root, "gone/index.ts"))).toBe(true);
  });

  it("裸包名不进入闭包（与 config 链改动无关）", () => {
    const root = fixture({
      "vite.config.ts": 'import { defineConfig } from "vite";\n',
    });
    const closure = viteConfigClosure(join(root, "vite.config.ts"));
    expect(closure.files.size).toBe(1);
    expect(closure.unresolved.size).toBe(0);
  });
});

describe("resolveCandidates", () => {
  it("原样在前，扩展名与 index 候选跟随其后", () => {
    const candidates = resolveCandidates("/x/git-env");
    expect(candidates[0]).toBe("/x/git-env");
    expect(candidates).toContain("/x/git-env.ts");
    expect(candidates).toContain("/x/git-env.mjs");
    expect(candidates).toContain("/x/git-env/index.ts");
    expect(candidates).toContain("/x/git-env/index.json");
  });
});

describe("parseNameStatus", () => {
  it("裸路径视作 M；重命名拆成新增 + 删除", () => {
    expect(parseNameStatus(["scripts/lib/repo-role.ts", ""])).toEqual([
      { status: "M", path: "scripts/lib/repo-role.ts" },
    ]);
    expect(
      parseNameStatus(["M\tscripts/lib/git-env.ts", "D\tscripts/lib/old.ts"]),
    ).toEqual([
      { status: "M", path: "scripts/lib/git-env.ts" },
      { status: "D", path: "scripts/lib/old.ts" },
    ]);
    expect(
      parseNameStatus(["R100\tscripts/lib/old.ts\tscripts/lib/new.ts"]),
    ).toEqual([
      { status: "R", path: "scripts/lib/new.ts" },
      { status: "D", path: "scripts/lib/old.ts" },
    ]);
  });
});

describe("affectedViteConfigs", () => {
  const tree = (): string =>
    fixture({
      "a/frontend/vite.config.ts": 'import "./helper";\n',
      "a/frontend/helper.ts": 'import "../../scripts/lib/chain";\n',
      "scripts/lib/chain.ts": "export const chain = 1;\n",
      "b/frontend/vite.config.ts": 'import "./other";\n',
      "b/frontend/other.ts": "export const other = 1;\n",
      "unrelated/notes.md": "# notes\n",
    });

  it("config 自身、闭包成员命中；无关文件不命中", () => {
    const root = tree();
    const configs = ["a/frontend/vite.config.ts", "b/frontend/vite.config.ts"];
    expect(
      affectedViteConfigs(configs, {
        root,
        changed: ["scripts/lib/chain.ts"],
        deleted: [],
      }),
    ).toEqual(["a/frontend/vite.config.ts"]);
    expect(
      affectedViteConfigs(configs, {
        root,
        changed: ["b/frontend/vite.config.ts"],
        deleted: [],
      }),
    ).toEqual(["b/frontend/vite.config.ts"]);
    expect(
      affectedViteConfigs(configs, {
        root,
        changed: ["unrelated/notes.md"],
        deleted: [],
      }),
    ).toEqual([]);
  });

  it("闭包内的依赖被删除 ⇒ 命中（导入方解析不到它）", () => {
    const root = tree();
    // `git rm` 后工作区已无该文件 ⇒ 导入方解析失败，闭包里只剩未解析候选
    rmSync(join(root, "scripts/lib/chain.ts"));
    expect(
      affectedViteConfigs(
        ["a/frontend/vite.config.ts", "b/frontend/vite.config.ts"],
        {
          root,
          changed: [],
          deleted: ["scripts/lib/chain.ts"],
        },
      ),
    ).toEqual(["a/frontend/vite.config.ts"]);
  });

  it("已删除的 config 自身跳过（无判定面）", () => {
    const root = tree();
    expect(
      affectedViteConfigs(["gone/frontend/vite.config.ts"], {
        root,
        changed: ["gone/frontend/vite.config.ts"],
        deleted: ["gone/frontend/vite.config.ts"],
      }),
    ).toEqual([]);
  });
});
