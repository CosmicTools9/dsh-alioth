#!/usr/bin/env bun
/**
 * capture-direction.ts — 方向稿截图与布局证据采集助手（AppAgent skill adapter 专用）
 *
 * 用法:
 *   bun Meta/backend/app-agent/skill-adapters/scripts/capture-direction.ts <相对HTML> <相对evidence-dir>
 *
 * 职责边界：仅把方向 HTML 转成绝对 file URL 并调用既有 `bun scripts/visual-verify.ts capture`
 * 采集 desktop/tablet/mobile 三档 PNG 与 layout JSON；不写 report、不改裁定、不登记降级门。
 * stdout/stderr 与退出码原样透传。
 */
import { spawn } from "node:child_process";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const PROJECT_ROOT = resolve(import.meta.dirname, "../../../../../");

function usage(): never {
  console.error(
    "用法: bun Meta/backend/app-agent/skill-adapters/scripts/capture-direction.ts <相对HTML> <相对evidence-dir>",
  );
  process.exit(2);
}

const [htmlArg, outArg] = process.argv.slice(2);
if (!htmlArg || !outArg) usage();

const htmlPath = resolve(PROJECT_ROOT, htmlArg);
const outDir = resolve(PROJECT_ROOT, outArg);
const url = pathToFileURL(htmlPath).href;

const child = spawn(
  "bun",
  ["scripts/visual-verify.ts", "capture", url, "--out", outDir],
  {
    cwd: PROJECT_ROOT,
    stdio: "inherit",
  },
);

child.on("error", (err) => {
  console.error(`capture-direction: 启动 capture 失败: ${err.message}`);
  process.exit(1);
});

child.on("close", (code, signal) => {
  if (signal) {
    console.error(`capture-direction: capture 被信号 ${signal} 终止`);
    process.exit(1);
  }
  process.exit(code ?? 1);
});
