/**
 * Consumer domain knowledge pack: self-contained SOP documents distilled from
 * AliothMeta sources, bundled inside the package and integrity-pinned by
 * `manifest.json` (sha256 per bundled file + upstream sourceSha256).
 *
 * Design boundaries:
 * - Consumer-safe ONLY: no internal platform git/parallel/checkout workflow skills,
 *   and no `docs/specs/` paths that don't exist in a consumer workspace.
 * - Accessed ONLY via `readKnowledgeDoc` (or its tool wrapper): `name` MUST be an
 *   exact key in `manifest.json` (never a raw directory name from user input), and
 *   `ref` MUST canonicalize inside that skill's directory — so it is safe to expose
 *   inside guarded workflow steps without widening `guard`'s filesystem roots.
 * - Step prompt enrichment (`enrichStepInstruction`) injects a SHORT iron-rule
 *   brief + knowledge names into `instruction` and relies on the model calling
 *   `alioth_skill_ref_read` for full text — it never relies on `inputs` inlining
 *   (which caps content and only reads under preProcRoot).
 * - Adapter load also auto-preloads core rule sections from mapped vendored
 *   SOPs (`preloadSopRulesForAdapter`, <=2000 chars, integrity-checked via
 *   `readKnowledgeDoc`) so rules reach the step context without a model tool call.
 * @module @dsh-alioth/skill-alioth/knowledge
 */

import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

interface KnowledgeManifestEntry {
  readonly description: string;
  readonly path: string;
  readonly sha256: string;
  readonly sourcePath: string;
  readonly sourceSha256: string;
}

export interface KnowledgeManifest {
  readonly schemaVersion: number;
  readonly sourceRevision: string;
  readonly skills: Readonly<Record<string, KnowledgeManifestEntry>>;
}

export interface KnowledgeDocRequest {
  readonly name?: string;
  readonly ref?: string;
  readonly offset?: number;
  readonly maxChars?: number;
}

export interface KnowledgeDocResult {
  readonly ok: true;
  readonly mode: "catalog" | "document";
  readonly name: string;
  readonly description: string;
  readonly content: string;
  readonly totalChars: number;
  readonly offset: number;
  readonly nextOffset: number;
  readonly done: boolean;
  readonly refs: readonly string[];
  readonly availableSkills: readonly string[];
  readonly sourceSha256: string;
  readonly sha256: string;
}

const DEFAULT_PAGE_CHARS = 8_000;
const MAX_PAGE_CHARS = 16_000;
const DATA_DIR = fileURLToPath(new URL("./data/skills/", import.meta.url));

let cachedManifest: KnowledgeManifest | undefined;

export function getKnowledgeManifest(): KnowledgeManifest {
  if (cachedManifest !== undefined) return cachedManifest;
  const raw = readFileSync(path.join(DATA_DIR, "manifest.json"), "utf8");
  const parsed = JSON.parse(raw) as KnowledgeManifest;
  if (
    parsed === null ||
    typeof parsed !== "object" ||
    parsed.schemaVersion !== 1 ||
    typeof parsed.skills !== "object" ||
    parsed.skills === null ||
    Array.isArray(parsed.skills)
  ) {
    throw new Error(
      "skill-alioth knowledge manifest malformed (expected schemaVersion 1 mapping)",
    );
  }
  cachedManifest = parsed;
  return parsed;
}

function sha256Hex(text: string): string {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

/** Return sorted catalog descriptions from the pinned manifest (never scans arbitrary fs dirs). */
export function listKnowledgeCatalog(): readonly {
  name: string;
  description: string;
}[] {
  const m = getKnowledgeManifest();
  return Object.entries(m.skills)
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([name, entry]) => ({ name, description: entry.description }));
}

/**
 * Read one whitelisted knowledge document (or catalog when `name` omitted).
 * Throws on unknown name, path traversal, or sha256 integrity mismatch — the
 * caller tool wrapper turns thrown errors into tool error results.
 */
export async function readKnowledgeDoc(
  request: KnowledgeDocRequest = {},
  dataDir?: string,
): Promise<KnowledgeDocResult> {
  const baseDir = dataDir ?? DATA_DIR;
  const manifest =
    dataDir === undefined
      ? getKnowledgeManifest()
      : (JSON.parse(
          readFileSync(path.join(dataDir, "manifest.json"), "utf8"),
        ) as KnowledgeManifest);
  const available = Object.keys(manifest.skills).sort();
  const listCat = () =>
    available.map((n) => ({ name: n, description: manifest.skills[n]?.description ?? "" }));
  const name = (request.name ?? "").trim();
  if (name === "") {
    const catalogText = listCat()
      .map((item) => `- ${item.name}：${item.description}`)
      .join("\n");
    const catalogLines = [
      "可读取的消费侧领域 SOP 目录（传 name 读取全文）：",
      catalogText,
    ];
    const joined = catalogLines.join("\n");
    return {
      ok: true,
      mode: "catalog",
      name: "",
      description: "",
      content: joined,
      totalChars: joined.length,
      offset: 0,
      nextOffset: joined.length,
      done: true,
      refs: [],
      availableSkills: available,
      sourceSha256: "",
      sha256: "",
    };
  }
  if (!Object.prototype.hasOwnProperty.call(manifest.skills, name)) {
    throw new Error(
      `未知消费侧知识技能 '${name}'（仅允许清单内技能：${available.join(", ")}）`,
    );
  }
  const entry = manifest.skills[name];
  if (entry === undefined) {
    throw new Error(`未知消费侧知识技能 '${name}'`);
  }
  const ref = (request.ref ?? "").trim();
  let targetPath: string;
  let relLabel: string;
  if (ref === "" || ref === "SKILL.md") {
    targetPath = path.resolve(baseDir, entry.path);
    relLabel = "SKILL.md";
  } else {
    if (
      path.isAbsolute(ref) ||
      ref.startsWith("\\") ||
      ref.split(/[\\/]+/).includes("..")
    ) {
      throw new Error(`非法参考路径 '${ref}'（禁止绝对路径与 .. 段）`);
    }
    const skillDir = path.resolve(baseDir, path.dirname(entry.path));
    targetPath = path.resolve(skillDir, ref);
    const rel = path.relative(skillDir, targetPath);
    if (rel.startsWith("..") || path.isAbsolute(rel)) {
      throw new Error(`参考路径越出技能目录：${ref}`);
    }
    relLabel = rel;
  }
  if (!targetPath.startsWith(path.resolve(baseDir) + path.sep)) {
    throw new Error("解析路径越出知识包根目录");
  }
  const text = await readFile(targetPath, "utf8");
  // Integrity check applies to primary SKILL.md (references are optional future files).
  if (relLabel === "SKILL.md" && sha256Hex(text) !== entry.sha256) {
    throw new Error(
      `知识包文件 ${name} 完整性校验失败（sha256 与 manifest 不符）`,
    );
  }
  const totalChars = text.length;
  const offset = Math.max(
    0,
    Math.min(totalChars, Math.trunc(request.offset ?? 0) || 0),
  );
  const maxChars = Math.max(
    500,
    Math.min(
      MAX_PAGE_CHARS,
      Math.trunc(request.maxChars ?? DEFAULT_PAGE_CHARS) || DEFAULT_PAGE_CHARS,
    ),
  );
  const content = text.slice(offset, Math.min(totalChars, offset + maxChars));
  const nextOffset = offset + content.length;
  return {
    ok: true,
    mode: "document",
    name,
    description: entry.description,
    content,
    totalChars,
    offset,
    nextOffset,
    done: nextOffset >= totalChars,
    refs: [relLabel],
    availableSkills: available,
    sourceSha256: entry.sourceSha256,
    sha256: entry.sha256,
  };
}

export interface KnowledgeSourceDriftRow {
  readonly skill: string;
  readonly status: "in_sync" | "drifted" | "source_missing";
  readonly recordedSha: string;
  readonly actualSha: string | null;
}

/** Compare recorded upstream sourceSha256 against files in a given source checkout root. */
export function checkKnowledgeSourceDrift(
  sourceRoot: string,
  manifest: KnowledgeManifest = getKnowledgeManifest(),
): readonly KnowledgeSourceDriftRow[] {
  return Object.entries(manifest.skills)
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([skill, entry]) => {
      const rootResolved = path.resolve(sourceRoot) + path.sep;
      const srcFile = path.resolve(sourceRoot, entry.sourcePath);
      if (!srcFile.startsWith(rootResolved) || !existsSync(srcFile)) {
        return { skill, status: "source_missing" as const, recordedSha: entry.sourceSha256, actualSha: null };
      }
      const actual = createHash("sha256").update(readFileSync(srcFile)).digest("hex");
      return {
        skill,
        status: actual === entry.sourceSha256 ? "in_sync" as const : "drifted" as const,
        recordedSha: entry.sourceSha256,
        actualSha: actual,
      };
    });
}

interface StepKnowledgeShape {
  readonly instruction: string;
  readonly tools: readonly string[];
}

/** Select <=3 relevant bundled knowledge SOPs for a step, with concrete reasons. */
function knowledgeRefsForStep(
  adapterName: string,
  step: StepKnowledgeShape,
): readonly { name: string; reason: string }[] {
  const text = `${adapterName} ${step.instruction}`;
  const toolsText = step.tools.join(" ");
  const out: { name: string; reason: string }[] = [];
  const push = (name: string, reason: string): void => {
    if (out.length < 3 && !out.some((e) => e.name === name))
      out.push({ name, reason });
  };
  if (
    adapterName === "alioth-service" ||
    /DTO|Request|Service|接口|api|API/.test(text)
  ) {
    push(
      "alioth-service-request-dto-payload",
      "Request DTO 完整字段与 id 字符串契约，防 400 missing field",
    );
  }
  if (
    /映射|本体|ontology|mapping|relation|关系|reference|外键/i.test(text) ||
    adapterName === "alioth-service"
  ) {
    push(
      "alioth-ontology-mapping",
      "字段映射、reference_config 方向（m2o/m2n/hm）与裸表名规范",
    );
  }
  if (
    /附件|attachment/i.test(text) ||
    (adapterName === "alioth-gui" && /表单|form/i.test(text))
  ) {
    push(
      "attachment-manager-standard",
      "附件交互、删除确认与软删清理归属引用标准",
    );
  }
  if (
    /滚动|overflow|高度|Tab|布局|layout|CSS|样式/i.test(text) ||
    adapterName === "alioth-block"
  ) {
    push(
      "alioth-content-scroll-calibration",
      "内容区滚动锁定与多面板高度链校准",
    );
    push("css-prototype-debug", "CSS 覆盖、flex 宽度错配与真实计算样式排查");
  }
  if (
    toolsText.includes("write") ||
    adapterName === "alioth-gui" ||
    adapterName === "alioth-module"
  ) {
    push(
      "common-infra-first",
      "crud/composables 复用、ReferenceSelect 与 id 为 string 铁律",
    );
  }
  return out;
}

/**
 * Verbatim four numbered rules from Meta `Meta/backend/app-agent/src/skills/iron_rules.md`
 * (upstream injects the whole block into every skill step via `include_str!`).
 * Parity pinned by `tests/iron-rules-sync.spec.ts` against the vendored file.
 */
export const IRON_RULES_TEXT = [
  '1. **复用优先与引用选择**：前端写面优先经 crud 通用面与 `@alioth/composables`；引用/外键字段选择器 MUST 用 `ReferenceSelect`（禁止自写裸 input/静态下拉模拟引用选择）；id 语义一律 `string`（禁止 number 截断雪花/长 id）。',
  '2. **Request DTO 完整字段（`serde` 契约）**：生成 Service 的 HTTP 写接口 Request DTO 没有 `serde(default)`——调用 create/update MUST 提交完整字段集（不得省略无 default 的字段，否则 400 `missing field`）；Rust 结构体字段名/serde rename 必须与 DTO 契约逐字对齐；`field_type="reference"` 关系字段必须带完整 `reference_config`（`target_table` + 非空 `local_key`/`junction_table`）。',
  '3. **附件管理统一标准**：凡涉及单据附件 MUST 含「附件入口按钮 + 附件列表 + 缩略图预览 + 预览/下载/删除按钮 + 删除二次确认弹窗 + 点击遮罩关闭」；删除走软删并同步清理归属单据附件引用，不得留孤儿引用。',
  '4. **内容区滚动与壳契约**：Gateway/OpenActivity 内容区不支持整页滚动——多数据面须锁定容器高度并内部滚动（`content-scroll` 门禁会拦）；App 壳 Tab 表一律 import 派生件 `llm-tsx/generated/app-tabs`，禁止手写三表 Tabs；OA/native 壳按 Host Profile 分派，禁在 OpenActivity 写 `host: "openactivity"` 到 app.json。',
].join("\n");



const KNOWLEDGE_MARKER = "## 运行时领域铁律（消费侧知识包注入）";

/** Per-adapter vendored SOP mapping used for automatic step-rule preloading. */
export const ADAPTER_SOP_SKILLS: Readonly<Record<string, readonly string[]>> = {
  "alioth-service": [
    "alioth-service-request-dto-payload",
    "alioth-ontology-mapping",
  ],
  "alioth-gui": [
    "common-infra-first",
    "frontend-form-single-source",
    "attachment-manager-standard",
  ],
  "alioth-module": [
    "common-infra-first",
    "alioth-content-scroll-calibration",
    "css-prototype-debug",
  ],
  "alioth-block": [
    "alioth-content-scroll-calibration",
    "css-prototype-debug",
  ],
  "alioth-design-directions": ["css-prototype-debug"],
  "alioth-app": [
    "alioth-content-scroll-calibration",
    "css-prototype-debug",
  ],
  "alioth-compose": [
    "alioth-ontology-mapping",
    "alioth-service-request-dto-payload",
  ],
  "mini-write": ["common-infra-first"],
  "mini-readonly": ["common-infra-first"],
};

export const MAX_SOP_PRELOAD_CHARS = 2_000;
export const MAX_STEP_ENRICH_CHARS = 4_200;

interface RuleSection {
  readonly heading: string;
  readonly body: string;
}

const CORE_RULE_PATTERN = /铁律|MUST|禁止|NEVER|红线|硬门禁|不可协商|硬性规则/;

/** Extract `##` / `###` sections from a Markdown skill document. */
function splitRuleSections(markdown: string): readonly RuleSection[] {
  const withoutFrontmatter = markdown.replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n/, "");
  const lines = withoutFrontmatter.split(/\r?\n/);
  const sections: RuleSection[] = [];
  let heading: string | null = null;
  let body: string[] = [];
  const flush = (): void => {
    if (heading === null) return;
    const text = body.join("\n").trim();
    sections.push({ heading, body: text });
  };
  for (const line of lines) {
    const match = /^#{2,3}\s+(.+?)\s*$/.exec(line);
    if (match !== null) {
      flush();
      heading = line.trim();
      body = [];
    } else if (heading !== null) {
      body.push(line);
    }
  }
  flush();
  return sections;
}

/** Truncate at a line or sentence boundary so no half-sentence fragment survives. */
export function truncateAtBoundary(text: string, maxChars: number): string {
  if (maxChars <= 0) return "";
  if (text.length <= maxChars) return text;
  const slice = text.slice(0, maxChars);
  const newline = slice.lastIndexOf("\n");
  if (newline >= Math.floor(maxChars * 0.4)) {
    return slice.slice(0, newline).trimEnd();
  }
  const sentence = slice.match(/[\s\S]*[。！？；.!?;]/);
  if (sentence !== null && sentence[0].length >= Math.floor(maxChars * 0.4)) {
    return sentence[0].trimEnd();
  }
  return slice.replace(/\s+\S*$/, "").trimEnd();
}

/**
 * Extract the core-rule summary from a Markdown SOP: sections whose heading or
 * body carries MUST/禁止/铁律 etc.; falls back to the first substantive section.
 */
export function extractCoreRulesSummary(
  markdown: string,
  maxChars: number = MAX_SOP_PRELOAD_CHARS,
): string {
  const sections = splitRuleSections(markdown);
  const matching = sections.filter(
    (section) => CORE_RULE_PATTERN.test(section.heading) || CORE_RULE_PATTERN.test(section.body),
  );
  const picked = matching.length > 0 ? matching : sections.slice(0, 1);
  const seen = new Set<string>();
  const chunks: string[] = [];
  for (const section of picked) {
    const chunk = `${section.heading}\n${section.body}`.trim();
    const key = chunk.replace(/\s+/g, " ").trim();
    if (chunk === "" || seen.has(key)) continue;
    seen.add(key);
    chunks.push(chunk);
  }
  return truncateAtBoundary(chunks.join("\n\n"), maxChars);
}

/** Read one full bundled SOP through the integrity-checked knowledge reader. */
async function readFullKnowledgeDocText(name: string): Promise<string> {
  let offset = 0;
  let text = "";
  for (let i = 0; i < 100; i++) {
    const page = await readKnowledgeDoc({ name, offset, maxChars: MAX_PAGE_CHARS });
    text += page.content;
    offset = page.nextOffset;
    if (page.done) return text;
  }
  throw new Error(`知识包技能 ${name} 分页读取未收敛`);
}

/**
 * Automatically preload core rules for an adapter from its mapped vendored
 * SKILL.md documents. Throws fail-closed on manifest/sha integrity errors.
 */
export async function preloadSopRulesForAdapter(
  adapterName: string,
  maxChars: number = MAX_SOP_PRELOAD_CHARS,
): Promise<string> {
  const names = ADAPTER_SOP_SKILLS[adapterName] ?? [];
  if (names.length === 0) return "";
  const sections: string[] = [];
  for (const name of names) {
    const fullText = await readFullKnowledgeDocText(name);
    const summary = extractCoreRulesSummary(fullText, maxChars);
    if (summary !== "") {
      sections.push(`### SOP 核心规则：${name}\n${summary}`);
    }
  }
  return truncateAtBoundary(sections.join("\n\n"), maxChars);
}

function sopPreloadMarker(adapterName: string): string {
  return `<!-- alioth-sop-preload:${adapterName} -->`;
}

/** Enrich a step instruction with concise iron rules + exact tool pointers for full SOPs. */
export function enrichStepInstruction(
  adapterName: string,
  step: StepKnowledgeShape,
  preloadedSopRules?: string,
): string {
  if (
    step.instruction.includes(KNOWLEDGE_MARKER) ||
    step.instruction.includes("<!-- alioth-sop-preload:")
  ) {
    return step.instruction;
  }
  const refs = knowledgeRefsForStep(adapterName, step);
  const refLines =
    refs.length > 0
      ? refs.map((r) => `- name: "${r.name}" — ${r.reason}`).join("\n")
      : '- 需要字段/组件复用规范时可传 name: "common-infra-first"';
  const baseSuffix = `\n\n${KNOWLEDGE_MARKER}\n${IRON_RULES_TEXT}\n需要详细 SOP 时调用 alioth_skill_ref_read 工具读取全文（不传 name 返回目录，传 name 分页返回正文，支持 offset/maxChars 翻页）：\n${refLines}`;
  let suffix = baseSuffix;
  const preloaded = (preloadedSopRules ?? "").trim();
  const marker = sopPreloadMarker(adapterName);
  if (preloaded !== "") {
    const header = `\n\n${marker}\n## 自动预载 SOP 核心规则（${adapterName}）\n`;
    const budget = Math.min(
      MAX_SOP_PRELOAD_CHARS,
      MAX_STEP_ENRICH_CHARS - baseSuffix.length - header.length,
    );
    const capped = truncateAtBoundary(preloaded, budget);
    if (capped !== "") {
      suffix += `${header}${capped}`;
    }
  }
  return `${step.instruction}${suffix}`;
}
