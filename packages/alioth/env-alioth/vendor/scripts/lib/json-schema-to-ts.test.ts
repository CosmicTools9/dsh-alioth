/// <reference types="bun" />
import { describe, expect, test } from "bun:test";

import {
  renderDefinitions,
  renderNamedDefinition,
  schemaToTs,
  SchemaToTsError,
  type SchemaObj,
} from "./json-schema-to-ts";

const defs: Record<string, SchemaObj> = {
  Producer: {
    type: "object",
    properties: { name: { type: "string" }, version: { type: "string" } },
    required: ["name", "version"],
  },
  Phase: { type: "string", enum: ["observed", "projected"] },
  Record: {
    type: "object",
    properties: {
      profile: { const: "provider_record", type: "string" },
      fields: { type: "object", additionalProperties: { $ref: "#/$defs/Value" } },
    },
    required: ["profile", "fields"],
  },
  Union: { anyOf: [{ $ref: "#/$defs/Producer" }, { type: "null" }] },
  Value: {
    oneOf: [
      {
        type: "object",
        properties: { kind: { const: "string" }, value: { type: "string" } },
        required: ["kind", "value"],
      },
      {
        type: "object",
        properties: { kind: { const: "null" } },
        required: ["kind"],
      },
    ],
  },
};

describe("schemaToTs positive shapes", () => {
  test("named objects render as interfaces", () => {
    expect(renderNamedDefinition("Producer", defs.Producer!, defs)).toBe(
      "export interface Producer {\n" +
        "  name: string;\n" +
        "  version: string;\n" +
        "}",
    );
  });

  test("closed objects still render as interfaces", () => {
    expect(
      renderNamedDefinition(
        "Closed",
        {
          type: "object",
          properties: { a: { type: "string" } },
          required: ["a"],
          additionalProperties: false,
        },
        defs,
      ),
    ).toBe("export interface Closed {\n  a: string;\n}");
  });

  test("unions and aliases render as type", () => {
    expect(renderNamedDefinition("Union", defs.Union!, defs)).toBe(
      "export type Union = Producer | null;",
    );
    expect(renderNamedDefinition("Phase", defs.Phase!, defs)).toBe(
      'export type Phase = "observed" | "projected";',
    );
  });

  test("nullable optional properties stay optional and nullable", () => {
    const schema: SchemaObj = {
      type: "object",
      properties: {
        model: { anyOf: [{ type: "string" }, { type: "null" }] },
      },
    };
    expect(schemaToTs(schema, defs)).toBe("{\n  model?: string | null;\n}");
  });

  test("dictionaries and arrays keep their value shape", () => {
    expect(
      schemaToTs({ type: "object", additionalProperties: { $ref: "#/$defs/Producer" } }, defs),
    ).toBe("Record<string, Producer>");
    expect(schemaToTs({ type: "array", items: { $ref: "#/$defs/Producer" } }, defs)).toBe(
      "Producer[]",
    );
    expect(
      schemaToTs({ type: "array", items: { anyOf: [{ type: "string" }, { type: "number" }] } }, defs),
    ).toBe("(string | number)[]");
  });

  test("intersections are explicit", () => {
    expect(
      schemaToTs(
        {
          allOf: [
            { type: "object", properties: { a: { type: "string" } }, required: ["a"] },
            { type: "object", properties: { b: { type: "number" } }, required: ["b"] },
          ],
        },
        defs,
      ),
    ).toBe("{\n  a: string;\n} & {\n  b: number;\n}");
  });

  test("non-identifier property names are quoted", () => {
    expect(
      schemaToTs(
        { type: "object", properties: { "external-field": { type: "string" } }, required: [] },
        defs,
      ),
    ).toBe('{\n  "external-field"?: string;\n}');
  });

  test("definitions render deterministically in name order", () => {
    const rendered = renderDefinitions({ B: { type: "string" }, A: { type: "number" } });
    expect(rendered.indexOf("export type A")).toBeLessThan(
      rendered.indexOf("export type B"),
    );
  });
});

describe("schemaToTs negative shapes fail closed", () => {
  test("unknown $ref is rejected", () => {
    expect(() => schemaToTs({ $ref: "#/$defs/Missing" }, defs)).toThrow(SchemaToTsError);
  });

  test("unsupported keywords are rejected", () => {
    expect(() => schemaToTs({ type: "string", if: { type: "string" } }, defs)).toThrow(
      /unsupported keyword if/,
    );
  });

  test("ambiguous multi-primary type arrays are rejected", () => {
    expect(() => schemaToTs({ type: ["string", "number"] }, defs)).toThrow(
      /multiple primaries/,
    );
  });

  test("empty enums are rejected", () => {
    expect(() => schemaToTs({ enum: [] }, defs)).toThrow(/non-empty array/);
  });

  test("non-schema children are rejected", () => {
    expect(() =>
      schemaToTs({ type: "array", items: "string" as unknown as SchemaObj }, defs),
    ).toThrow(/must be a schema object/);
  });

  test("unknown types are rejected instead of degrading to string", () => {
    expect(() => schemaToTs({ type: "function" }, defs)).toThrow(/unsupported type function/);
  });

  test("invalid definition names are rejected", () => {
    expect(() =>
      renderNamedDefinition("bad-name", { type: "string" }, defs),
    ).toThrow(/not a TS identifier/);
  });
});
