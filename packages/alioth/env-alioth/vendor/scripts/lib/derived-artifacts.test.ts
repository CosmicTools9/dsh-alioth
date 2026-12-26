#!/usr/bin/env bun
/// <reference types="bun" />
/**
 * derived-artifacts.test.ts — 「派生产物族」判据传导的回归护栏（change `add-exchange-ontology-contract` tasks 2.3）。
 *
 * 回归背景（实测假绿）：`exchange-model-snapshot` 族的 `argvByContext` 曾为裸调用（`[]`）。
 * 该族 probe（`check-exchange-model-snapshot.ts`）发现漂移时默认只打印、`--fail` 才 `rc=1`
 * （`return fail ? 1 : 0`）⇒ probe rc=0 ⇒ dispatcher 聚合判「通过」。**判据本身有效，传导断开。**
 *
 * 本测试因此断言**退出码因果**，而非输出文字：以真实 dispatcher（`scripts/check/derived-freshness.ts`）
 * 驱动一个「检出违规时仅 `--fail` 才 rc=1」的 probe stub，族表 argv 取自真实 `DERIVED_FAMILIES`
 * （仅把 probe 换成 stub）：
 *   · 真实族（两档 `--fail`）⇒ family rc=1（阻断）；
 *   · 对照族（argv `[]`，模拟原缺陷）⇒ family rc=0（复现假绿）。
 * 若有人把 `--fail` 从族 argv 删除，第一条断言即红。
 *
 * 夹具说明：dispatcher 的 `ctx.root` 由模块位置派生 ⇒ 必须把 dispatcher 与其相对 import 闭包复制进
 * 夹具仓（放在仓库 `.tmp/` 下，node_modules 沿祖先目录解析；`git init` 以满足 `--staged` 档取域）。
 */
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";

import { resolveFamilies } from "./derived-artifacts";

const REPO_ROOT = resolve(import.meta.dirname, "..", "..");
const DISPATCHER_REL = "scripts/check/derived-freshness.ts";
const FAMILY = "exchange-model-snapshot";
const CONTROL_FAMILY = `${FAMILY}-without-fail`;
const STUB_REL = "scripts/check/exchange-snapshot-probe-stub.ts";
const REAL_LIB_ABS = resolve(REPO_ROOT, "scripts/lib/derived-artifacts.ts");

/** 相对 import 闭包复制（dispatcher + 其 `scripts/**` 依赖；裸包留待仓库 node_modules 解析）。 */
function copyModuleClosure(entryAbs: string, fixtureRoot: string): void {
  const pending = [entryAbs];
  const seen = new Set<string>();
  const importRe = /(?:from\s+|import\s*\(\s*|^import\s+)["']([^"']+)["']/gm;
  const resolveModule = (fromDir: string, spec: string): string => {
    const base = resolve(fromDir, spec);
    for (const cand of [base, `${base}.ts`, `${base}.tsx`, `${base}.js`, join(base, "index.ts")]) {
      if (existsSync(cand) && statSync(cand).isFile()) return cand;
    }
    throw new Error(`fixture: 无法解析相对 import "${spec}"（自 ${fromDir}）`);
  };
  while (pending.length > 0) {
    const abs = pending.pop()!;
    if (seen.has(abs)) continue;
    seen.add(abs);
    if (!abs.startsWith(`${REPO_ROOT}/`)) continue;
    const rel = abs.slice(REPO_ROOT.length + 1);
    // 族表由夹具包装模块替换（见下），其余按真实源逐字节复制。
    if (rel === "scripts/lib/derived-artifacts.ts") continue;
    const src = readFileSync(abs, "utf8");
    const dest = join(fixtureRoot, rel);
    mkdirSync(dirname(dest), { recursive: true });
    writeFileSync(dest, src);
    for (const match of src.matchAll(importRe)) {
      const spec = match[1]!;
      if (spec.startsWith(".")) pending.push(resolveModule(dirname(abs), spec));
    }
  }
}

/** 夹具族表：真实族元数据 + probe 换 stub；另加一个 argv `[]` 的对照族（复现原缺陷形态）。 */
function writeFixtureFamily(fixtureRoot: string): void {
  const dest = join(fixtureRoot, "scripts/lib/derived-artifacts.ts");
  mkdirSync(dirname(dest), { recursive: true });
  writeFileSync(
    dest,
    `// 夹具：族元数据从真实源码导入（只替换 probe 落点）
import * as real from ${JSON.stringify(REAL_LIB_ABS)};
export type { DerivedContext, DerivedFamily, DerivedStage, FamilyRun } from ${JSON.stringify(REAL_LIB_ABS)};
export const DERIVED_ROOT = real.DERIVED_ROOT;
export const aggregate = real.aggregate;
export const integrityProblems = real.integrityProblems;

const TARGET = ${JSON.stringify(FAMILY)};
const STUB = ${JSON.stringify(STUB_REL)};

export const DERIVED_FAMILIES: readonly real.DerivedFamily[] = real.DERIVED_FAMILIES.map(
  (fam) => (fam.id === TARGET ? { ...fam, probe: STUB } : fam),
);
const CONTROL: real.DerivedFamily = {
  ...DERIVED_FAMILIES.find((fam) => fam.id === TARGET)!,
  id: ${JSON.stringify(CONTROL_FAMILY)},
  argvByContext: { staged: [], full: [] },
};
const TABLE: readonly real.DerivedFamily[] = [...DERIVED_FAMILIES, CONTROL];

export function resolveFamilies(family: string): real.DerivedFamily[] {
  if (family === "all") return [...TABLE];
  const hit = TABLE.find((fam) => fam.id === family);
  if (hit === undefined) throw new Error(\`fixture: 未知族 id "\${family}"\`);
  return [hit];
}
`,
  );
}

/** probe stub：模拟 `check-exchange-model-snapshot.ts` 的退出语义（违规时仅 `--fail` 才非零）。 */
function writeProbeStub(fixtureRoot: string): void {
  const dest = join(fixtureRoot, STUB_REL);
  mkdirSync(dirname(dest), { recursive: true });
  writeFileSync(
    dest,
    `#!/usr/bin/env bun
// 夹具 probe：判定面恒为「漂移」，退出码只由 --fail 决定（与真实 probe 的 fail 传导同形）。
console.error("❌ 夹具：exchange-model-snapshot 漂移（fixture）");
process.exit(process.argv.includes("--fail") ? 1 : 0);
`,
  );
}

describe("exchange-model-snapshot 族 argv 的 fail 传导", () => {
  let fixtureRoot = "";
  let stubAbs = "";

  beforeAll(() => {
    mkdirSync(join(REPO_ROOT, ".tmp"), { recursive: true });
    fixtureRoot = mkdtempSync(join(REPO_ROOT, ".tmp", "derived-artifacts-fixture-"));
    copyModuleClosure(join(REPO_ROOT, DISPATCHER_REL), fixtureRoot);
    writeFixtureFamily(fixtureRoot);
    writeProbeStub(fixtureRoot);
    // `--staged` 档经 fileDomain 取 `git -C <root> diff --cached`；夹具自成 repo。
    const init = spawnSync("git", ["-C", fixtureRoot, "init", "-q"], { encoding: "utf8" });
    if (init.status !== 0) {
      throw new Error(`fixture: git init 失败：${init.stderr}`);
    }
    stubAbs = join(fixtureRoot, STUB_REL);
  });

  afterAll(() => {
    if (fixtureRoot !== "") rmSync(fixtureRoot, { recursive: true, force: true });
  });

  const dispatch = (
    family: string,
    context: "--full" | "--staged",
    entry = join(fixtureRoot, DISPATCHER_REL),
  ) => {
    const env = { ...process.env };
    delete env["ALIOTH_GATE_ROOT"];
    return spawnSync("bun", [entry, "--family", family, context, "--fail"], {
      cwd: fixtureRoot,
      encoding: "utf8",
      timeout: 120_000,
      env,
    });
  };

  test("族元数据：staged/full 两档 argv 均含 --fail", () => {
    const fam = resolveFamilies(FAMILY)[0]!;
    expect(fam.argvByContext.staged).toContain("--fail");
    expect(fam.argvByContext.full).toContain("--fail");
  });

  test("stub 前提：probe 检出违规时仅 --fail 才 rc=1", () => {
    const without = spawnSync("bun", [stubAbs], { encoding: "utf8" });
    expect(without.status).toBe(0);
    const withFail = spawnSync("bun", [stubAbs, "--fail"], { encoding: "utf8" });
    expect(withFail.status).toBe(1);
  });

  test("dispatcher 负例（--full）：probe 违规退出 1 ⇒ family rc=1", () => {
    const r = dispatch(FAMILY, "--full");
    // 主断言 = 退出码；摘要行只作路径佐证（防止把夹具崩溃误当「传导成功」）。
    expect(r.status).toBe(1);
    expect(r.stdout).toContain(`context=full：族 1 项 —— 通过 0 / 失败 1`);
  });

  test("dispatcher 负例（--staged）：probe 违规退出 1 ⇒ family rc=1", () => {
    const r = dispatch(FAMILY, "--staged");
    expect(r.status).toBe(1);
    expect(r.stdout).toContain(`context=staged：族 1 项 —— 通过 0 / 失败 1`);
  });

  test("对照：同 probe 去掉 --fail ⇒ family rc=0（族 argv 是阻断的因果来源）", () => {
    const r = dispatch(CONTROL_FAMILY, "--full");
    expect(r.status).toBe(0);
    expect(r.stdout).toContain(`族 1 项 —— 通过 1 / 失败 0`);
  });
});
