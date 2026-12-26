/// <reference types="bun" />
import { describe, expect, it } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createAnnotationLogWriter } from "./annotation-log.js";

describe("annotation-log bounded JSONL", () => {
  it("写入带环境/命名空间/版本元数据并覆盖不可信同名字段", () => {
    const dir = mkdtempSync(join(tmpdir(), "fb-log-"));
    const path = join(dir, "annotations.jsonl");
    try {
      const writer = createAnnotationLogWriter({
        logPath: path,
        maxBytes: 1024 * 1024,
        environment: "production",
        namespace: "Cosmic-Tools",
        version: "abc123",
        source: "test",
      });
      writer.append({
        id: "a1",
        status: "pending",
        comment: "button broken",
        environment: "spoofed",
        namespace: "spoofed",
        version: "spoofed",
      });
      const lines = readFileSync(path, "utf8").trim().split("\n");
      expect(lines).toHaveLength(1);
      const rec = JSON.parse(lines[0]!);
      expect(rec.schema).toBe("alioth-feedback-log-1");
      expect(rec.id).toBe("a1");
      expect(rec.comment).toBe("button broken");
      expect(rec.environment).toBe("production");
      expect(rec.namespace).toBe("Cosmic-Tools");
      expect(rec.version).toBe("abc123");
      expect(rec.source).toBe("test");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("超过容量上限时截断旧行，文件体积始终 ≤ maxBytes 且保留最新整行", () => {
    const dir = mkdtempSync(join(tmpdir(), "fb-log-cap-"));
    const path = join(dir, "annotations.jsonl");
    try {
      const maxBytes = 900;
      const writer = createAnnotationLogWriter({
        logPath: path,
        maxBytes,
        environment: "prod",
        namespace: "NS",
        version: "v1",
      });
      for (let i = 0; i < 40; i += 1) {
        writer.append({ id: `a${i}`, status: "pending", comment: "x".repeat(80) });
        expect(statSync(path).size).toBeLessThanOrEqual(maxBytes);
      }
      const lines = readFileSync(path, "utf8").trim().split("\n").filter(Boolean);
      expect(lines.length).toBeGreaterThan(0);
      const last = JSON.parse(lines[lines.length - 1]!);
      expect(last.id).toBe("a39");
      // 每一行必须是完整可解析 JSON（没有截断尾部留下的半行）
      for (const line of lines) expect(() => JSON.parse(line)).not.toThrow();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
