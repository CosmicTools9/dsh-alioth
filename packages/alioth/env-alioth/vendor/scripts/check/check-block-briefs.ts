#!/usr/bin/env bun
/** block-briefs.json 模板契约：注册 id 或 custom+理由，禁止 capability 占位残留。 */
import { readdirSync } from "node:fs";
import { basename, join } from "node:path";
import { defineCheck, type Violation } from "./lib/check-interface";

const REGISTRY = ".agents/skills/alioth-module/references/assembly-templates";

function templateIds(root: string): Set<string> {
  return new Set(
    readdirSync(join(root, REGISTRY))
      .filter((name) => name.endsWith(".json"))
      .map((name) => basename(name, ".json")),
  );
}

export function validateBrief(
  root: string,
  path: string,
  text: string,
): Violation[] {
  let doc: Record<string, unknown>;
  try {
    const parsed = JSON.parse(text) as unknown;
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed))
      throw new Error("top-level");
    doc = parsed as Record<string, unknown>;
  } catch {
    return [{ path, message: "block-briefs.json 顶层必须是 JSON 对象" }];
  }
  const violations: Violation[] = [];
  const template = doc.template;
  if (typeof template !== "string" || template.trim() === "") {
    violations.push({
      path,
      message: "缺少非空 template（注册 id 或 custom）",
    });
  } else if (template !== "custom" && !templateIds(root).has(template)) {
    violations.push({
      path,
      message: `未注册 template「${template}」；可用 ${[...templateIds(root)].join(", ")} 或 custom`,
    });
  }
  if (template === "custom") {
    const reason = doc.templateReason;
    if (typeof reason !== "string" || reason.trim() === "") {
      violations.push({
        path,
        message: "template=custom 时必须填写非空 templateReason",
      });
    }
  }
  if (!Array.isArray(doc.blocks)) {
    violations.push({ path, message: "blocks 必须是数组" });
  } else {
    for (const [index, block] of doc.blocks.entries()) {
      if (typeof block !== "object" || block === null) {
        violations.push({ path, message: `blocks[${index}] 必须是对象` });
        continue;
      }
      const id = (block as Record<string, unknown>).id;
      if (typeof id !== "string" || id.trim() === "") {
        violations.push({ path, message: `blocks[${index}].id 必须非空` });
      } else if (id.includes("<capability:")) {
        violations.push({
          path,
          message: `blocks[${index}].id 残留模板占位符「${id}」`,
        });
      }
    }
  }
  return violations;
}

const gate = defineCheck({
  id: "block-briefs-contract",
  label: "block-briefs.json 模板契约",
  enforcement: "always",
  predicate: (ctx) => {
    const path = ctx.argv[0];
    if (!path)
      return [
        { path: "(args)", message: "必须传入仓库相对 block-briefs.json 路径" },
      ];
    return validateBrief(ctx.root, path, ctx.readText(path));
  },
  selfTest() {
    const root = process.cwd();
    const validNamed = JSON.stringify({
      module: "m",
      template: "approval-tracking",
      blocks: [{ id: "approval-list" }],
    });
    const validCustom = JSON.stringify({
      module: "m",
      template: "custom",
      templateReason: "无同构模板",
      blocks: [],
    });
    const cases: Array<[string, number]> = [
      [validNamed, 0],
      [validCustom, 0],
      [JSON.stringify({ module: "m", blocks: [] }), 1],
      [JSON.stringify({ module: "m", template: "unknown", blocks: [] }), 1],
      [JSON.stringify({ module: "m", template: "custom", blocks: [] }), 1],
      [
        JSON.stringify({
          module: "m",
          template: "approval-tracking",
          blocks: [{ id: "<capability:queue-list>" }],
        }),
        1,
      ],
      ["not-json", 1],
    ];
    let failed = 0;
    for (const [index, [text, expected]] of cases.entries()) {
      const actual =
        validateBrief(root, "fixture/block-briefs.json", text).length === 0
          ? 0
          : 1;
      const ok = actual === expected;
      if (!ok) failed += 1;
      console.log(`${ok ? "PASS" : "FAIL"} brief 自测 ${index + 1}`);
    }
    return failed === 0 ? 0 : 1;
  },
});

if (import.meta.main) process.exit(await gate.main());
