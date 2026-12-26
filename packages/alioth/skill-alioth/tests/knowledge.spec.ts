import { createHash } from "node:crypto";
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { loadAdapter, parseAdapterDocument } from "../src/adapter.ts";
import {
  ADAPTER_SOP_SKILLS,
  checkKnowledgeSourceDrift,
  extractCoreRulesSummary,
  getKnowledgeManifest,
  listKnowledgeCatalog,
  MAX_SOP_PRELOAD_CHARS,
  MAX_STEP_ENRICH_CHARS,
  readKnowledgeDoc,
  truncateAtBoundary,
} from "../src/knowledge.ts";
import { enrichStepInstruction } from "../src/knowledge.ts";
import {
  ADAPTER_TOOL_TO_DSH,
  ADAPTER_TOOL_VOCABULARY,
  MANUAL_ADAPTER_TOOLS,
} from "../src/mapping.ts";

const tempDirs: string[] = [];
function makeTemp(): string {
  const d = path.join(
    tmpdir(),
    `skill-knowledge-test-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2)}`,
  );
  mkdirSync(d, { recursive: true });
  tempDirs.push(d);
  return d;
}
afterEach(() => {
  while (tempDirs.length > 0)
    rmSync(tempDirs.pop() as string, { recursive: true, force: true });
});

describe("consumer knowledge pack integrity & hygiene", () => {
  it("has only consumer-safe whitelisted skills with valid sha256 and zero internal paths", async () => {
    const manifest = getKnowledgeManifest();
    expect(manifest.sourceRevision).toMatch(/^[0-9a-f]{40}$/);
    const names = Object.keys(manifest.skills);
    expect(names.length).toBeGreaterThanOrEqual(9);
    for (const required of [
      "frontend-form-single-source",
      "debug-frontend-change-not-effective",
      "alioth-mobile",
    ]) {
      expect(names, required).toContain(required);
    }
    // Platform-dev-only workflow skills MUST NOT ship in this pack.
    for (const forbidden of [
      "parallel",
      "dag-safe-commit-rewrite",
      "shared-checkout-commit-survival",
      "alioth-pj-join-loop-recovery",
      "gate-triage-dispatch",
    ]) {
      expect(names).not.toContain(forbidden);
    }

    for (const name of names) {
      const entry = manifest.skills[name] as {
        description: string;
        path: string;
        sha256: string;
        sourcePath: string;
        sourceSha256: string;
      };
      expect(entry.sourceSha256).toMatch(/^[0-9a-f]{64}$/);
      expect(
        entry.sourcePath.startsWith(".agents/skills/") ||
          entry.sourcePath.startsWith(".omp/rules/"),
      ).toBe(true);

      // Read across multiple pages to verify sha256 integrity AND full content reassembly.
      let offset = 0;
      let assembled = "";
      let guard = 0;
      for (;;) {
        expect(guard++).toBeLessThan(50);
        const page = await readKnowledgeDoc({ name, offset, maxChars: 700 });
        expect(page.mode).toBe("document");
        assembled += page.content;
        offset = page.nextOffset;
        if (page.done) break;
        expect(page.nextOffset).toBeGreaterThan(0);
      }
      expect(createHash("sha256").update(assembled, "utf8").digest("hex")).toBe(entry.sha256);
      expect(assembled.length).toBeGreaterThan(500);
      expect(assembled).not.toContain("docs/specs/");
      expect(/appcreator|app-creator/i.test(assembled)).toBe(false);
      expect(assembled).not.toContain("alioth-pj-join-loop");
      expect(assembled).not.toContain("dag-safe-commit-rewrite");
      expect(assembled).not.toContain("shared-checkout-");
    }
  });

  it("extracts core rule sections and truncates on clean boundaries", () => {
    const md = [
      "---",
      "name: demo",
      "description: demo",
      "---",
      "# Demo SOP",
      "",
      "## 背景",
      "这是背景说明，不含硬规则。",
      "",
      "## 硬性规则",
      "1. 字段 MUST 单一来源。",
      "2. 禁止提交二次读取。",
      "",
      "## 验收",
      "运行类型检查并核对 payload。",
    ].join("\n");
    const summary = extractCoreRulesSummary(md, MAX_SOP_PRELOAD_CHARS);
    expect(summary).toContain("硬性规则");
    expect(summary).toContain("单一来源");
    expect(summary).not.toContain("这是背景说明");
    const truncated = truncateAtBoundary("第一句完整。第二句完整。第三句很长很长", 12);
    expect(truncated.length).toBeLessThanOrEqual(12);
    expect(truncated.endsWith("。")).toBe(true);
    expect(truncated).not.toContain("第三句");
  });

  it("auto-preloads mapped SOP core rules into every vendored adapter step without duplication or internal commands", async () => {
    const vendorDir = fileURLToPath(
      new URL("../../env-alioth/vendor", import.meta.url),
    );
    const adaptersDir = path.join(vendorDir, "skill-adapters");
    const adapterFiles = readdirSync(adaptersDir)
      .filter((f) => f.endsWith(".yaml") && !f.startsWith("_"))
      .sort();
    expect(adapterFiles.length).toBeGreaterThanOrEqual(6);
    for (const file of adapterFiles) {
      const pureSource = readFileSync(path.join(adaptersDir, file), "utf8");
      const pure = parseAdapterDocument(pureSource, file);
      const first = await loadAdapter(vendorDir, file);
      const second = await loadAdapter(vendorDir, file);
      const pureSteps = pure.tracks.flatMap((t) => t.steps);
      const firstSteps = first.tracks.flatMap((t) => t.steps);
      const secondSteps = second.tracks.flatMap((t) => t.steps);
      expect(firstSteps.length).toBe(pureSteps.length);
      expect(firstSteps.map((s) => s.instruction)).toEqual(
        secondSteps.map((s) => s.instruction),
      );
      expect(ADAPTER_SOP_SKILLS[first.name]?.length ?? 0).toBeGreaterThan(0);
      firstSteps.forEach((step, index) => {
        const base = pureSteps[index]?.instruction ?? "";
        const added = step.instruction.length - base.length;
        expect(added, `${file} step ${step.id}`).toBeGreaterThan(0);
        expect(added, `${file} step ${step.id}`).toBeLessThanOrEqual(
          MAX_STEP_ENRICH_CHARS,
        );
        expect(step.instruction, `${file} step ${step.id}`).toContain(
          `<!-- alioth-sop-preload:${first.name} -->`,
        );
        expect(
          step.instruction.split(`<!-- alioth-sop-preload:${first.name} -->`).length,
        ).toBe(2);
        expect(step.instruction).toContain("自动预载 SOP 核心规则");
        const addedText = step.instruction.slice(base.length);
        expect(addedText).not.toContain("docs/specs/");
        // 禁令只针对消费侧注入段（防注入夹带命令）；上游 adapter 原文（如「禁止 CREATE TABLE」）不在本门禁范围。
        expect(addedText).not.toMatch(/git\s+(push|merge|rebase|commit)/i);
        expect(addedText).not.toMatch(/\bp\s*s\s*q\s*l\b/i);
        expect(addedText).not.toMatch(/\b(CREATE|ALTER|DROP)\s+TABLE\b/i);
        // Idempotent re-enrichment over an already enriched instruction.
        expect(
          enrichStepInstruction(first.name, {
            instruction: step.instruction,
            tools: step.tools,
          }),
        ).toBe(step.instruction);
      });
    }
  });

  it("catalog lists whitelisted descriptions and rejects unknown names and traversal refs", async () => {
    const cat = await readKnowledgeDoc();
    expect(cat.mode).toBe("catalog");
    expect(cat.done).toBe(true);
    for (const item of listKnowledgeCatalog())
      expect(cat.content).toContain(item.name);

    await expect(readKnowledgeDoc({ name: "parallel" })).rejects.toThrow(
      /未知消费侧知识技能/,
    );
    await expect(
      readKnowledgeDoc({ name: "../common-infra-first" }),
    ).rejects.toThrow(/未知消费侧知识技能/);
    await expect(
      readKnowledgeDoc({
        name: "common-infra-first",
        ref: "../../../manifest.json",
      }),
    ).rejects.toThrow();
    await expect(
      readKnowledgeDoc({ name: "common-infra-first", ref: "/etc/hosts" }),
    ).rejects.toThrow();
  });

  it("detects bundled document tamper via sha256 and reports upstream source drift on a source root", async () => {
    const manifest = getKnowledgeManifest();
    const srcDir = path.resolve(
      path.dirname(new URL(import.meta.url).pathname),
      "../src/data/skills",
    );
    const copyDir = path.join(makeTemp(), "skills-copy");
    cpSync(srcDir, copyDir, { recursive: true });
    const target = path.join(copyDir, "common-infra-first", "SKILL.md");
    writeFileSync(target, `${readFileSync(target, "utf8")}\nTAMPERED`);
    await expect(
      readKnowledgeDoc({ name: "common-infra-first" }, copyDir),
    ).rejects.toThrow(/sha256/);

    // Build a synthetic upstream source tree matching ONLY the first skill's sha.
    const srcRoot = makeTemp();
    const firstName = "common-infra-first";
    const firstEntry = manifest.skills[firstName];
    if (firstEntry === undefined) throw new Error("missing manifest entry");
    const srcPath = path.join(srcRoot, firstEntry.sourcePath);
    mkdirSync(path.dirname(srcPath), { recursive: true });
    // Write exact bytes from our manifest sha cannot be fabricated — test both source_missing and drifted deterministically:
    writeFileSync(srcPath, "different upstream content");
    const rows = checkKnowledgeSourceDrift(srcRoot);
    const firstRow = rows.find((r) => r.skill === firstName);
    expect(firstRow?.status).toBe("drifted");
    expect(firstRow?.actualSha).toMatch(/^[0-9a-f]{64}$/);
    expect(
      rows.filter((r) => r.status === "source_missing").length,
    ).toBeGreaterThan(0);

    // Happy in_sync row via custom test manifest with sha of what we actually wrote.
    const customManifest = {
      ...manifest,
      skills: {
        testitem: {
          description: "x",
          path: "testitem/SKILL.md",
          sha256: "",
          sourcePath: "custom/source.md",
          sourceSha256: createHash("sha256")
            .update("exact upstream bytes")
            .digest("hex"),
        },
      },
    };
    mkdirSync(path.join(srcRoot, "custom"), { recursive: true });
    writeFileSync(
      path.join(srcRoot, "custom", "source.md"),
      "exact upstream bytes",
    );
    const okRows = checkKnowledgeSourceDrift(srcRoot, customManifest);
    expect(okRows).toEqual([
      expect.objectContaining({ skill: "testitem", status: "in_sync" }),
    ]);
  });
});

describe("loadAdapter instruction enrichment and mapping integrity", () => {
  it("enriches runtime loadAdapter instructions with iron rules and skill tool pointers but keeps parseAdapterDocument pure", async () => {
    const dir = makeTemp();
    mkdirSync(path.join(dir, "skill-adapters"), { recursive: true });
    const yaml = [
      "name: alioth-service",
      "description: probe",
      'version: "1.0"',
      "tracks:",
      "  - name: T",
      "    steps:",
      '      - id: "1.1"',
      '        instruction: "生成 DTO 接口与 reference 关系映射"',
      "        tools: [read_file, write_file]",
      "        gates: []",
    ].join("\n");
    writeFileSync(path.join(dir, "skill-adapters", "probe.yaml"), yaml);
    const loaded = await loadAdapter(dir, "probe.yaml");
    const step = loaded.tracks[0]?.steps[0];
    expect(step?.instruction).toContain("运行时领域铁律");
    expect(step?.instruction).toContain("ReferenceSelect");
    expect(step?.instruction).toContain("serde");
    expect(step?.instruction).toContain("alioth_skill_ref_read");
    expect(step?.instruction).toContain("alioth-service-request-dto-payload");
    expect(step?.instruction).not.toContain("docs/specs/");
    expect(step?.instruction).toContain("自动预载 SOP 核心规则");
    const pureInstruction = "生成 DTO 接口与 reference 关系映射";
    const added = (step?.instruction.length ?? 0) - pureInstruction.length;
    expect(added).toBeGreaterThan(0);
    expect(added).toBeLessThanOrEqual(MAX_STEP_ENRICH_CHARS);
    expect(
      (step?.instruction ?? "").split("<!-- alioth-sop-preload:alioth-service -->").length,
    ).toBe(2);
    const preloadIndex = (step?.instruction ?? "").indexOf("<!-- alioth-sop-preload:alioth-service -->");
    expect((step?.instruction ?? "").length - preloadIndex).toBeLessThanOrEqual(
      MAX_SOP_PRELOAD_CHARS + 120,
    );

    // Pure parser unchanged for static analysis tools.
    const pure = parseAdapterDocument(yaml, "probe.yaml");
    expect(pure.tracks[0]?.steps[0]?.instruction).toBe(
      "生成 DTO 接口与 reference 关系映射",
    );
    // Idempotent enrichment.
    expect(
      enrichStepInstruction("alioth-service", {
        instruction: step?.instruction ?? "",
        tools: ["read_file"],
      }),
    ).toBe(step?.instruction);
  });

  it("maps visual_verify/lint_file to real tools and manual entries cite no unshipped skills", () => {
    expect(ADAPTER_TOOL_TO_DSH.read_file).toContain("alioth_skill_ref_read");
    expect(ADAPTER_TOOL_TO_DSH.visual_verify).toEqual(["alioth_visual_verify"]);
    expect(ADAPTER_TOOL_TO_DSH.lint_file).toEqual(["alioth_lint_file"]);
    for (const key of ["visual_verify", "lint_file"]) {
      expect(MANUAL_ADAPTER_TOOLS[key]).toBeUndefined();
    }
    // Completeness vs vocabulary unchanged: every vocab item still mapped or manual, never both.
    for (const t of ADAPTER_TOOL_VOCABULARY) {
      const mapped = ADAPTER_TOOL_TO_DSH[t] !== undefined;
      const manual = MANUAL_ADAPTER_TOOLS[t] !== undefined;
      expect(
        mapped !== manual,
        `tool ${t} must be exactly one of mapped/manual`,
      ).toBe(true);
    }
    for (const [tool, reason] of Object.entries(MANUAL_ADAPTER_TOOLS)) {
      expect(reason, tool).not.toMatch(/ego-browser 技能|技能目视验证/);
      expect(reason.length, tool).toBeGreaterThan(8);
    }
  });
});
