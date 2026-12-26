/**
 * openapi-render.ts — 调 Rust 单源渲染器把有序 IR 渲染为 OAS3 文档文本。
 *
 * 定位（`openapi-external-access :: openapi-oas3-docs`）：OAS3 文档的**序列化单源**
 * = alioth-gen `generator::api::render`（`openapi-render` 子命令）。本模块只做
 * 「找到二进制 → 喂 IR → 取文本」，MUST NOT 在 JS 侧保留第二份序列化实现。
 *
 * 二进制解析顺序：
 *   1. `ALIOTH_OPENAPI_RENDER_BIN`（显式路径；CI/隔离档用）
 *   2. `.tmp/alioth-bin/alioth`（由 `bun scripts/openapi-render-build.ts` 产出）
 * 缺失即 fail-closed（抛 `OpenapiRenderUnavailable`），错误文案给出构建命令——
 * 门禁在缺失时给出可执行修复，而不是静默降级回 JS 序列化。
 */

import { spawnSync } from "node:child_process";
import { existsSync, realpathSync } from "node:fs";
import { join, resolve } from "node:path";

/**
 * 仓根：`scripts/lib/..` 的**真实路径**——ns 仓的 `scripts` 是指向平台仓的符号链接，
 * 必须经 realpath 解析，否则 `REPO_ROOT` 落在 ns 仓（无构建产物、无 cargo workspace）。
 */
export const REPO_ROOT = resolve(
  realpathSync(resolve(import.meta.dirname, "..", "..")),
);
export const DEFAULT_RENDER_BIN = join(
  REPO_ROOT,
  ".tmp",
  "alioth-bin",
  "alioth",
);

/** 渲染器不可用（缺失/执行失败）——fail-closed，附可执行修复命令。 */
export class OpenapiRenderUnavailable extends Error {
  constructor(message: string) {
    super(message);
    this.name = "OpenapiRenderUnavailable";
  }
}

export function resolveRenderBin(): string {
  const explicit = process.env.ALIOTH_OPENAPI_RENDER_BIN;
  if (explicit) {
    if (!existsSync(explicit)) {
      throw new OpenapiRenderUnavailable(
        `ALIOTH_OPENAPI_RENDER_BIN 指向的文件不存在：${explicit}`,
      );
    }
    return explicit;
  }
  if (!existsSync(DEFAULT_RENDER_BIN)) {
    // 自举（换机器通用）：缺失时按既有构建脚本就地构建一次；构建失败才 fail-closed。
    // 关闭自举 = `ALIOTH_OPENAPI_RENDER_NO_AUTOBUILD=1`（CI/只读档用，避免在判定面里跑 cargo）。
    if (process.env.ALIOTH_OPENAPI_RENDER_NO_AUTOBUILD !== "1") {
      const built = spawnSync("bun", [join(REPO_ROOT, "scripts", "openapi-render-build.ts")], {
        cwd: REPO_ROOT,
        encoding: "utf8",
        timeout: 15 * 60_000,
      });
      if (built.status === 0 && existsSync(DEFAULT_RENDER_BIN)) return DEFAULT_RENDER_BIN;
    }
    throw new OpenapiRenderUnavailable(
      `OAS3 渲染器缺失：${DEFAULT_RENDER_BIN}——在**平台仓**跑 \`bun scripts/openapi-render-build.ts\`` +
        `（ns 仓档的 scripts 为平台符号链接，产物须由平台仓构建；或设置 ALIOTH_OPENAPI_RENDER_BIN 指向已构建的 alioth 二进制）`,
    );
  }
  return DEFAULT_RENDER_BIN;
}

/** 把有序 IR（OJSON 字符串）渲染为 OAS3 文档文本（含结尾换行）。 */
export function renderOrderedIr(irJson: string): string {
  const bin = resolveRenderBin();
  const res = spawnSync(
    bin,
    ["openapi-render", "--input", "-", "--output", "-"],
    {
      input: irJson,
      encoding: "utf8",
      maxBuffer: 256 * 1024 * 1024,
    },
  );
  if (res.error) {
    throw new OpenapiRenderUnavailable(
      `渲染器执行失败（${bin}）：${res.error.message}`,
    );
  }
  if (res.status !== 0) {
    throw new OpenapiRenderUnavailable(
      `渲染器非零退出（${res.status}）：${(res.stderr || "").trim() || "(无 stderr)"}`,
    );
  }
  return res.stdout;
}
