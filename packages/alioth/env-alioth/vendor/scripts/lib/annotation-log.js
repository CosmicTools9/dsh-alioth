/**
 * 批注本地日志（alioth-feedback-log-1）——生产/开发批注服务的独立本地留存。
 *
 * - 每条批注快照一行 JSONL，带 environment / namespace / version 对齐字段。
 * - 最大容量上限（默认 100MB）：超过时仅保留最新的尾部整行并重写当前日志，保证单文件
 *   体积不超过上限（不保留无界 .1/.2 备份）。
 * - 仅依赖 Node 内建模块，供 `scripts/gateway/frontend-server.js`（发布包内，零 node_modules）
 *   与 `scripts/feedback/server.ts`（dev server）共用；禁止引入三方依赖。
 */

"use strict";

const fs = require("fs");
const path = require("path");
const os = require("os");

const DEFAULT_ANNOTATION_LOG_MAX_BYTES = 100 * 1024 * 1024;

function parseAnnotationLogMaxBytes(value) {
  if (value === undefined || value === null || value === "") {
    return DEFAULT_ANNOTATION_LOG_MAX_BYTES;
  }
  const parsed =
    typeof value === "number" ? value : Number(String(value).trim());
  if (!Number.isFinite(parsed) || parsed <= 0) {
    return DEFAULT_ANNOTATION_LOG_MAX_BYTES;
  }
  return Math.floor(parsed);
}

function defaultAnnotationLogPath() {
  return path.resolve(os.homedir(), ".alioth", "feedback-annotations.jsonl");
}

function readTailUtf8(filePath, startOffset, size) {
  if (size <= 0) return "";
  const fd = fs.openSync(filePath, "r");
  try {
    const len = size - startOffset;
    if (len <= 0) return "";
    const buf = Buffer.alloc(len);
    let read = 0;
    while (read < len) {
      const n = fs.readSync(fd, buf, read, len - read, startOffset + read);
      if (n <= 0) break;
      read += n;
    }
    return buf.subarray(0, read).toString("utf8");
  } finally {
    fs.closeSync(fd);
  }
}

/**
 * 追加一条日志；保证文件总字节数 ≤ maxBytes。
 * 超限时从磁盘读取尾部，按整行边界截断最旧行后与当前行一起重写（原子 rename）。
 */
function appendAnnotationLogLine(
  logPath,
  record,
  maxBytes = DEFAULT_ANNOTATION_LOG_MAX_BYTES,
) {
  const limit = parseAnnotationLogMaxBytes(maxBytes);
  const line = `${JSON.stringify(record)}\n`;
  const lineBytes = Buffer.byteLength(line, "utf8");
  if (lineBytes > limit) {
    throw new Error(
      `annotation log record too large (${lineBytes} > ${limit})`,
    );
  }
  fs.mkdirSync(path.dirname(logPath), { recursive: true });
  let size = 0;
  try {
    size = fs.statSync(logPath).size;
  } catch {
    size = 0;
  }
  if (size + lineBytes <= limit) {
    fs.appendFileSync(logPath, line, { encoding: "utf8", mode: 0o600 });
    return limit;
  }
  // 需要截断旧内容：保留最新尾部整行，预算 = limit - lineBytes
  const budget = limit - lineBytes;
  let tail = "";
  if (budget > 0 && size > 0) {
    const start = Math.max(0, size - budget);
    tail = readTailUtf8(logPath, start, size);
    if (start > 0) {
      const nl = tail.indexOf("\n");
      tail = nl >= 0 ? tail.slice(nl + 1) : "";
    }
    // 多字节字符可能导致截断片段略超预算；继续从前面丢整行
    while (tail !== "" && Buffer.byteLength(tail, "utf8") > budget) {
      const nl = tail.indexOf("\n");
      if (nl < 0) {
        tail = "";
        break;
      }
      tail = tail.slice(nl + 1);
    }
    if (tail !== "" && !tail.endsWith("\n")) tail += "\n";
  }
  const tmp = `${logPath}.tmp-${process.pid}`;
  fs.writeFileSync(tmp, tail + line, { encoding: "utf8", mode: 0o600 });
  fs.renameSync(tmp, logPath);
  return limit;
}

/**
 * 创建批注日志 writer；metadata 字段（environment/namespace/version/source）由 writer 最后写入，
 * 覆盖批注 payload 中可能出现的同名字段，保证对齐信息可信。
 */
function createAnnotationLogWriter(options = {}) {
  const logPath =
    options.logPath ||
    process.env.FEEDBACK_LOG_PATH ||
    defaultAnnotationLogPath();
  const maxBytes = parseAnnotationLogMaxBytes(
    options.maxBytes !== undefined
      ? options.maxBytes
      : process.env.FEEDBACK_LOG_MAX_BYTES,
  );
  const environment =
    options.environment !== undefined
      ? options.environment
      : process.env.FEEDBACK_ENVIRONMENT || "dev";
  const namespace =
    options.namespace !== undefined
      ? options.namespace
      : process.env.FEEDBACK_NAMESPACE || process.env.NAMESPACE || "";
  const version =
    options.version !== undefined
      ? options.version
      : process.env.FEEDBACK_VERSION || "";
  const source = options.source || "feedback-server";
  return {
    logPath,
    maxBytes,
    environment,
    namespace,
    version,
    append(annotation, extra = {}) {
      const record = {
        ...(annotation && typeof annotation === "object" ? annotation : {}),
        schema: "alioth-feedback-log-1",
        recordedAt: new Date().toISOString(),
        environment,
        namespace,
        version,
        source,
        ...extra,
      };
      appendAnnotationLogLine(logPath, record, maxBytes);
      return record;
    },
  };
}

module.exports = {
  DEFAULT_ANNOTATION_LOG_MAX_BYTES,
  defaultAnnotationLogPath,
  parseAnnotationLogMaxBytes,
  appendAnnotationLogLine,
  createAnnotationLogWriter,
};
