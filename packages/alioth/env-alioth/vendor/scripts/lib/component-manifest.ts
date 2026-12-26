/**
 * component-manifest.ts — 组件目录 manifest 的提取/构建/渲染（真源 = @alioth/components barrel）。
 *
 * 单源链：`Framework/frontend/components/src/index.ts`（真源）
 *   → component-manifest.json（机器可读投影，本模块构建）
 *   → references/component-index.md（dense 引用，本模块渲染）
 *
 * 提取路线（change add-component-catalog-manifest §D1，实测 2026-11-14）：
 *   meriyah 不能直接解析含 `type X` 内联 specifier 的 TS ⇒ 先经 Bun.Transpiler(loader: ts)
 *   去类型（parsers.ts 头注指定的 TS 路线），再 meriyah `parseModule` AST（经 scripts/lib/parsers
 *   单源门面）。manifest 收录**运行时导出面**——type-only 导出经 transpiler 自然去除。
 *
 * 判定/生成双消费方：`scripts/check/check-component-manifest.ts`（drift 门禁 + --write 再生成）、
 * `add-appagent-vibe-eval` 评分器（manifest 形状消费方）。
 * 形状是契约（见 openspec capability design-component-catalog）——改形状 MUST 同批改消费方。
 */
import { js } from "./parsers";

/** 判据/生成面共用的仓库相对路径（MUST NOT 在消费方各自复制）。 */
export const MANIFEST_PATH = "Framework/frontend/components/component-manifest.json";
export const DENSE_INDEX_PATH =
  ".agents/skills/alioth-design/references/component-index.md";
export const BARREL_PATH = "Framework/frontend/components/src/index.ts";
export const REGEN_COMMAND =
  "bun scripts/check/check-component-manifest.ts --write";

/** kind 闭集（capability design-component-catalog :: manifest 形状 MUST 确定且可机读）。 */
export type ExportKind =
  | "component"
  | "hook"
  | "constant"
  | "util"
  | "locale"
  | "namespace";

export interface ManifestExport {
  name: string;
  kind: ExportKind;
}

export interface ManifestGroup {
  module: string;
  exports: ManifestExport[];
}

export interface ComponentManifest {
  schema: 1;
  truthSource: string;
  groups: ManifestGroup[];
}

/** 名称/来源 → kind（顺序敏感：locale/namespace 由来源/形态优先判定，再按名称判）。 */
export function classifyExport(name: string, module: string): ExportKind {
  if (module.startsWith("./locales/")) return "locale";
  if (/^[A-Z][A-Z0-9_]*$/.test(name) && name === name.toUpperCase())
    return "constant";
  if (/^use[A-Z]/.test(name)) return "hook";
  if (/^[A-Z]/.test(name)) return "component";
  return "util";
}

/** meriyah 导出名（Identifier.name | StringLiteral.value 的显式收窄）。 */
function exportedName(
  node: { type: string; name?: string; value?: string } | null | undefined,
): string | undefined {
  if (node === null || node === undefined) return undefined;
  if (node.type === "Identifier") return node.name;
  if (node.type === "Literal" || node.type === "StringLiteral") return node.value;
  return undefined;
}

/**
 * barrel TS 源 → manifest（确定性：groups 按 module 排序，exports 按 name 排序）。
 * 解析失败（语法错/形态意外）MUST 抛错——调用方 fail-loud，绝不猜。
 */
export function extractManifest(barrelSource: string): ComponentManifest {
  const stripped = new Bun.Transpiler({ loader: "ts" }).transformSync(
    barrelSource,
  );
  const ast = js.parseModule(stripped, { next: true, ranges: true });
  const byModule = new Map<string, Set<string>>();
  /** `export * as <name>` 条目（形态即语义 ⇒ kind = namespace，不落名称分类）。 */
  const nsNames = new Map<string, Set<string>>();
  const add = (module: string, name: string, ns = false): void => {
    const set = byModule.get(module) ?? new Set<string>();
    set.add(name);
    byModule.set(module, set);
    if (ns) {
      const s = nsNames.get(module) ?? new Set<string>();
      s.add(name);
      nsNames.set(module, s);
    }
  };
  for (const node of ast.body) {
    if (node.type !== "ExportNamedDeclaration" && node.type !== "ExportAllDeclaration")
      continue;
    const source = node.source?.value;
    if (node.type === "ExportAllDeclaration") {
      // `export * as tokens from "./tokens"` → namespace 条目（exported 名）
      const nsName = exportedName(node.exported);
      if (typeof source === "string" && nsName !== undefined)
        add(source, nsName, true);
      continue;
    }
    if (typeof source !== "string") continue; // barrel 本地声明（当前为零，出现时按 module "(self)" 归组
    for (const spec of node.specifiers ?? []) {
      const name = exportedName(spec.exported);
      if (name !== undefined) add(source, name);
    }
  }
  const groups: ManifestGroup[] = [...byModule.entries()]
    .map(([module, names]) => ({
      module,
      exports: [...names]
        .sort()
        .map((name) => ({
          name,
          kind: nsNames.get(module)?.has(name)
            ? ("namespace" as const)
            : classifyExport(name, module),
        })),
    }))
    .sort((a, b) => (a.module < b.module ? -1 : a.module > b.module ? 1 : 0));
  return { schema: 1, truthSource: "src/index.ts", groups };
}

/** manifest → 确定性 JSON 文本（字节级可比较；无时间戳/环境值）。 */
export function renderManifestJson(manifest: ComponentManifest): string {
  return `${JSON.stringify(manifest, null, 2)}\n`;
}

/** dense 引用头（生成物身份声明；MUST NOT 手改正文的机读锚）。 */
export const DENSE_HEADER = `<!-- 生成物：${REGEN_COMMAND}；MUST NOT 手改（真源 = src/index.ts → component-manifest.json → 本文件） -->`;

/** manifest → dense Markdown 引用（agent 省 token 的组件索引，扁平单表按名排序）。 */
export function renderDenseIndex(manifest: ComponentManifest): string {
  const rows = manifest.groups
    .flatMap((g) => g.exports.map((e) => ({ ...e, module: g.module })))
    .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  const byKind = new Map<string, number>();
  for (const r of rows) byKind.set(r.kind, (byKind.get(r.kind) ?? 0) + 1);
  const summary = [...byKind.entries()]
    .sort()
    .map(([k, n]) => `${k} ${n}`)
    .join(" / ");
  const lines: string[] = [
    DENSE_HEADER,
    "# @alioth/components 组件索引（dense）",
    "",
    `> 真源 = \`Framework/frontend/components/src/index.ts\`（${manifest.groups.length} 源模块 / ${rows.length} 运行时导出：${summary}）。`,
    "> 本文件是 manifest 的确定性投影：改真源后重生成（见文件头命令），MUST NOT 手改。",
    "",
    "| 名称 | 类别 | 来源模块 |",
    "| --- | --- | --- |",
  ];
  for (const r of rows) lines.push(`| ${r.name} | ${r.kind} | ${r.module} |`);
  lines.push("");
  return lines.join("\n");
}

export interface ManifestDiffEntry {
  channel: "manifest-drift" | "dense-ref-drift";
  message: string;
}

/**
 * 期望 manifest ↔ 磁盘 manifest 文本 → drift 条目（新增/缺失逐项枚举；shape 违规单列）。
 * 磁盘文本非合法 JSON ⇒ 记为 drift（手改坏形态），不抛错。
 */
export function diffManifest(
  expected: ComponentManifest,
  diskText: string,
): { entries: ManifestDiffEntry[]; disk: ComponentManifest | null } {
  let disk: ComponentManifest;
  try {
    disk = JSON.parse(diskText) as ComponentManifest;
  } catch {
    return {
      entries: [
        {
          channel: "manifest-drift",
          message: "manifest 不是合法 JSON（重生成：见 --write）",
        },
      ],
      disk: null,
    };
  }
  const entries: ManifestDiffEntry[] = [];
  if (disk.schema !== 1 || disk.truthSource !== expected.truthSource) {
    entries.push({
      channel: "manifest-drift",
      message: `manifest 头部漂移（schema=${String(disk.schema)} / truthSource=${String(disk.truthSource)}；期望 ${expected.schema} / ${expected.truthSource}）`,
    });
  }
  const exp = new Map(
    expected.groups.map((g) => [g.module, new Map(g.exports.map((e) => [e.name, e.kind]))]),
  );
  const act = new Map(
    (disk.groups ?? []).map((g) => [
      g.module,
      new Map((g.exports ?? []).map((e) => [e.name, e.kind])),
    ]),
  );
  const modules = [...new Set([...exp.keys(), ...act.keys()])].sort();
  for (const mod of modules) {
    const e = exp.get(mod);
    const a = act.get(mod);
    if (e === undefined) {
      entries.push({
        channel: "manifest-drift",
        message: `manifest 多出源模块 ${mod}（${String(a?.size ?? 0)} 导出）`,
      });
      continue;
    }
    if (a === undefined) {
      entries.push({
        channel: "manifest-drift",
        message: `manifest 缺源模块 ${mod}（${e.size} 导出）`,
      });
      continue;
    }
    for (const [name, kind] of e) {
      const ak = a.get(name);
      if (ak === undefined)
        entries.push({
          channel: "manifest-drift",
          message: `manifest 缺导出 ${name}（${mod}，期望 kind=${kind}）`,
        });
      else if (ak !== kind)
        entries.push({
          channel: "manifest-drift",
          message: `manifest kind 漂移 ${mod}::${name}（${ak} ≠ ${kind}）`,
        });
    }
    for (const name of a.keys())
      if (!e.has(name))
        entries.push({
          channel: "manifest-drift",
          message: `manifest 多出导出 ${name}（${mod}）`,
        });
  }
  return { entries, disk };
}
