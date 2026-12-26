#!/usr/bin/env bun
/**
 * json-schema-to-ts.ts — JSON Schema → TypeScript 的**公共机械翻译器**（单源）。
 *
 * 为什么存在：派生类型生成器（帧契约 `gen-agent-frame-types.ts`、交换契约
 * `gen-exchange-ontology-types.ts`）此前/本应各自内联一份翻译逻辑；复制两份必然
 * 在 interface/type 形态、可空、联合、字典上漂移。本模块只做机械翻译，不内置任何
 * 具体契约知识。
 *
 * 形态判据（调用方与测试共同依赖）：
 *   · 命名对象（`type:"object"` 且仅 properties）→ `export interface`
 *   · 联合 / 交叉 / 别名 / 枚举 / 字典 → `export type`
 *   · 未知或无法机械表达的 schema 形态 MUST 抛错（fail-closed，不静默降级为 string）
 */

export type Json = unknown;
export type SchemaObj = Record<string, Json>;

export class SchemaToTsError extends Error {
  constructor(message: string) {
    super(`json-schema-to-ts: ${message}`);
    this.name = "SchemaToTsError";
  }
}

/** 该 schema 是否应生成 `export interface`（命名对象）。 */
export function isNamedObjectSchema(schema: SchemaObj): boolean {
  if (schema.$ref !== undefined) return false;
  if (schema.anyOf !== undefined || schema.oneOf !== undefined) return false;
  if (schema.allOf !== undefined) return false;
  if (schema.enum !== undefined || schema.const !== undefined) return false;
  const properties = schema.properties;
  const additional = schema.additionalProperties;
  return (
    typeof properties === "object" &&
    properties !== null &&
    Object.keys(properties).length > 0 &&
    (additional === undefined || additional === false)
  );
}

function schemaObject(value: Json, context: string): SchemaObj {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new SchemaToTsError(`${context} must be a schema object`);
  }
  return value as SchemaObj;
}

function requireDef(defs: Record<string, SchemaObj>, name: string, context: string): void {
  if (!(name in defs)) {
    throw new SchemaToTsError(`${context} references unknown definition ${name}`);
  }
}

function literal(value: Json, context: string): string {
  if (
    typeof value === "string" ||
    typeof value === "number" ||
    typeof value === "boolean" ||
    value === null
  ) {
    return JSON.stringify(value);
  }
  throw new SchemaToTsError(`${context} has a non-primitive literal`);
}

function propertyName(name: string): string {
  return /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(name) ? name : JSON.stringify(name);
}

function needsParens(type: string): boolean {
  return type.includes(" | ") || type.includes(" & ");
}

function objectMembers(
  schema: SchemaObj,
  defs: Record<string, SchemaObj>,
  context: string,
): string {
  const properties = schema.properties;
  if (typeof properties !== "object" || properties === null) {
    throw new SchemaToTsError(`${context}.properties must be an object`);
  }
  const required = new Set(
    Array.isArray(schema.required) ? (schema.required as string[]) : [],
  );
  const lines: string[] = [];
  for (const [key, raw] of Object.entries(properties as Record<string, Json>)) {
    const child = schemaObject(raw, `${context}.properties.${key}`);
    const optional = required.has(key) ? "" : "?";
    lines.push(
      `  ${propertyName(key)}${optional}: ${schemaToTs(child, defs, `${context}.properties.${key}`)};`,
    );
  }
  return lines.join("\n");
}

function renderObject(schema: SchemaObj, defs: Record<string, SchemaObj>, context: string): string {
  const hasProperties =
    typeof schema.properties === "object" &&
    schema.properties !== null &&
    Object.keys(schema.properties as Record<string, Json>).length > 0;
  const additional = schema.additionalProperties;
  if (additional !== undefined && additional !== false && additional !== true) {
    const value = schemaToTs(
      schemaObject(additional, `${context}.additionalProperties`),
      defs,
      `${context}.additionalProperties`,
    );
    if (!hasProperties) return `Record<string, ${value}>`;
    return `{\n${objectMembers(schema, defs, context)}\n} & Record<string, ${value}>`;
  }
  if (hasProperties) return `{\n${objectMembers(schema, defs, context)}\n}`;
  return additional === false ? "Record<string, never>" : "Record<string, unknown>";
}

function rejectUnsupported(schema: SchemaObj, context: string): void {
  const unsupported = [
    "not",
    "if",
    "then",
    "else",
    "patternProperties",
    "prefixItems",
    "contains",
    "dependentSchemas",
    "dependentRequired",
    "propertyNames",
  ];
  for (const key of unsupported) {
    if (schema[key] !== undefined) {
      throw new SchemaToTsError(`${context} uses unsupported keyword ${key}`);
    }
  }
}

/** 翻译一个 schema 节点为 TypeScript 类型表达式。 */
export function schemaToTs(
  schema: SchemaObj,
  defs: Record<string, SchemaObj>,
  context = "$",
): string {
  rejectUnsupported(schema, context);

  const ref = schema.$ref;
  if (typeof ref === "string") {
    const name = ref.split("/").pop();
    if (!name || !ref.startsWith("#/")) {
      throw new SchemaToTsError(`${context} has an unsupported $ref ${ref}`);
    }
    requireDef(defs, name, context);
    return name;
  }

  const unionKeys = ["anyOf", "oneOf"].filter((key) => schema[key] !== undefined);
  if (unionKeys.length > 1) {
    throw new SchemaToTsError(`${context} has both anyOf and oneOf`);
  }
  if (unionKeys.length === 1) {
    const key = unionKeys[0]!;
    const members = schema[key];
    if (!Array.isArray(members) || members.length === 0) {
      throw new SchemaToTsError(`${context}.${key} must be a non-empty array`);
    }
    return members
      .map((member, index) =>
        schemaToTs(schemaObject(member, `${context}.${key}[${index}]`), defs, `${context}.${key}[${index}]`),
      )
      .join(" | ");
  }

  if (schema.allOf !== undefined) {
    const members = schema.allOf;
    if (!Array.isArray(members) || members.length === 0) {
      throw new SchemaToTsError(`${context}.allOf must be a non-empty array`);
    }
    return members
      .map((member, index) => {
        const type = schemaToTs(
          schemaObject(member, `${context}.allOf[${index}]`),
          defs,
          `${context}.allOf[${index}]`,
        );
        return type.includes(" | ") ? `(${type})` : type;
      })
      .join(" & ");
  }

  if (schema.const !== undefined) return literal(schema.const, `${context}.const`);

  if (schema.enum !== undefined) {
    if (!Array.isArray(schema.enum) || schema.enum.length === 0) {
      throw new SchemaToTsError(`${context}.enum must be a non-empty array`);
    }
    return schema.enum
      .map((value, index) => literal(value, `${context}.enum[${index}]`))
      .join(" | ");
  }

  const rawType = schema.type;
  const types = Array.isArray(rawType) ? rawType : rawType ? [rawType] : [];
  if (types.some((type) => typeof type !== "string")) {
    throw new SchemaToTsError(`${context}.type must contain strings`);
  }
  const nullable = types.includes("null");
  const primary = types.filter((type) => type !== "null");
  if (primary.length > 1) {
    throw new SchemaToTsError(
      `${context}.type has multiple primaries; use anyOf for an explicit union`,
    );
  }
  if (types.length > 0 && primary.length === 0) {
    return nullable ? "null" : "unknown";
  }

  let out: string;
  const type = primary[0];
  if (type === "array") {
    const items = schema.items;
    if (items === undefined) {
      out = "unknown[]";
    } else {
      const item = schemaToTs(schemaObject(items, `${context}.items`), defs, `${context}.items`);
      out = `${needsParens(item) ? `(${item})` : item}[]`;
    }
  } else if (type === "object" || (type === undefined && schema.properties !== undefined)) {
    out = renderObject(schema, defs, context);
  } else if (type === "string") {
    out = "string";
  } else if (type === "integer" || type === "number") {
    out = "number";
  } else if (type === "boolean") {
    out = "boolean";
  } else if (type === "null") {
    out = "null";
  } else if (type === undefined) {
    out = "unknown";
  } else {
    throw new SchemaToTsError(`${context} has unsupported type ${String(type)}`);
  }

  return nullable ? `${out} | null` : out;
}

/** 为一个命名定义生成 interface 或 type 别名。 */
export function renderNamedDefinition(
  name: string,
  schema: SchemaObj,
  defs: Record<string, SchemaObj>,
): string {
  if (!/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(name)) {
    throw new SchemaToTsError(`definition name ${JSON.stringify(name)} is not a TS identifier`);
  }
  if (isNamedObjectSchema(schema)) {
    return `export interface ${name} {\n${objectMembers(schema, defs, `$defs.${name}`)}\n}`;
  }
  return `export type ${name} = ${schemaToTs(schema, defs, `$defs.${name}`)};`;
}

/** 按名称稳定排序输出全部定义（命名对象 → interface，其余 → type）。 */
export function renderDefinitions(
  defs: Record<string, SchemaObj>,
  headerLines: readonly string[] = [],
): string {
  const lines: string[] = [...headerLines];
  for (const name of Object.keys(defs).sort()) {
    lines.push(renderNamedDefinition(name, defs[name]!, defs));
    lines.push("");
  }
  return lines.join("\n");
}
