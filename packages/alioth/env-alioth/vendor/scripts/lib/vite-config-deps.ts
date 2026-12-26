#!/usr/bin/env bun
/// <reference types="bun" />
/**
 * vite-config-deps.ts — Vite config 的**传递依赖闭包**（唯一实现）
 *
 * 为什么需要：`check-vite-config.sh` 的判定面是「config 在 `configLoader: 'native'` 面能不能
 * 原生加载 / 会不会打兼容性警告」，而结论由**整条 config 加载链**决定，不是 config 文件本身。
 * 2026-11-11 实证：`scripts/lib/repo-role.ts` 的无扩展名导入 `./git-env` 让 Meta 前端 dev server
 * 每次启动刷 `unsupported by `configLoader`` 警告，而门禁只看 `vite.config.*` 路径 ⇒ 零校验。
 *
 * 判据面（本模块 MUST 是闭包的唯一实现；门禁脚本 MUST NOT 自持 import 图）：
 *   · 只跟相对说明符（`./`、`../`）——裸包名走 `node_modules`，与「config 链被改」无关；
 *   · 解析候选 = Node/Vite 实际可解析顺序（原样 → `.ts/.tsx/.mts/.cts/.mjs/.cjs/.js/.jsx/.json`
 *     → 同序 `index.*`）；解析不到 ⇒ 其**候选路径**记入 `unresolved`，供「依赖被删除」回收
 *     （删除后导入方解析失败，当前闭包里已看不到该文件）；
 *   · 宽松正则（注释里的假 import 也命中）是**有意的**：误报只多校验一个 config（安全），
 *     漏报才是盲区。
 */
import { existsSync, readFileSync, statSync } from "node:fs";
import { dirname, isAbsolute, resolve } from "node:path";

/** 解析候选后缀（顺序 = 可解析优先级；空串 = 说明符自带扩展名）。 */
const RESOLVE_SUFFIXES = [
  "",
  ".ts",
  ".tsx",
  ".mts",
  ".cts",
  ".mjs",
  ".cjs",
  ".js",
  ".jsx",
  ".json",
] as const;

/** 会继续读取 import 的扩展名（`.json` 等叶子不解析）。 */
const WALKABLE = /\.(ts|tsx|mts|cts|mjs|cjs|js|jsx)$/;

/**
 * 相对 import 语句：`from "./x"` / `import "./x"` / `import("./x")` / `require("./x")`。
 * 反引号模板与多行字符串不匹配（说明符按单行引号串取）。
 */
const RELATIVE_IMPORT_RE =
  /(?:\bfrom\s*|\bimport\s*\(?\s*|\brequire\s*\(\s*)["'](\.[^"'\n]*)["']/g;

export interface ViteConfigClosure {
  /** 入口自身 + 全部可解析的相对依赖（绝对路径）。 */
  files: Set<string>;
  /** 解析失败的相对说明符候选路径（含后缀变体）——删除该文件后其导入方会落在这里。 */
  unresolved: Set<string>;
}

/** 说明符 → 解析候选（顺序即尝试顺序）。 */
export function resolveCandidates(base: string): string[] {
  const out: string[] = [];
  for (const suffix of RESOLVE_SUFFIXES) out.push(base + suffix);
  for (const suffix of RESOLVE_SUFFIXES.slice(1))
    out.push(resolve(base, `index${suffix}`));
  return out;
}

function isFile(path: string): boolean {
  try {
    return statSync(path).isFile();
  } catch {
    return false;
  }
}

/** 说明符里的查询串（`?raw` / `?url` 等）不参与解析。 */
function stripQuery(specifier: string): string {
  const cut = specifier.indexOf("?");
  return cut === -1 ? specifier : specifier.slice(0, cut);
}

/** 从入口出发的传递依赖闭包（BFS；坏符号链接/越界路径按「不存在」处理）。 */
export function viteConfigClosure(entry: string): ViteConfigClosure {
  const files = new Set<string>();
  const unresolved = new Set<string>();
  const stack: string[] = [resolve(entry)];
  while (stack.length > 0) {
    const file = stack.pop() as string;
    if (files.has(file) || !isFile(file)) continue;
    files.add(file);
    if (!WALKABLE.test(file)) continue;
    let text: string;
    try {
      text = readFileSync(file, "utf8");
    } catch {
      continue;
    }
    for (const match of text.matchAll(RELATIVE_IMPORT_RE)) {
      const specifier = stripQuery(match[1] as string);
      if (specifier.length === 0) continue;
      const candidates = resolveCandidates(resolve(dirname(file), specifier));
      const found = candidates.find(isFile);
      if (found === undefined) {
        for (const candidate of candidates) unresolved.add(candidate);
        continue;
      }
      stack.push(found);
    }
  }
  return { files, unresolved };
}

export interface ChangedSet {
  /** 仓根（相对路径据此解析）。 */
  root: string;
  /** 变更集（相对 root 或绝对）。 */
  changed: readonly string[];
  /** 变更集中的删除项（`changed` 的子集口径，用于「依赖被删除」回收）。 */
  deleted: readonly string[];
}

export interface StagedEntry {
  /** `A|C|M|R|D` 等 git 状态首字母（`--name-status`）。 */
  status: string;
  path: string;
}

/**
 * 解析 `git diff --cached --name-status` 的原始行（也接受裸路径行，视作 `M`）。
 * 重命名（`R100\told\tnew`）拆成「new 变更 + old 删除」，否则旧路径的消失对闭包不可见。
 */
export function parseNameStatus(lines: readonly string[]): StagedEntry[] {
  const entries: StagedEntry[] = [];
  for (const raw of lines) {
    const line = raw.trimEnd();
    if (line.length === 0) continue;
    const fields = line.split("\t").filter((field) => field.length > 0);
    if (fields.length === 1) {
      entries.push({ status: "M", path: fields[0] as string });
      continue;
    }
    const status = (fields[0] as string).trim().charAt(0) || "M";
    if (fields.length === 2) {
      entries.push({ status, path: fields[1] as string });
      continue;
    }
    // 重命名/复制：末字段 = 新路径（存在），之前的字段 = 旧路径（已消失）
    const path = fields[fields.length - 1] as string;
    entries.push({ status, path });
    for (const old of fields.slice(1, -1))
      entries.push({ status: "D", path: old });
  }
  return entries;
}

/**
 * 受影响的 config 子集（按入参顺序）：
 *   ① config 自身在变更集；或
 *   ② 闭包内任一文件在变更集；或
 *   ③ 变更集中的删除项落在该 config 闭包的 `unresolved` 候选里（导入方现在解析不到它）。
 * 已不存在（删除/未检出）的 config 直接跳过——无判定面。
 */
export function affectedViteConfigs(
  configs: readonly string[],
  input: ChangedSet,
): string[] {
  const changed = new Set(
    input.changed.map((path) =>
      isAbsolute(path) ? path : resolve(input.root, path),
    ),
  );
  const deleted = [
    ...new Set(
      input.deleted.map((path) =>
        isAbsolute(path) ? path : resolve(input.root, path),
      ),
    ),
  ];
  const affected: string[] = [];
  for (const config of configs) {
    const configPath = isAbsolute(config)
      ? config
      : resolve(input.root, config);
    if (!isFile(configPath)) continue;
    if (changed.has(configPath)) {
      affected.push(config);
      continue;
    }
    const closure = viteConfigClosure(configPath);
    let hit = false;
    for (const file of closure.files) {
      if (changed.has(file)) {
        hit = true;
        break;
      }
    }
    if (!hit && deleted.length > 0) {
      hit = deleted.some((path) => closure.unresolved.has(path));
    }
    if (hit) affected.push(config);
  }
  return affected;
}

/** CLI：`--affected --root <root> <config>…`，变更集从 stdin 读（`--name-status` 行或裸路径）。 */
function main(argv: readonly string[]): number {
  let affected = false;
  let root = process.cwd();
  const configs: string[] = [];
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i] as string;
    if (arg === "--affected") affected = true;
    else if (arg === "--root") root = argv[++i] ?? root;
    else configs.push(arg);
  }
  if (!affected || configs.length === 0) {
    process.stderr.write(
      "用法: bun scripts/lib/vite-config-deps.ts --affected [--root <root>] <config>…（变更集走 stdin，git diff --cached --name-status 行）\n",
    );
    return 2;
  }
  const stdin = readFileSync(0, "utf8");
  const entries = parseNameStatus(stdin.split("\n"));
  const selected = affectedViteConfigs(configs, {
    root,
    changed: entries.map((entry) => entry.path),
    deleted: entries
      .filter((entry) => entry.status === "D")
      .map((entry) => entry.path),
  });
  for (const config of selected) process.stdout.write(`${config}\n`);
  return 0;
}

if (import.meta.main) {
  process.exit(main(process.argv.slice(2)));
}
