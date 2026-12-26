/**
 * model-applied-marker.ts — 「已应用模型版本」标记文件（`.tmp/model-applied.json`）的形态与读取。
 *
 * 写入面**只有** `scripts/db/reset-db.sh`（参考库重建成功后经
 * `scripts/db/lib/model-service-retention.sh::model_applied_mark` 落盘）；本模块只读。
 *
 * 为什么下沉到 lib：标记路径与读取语义原先住在 `scripts/model-service/constants.ts` /
 * `protocol.ts`（CLI 层）。消费方现在还包括 `scripts/lib/model-version.ts`（六个 DB 派生产物
 * 生成器的共同入口）与 `scripts/model-service/post-pull.ts`，放在 CLI 层会让库反向依赖命令行。
 * CLI 侧保留再导出，对外 API 逐字不变。
 *
 * 语义边界：标记 = **本机 dev 库最近一次成功重放的模型锚点**。它**不是**发布台账
 * （`isahl_meta.model_publish_records`：发布 timeline 的只读投影，唯一写者 = 发布链），
 * 两者只在「取较新者」这一点上合流（见 `scripts/lib/model-version.ts`）。
 */
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

/** 项目根（本文件位于 `<root>/scripts/lib/`）。 */
const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");

/** 已应用模型版本标记的默认路径（可选 env 覆盖见 {@link resolveAppliedMarkerPath}） */
export const MODEL_APPLIED_FILE = join(ROOT, ".tmp/model-applied.json");

/** 已应用版本标记（写入面 = DB 重放脚本；本模块只读） */
export type AppliedMarker = {
  known: boolean;
  version: string | null;
  source: string | null;
  applied_at: string | null;
  reason?: string;
};

/** 标记路径（env `ALIOTH_MODEL_APPLIED_FILE` 覆盖，与 shell 侧同契约） */
export function resolveAppliedMarkerPath(env: NodeJS.ProcessEnv = process.env): string {
  const override = env.ALIOTH_MODEL_APPLIED_FILE?.trim();
  return resolve(override || MODEL_APPLIED_FILE);
}

/** 读 applied 标记；不存在/不可解析/`version` 为空 ⇒ `known:false` + 原因（MUST NOT 猜测） */
export function readAppliedMarker(path: string): AppliedMarker {
  if (!existsSync(path)) {
    return {
      known: false,
      version: null,
      source: null,
      applied_at: null,
      reason: `标记文件不存在（${path}）——DB 重放收尾未记录已应用版本`,
    };
  }
  try {
    const raw: unknown = JSON.parse(readFileSync(path, "utf8"));
    // 运行时收窄（禁内联断言直取成员）：version 是字符串且非空才算已知
    if (!raw || typeof raw !== "object" || !("version" in raw) || typeof raw.version !== "string") {
      return {
        known: false,
        version: null,
        source: null,
        applied_at: null,
        reason: `标记文件缺 version（${path}）`,
      };
    }
    const version = raw.version.trim();
    if (!version) {
      return {
        known: false,
        version: null,
        source: null,
        applied_at: null,
        reason: `标记文件缺 version（${path}）`,
      };
    }
    const source = "source" in raw && typeof raw.source === "string" ? raw.source : null;
    const appliedAt = "applied_at" in raw && typeof raw.applied_at === "string" ? raw.applied_at : null;
    return { known: true, version, source, applied_at: appliedAt };
  } catch (e) {
    return {
      known: false,
      version: null,
      source: null,
      applied_at: null,
      reason: `标记文件无法解析（${path}）：${e instanceof Error ? e.message : String(e)}`,
    };
  }
}
