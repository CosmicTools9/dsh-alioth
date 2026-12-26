/**
 * appagent-trace.ts — AppAgent trace / retro 读取单源（deepen-appagent-turn-tui-and-verify-seams D7）。
 *
 * 收敛前：`appagent-probe.ts` 与 `appagent-feedback.ts` 各自用 `readFileSync + JSON.parse`
 * 解析 trace JSONL / retro JSON——事件枚举与计数口径可各自漂移。现在所有消费方经本模块，
 * 结构化解析（JSON.parse，无正则）与计数口径只此一份。
 *
 * 纪律：只读；不存在的文件返回空结构（调用方按自身判据决定 degraded / unknown）；
 * 坏行跳过但不静默——`corruptLines` 供调用方呈现证据缺口。
 */

import { existsSync, readFileSync } from "node:fs";

/** 读取面 schema 版本（字段/语义变更时递增）。 */
export const TRACE_SCHEMA_VERSION = 1;

export type TraceEvent = {
  seq?: number;
  ts?: string;
  type?: string;
  decision_id?: string;
  kind?: string;
  elapsed_ms?: number;
  [key: string]: unknown;
};

export type TraceRead = {
  events: TraceEvent[];
  /** 非法 JSON 行数（证据缺口；调用方 MUST NOT 把它当 0 事件） */
  corruptLines: number;
  /** 文件不存在（调用方按 degraded 处置） */
  missing: boolean;
};

/** trace 落盘路径：`Pre-Proc/{ns}/AppAgentTraces/{session}.jsonl`（与 Rust `trace` 同契约）。 */
export function tracePath(
  namespace: string,
  sessionId: string | number,
): string {
  return `Pre-Proc/${namespace}/AppAgentTraces/${sessionId}.jsonl`;
}

/** 读取整份 trace（结构化解析；坏行计入 `corruptLines`）。 */
export function readTrace(path: string): TraceRead {
  if (!existsSync(path)) return { events: [], corruptLines: 0, missing: true };
  const text = readFileSync(path, "utf8");
  const events: TraceEvent[] = [];
  let corruptLines = 0;
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    try {
      events.push(JSON.parse(line) as TraceEvent);
    } catch {
      corruptLines += 1;
    }
  }
  return { events, corruptLines, missing: false };
}

/** 读取 trace 末尾 n 条事件（同一解析实现）。 */
export function readTraceTail(path: string, n: number): TraceRead {
  const read = readTrace(path);
  if (read.events.length <= n) return read;
  return { ...read, events: read.events.slice(-n) };
}

/** 读取 retro JSON（`{session}-retro.json` / `{app}/retro-report.json`）。 */
export function readRetro(path: string): Record<string, unknown> | null {
  if (!existsSync(path)) return null;
  try {
    return JSON.parse(readFileSync(path, "utf8")) as Record<string, unknown>;
  } catch {
    return null;
  }
}

/** 事件类型（`type` 字段；trace 行以 `type` 为判别键）。 */
export function eventType(e: TraceEvent): string {
  return typeof e.type === "string" ? e.type : "";
}

/** turn 边界与工具调用计数（e2e / 探针 / 反馈共用同一口径）。 */
export function turnCounts(events: TraceEvent[]): {
  turnStarts: number;
  turnEnds: number;
  toolCalls: number;
} {
  let turnStarts = 0;
  let turnEnds = 0;
  let toolCalls = 0;
  for (const e of events) {
    const t = eventType(e);
    if (t === "turn_start") turnStarts += 1;
    else if (t === "turn_end") turnEnds += 1;
    else if (t === "tool_call") toolCalls += 1;
  }
  return { turnStarts, turnEnds, toolCalls };
}

/** 尾事件时间（epoch ms；无 `ts` 返回 null）。 */
export function latestEventAt(events: TraceEvent[]): number | null {
  if (events.length === 0) return null;
  const ts = events[events.length - 1].ts;
  if (!ts) return null;
  const t = new Date(ts).getTime();
  return Number.isNaN(t) ? null : t;
}

/** 同 `decision_id` 出现次数（L4 循环判定用）。 */
export function decisionCounts(events: TraceEvent[]): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const e of events) {
    if (e.decision_id) counts[e.decision_id] = (counts[e.decision_id] ?? 0) + 1;
  }
  return counts;
}
