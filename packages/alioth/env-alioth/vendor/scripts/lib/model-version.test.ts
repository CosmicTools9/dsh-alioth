/**
 * model-version 单元测试 — 「已应用模型版本」两源取较新的判定矩阵。
 *
 * 契约（openspec/specs/db-reset :: consumer-applied-version-resolution）：
 *   `ALIOTH_MODEL_VERSION` > max(发布台账, applied 标记) > null；等值取台账；
 *   标记缺失/损坏/`version:null` ⇒ 退回台账（不抛错、不把 null 当版本号）。
 * 动机：2026-11-19 实测消费机台账恒停在 v10.0.45 而库已重建到 v10.0.91
 * （台账写入面唯一 = 发布链；消费机无写通道）⇒ 只读台账会把产物头行盖成旧版本。
 */
import { describe, expect, it } from 'bun:test';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { pickAppliedModelVersion, resolveAppliedModelVersion } from './model-version.ts';

/** 假 sql 句柄：`dbModelVersion` 只调 `unsafe` 并读首行 `version`。 */
const fakeSql = (version: string | null) => ({
  unsafe: async () => (version === null ? [] : [{ version }]),
});

const withMarker = (content: string | null, fn: (path: string) => Promise<void>) => async () => {
  const dir = mkdtempSync(join(tmpdir(), 'model-version-test-'));
  const file = join(dir, 'model-applied.json');
  if (content !== null) writeFileSync(file, content);
  try {
    await fn(file);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
};

describe('pickAppliedModelVersion（纯判定）', () => {
  it('标记更新 ⇒ 取标记', () => {
    expect(pickAppliedModelVersion('v10.0.45', 'v10.0.91')).toEqual({
      version: 'v10.0.91',
      source: 'applied-marker',
    });
  });

  it('台账更新（回退重建）⇒ 取台账', () => {
    expect(pickAppliedModelVersion('v10.0.91', 'v10.0.45')).toEqual({
      version: 'v10.0.91',
      source: 'ledger',
    });
  });

  it('等值 ⇒ 取台账（可审计）', () => {
    expect(pickAppliedModelVersion('v10.0.91', 'v10.0.91')).toEqual({
      version: 'v10.0.91',
      source: 'ledger',
    });
  });

  it('只有一源 ⇒ 该源；两源皆无 ⇒ null', () => {
    expect(pickAppliedModelVersion(null, 'v10.0.91')).toEqual({
      version: 'v10.0.91',
      source: 'applied-marker',
    });
    expect(pickAppliedModelVersion('v10.0.91', null)).toEqual({ version: 'v10.0.91', source: 'ledger' });
    expect(pickAppliedModelVersion(null, null)).toEqual({ version: null, source: null });
  });

  it('空白 / 字面量 unknown 视为不可判（不参与比较）', () => {
    expect(pickAppliedModelVersion('', 'unknown')).toEqual({ version: null, source: null });
    expect(pickAppliedModelVersion('  ', 'v10.0.91')).toEqual({ version: 'v10.0.91', source: 'applied-marker' });
  });
});

describe('resolveAppliedModelVersion（env > 两源取较新）', () => {
  it(
    '标记高于台账 ⇒ 返回标记版本',
    withMarker('{"version":"v10.0.91","source":"/Bk/model-ddl-live"}', async (file) => {
      expect(await resolveAppliedModelVersion(fakeSql('v10.0.45'), file)).toBe('v10.0.91');
    }),
  );

  it(
    '标记低于台账 ⇒ 返回台账版本',
    withMarker('{"version":"v10.0.45"}', async (file) => {
      expect(await resolveAppliedModelVersion(fakeSql('v10.0.91'), file)).toBe('v10.0.91');
    }),
  );

  it(
    '标记缺失 ⇒ 退出台账',
    withMarker(null, async (file) => {
      expect(await resolveAppliedModelVersion(fakeSql('v10.0.45'), file)).toBe('v10.0.45');
    }),
  );

  it(
    '标记损坏 / version:null ⇒ 退出台账（不抛错、不把 null 当版本）',
    withMarker('{"version":null}', async (file) => {
      expect(await resolveAppliedModelVersion(fakeSql('v10.0.45'), file)).toBe('v10.0.45');
      writeFileSync(file, '{不是 JSON');
      expect(await resolveAppliedModelVersion(fakeSql('v10.0.45'), file)).toBe('v10.0.45');
    }),
  );

  it(
    '台账不可达且标记缺失 ⇒ null（由调用方回退，不在解析器内吞）',
    withMarker(null, async (file) => {
      expect(await resolveAppliedModelVersion(fakeSql(null), file)).toBeNull();
    }),
  );

  it(
    'ALIOTH_MODEL_VERSION 最上级（发布链显式注入）',
    withMarker('{"version":"v10.0.91"}', async (file) => {
      const prev = process.env.ALIOTH_MODEL_VERSION;
      process.env.ALIOTH_MODEL_VERSION = 'v10.0.88';
      try {
        expect(await resolveAppliedModelVersion(fakeSql('v10.0.91'), file)).toBe('v10.0.88');
      } finally {
        if (prev === undefined) delete process.env.ALIOTH_MODEL_VERSION;
        else process.env.ALIOTH_MODEL_VERSION = prev;
      }
    }),
  );
});
