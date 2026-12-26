import * as fs from "node:fs";
import * as path from "node:path";

/** human-channel 合法 gate 闭集（三条硬门禁 + 外部窗口 + 人工执行通道）。 */
export const HUMAN_GATES: Record<string, true> = {
  "isahl-freeze": true,
  "push-authorization": true,
  "rejected-proposal": true,
  "external-window": true,
  "manual-exec": true,
};

export type ChangeResolver = (id: string) => boolean;
export type ModelRequestResolver = (id: string) => boolean;

export interface DispositionResolvers {
  change: ChangeResolver;
  modelRequest?: ModelRequestResolver;
}

/** 生产 change resolver：活跃目录或归档目录存在；无 OpenSpec 面的调用仓显式降级。 */
export function makeChangeResolver(root: string): {
  resolve: ChangeResolver;
  degraded: boolean;
} {
  const changesDir = path.join(root, "openspec", "changes");
  const archiveDir = path.join(changesDir, "archive");
  const degraded = !fs.existsSync(changesDir) && !fs.existsSync(archiveDir);
  return {
    degraded,
    resolve(id: string): boolean {
      if (!/^[a-z0-9][a-z0-9-]*$/.test(id) || id.length >= 64) return false;
      if (degraded) return true;
      if (fs.existsSync(path.join(changesDir, id))) return true;
      if (!fs.existsSync(archiveDir)) return false;
      for (const entry of fs.readdirSync(archiveDir)) {
        if (entry.length > 11 && entry[10] === "-" && entry.slice(11) === id)
          return true;
      }
      return false;
    },
  };
}

/** 只读引用既有模型申请；落地/驳回申请不能继续充当 open/deferred 的处置。 */
export function makeModelRequestResolver(root: string): ModelRequestResolver {
  return (id: string): boolean => {
    const validId =
      id.length > 0 &&
      id.length <= 64 &&
      /^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(id) &&
      !id.includes("..");
    if (!validId) return false;
    const file = path.join(root, ".planning", "model-requests", `${id}.json`);
    try {
      const row = JSON.parse(fs.readFileSync(file, "utf8")) as {
        id?: unknown;
        status?: unknown;
      };
      return (
        row.id === id &&
        typeof row.status === "string" &&
        ["proposed", "accepted", "deferred"].includes(row.status)
      );
    } catch {
      return false;
    }
  };
}

/** 单个 disposition 的共享判定；null = 合法，字符串 = 可归因错误。 */
export function dispositionError(
  kind: string,
  rawArg: string,
  resolvers: DispositionResolvers,
  allowModelRequest = false,
): string | null {
  const arg = rawArg.trim();
  if (kind === "decision-sheet") {
    if (
      /^\d{4}-\d{2}-\d{2}$/.test(arg) &&
      !Number.isNaN(Date.parse(`${arg}T00:00:00Z`))
    )
      return null;
    return `decision-sheet 日期非法（${arg || "空"}，须 YYYY-MM-DD）`;
  }
  if (kind === "human-channel") {
    const gate = arg.split(":", 1)[0]!.trim();
    if (HUMAN_GATES[gate] === true) return null;
    return `human-channel gate 未知（${gate || "空"}；闭集 = ${Object.keys(HUMAN_GATES).join(" | ")}）`;
  }
  if (kind === "change") {
    if (resolvers.change(arg)) return null;
    return `change 不可解析（${arg || "空"}；须存在 openspec/changes/<id>/ 或 archive/YYYY-MM-DD-<id>/）`;
  }
  if (allowModelRequest && kind === "model-request") {
    if (resolvers.modelRequest?.(arg) === true) return null;
    return `model-request 不可解析或已终结（${arg || "空"}；须存在 .planning/model-requests/<id>.json 且状态为 proposed/accepted/deferred）`;
  }
  return `未知 disposition 形态（${kind}；合法 = decision-sheet | human-channel | change${allowModelRequest ? " | model-request" : ""}）`;
}
