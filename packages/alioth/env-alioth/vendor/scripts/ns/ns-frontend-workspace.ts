#!/usr/bin/env bun
/**
 * ns-frontend-workspace.ts — ns 仓**自持前端安装面**的单源生成器（change `move-ns-frontend-assembly-to-ns`）
 *
 * 契约（ADR D-046 修订 2026-10-05；openspec/specs/ns-frontend-toolchain）：
 *   · 供给通道 = **ns 仓自持安装面**：`<nsRepo>/pnpm-workspace.yaml` 成员 = 该 ns 的模块/Block 前端；
 *     平台**受版本控制文件** MUST NOT 记录 ns 成员（反向依赖禁止）。
 *   · `catalog:` / `overrides:` 是**平台权威的镜像**（版本对齐由 `check-ns-frontend-dep-declarations`
 *     的 catalog 对齐判据守护；分歧即 fail-loud —— 本工具只为镜像，MUST NOT 自行发明版本）。
 *   · `allowBuilds:` 镜像平台 `allowBuilds`（pnpm ≥11 构建脚本裁定；ns 不自行发明 —— 未裁定的
 *     依赖生命周期脚本在 pnpm 12 缺省 `strictDepBuilds` 下使安装硬失败
 *     `ERR_PNPM_IGNORED_BUILDS`），与 catalog 同为「只为镜像」。
 *   · ns 前端对平台包（`@alioth/*`）的依赖声明 = `link:<目标>`（相对本 package.json 目录；pnpm 实测
 *     以声明目录为基准解析），目标经**本 ns 仓的 `Framework` 链接**表达 ⇒ 机器无关（不写平台仓相对路径）。
 *
 * 用法（dry-run 为缺省；`--write` 落盘 / `--check` 只校验漂移）：
 *   bun scripts/ns/ns-frontend-workspace.ts sync [--ns NS|all] [--write|--check] [--platform-root DIR]
 *   bun scripts/ns/ns-frontend-workspace.ts link [--ns NS|all] [--write|--check] [--platform-root DIR]
 *
 * 双档位：平台仓根 ⇒ 遍历挂载 ns（`mountedNs` 单一实现，可 `--ns` 限定）；ns 仓根（`.alioth/platform.conf`
 * 在场）⇒ 只作用本仓。`--platform-root` 供夹具/测试显式指定（缺省 = `portsTableRoot` 单一实现）。
 *
 * 退出码：0 正常（含 `--check` 无漂移）；1 有漂移/失败；2 用法或前置错误。
 */
import { yaml } from "../lib/parsers";
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { intake } from "../lib/ns-frontend-intake";
import { linkSpecFor, platformPackageIndex } from "../lib/ns-frontend-link";
import { join, resolve } from "node:path";

import { mountedNs, nsRepoOf, portsTableRoot } from "../lib/ns-mounts";

type Verb = "sync" | "link";
type Mode = "dry" | "write" | "check";

/** JSON 边界收窄：`object` 已判非 null ⇒ 记为字符串键记录（后续逐个值校验；`in` 只给 unknown）。 */
function asRecord(v: unknown): Record<string, unknown> | null {
  return v !== null && typeof v === "object"
    ? Object.fromEntries(Object.entries(v))
    : null;
}

interface Target {
  ns: string;
  repo: string;
}

const USAGE =
  "用法: bun scripts/ns/ns-frontend-workspace.ts <sync|link> [--ns NS|all] [--write|--check] [--platform-root DIR]";

/**
 * 单例族（split-store 单副本契约；与 `Framework/frontend/config/vite/singletons.ts` 的正本 `SINGLETON_DEDUPE` 同旨）：
 * ns store 与平台 store 各持一份 ⇒ hooks/上下文跨实例失配（实测 2026-10-05：`useState`/`useRef` 读 null）。
 * 收敛手段 = ns workspace `overrides` 把本族指向**平台的实体副本**（经本 ns 仓 `Framework` 链接表达 ⇒ 机器无关）；
 * 两 store 共用同一物理目录，Node 级解析（CJS 依赖）也单副本。
 */
const SINGLETON_PKGS = [
  "react",
  "react-dom",
  "jotai",
  "react-router",
  "@tanstack/react-query",
] as const;

/** 单例族的平台实体基点：`Framework/frontend/<pkgDir>/node_modules/<pkg>`（首个命中者；缺 ⇒ 不覆盖）。 */
function singletonOverrideBases(platformRoot: string): {
  links: Map<string, string>;
  warnings: string[];
} {
  const links = new Map<string, string>();
  const warnings: string[] = [];
  const frontendDir = join(platformRoot, "Framework", "frontend");
  if (!existsSync(frontendDir))
    return {
      links,
      warnings: [`平台缺 Framework/frontend（无法解析单例基点）`],
    };
  for (const pkg of SINGLETON_PKGS) {
    let hit: string | null = null;
    // 基点选择 MUST 确定且**落在共享壳**：`Framework/frontend/` 下多数包都链了 react 等单例，
    // 按字典序取首个会随新增目录漂移（2026-11-16 实测：`activity-shell` 排序在 `api` 前 ⇒
    // 全部单例被指向 activity-shell，与平台/上游锁口径 `api` 不一致，锁面反复冲突）。
    // 规范基点 = `api`（共享壳，`Framework/frontend/config/vite/singletons.ts` 同源口径），
    // 缺失时再按字典序回退。
    const dirs = readdirSync(frontendDir).sort();
    const ordered = dirs.includes("api")
      ? ["api", ...dirs.filter((d) => d !== "api")]
      : dirs;
    for (const d of ordered) {
      if (existsSync(join(frontendDir, d, "node_modules", pkg))) {
        hit = `Framework/frontend/${d}/node_modules/${pkg}`;
        break;
      }
    }
    if (hit === null)
      warnings.push(
        `单例基点缺失：${pkg}（平台前端包均未链接该包 ⇒ 保留平台 overrides 版本口径）`,
      );
    else links.set(pkg, hit);
  }
  return { links, warnings };
}

// YAML 唯一解析器 = lib/parsers::yaml（js-yaml;2026-10-11 收敛,此前经 yq 子进程——
// 同仓另一条 js-yaml 直引线并存,双工具分叉风险）。yqJson 的 yq 表达式面已收窄为
// 顶层单键取值（仅 .catalog/.overrides 两个既有调用形态）。
// 注：`file` 为**相对 cwd 的路径**（旧 yq 形态 `spawnSync('yq', …, { cwd })` 语义）
// ⇒ MUST `join(cwd, file)`，否则按进程 cwd 解析（2026-10-13 实测：相对 `pnpm-workspace.yaml`
// 在平台根 ≠ 进程 cwd 时 ENOENT，工具 rc=1）。
function yqJson(cwd: string, file: string, expr: string): unknown {
  const doc = yaml.load(readFileSync(join(cwd, file), "utf8")) as Record<
    string,
    unknown
  > | null;
  if (doc === null || typeof doc !== "object") return null;
  const key = expr.replace(/^\./, "");
  return key in doc ? (doc[key] ?? null) : null;
}

function roleOf(root: string): "platform" | "ns" {
  return existsSync(join(root, ".alioth", "platform.conf")) ? "ns" : "platform";
}

function targetsFor(root: string, nsArg: string | null): Target[] {
  if (roleOf(root) === "ns") {
    const preproc = join(root, "Pre-Proc");
    if (!existsSync(preproc))
      throw new Error(`${root} 是 ns 仓但缺 Pre-Proc/（形态不符）`);
    const nss = readdirSync(preproc).filter((e) => !e.startsWith("."));
    if (nss.length === 0) throw new Error(`${root}/Pre-Proc 下无 ns 目录`);
    const ns = nss[0] as string;
    return [{ ns, repo: root }];
  }
  const all = mountedNs(root).map((d) => ({
    ns: d.split("/").pop() as string,
    repo: nsRepoOf(d),
  }));
  if (nsArg !== null && nsArg !== "all") {
    const hit = all.find((t) => t.ns.toLowerCase() === nsArg.toLowerCase());
    if (hit === undefined)
      throw new Error(
        `--ns ${nsArg} 不在已挂载 ns 清单（${all.map((t) => t.ns).join(", ")}）`,
      );
    return [hit];
  }
  if (all.length === 0)
    throw new Error(
      "平台仓无已挂载 ns（先运行 bash .alioth/bootstrap.sh 或 scripts/setup.sh）",
    );
  return all;
}

/** 该 ns 的成员清单（App 声明面 → 磁盘存在的前端目录）；未归属前端以 warn 列出（判据归 check-app-frontend-isolation）。 */
function membersOf(t: Target): { members: string[]; warnings: string[] } {
  // 单一事实/单一实现：`scripts/lib/ns-frontend-intake.ts`（change `unify-ns-frontend-intake`）。
  // 布局 `apps` = `Sources/Apps/{kind}`（与迁移前的成员面规则一致；若某 ns 未迁移到 Apps 布局，
  // 单一源经 `preproc-layout` 回退扁平 `Sources` —— 现网五 ns 全为 Apps 布局，成员集实测逐字不变）。
  const res = intake(t.repo, { ns: t.ns, layout: "apps" });
  // 成员面基准 = `frontend/package.json`（与迁移前规则一致：无 package.json 的目录不入成员）
  const members = [
    ...new Set(res.units.filter((u) => u.hasPackageJson).map((u) => u.rel)),
  ].sort();
  const warnCodes = new Set([
    "unit-frontend-missing",
    "unit-frontend-no-package-json",
  ]);
  const warnUnassigned = res.warnings.filter(
    (w) => w.code === "unit-unassigned" && w.hasPackageJson === true,
  );
  const warnings = [
    ...res.warnings.filter(
      (w) =>
        warnCodes.has(w.code) ||
        w.code === "app-json-unparsable" ||
        w.code === "no-apps-dir",
    ),
    ...warnUnassigned,
  ].map((w) => w.detail);
  return { members, warnings };
}

/** 渲染 ns 仓 `pnpm-workspace.yaml`（确定性：键排序 + 单引号；catalog/allowBuilds 镜像平台权威；overrides = 平台镜像 + 单例族指向平台实体）。 */
function renderWorkspace(
  ns: string,
  members: string[],
  catalog: Record<string, string>,
  overrides: Record<string, string>,
  allowBuilds: Readonly<Record<string, boolean>>,
  singletonLinks: ReadonlyMap<string, string>,
): string {
  const q = (s: string): string => `'${s.replace(/'/g, "''")}'`;
  const merged: Record<string, string> = { ...overrides };
  for (const [pkg, rel] of singletonLinks) merged[pkg] = `link:${rel}`;
  const lines: string[] = [
    `# 生成物：bun scripts/ns/ns-frontend-workspace.ts sync --write（MUST NOT 手改）`,
    `# ns: ${ns}（成员 = 该 ns 的 App 声明面 ∩ 磁盘存在的前端目录）`,
    `# 供给通道 = ns 仓自持安装面（change move-ns-frontend-assembly-to-ns / ADR D-046 修订 2026-10-05）；`,
    `# catalog 为**平台权威镜像**（版本权威 = 平台 pnpm-workspace.yaml；对齐判据 = check-ns-frontend-dep-declarations）。`,
    `# overrides = 平台镜像 + 单例族（react/react-dom/jotai/react-router/@tanstack/react-query）指向**平台实体副本**`,
    `#（link: 经本仓 Framework 链接表达 ⇒ 机器无关）：ns store 与平台 store 共用同一物理副本，`,
    `# 否则 CJS/Node 级解析会各自绑定本方 store 的 react ⇒ hooks 读到 null（2026-10-05 实测）。`,
    `# allowBuilds = 平台 allowBuilds 镜像（依赖生命周期脚本裁定；裁定权在平台）；`,
    `# pnpm ≥11 strictDepBuilds 缺省 true：未裁定 ⇒ 安装硬失败（ERR_PNPM_IGNORED_BUILDS）。`,
    `packages:`,
  ];
  for (const m of members) lines.push(`  - ${q(m)}`);
  if (members.length === 0) lines.push(`  []`);
  if (Object.keys(allowBuilds).length > 0) {
    lines.push(`allowBuilds:`);
    for (const k of Object.keys(allowBuilds).sort())
      lines.push(`  ${q(k)}: ${allowBuilds[k] === true ? "true" : "false"}`);
  }
  lines.push(`catalog:`);
  for (const k of Object.keys(catalog).sort())
    lines.push(`  ${q(k)}: ${q(catalog[k] as string)}`);
  if (Object.keys(catalog).length === 0) lines.push(`  {}`);
  lines.push(`overrides:`);
  for (const k of Object.keys(merged).sort())
    lines.push(`  ${q(k)}: ${q(merged[k] as string)}`);
  if (Object.keys(merged).length === 0) lines.push(`  {}`);
  return `${lines.join("\n")}\n`;
}

interface LinkPlan {
  file: string;
  dep: string;
  from: string;
  to: string;
}

/** `@alioth/*: workspace:*` → `link:<目标>` 计划（目标经本 ns 仓 `Framework` 链接 ⇒ 机器无关）。 */
function planLinks(
  t: Target,
  pkgIndex: Map<string, string>,
): { plan: LinkPlan[]; warnings: string[] } {
  const plan: LinkPlan[] = [];
  const warnings: string[] = [];
  const { members } = membersOf(t);
  for (const rel of members) {
    const pj = join(t.repo, rel, "package.json");
    let parsed: Record<string, unknown>;
    try {
      const raw: unknown = JSON.parse(readFileSync(pj, "utf8"));
      if (raw === null || typeof raw !== "object") continue;
      parsed = raw as Record<string, unknown>;
    } catch (e) {
      warnings.push(`${rel}/package.json 解析失败（${(e as Error).message}）`);
      continue;
    }
    for (const field of ["dependencies", "devDependencies"] as const) {
      const deps = parsed[field];
      if (deps === undefined || deps === null || typeof deps !== "object")
        continue;
      for (const dep of Object.keys(deps as Record<string, unknown>)) {
        if (!dep.startsWith("@alioth/")) continue;
        const relDir = pkgIndex.get(dep);
        if (relDir === undefined) {
          warnings.push(
            `${rel}: 平台包索引缺 ${dep}（跳过；若为退役包请删声明）`,
          );
          continue;
        }
        const target = join(t.repo, relDir); // 经 ns 仓 Framework 链接（bootstrap LINKS 自愈）
        const spec = linkSpecFor(join(t.repo, rel), target);
        const cur = (deps as Record<string, unknown>)[dep];
        if (cur === spec) continue;
        plan.push({
          file: join(rel, "package.json"),
          dep,
          from: String(cur),
          to: spec,
        });
      }
    }
  }
  return { plan, warnings };
}

function main(): number {
  const argv = process.argv.slice(2);
  const verb = argv[0] as Verb | undefined;
  if (verb !== "sync" && verb !== "link") {
    console.error(USAGE);
    return 2;
  }
  const nsArg = argv.includes("--ns")
    ? (argv[argv.indexOf("--ns") + 1] ?? null)
    : null;
  const platformRootArg = argv.includes("--platform-root")
    ? (argv[argv.indexOf("--platform-root") + 1] ?? null)
    : null;
  const mode: Mode = argv.includes("--write")
    ? "write"
    : argv.includes("--check")
      ? "check"
      : "dry";

  const root = resolve(process.cwd());
  let platformRoot: string;
  try {
    platformRoot =
      platformRootArg !== null
        ? resolve(platformRootArg)
        : (portsTableRoot(root) ?? "");
    if (platformRoot === "")
      throw new Error(
        "平台仓根解析失败（Deploy/ports.conf 与 .alioth/platform.conf::META_DIR 均不可得）",
      );
  } catch (e) {
    console.error(`[ns-fe-workspace] ${(e as Error).message}`);
    return 2;
  }

  let targets: Target[];
  try {
    targets = targetsFor(root, nsArg);
  } catch (e) {
    console.error(`[ns-fe-workspace] ${(e as Error).message}`);
    return 2;
  }

  const catalog =
    (yqJson(platformRoot, "pnpm-workspace.yaml", ".catalog") as Record<
      string,
      string
    > | null) ?? {};
  const overrides =
    (yqJson(platformRoot, "pnpm-workspace.yaml", ".overrides") as Record<
      string,
      string
    > | null) ?? {};
  // allowBuilds 镜像（pnpm ≥11 构建脚本裁定；与 catalog 同为「只为镜像」，ns 不自行发明）。
  // 非布尔值跳过 + warn：pnpm 语义只认 true/false，字符串 'true' 会被 YAML 读成 string 而失义。
  const allowBuilds: Record<string, boolean> = {};
  for (const [k, v] of Object.entries(
    asRecord(yqJson(platformRoot, "pnpm-workspace.yaml", ".allowBuilds")) ?? {},
  )) {
    if (typeof v === "boolean") allowBuilds[k] = v;
    else
      console.error(
        `[ns-fe-workspace] warn: 平台 allowBuilds.${k} 非布尔（${String(v)}）⇒ 跳过（pnpm 语义 = true/false）`,
      );
  }
  const { links: singletonLinks, warnings: singletonWarnings } =
    singletonOverrideBases(platformRoot);
  for (const w of singletonWarnings)
    console.error(`[ns-fe-workspace] warn: ${w}`);
  let rc = 0;

  for (const t of targets) {
    if (verb === "sync") {
      const { members, warnings } = membersOf(t);
      for (const w of warnings) console.error(`[ns-fe-workspace] warn: ${w}`);
      const content = renderWorkspace(
        t.ns,
        members,
        catalog,
        overrides,
        allowBuilds,
        singletonLinks,
      );
      const out = join(t.repo, "pnpm-workspace.yaml");
      const current = existsSync(out) ? readFileSync(out, "utf8") : null;
      const drift = current !== content;
      if (mode === "write") {
        if (drift) {
          writeFileSync(out, content);
          console.log(
            `[ns-fe-workspace] ${t.ns}: 已写 ${out}（成员 ${members.length} / catalog ${Object.keys(catalog).length} / overrides ${Object.keys(overrides).length} / allowBuilds ${Object.keys(allowBuilds).length}）`,
          );
        } else {
          console.log(`[ns-fe-workspace] ${t.ns}: 无漂移（跳过）`);
        }
      } else if (mode === "check") {
        if (drift) {
          console.error(
            `[ns-fe-workspace] ${t.ns}: 漂移 —— ${out} 与生成结果不一致（运行 sync --write）`,
          );
          rc = 1;
        } else {
          console.log(
            `[ns-fe-workspace] ${t.ns}: OK（成员 ${members.length}）`,
          );
        }
      } else {
        console.log(
          `[ns-fe-workspace] ${t.ns}: 计划成员 ${members.length} 项${drift ? "（有漂移）" : "（无漂移）"}`,
        );
        for (const m of members) console.log(`    - ${m}`);
      }
      continue;
    }

    // verb === 'link'
    const idx = platformPackageIndex(platformRoot);
    const { plan, warnings } = planLinks(t, idx);
    for (const w of warnings) console.error(`[ns-fe-workspace] warn: ${w}`);
    if (plan.length === 0) {
      console.log(
        `[ns-fe-workspace] ${t.ns}: 无待换轨声明（${idx.size} 平台包索引）`,
      );
      continue;
    }
    if (mode === "dry" || mode === "check") {
      for (const p of plan)
        console.log(`    ${p.file}: ${p.dep} ${p.from} → ${p.to}`);
      if (mode === "check") {
        console.error(
          `[ns-fe-workspace] ${t.ns}: ${plan.length} 处声明未换轨（运行 link --write）`,
        );
        rc = 1;
      } else {
        console.log(
          `[ns-fe-workspace] ${t.ns}: 计划换轨 ${plan.length} 处（--write 落盘）`,
        );
      }
      continue;
    }
    // write：按文件聚合，保持 JSON 键序（JSON.parse 保序），缩进 2 空格 + 尾换行（与既有风格一致）
    const byFile = new Map<string, LinkPlan[]>();
    for (const p of plan)
      byFile.set(p.file, [...(byFile.get(p.file) ?? []), p]);
    for (const [file, items] of byFile) {
      const abs = join(t.repo, file);
      const parsed = JSON.parse(readFileSync(abs, "utf8")) as Record<
        string,
        Record<string, string>
      >;
      for (const it of items) {
        for (const field of ["dependencies", "devDependencies"] as const) {
          const deps = parsed[field];
          if (deps !== undefined && it.dep in deps) deps[it.dep] = it.to;
        }
      }
      writeFileSync(abs, `${JSON.stringify(parsed, null, 2)}\n`);
    }
    console.log(
      `[ns-fe-workspace] ${t.ns}: 已换轨 ${plan.length} 处（${byFile.size} 文件）`,
    );
  }
  return rc;
}

if (import.meta.main) process.exit(main());
