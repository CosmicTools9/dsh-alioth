#!/usr/bin/env bun
/** module.json 全字段 capability 占位检查：对象键与字符串值递归扫描。 */
import { defineCheck, type Violation } from "./lib/check-interface";

export function validateModuleJson(path: string, text: string): Violation[] {
  let doc: unknown;
  try {
    doc = JSON.parse(text) as unknown;
  } catch {
    return [{ path, message: "module.json 不是合法 JSON" }];
  }
  const violations: Violation[] = [];
  const walk = (value: unknown, pointer: string) => {
    if (typeof value === "string") {
      if (value.includes("<capability:")) {
        violations.push({
          path,
          message: `${pointer || "/"} 残留模板占位符「${value}」`,
        });
      }
      return;
    }
    if (Array.isArray(value)) {
      value.forEach((item, index) => walk(item, `${pointer}/${index}`));
      return;
    }
    if (typeof value === "object" && value !== null) {
      for (const [key, item] of Object.entries(value)) {
        if (key.includes("<capability:")) {
          violations.push({
            path,
            message: `${pointer}/${key.replaceAll("~", "~0").replaceAll("/", "~1")} 的对象键残留模板占位符`,
          });
        }
        walk(
          item,
          `${pointer}/${key.replaceAll("~", "~0").replaceAll("/", "~1")}`,
        );
      }
    }
  };
  walk(doc, "");
  return violations;
}

const gate = defineCheck({
  id: "module-json-placeholders",
  label: "module.json capability 占位检查",
  enforcement: "always",
  predicate: (ctx) => {
    const path = ctx.argv[0];
    if (!path)
      return [{ path: "(args)", message: "必须传入仓库相对 module.json 路径" }];
    return validateModuleJson(path, ctx.readText(path));
  },
  selfTest() {
    const cases: Array<[string, unknown, number]> = [
      [
        "真实块引用通过",
        {
          defaultBlock: "real-block",
          serviceBindings: { "real-block": { services: ["s"] } },
        },
        0,
      ],
      ["defaultBlock 占位", { defaultBlock: "<capability:queue-list>" }, 1],
      [
        "serviceBindings 键占位",
        { serviceBindings: { "<capability:queue-list>": { services: ["s"] } } },
        1,
      ],
      [
        "嵌套文本占位",
        { blocks: [{ label: "使用 <capability:queue-list>" }] },
        1,
      ],
      ["非法 JSON", "not-json", 1],
    ];
    let failed = 0;
    for (const [name, value, expected] of cases) {
      const text = typeof value === "string" ? value : JSON.stringify(value);
      const actual =
        validateModuleJson("fixture/module.json", text).length === 0 ? 0 : 1;
      const ok = actual === expected;
      if (!ok) failed += 1;
      console.log(`${ok ? "PASS" : "FAIL"} ${name}`);
    }
    return failed === 0 ? 0 : 1;
  },
});

if (import.meta.main) process.exit(await gate.main());
