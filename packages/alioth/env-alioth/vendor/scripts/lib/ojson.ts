/**
 * ojson.ts — 有序 JSON（Ordered JSON）编码：把普通 JS 值编码为**保序** IR。
 *
 * 为什么需要：OAS3 产物键序是内容的一部分（`paths` / `tags` 按 service.json 声明序，
 * 非字典序——实测 WZ `outgo-waybills` 排在 `outgo-payables` 之前）。`JSON.stringify`
 * 恰好保序，一旦跨进程交给 Rust（`serde_json` 的 `Map` 是字典序），顺序即丢失。
 * 本编码把顺序显式化，供 Rust 单源渲染器（`Meta/backend/alioth-gen/src/generator/api/render.rs`）
 * 逐字节复现 `JSON.stringify(value, null, 2) + '\n'`。
 *
 * 节点语法（与 Rust 侧一一对应）：
 * - 对象 `{ o: [[key, node], ...] }`
 * - 数组 `{ a: [node, ...] }`
 * - 字符串 `{ s: string }`
 * - 数字 `{ d: string }`（用 JS `String(n)`，保证与 `JSON.stringify` 的数字文本一致）
 * - 字面量 `{ lit: 'true' | 'false' | 'null' }`
 */

export interface OjObject {
  o: Array<[string, OjNode]>;
}
export interface OjArray {
  a: OjNode[];
}
export interface OjString {
  s: string;
}
export interface OjNumber {
  d: string;
}
export interface OjLiteral {
  lit: "true" | "false" | "null";
}

export type OjNode = OjObject | OjArray | OjString | OjNumber | OjLiteral;

/** 编码任意 JS 值为保序 IR。非有限数字按 `JSON.stringify` 语义降为 `null`。 */
export function encodeOrdered(value: unknown): OjNode {
  if (value === null || value === undefined) return { lit: "null" };

  switch (typeof value) {
    case "string":
      return { s: value };
    case "boolean":
      return { lit: value ? "true" : "false" };
    case "number":
      return Number.isFinite(value) ? { d: String(value) } : { lit: "null" };
    case "object": {
      if (Array.isArray(value)) {
        return { a: value.map((item) => encodeOrdered(item)) };
      }
      const entries = Object.entries(value as Record<string, unknown>);
      return {
        o: entries.map(([k, v]) => [k, encodeOrdered(v)] as [string, OjNode]),
      };
    }
    default:
      throw new Error(`ojson: unsupported value type ${typeof value}`);
  }
}

/** 编码为可传输的 IR JSON 字符串。 */
export function toOrderedJson(value: unknown): string {
  return JSON.stringify(encodeOrdered(value));
}
