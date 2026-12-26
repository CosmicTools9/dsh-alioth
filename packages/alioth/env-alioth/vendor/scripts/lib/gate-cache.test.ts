#!/usr/bin/env bun
/**
 * gate-cache.test.ts — 「通过态缓存」键面的确定性部分
 *
 * 覆盖 change `harden-gate-pass-cache-key-coverage` 新增的判定输入指纹原语：
 * `fileToken`（常量输入文件，缺位可区分）、`envToken`（env 值）、
 * `scanSurfaceDigest(files, self, extra)`（extra 折入键 ⇒ 同扫描面异输入必异键）。
 * **不覆盖** DB 摘要/真实门禁接线：那部分由各门禁的冷/温/改输入四态实测覆盖
 * （见 change tasks §3.2）。
 */
/// <reference types="bun" />
import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { envToken, fileToken, scanSurfaceDigest } from "./gate-cache";

let dir = "";

beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "gate-cache-"));
  delete process.env.ALIOTH_NO_GATE_CACHE; // 键原语在缓存禁用时返回 null ⇒ 测试须启用
});

afterEach(() => {
  rmSync(dir, { recursive: true, force: true });
  delete process.env.ALIOTH_NO_GATE_CACHE;
  delete process.env.GATE_CACHE_TEST_PROBE;
});

describe("fileToken", () => {
  it("内容不同 ⇒ 指纹不同；缺位可区分（出现/消失即改键）", async () => {
    const p = join(dir, "baseline.txt");
    const absent = await fileToken(p);
    writeFileSync(p, "v1");
    const v1 = await fileToken(p);
    writeFileSync(p, "v2");
    const v2 = await fileToken(p);
    expect(absent).not.toBe(v1);
    expect(v1).not.toBe(v2);
    expect(v1).not.toBe(await fileToken(p)); // 稳定（同内容同指纹）
    expect(v2).toBe(await fileToken(p));
  });
});

describe("envToken", () => {
  it("unset / 值变更均改指纹", () => {
    const unset = envToken(["GATE_CACHE_TEST_PROBE"]);
    process.env.GATE_CACHE_TEST_PROBE = "a";
    const a = envToken(["GATE_CACHE_TEST_PROBE"]);
    process.env.GATE_CACHE_TEST_PROBE = "b";
    const b = envToken(["GATE_CACHE_TEST_PROBE"]);
    expect(unset).not.toBe(a);
    expect(a).not.toBe(b);
  });
});

describe("scanSurfaceDigest extra", () => {
  it("同扫描面、异 extra ⇒ 异键（判定输入全体折入）", async () => {
    const self = join(dir, "self.ts");
    writeFileSync(self, "self-content");
    const none = await scanSurfaceDigest([], self, []);
    const x = await scanSurfaceDigest([], self, ["tok-x"]);
    const y = await scanSurfaceDigest([], self, ["tok-y"]);
    expect(none).not.toBe(null);
    expect(x).not.toBe(none);
    expect(x).not.toBe(y);
    expect(x).toBe(await scanSurfaceDigest([], self, ["tok-x"])); // 稳定
  });

  it("cacheDisabled 时返回 null（逃生开关不受 extra 影响）", async () => {
    const self = join(dir, "self.ts");
    writeFileSync(self, "self-content");
    process.env.ALIOTH_NO_GATE_CACHE = "1";
    expect(await scanSurfaceDigest([], self, ["tok"])).toBe(null);
  });
});
