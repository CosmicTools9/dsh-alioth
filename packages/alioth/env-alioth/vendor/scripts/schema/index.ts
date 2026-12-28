#!/usr/bin/env bun
/**
 * scripts/schema/index.ts — Pre-Proc 清单 JSON Schema 的**唯一 canonical 源**访问器。
 *
 * 单源事实（openspec/specs/preproc-schema-single-source）：
 *   · 权威文件 = 本目录 `{app,block,module,service}.schema.json`（平台仓跟踪，
 *     superset 代际：app 面 18 properties + 3 enum + `additionalProperties: false`）；
 *   · `Pre-Proc/{ns}/_schema/<name>.schema.json` MUST 为指向本目录的符号链接
 *     （相对目标 `../../../scripts/schema/<name>.schema.json`——ns 仓 `scripts` 是指向
 *     平台仓 `scripts/` 的符号链接，故 ns 侧解析链同样落到本目录）；
 *   · 门禁 = `scripts/check/check-schema-single-source.ts`（no-copies 不变式）。
 *
 * 读法唯一性：所有读者（capability-catalog / check-block-json / 新读者）MUST 经本模块取
 * schema 事实，MUST NOT 自行按 ns 局部路径读取副本；解析失败一律**显式**返回错误
 * （MUST NOT 静默 `undefined`——2026-10-03 实测：WZ/AVIC-CAASEC/SE 的陈旧代际副本
 * 缺 `properties.status.enum`，旧读法静默产出 `undefined`）。
 */
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { isRecord } from '../lib/type-guards';

/** canonical 目录（仓库相对）；ns 面 `_schema/` 的全部合法文件名 = `SCHEMA_NAMES` × `.schema.json`。 */
export const SCHEMA_DIR_REL = 'scripts/schema';

export const SCHEMA_NAMES = ['app', 'block', 'module', 'service'] as const;
export type SchemaName = (typeof SCHEMA_NAMES)[number];

export type SchemaRead =
  | { ok: true; value: Record<string, unknown>; rel: string }
  | { ok: false; rel: string; error: string };

/** 读 canonical schema（缺失/不可解析/非对象 ⇒ 显式错误）。 */
export function readSchema(root: string, name: SchemaName): SchemaRead {
  const rel = `${SCHEMA_DIR_REL}/${name}.schema.json`;
  let text: string;
  try {
    text = readFileSync(join(root, rel), 'utf-8');
  } catch (e) {
    return { ok: false, rel, error: `canonical schema 不可读：${rel}（${(e as Error).message}）` };
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch (e) {
    return { ok: false, rel, error: `canonical schema 非法 JSON：${rel}（${(e as Error).message}）` };
  }
  if (!isRecord(parsed)) return { ok: false, rel, error: `canonical schema 顶层非对象：${rel}` };
  return { ok: true, value: parsed, rel };
}

export type SchemaNode =
  | { ok: true; value: unknown }
  | { ok: false; error: string };

/** 沿 JSON 指针路径取子节点（缺键/非对象 ⇒ 显式错误，不静默 undefined）。 */
export function schemaNode(schema: Record<string, unknown>, path: readonly string[]): SchemaNode {
  let cur: unknown = schema;
  const walked: string[] = [];
  for (const key of path) {
    if (!isRecord(cur)) {
      return {
        ok: false,
        error: `路径中断：${walked.join('.') || '<root>'} 非对象（下一段 '${key}'）`,
      };
    }
    if (!(key in cur)) {
      return { ok: false, error: `缺键：${[...walked, key].join('.')}` };
    }
    cur = cur[key];
    walked.push(key);
  }
  return { ok: true, value: cur };
}

export type SchemaEnum =
  | { ok: true; values: string[] }
  | { ok: false; error: string };

/** 沿路径取字符串枚举（缺键/非数组/含非字符串 ⇒ 显式错误）。 */
export function schemaEnum(schema: Record<string, unknown>, path: readonly string[]): SchemaEnum {
  const node = schemaNode(schema, path);
  if (!node.ok) return { ok: false, error: node.error };
  if (!Array.isArray(node.value)) {
    return { ok: false, error: `非数组：${path.join('.')}` };
  }
  const bad = node.value.filter((x) => typeof x !== 'string').length;
  if (bad > 0) {
    return { ok: false, error: `含非字符串元素 ${bad} 个：${path.join('.')}` };
  }
  return { ok: true, values: node.value as string[] };
}

export type SchemaEnumRead =
  | { ok: true; values: string[]; rel: string }
  | { ok: false; rel: string; error: string };

/**
 * 组合入口：读 canonical 文件 + 取枚举；错误信息带 canonical 相对路径与 JSON 指针
 * （供 `unresolved` 直接落账，全链路无静默面）。
 */
export function readSchemaEnum(
  root: string,
  name: SchemaName,
  path: readonly string[],
): SchemaEnumRead {
  const read = readSchema(root, name);
  if (!read.ok) return { ok: false, rel: read.rel, error: read.error };
  const got = schemaEnum(read.value, path);
  if (!got.ok) {
    return {
      ok: false,
      rel: read.rel,
      error: `枚举面不可得：${read.rel}#${path.join('.')}（${got.error}）`,
    };
  }
  return { ok: true, values: got.values, rel: read.rel };
}
