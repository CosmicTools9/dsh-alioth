/**
 * task-ledger-lease — 账本 owner 租约与回收（OMP / ZCode / CLI 共用）。
 *
 * 设计约束：
 * - 状态存用户级目录（~/.omp/task-ledger/owners），不写账本、不写仓库；
 * - owner 指纹 = PID + 命令行 + 启动时刻（LC_ALL=C 的 ps），防 PID 复用；
 * - claim 用 `open(..., "wx")` 原子创建；存活冲突拒绝，可证明已退出才回收；
 * - 只有 `dead` 可回收；`unknown` 一律保留（无证据不得判死）。
 *
 * 本模块只做文件/进程判定，不读账本正文；账本选择在 task-ledger-guard。
 */
import * as fs from "node:fs";
import * as path from "node:path";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { homedir } from "node:os";

export const LEDGER_DIR = ".planning/ledger";
export const SESSION_DIR = "sessions";
export const ARCHIVE_DIR = "archive";

export type OwnerKind = "omp" | "zcode" | "cli";

export interface LedgerOwnerRecord {
  ledger: string;
  ownerPid: number;
  ownerKind: OwnerKind;
  ownerCmd: string;
  ownerStart: string;
  claimedAt: string;
  heartbeatAt: string;
}

export type OwnerLiveness = "alive" | "dead" | "unknown";

export interface ClaimResult {
  ok: boolean;
  reason:
    | "claimed"
    | "already-owner"
    | "live-other"
    | "unverifiable"
    | "invalid"
    | "error";
  message?: string;
  owner?: LedgerOwnerRecord;
}

/** owner 状态目录；测试可经 OMP_TASK_LEDGER_STATE_DIR 完全隔离。 */
export function ownerStateDir(): string {
  const override = process.env.OMP_TASK_LEDGER_STATE_DIR;
  if (override && override.trim() !== "") return path.resolve(override);
  return path.join(homedir(), ".omp", "task-ledger", "owners");
}

/** 账本绑定路径校验：顶层 `task.md` 或 `sessions/<session>/<task>.md`。 */
export function normalizeLedgerRel(
  requested: string | undefined,
): string | null {
  if (typeof requested !== "string" || requested.trim() === "") return null;
  if (path.isAbsolute(requested)) return null;
  const rel = requested.replace(/\\/g, "/");
  if (!rel.endsWith(".md")) return null;
  const parts = rel.split("/");
  if (parts.some((part) => part === "" || part === "." || part === ".."))
    return null;
  if (parts.length === 1) return parts[0];
  if (parts.length === 3 && parts[0] === SESSION_DIR && parts[1] && parts[2]) {
    return `${parts[0]}/${parts[1]}/${parts[2]}`;
  }
  return null;
}

/** 相对绑定 → 绝对账本路径（调用方已 normalize）。 */
export function ledgerAbs(cwd: string, rel: string): string {
  return path.join(cwd, LEDGER_DIR, ...rel.split("/"));
}

/** 从绝对路径推回绑定相对路径；不在 ledger 根内返回 null。 */
export function ledgerRelFromAbs(cwd: string, abs: string): string | null {
  const root = path.resolve(cwd, LEDGER_DIR);
  const resolved = path.resolve(abs);
  const relative = path.relative(root, resolved);
  if (relative.startsWith("..") || path.isAbsolute(relative)) return null;
  return normalizeLedgerRel(relative.split(path.sep).join("/"));
}

function psField(pid: number, field: "command" | "lstart"): string | null {
  try {
    const value = execFileSync("ps", ["-o", `${field}=`, "-p", String(pid)], {
      encoding: "utf8",
      env: { ...process.env, LC_ALL: "C" },
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    return value === "" ? null : value;
  } catch {
    return null;
  }
}

function pidExists(pid: number): boolean | null {
  if (!Number.isInteger(pid) || pid <= 1) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    const code = (error as { code?: string } | null)?.code;
    // ESRCH = no such process; EPERM = exists but not ours.
    if (code === "ESRCH") return false;
    return null;
  }
}

/** 当前进程指纹；ps 不可读 ⇒ null（调用方 fail-closed）。 */
export function currentProcessFingerprint(pid: number = process.pid): {
  pid: number;
  cmd: string;
  start: string;
} | null {
  const exists = pidExists(pid);
  if (exists !== true) return null;
  const cmd = psField(pid, "command");
  const start = psField(pid, "lstart");
  if (!cmd || !start) return null;
  return { pid, cmd, start };
}

/** 记录是否仍由原进程持有；只有明确 dead 才返回 dead。 */
export function ownerLiveness(
  record: Pick<LedgerOwnerRecord, "ownerPid" | "ownerCmd" | "ownerStart">,
): OwnerLiveness {
  if (
    !Number.isInteger(record.ownerPid) ||
    record.ownerPid <= 1 ||
    !record.ownerCmd ||
    !record.ownerStart
  ) {
    return "unknown";
  }
  const exists = pidExists(record.ownerPid);
  if (exists === false) return "dead";
  if (exists === null) return "unknown";
  const cmd = psField(record.ownerPid, "command");
  const start = psField(record.ownerPid, "lstart");
  if (!cmd || !start) return "unknown";
  return cmd === record.ownerCmd && start === record.ownerStart
    ? "alive"
    : "dead";
}

/** owner 状态文件路径（测试/诊断使用；调用方不应手写生产记录）。 */
export function ownerFileFor(abs: string): string {
  const key = createHash("sha256").update(path.resolve(abs)).digest("hex");
  return path.join(ownerStateDir(), `${key}.json`);
}

export function readOwner(abs: string): LedgerOwnerRecord | null {
  try {
    const text = fs.readFileSync(ownerFileFor(abs), "utf8");
    const parsed = JSON.parse(text) as Partial<LedgerOwnerRecord>;
    if (
      typeof parsed.ledger !== "string" ||
      !Number.isInteger(parsed.ownerPid) ||
      (parsed.ownerKind !== "omp" &&
        parsed.ownerKind !== "zcode" &&
        parsed.ownerKind !== "cli") ||
      typeof parsed.ownerCmd !== "string" ||
      typeof parsed.ownerStart !== "string" ||
      typeof parsed.claimedAt !== "string" ||
      typeof parsed.heartbeatAt !== "string"
    ) {
      return null;
    }
    return parsed as LedgerOwnerRecord;
  } catch {
    return null;
  }
}

function writeOwner(abs: string, record: LedgerOwnerRecord): void {
  fs.mkdirSync(ownerStateDir(), { recursive: true });
  const temp = path.join(
    ownerStateDir(),
    `.owner-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2)}.tmp`,
  );
  try {
    fs.writeFileSync(temp, `${JSON.stringify(record)}\n`, {
      encoding: "utf8",
      mode: 0o600,
    });
    fs.renameSync(temp, ownerFileFor(abs));
  } finally {
    fs.rmSync(temp, { force: true });
  }
}

/**
 * 原子 claim。`ownerPid` 默认为当前进程；ZCode injector 传 host PID。
 * 已由同一指纹持有 ⇒ 刷新 heartbeat 并成功。
 */
export function claimOwner(
  abs: string,
  ledger: string,
  kind: OwnerKind,
  ownerPid: number = process.pid,
): ClaimResult {
  const rel = normalizeLedgerRel(ledger);
  if (!rel)
    return { ok: false, reason: "invalid", message: `非法账本绑定: ${ledger}` };
  const fingerprint = currentProcessFingerprint(ownerPid);
  if (!fingerprint) {
    return {
      ok: false,
      reason: "unverifiable",
      message: `无法读取 owner 指纹（pid=${ownerPid}）`,
    };
  }
  const now = new Date().toISOString();
  const record: LedgerOwnerRecord = {
    ledger: rel,
    ownerPid: fingerprint.pid,
    ownerKind: kind,
    ownerCmd: fingerprint.cmd,
    ownerStart: fingerprint.start,
    claimedAt: now,
    heartbeatAt: now,
  };
  fs.mkdirSync(ownerStateDir(), { recursive: true });
  const temp = path.join(
    ownerStateDir(),
    `.claim-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2)}.tmp`,
  );
  try {
    fs.writeFileSync(temp, `${JSON.stringify(record)}\n`, {
      encoding: "utf8",
      mode: 0o600,
    });
    for (let attempt = 0; attempt < 2; attempt += 1) {
      try {
        // 先完整写临时文件，再用 link 原子发布；避免“空文件可见”半写窗口。
        fs.linkSync(temp, ownerFileFor(abs));
        return { ok: true, reason: "claimed", owner: record };
      } catch (error) {
        const code = (error as { code?: string } | null)?.code;
        if (code !== "EEXIST") {
          return { ok: false, reason: "error", message: String(error) };
        }
        const existing = readOwner(abs);
        if (!existing) {
          // 损坏记录不是证据；清理后重试，若并发 claim 由下一轮 EEXIST 裁决。
          try {
            fs.rmSync(ownerFileFor(abs), { force: true });
          } catch {
            return {
              ok: false,
              reason: "error",
              message: "owner 状态不可读且无法清理",
            };
          }
          continue;
        }
        if (
          existing.ownerPid === record.ownerPid &&
          existing.ownerCmd === record.ownerCmd &&
          existing.ownerStart === record.ownerStart
        ) {
          const heartbeat: LedgerOwnerRecord = {
            ...existing,
            heartbeatAt: now,
          };
          writeOwner(abs, heartbeat);
          return { ok: true, reason: "already-owner", owner: heartbeat };
        }
        const liveness = ownerLiveness(existing);
        if (liveness === "alive") {
          return {
            ok: false,
            reason: "live-other",
            message: `账本已被存活 owner 持有: pid=${existing.ownerPid} kind=${existing.ownerKind}`,
            owner: existing,
          };
        }
        if (liveness === "unknown") {
          return {
            ok: false,
            reason: "unverifiable",
            message: `账本 owner 状态不可判定（pid=${existing.ownerPid}）；拒绝共享`,
            owner: existing,
          };
        }
        // dead：回收后重试一次；若并发 claim，下一轮 EEXIST 由存活检查裁决。
        try {
          fs.rmSync(ownerFileFor(abs), { force: true });
        } catch {
          return {
            ok: false,
            reason: "error",
            message: "stale owner 清理失败",
          };
        }
      }
    }
    return { ok: false, reason: "live-other", message: "owner claim 竞争失败" };
  } finally {
    fs.rmSync(temp, { force: true });
  }
}

/** 释放自己持有的 owner；不是自己的记录绝不删除。 */
export function releaseOwner(
  abs: string,
  ownerPid: number = process.pid,
): boolean {
  const existing = readOwner(abs);
  if (!existing || existing.ownerPid !== ownerPid) return false;
  const fingerprint = currentProcessFingerprint(ownerPid);
  if (
    !fingerprint ||
    existing.ownerCmd !== fingerprint.cmd ||
    existing.ownerStart !== fingerprint.start
  ) {
    return false;
  }
  try {
    fs.rmSync(ownerFileFor(abs), { force: true });
    return true;
  } catch {
    return false;
  }
}

/** 显式 CLI settle/release 使用：删除任意 owner 记录（账本已归档/用户明确释放）。 */
export function forceReleaseOwner(abs: string): boolean {
  try {
    if (!fs.existsSync(ownerFileFor(abs))) return false;
    fs.rmSync(ownerFileFor(abs), { force: true });
    return true;
  } catch {
    return false;
  }
}

/** GC：只删除明确 dead 的 owner；unknown 保留。 */
export function gcOwners(): { reclaimed: number; retained: number } {
  const dir = ownerStateDir();
  let reclaimed = 0;
  let retained = 0;
  let files: string[];
  try {
    files = fs.readdirSync(dir).filter((f) => f.endsWith(".json"));
  } catch {
    return { reclaimed: 0, retained: 0 };
  }
  for (const file of files) {
    try {
      const text = fs.readFileSync(path.join(dir, file), "utf8");
      const parsed = JSON.parse(text) as Partial<LedgerOwnerRecord>;
      if (
        typeof parsed.ownerPid !== "number" ||
        typeof parsed.ownerCmd !== "string" ||
        typeof parsed.ownerStart !== "string"
      ) {
        fs.rmSync(path.join(dir, file), { force: true });
        reclaimed += 1;
        continue;
      }
      if (ownerLiveness(parsed as LedgerOwnerRecord) === "dead") {
        fs.rmSync(path.join(dir, file), { force: true });
        reclaimed += 1;
      } else {
        retained += 1;
      }
    } catch {
      // 损坏记录不是证据，但也不阻塞；保留待人工/后续 GC。
      retained += 1;
    }
  }
  return { reclaimed, retained };
}

/** 删除空的 sessions/<dir>；不递归删非空目录。 */
export function pruneEmptySessionDirs(cwd: string): number {
  const root = path.join(cwd, LEDGER_DIR, SESSION_DIR);
  let removed = 0;
  let entries: fs.Dirent[];
  try {
    entries = fs.readdirSync(root, { withFileTypes: true });
  } catch {
    return 0;
  }
  for (const entry of entries) {
    if (!entry.isDirectory()) continue;
    const dir = path.join(root, entry.name);
    try {
      if (fs.readdirSync(dir).length === 0) {
        fs.rmdirSync(dir);
        removed += 1;
      }
    } catch {
      // 权限/竞态：保留
    }
  }
  return removed;
}

/** settle 归档：追加 marker + 收尾段，移动到 archive（重名加时间戳）。 */
export function settleLedger(
  cwd: string,
  rel: string,
  reason = "任务收尾",
): { archived: string; released: boolean } {
  const normalized = normalizeLedgerRel(rel);
  if (!normalized) throw new Error(`非法账本绑定: ${rel}`);
  const abs = ledgerAbs(cwd, normalized);
  const text = fs.readFileSync(abs, "utf8");
  if (!text.includes("<!-- ledger:settled -->")) {
    const date = new Date().toISOString().slice(0, 10);
    fs.appendFileSync(
      abs,
      `\n## 收尾\n<!-- ledger:settled -->\n- ${date}：${reason}\n`,
      "utf8",
    );
  }
  const archiveDir = path.join(cwd, LEDGER_DIR, ARCHIVE_DIR);
  fs.mkdirSync(archiveDir, { recursive: true });
  const base = path.basename(normalized);
  let target = path.join(archiveDir, base);
  if (fs.existsSync(target)) {
    target = path.join(
      archiveDir,
      `${base.replace(/\.md$/, "")}-${Date.now()}.md`,
    );
  }
  fs.renameSync(abs, target);
  const released = forceReleaseOwner(abs);
  pruneEmptySessionDirs(cwd);
  return {
    archived: path
      .relative(path.join(cwd, LEDGER_DIR), target)
      .split(path.sep)
      .join("/"),
    released,
  };
}

/** 是否已收尾（正文标记）。 */
export function isSettledText(text: string): boolean {
  return text.includes("<!-- ledger:settled -->");
}
