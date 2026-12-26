#!/usr/bin/env bun
/**
 * openapi-render.test.ts — OAS3 序列化单源自证（`openapi-external-access :: openapi-oas3-docs`）
 *
 * 判据（change `add-architecture-contract-foundation` tasks 3.0/3.2）：
 *   ① 渲染器对「已提交产物」逐字节等价——`renderDocument(generate(ns))` 必须与
 *      `Pre-Proc/{ns}/openapi.json` 完全一致（键序、转义、缩进、尾换行）。
 *   ② 有序 IR 编码不丢序（对象/数组/数字/字面量）。
 *
 * 依赖：`.tmp/alioth-bin/alioth`（`bun scripts/openapi-render-build.ts`）。缺失时**失败**
 * 而非跳过——跳过会掩盖「渲染器未构建 ⇒ 单源未生效」。
 */

import { describe, expect, test } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";

import { encodeOrdered, toOrderedJson } from "./ojson";
import { defaultOutputPath, generate, renderDocument } from "./openapi-doc";
import { DEFAULT_RENDER_BIN, renderOrderedIr } from "./openapi-render";

const BIN_HINT = `缺少 ${DEFAULT_RENDER_BIN} —— 先跑 \`bun scripts/openapi-render-build.ts\``;

// `scripts/run-unit-tests.sh` 以 `cd scripts && bun test .` 运行（bun 子进程 stdout 规避），
// 而本测试的判据面（`Pre-Proc/{ns}/…`、DEFAULT_RENDER_BIN）是**仓根相对**路径 ⇒
// 进入测试前定锚到仓根，否则 ns 清单恒空（防判据面空转的断言会以「环境缺失」名义假红）。
process.chdir(resolve(import.meta.dir, "../.."));

/** 有产物且挂载齐备的 ns（其余 ns 在平台仓不可判）。 */
function nsWithProduct(): string[] {
  return ["Alioth", "AVIC-CAASEC", "Cosmic-Tools", "MAT", "SE", "WZ"].filter(
    (ns) =>
      existsSync(defaultOutputPath(ns)) &&
      existsSync(`Pre-Proc/${ns}/Sources/Apps/Services`),
  );
}

describe("renderDocument — 与已提交产物逐字节等价", () => {
  const cases = nsWithProduct();

  test("存在至少一个可判 ns（防判据面空转）", () => {
    expect(cases.length).toBeGreaterThan(0);
    expect(existsSync(DEFAULT_RENDER_BIN), BIN_HINT).toBe(true);
  });

  for (const ns of cases) {
    test(`${ns}: renderDocument(generate()) === 提交产物`, () => {
      const product = readFileSync(defaultOutputPath(ns), "utf8");
      const rendered = renderDocument(generate(ns));
      expect(rendered.length).toBe(product.length);
      expect(rendered).toBe(product);
    });
  }
});

describe("有序 IR 编码", () => {
  test("对象保持插入序（非字典序）", () => {
    const ir = toOrderedJson({ b: 1, a: 2 });
    expect(ir).toBe('{"o":[["b",{"d":"1"}],["a",{"d":"2"}]]}');
  });

  test("数字/布尔/null/数组按 JSON.stringify 语义编码", () => {
    expect(encodeOrdered(0.1)).toEqual({ d: "0.1" });
    expect(encodeOrdered(-0)).toEqual({ d: "0" });
    expect(encodeOrdered(Number.NaN)).toEqual({ lit: "null" });
    expect(encodeOrdered(true)).toEqual({ lit: "true" });
    expect(encodeOrdered(null)).toEqual({ lit: "null" });
    expect(encodeOrdered([1, "x"])).toEqual({
      a: [{ d: "1" }, { s: "x" }],
    });
  });

  test("渲染器拒绝非法节点（fail-closed）", () => {
    expect(() => renderOrderedIr(JSON.stringify({ x: 1 }))).toThrow();
    expect(() => renderOrderedIr(JSON.stringify({ lit: "yes" }))).toThrow();
  });
});
