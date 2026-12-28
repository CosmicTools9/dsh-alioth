#!/usr/bin/env bun
/**
 * visual-verify.ts — 视觉验证 CLI 工具（ego-browser 后端）
 *
 * 原浏览器桥实现已整体替换：浏览器操作经 `ego-browser nodejs` heredoc
 * （task space + openOrReuseTab + captureScreenshot + CDP viewport）。
 *
 * 子命令:
 *   ensure                          ego-browser 可用性检查
 *   probe                           运行时能力探针（helper facade typeof；不创建 task space）
 *   capture <url> --out <dir>       截图（三档 viewport 硬编码循环）
 *   element <url> --path <css> --out <dir> [--expect-gone]  元素级复核（定位 + bounding rect 截图）
 *   quote <url> --exact <文本> [--prefix <文本>] [--suffix <文本>] --out <dir> [--expect-gone]
 *                                                     文本引文复核（页内模糊匹配第三定位腿）
 *   report [options]                生成 report.json 并存到原型旁
 *   close                           （已移除：capture/verify 结束总是关闭 task space）
 *   verify <prototype.html>         全自动流水线（推荐）
 *
 * 用法:
 *   bun scripts/visual-verify.ts ensure
 *   bun scripts/visual-verify.ts capture file:///path/to/proto.html --out /tmp/vv
 *   bun scripts/visual-verify.ts element http://localhost:49494 --path 'body' --out /tmp/vv-element
 *   bun scripts/visual-verify.ts report --type module --ns WZ --name user-mgmt --version v5 --score 95
 *   bun scripts/visual-verify.ts close
 *   （close 子命令已移除——capture/verify 结束总是关闭 task space）
 *   bun scripts/visual-verify.ts verify Pre-Proc/WZ/Prototypes/Modules/user-mgmt/m-v5.html
 *
 * 所有子命令输出 JSON 到 stdout，日志到 stderr。
 * 退出码: 0=PASS, 1=FAIL, 2=UNREACHABLE
 */
import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { resolve, dirname, relative } from "node:path";
import { tmpdir } from "node:os";
import {
  spawn,
  spawnSync,
  execSync,
  type ChildProcessWithoutNullStreams,
} from "node:child_process";
import {
  LAYOUT_PROBE,
  LAYOUT_PROBE_VERSION,
  dimensionsFrom,
  narrowViolations,
  scoreFrom,
  maxSignals,
  HARD_ERROR_CAP,
  HARD_ERROR_DEDUCTION,
  NARROW_CAP,
  NARROW_DEDUCTION,
  SCORE_BASE,
  SCORE_MIN,
  SCORING_VERSION,
  VISUAL_PASS_SCORE,
  type ViewportMetrics,
  type ViewportSignals,
  type NarrowViolation,
} from "./lib/layout-signals";
import {
  EGO_PROFILE_ENV,
  EGO_PROFILES_SCRIPT,
  egoSpaceHeader,
  resolveEgoProfile,
} from "./lib/ego-space";
import { egoSafePreamble } from "./lib/ego-safe-preamble";
import {
  egoCompatPrelude,
  egoSpawnArgs as egoCliSpawnArgs,
} from "./lib/ego-cli";
import { loadHostProfiles, resolveDesignTarget } from "./lib/design-target";
import { selectPrototypeAssembly } from "./prototype-tool.js";
import {
  HEARTBEAT_INTERVAL_MS,
  LOCK_WAIT_DEFAULT_MS,
  lockStaleness,
} from "./lib/ego-lock-staleness";
import { elementResolveScript, quoteResolveScript, type QuoteAnchorSpec } from "./visual-verify-element-probe.ts";

// ── Config ──
const EGO_BIN = "ego-browser";
const EGO_RESULT_PREFIX = "EGO_RESULT:";

/** 命名运行时实例（`--ego-server-name` / `VV_EGO_SERVER_NAME`）：ego 支持多实例并存，
 * 并发会话据此使用**独立实例**，从结构上免除共享锁排队与「一个会话毒化全体」的传染
 * （2026-09-22 全仓通道死锁的根因之一是共享单实例）。未指定 = 默认实例（向后兼容）。 */
let egoServerName = process.env.VV_EGO_SERVER_NAME ?? "";

/** ego 子进程参数：代际适配（`nodejs` / `stdin`）+ 命名实例前置。所有 spawn 点 MUST 经此。 */
function egoSpawnArgs(): string[] {
  return egoCliSpawnArgs(egoServerName, EGO_BIN);
}

/** 运行时版本闸门（`verify` / `capture` / `element` 入口 MUST 调用）。
 *
 * 规则（2026-11-08 裁决）：ego 是外部 app，**更新的版本一律可用**（不钉死版本）；
 * 只有「低于基线」（需要退化版本时）才拦，且可用 `EGO_ALLOW_OLDER=1` 显式放行。
 * 运行时不可达/断言脚本执行失败 ⇒ exit 2（UNREACHABLE），可用 `VV_SKIP_EGO_VERSION_CHECK=1` 豁免。 */
function assertEgoVersion(): void {
  if (process.env.VV_SKIP_EGO_VERSION_CHECK === "1") {
    log("  ⚠ 已豁免 ego 运行时版本断言（VV_SKIP_EGO_VERSION_CHECK=1）");
    return;
  }
  const script = resolve(import.meta.dir ?? ".", "check/check-ego-version.sh");
  if (!existsSync(script)) {
    log("  ⚠ 未找到 check-ego-version.sh，跳过版本断言");
    return;
  }
  let out = "";
  let status = 0;
  try {
    const r = spawnSync("bash", [script], {
      timeout: 20_000,
      encoding: "utf-8",
    });
    status = r.status ?? 0;
    out = `${r.stdout ?? ""}${r.stderr ?? ""}`.trim();
  } catch (e) {
    log(`✗ ego 运行时版本断言执行失败：${String(e).slice(0, 200)}`);
    log("  （离线/无浏览器环境可用 VV_SKIP_EGO_VERSION_CHECK=1 显式豁免）");
    process.exit(2);
  }
  const first = out.split("\n")[0] ?? "";
  if (
    status === 0 &&
    (first.includes("版本匹配") || first.includes("版本兼容"))
  ) {
    log(`  ✓ ${first}`);
    return;
  }
  if (first.includes("低于基线")) {
    // `EGO_ALLOW_OLDER=1` 是 check-ego-version.sh 的**文档化逃生舱**（rc=0 + ⚠️ 首行）：
    // 放行必须生效，MUST NOT 在包裹层二次拦截（2026-11-10 实测：恰好被此处误杀）。
    if (status === 0) {
      log(`  ⚠ ego 运行时低于基线（已显式放行）：\n${out}`);
      return;
    }
    log(`✗ ego 运行时低于基线：\n${out}`);
    log(
      "  → 处置：升级 ego-browser 即可；确实需要退化运行时用 EGO_ALLOW_OLDER=1 显式放行（会话内标注原因）",
    );
    process.exit(2);
  }
  log(`✗ ego 运行时版本断言失败：\n${out}`);
  log("  （离线/无浏览器环境可用 VV_SKIP_EGO_VERSION_CHECK=1 显式豁免）");
  process.exit(2);
}

/** 本次 run 请求的 ego profile（`--profile` > `EGO_PROFILE_ID`）；未指定 → ego 默认 profile。
 * profile 决定 task space 的 cookie jar（与用户标签页共享）⇒ 登录态复用入口。 */
let requestedProfile: string | undefined;

/** 三档 viewport — 硬编码循环 */
const VIEWPORTS = [
  { label: "desktop", w: 1440, h: 900 },
  { label: "tablet", w: 768, h: 1024 },
  { label: "mobile", w: 375, h: 812 },
] as const;

// 每次 run 唯一 task space 名（内部生成，不接受外部覆盖——防止误关用户/他人空间）
const SESSION_NAME = `alioth-visual-verify-${process.pid}-${Date.now()}`;
/** lease CLI 绝对路径（cwd 无关——异 cwd 调用同样可用，见 ego-browser SKILL 的 cwd 坑）。 */
const LEASE_CLI = resolve(import.meta.dir, "ego", "lease.ts");

// ── 跨进程并发闸门 ──
// 每个 capture/verify 进程运行期间持有一个导航浏览器（~150-250MB renderer）；
// 并行启动多个会累积内存直至爆炸。闸门保证**同一作用域**内同一时刻仅一个 capture/verify：
// 作用域 = ns（按目标路径/仓库身份解析）——不同 ns 可并行（各持 1 个 renderer，上限 = ns 数），
// 同 ns 仍串行；无法解析出 ns（临时目录/任意 URL）⇒ 回落 `all` 全局作用域（保持旧语义）。
// 锁为目录（mkdirSync 原子获取）；陈旧回收用原子 rename 到唯一 quarantine 名，
// 只有 rename 成功者有权删除——杜绝“读 pid 后 unlink”的删除竞态。
// 锁根 = 临时根（仓父目录 `/.tmp`；跨平台统一，见 scripts/lib/cargo-target-dirs.sh::cargo_tmp_root）
const LOCK_BASE =
  process.env.ALIOTH_TMP_ROOT ?? resolve(import.meta.dir, "..", "..", ".tmp");

/** 锁目录（按作用域分片）：`alioth-visual-verify-<scope>.lock.d`；`scope=all` 为全局兜底。 */
function lockDirFor(scope: string): string {
  return `${LOCK_BASE}/alioth-visual-verify-${scope}.lock.d`;
}

/** 作用域解析：`VV_LOCK_SCOPE` 显式 > 目标提示/cwd 中的 `Pre-Proc/<ns>/` 或 `Alioth-NS-<ns>` > `all`。 */
function lockScope(hint: string): string {
  const explicit = process.env.VV_LOCK_SCOPE;
  const pick = (s: string): string | null => {
    const m =
      /Pre-Proc\/([A-Za-z0-9-]+)\//.exec(s) ??
      /Alioth-NS-([A-Za-z0-9-]+)/.exec(s);
    return m === null ? null : m[1]!.replace(/[^A-Za-z0-9_-]/g, "_");
  };
  if (explicit !== undefined && explicit !== "")
    return explicit.replace(/[^A-Za-z0-9_-]/g, "_");
  return pick(hint) ?? pick(process.cwd()) ?? "all";
}
/** 锁等待上限（默认 180s > 单轮 verify ~85s）。同一 checkout 上多会话并发时，窗口小于对方
 * 单轮时长会让后来者被持续饿死（实测 26 分钟零次获取）。`VV_LOCK_WAIT_MS` 可放宽/收紧
 * （等待即不动用 renderer，加大等待不增加内存风险）；非法/非正数回退默认值。 */
const LOCK_TIMEOUT_MS = (() => {
  const raw = Number(process.env.VV_LOCK_WAIT_MS);
  return Number.isFinite(raw) && raw > 0 ? raw : LOCK_WAIT_DEFAULT_MS;
})();

/** 当前持有者的心跳刷新计时器（释放时清除） */
let lockHeartbeatTimer: NodeJS.Timeout | null = null;

function heartbeatAgeMs(lockDir: string, now = Date.now()): number | null {
  const st = statSync(`${lockDir}/heartbeat`, { throwIfNoEntry: false });
  return st ? Math.max(0, now - st.mtimeMs) : null;
}

function tokenAgeMs(lockDir: string, now = Date.now()): number {
  const st = statSync(`${lockDir}/token`, { throwIfNoEntry: false });
  return st ? Math.max(0, now - st.mtimeMs) : Number.POSITIVE_INFINITY;
}

function holderPidOf(lockDir: string): number {
  try {
    const token = readFileSync(`${lockDir}/token`, "utf-8").trim();
    const pid = Number(token.split("-")[0]);
    return Number.isInteger(pid) && pid > 0 ? pid : 0;
  } catch {
    return 0;
  }
}

function pidAlive(pid: number): boolean {
  if (pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

async function acquireLock(
  scope: string,
): Promise<{ ok: true; released: () => void } | { ok: false; error: string }> {
  const lockDir = lockDirFor(scope);
  const heartbeatFile = `${lockDir}/heartbeat`;
  const token = `${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  const deadline = Date.now() + LOCK_TIMEOUT_MS;
  const waitStartedAt = Date.now();
  let lastWaitLogAt = waitStartedAt;
  for (;;) {
    try {
      mkdirSync(lockDir); // 原子获取
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== "EEXIST") {
        return { ok: false, error: `lock acquire failed: ${String(e)}` };
      }
      const holderPid = holderPidOf(lockDir);
      const verdict = lockStaleness({
        pidAlive: pidAlive(holderPid),
        heartbeatAgeMs: heartbeatAgeMs(lockDir),
        tokenAgeMs: tokenAgeMs(lockDir),
      });
      if (!verdict.stale) {
        if (Date.now() >= deadline) {
          return {
            ok: false,
            error:
              `另一个 visual-verify 进程 (pid=${holderPid}) 仍在运行（心跳新鲜），已排队 ${LOCK_TIMEOUT_MS / 1000}s 未获得共享锁。` +
              `共享锁用于串行化以避免 renderer 内存累积；持有者健康时**不要**删除锁目录 ${lockDir}。` +
              `出路：① 放宽等待（VV_LOCK_WAIT_MS=<毫秒>）；② 独立实例隔离（VV_EGO_SERVER_NAME=<name>，需 app 侧起命名服务）`,
          };
        }
        // 显式排队状态（每 10s 一行），避免「静默失败」被误读为工具无响应
        if (Date.now() - lastWaitLogAt > 10_000) {
          lastWaitLogAt = Date.now();
          log(
            `  ⏳ 在共享锁上排队：持有者 pid=${holderPid}，已等待 ${Math.round((Date.now() - waitStartedAt) / 1000)}s（上限 ${LOCK_TIMEOUT_MS / 1000}s）`,
          );
        }
        // 轮询间隔必须显著小于「持有者循环重启」的间隔，否则等待方在结构上永远输：
        // 实测另一会话的 shell 循环在释放瞬间 ~100ms 内重新 mkdir，而 1s 轮询的探测
        // 相位必然落后 ⇒ 900s 等待窗口内零次获取（饥饿）。100ms 给出公平胜率；
        // 20 次/秒的 stat+mkdir 开销可忽略。
        await delay(100);
        continue;
      }
      // 陈旧锁（PID 已死 / 心跳过期 / 心跳缺失且锁年龄超阈值）：原子 rename 到唯一
      // quarantine 名，只有 rename 成功者可删除；rename 失败说明另一等待者已抢先回收
      // 或持有者已恢复 → 重试
      log(`  ♻️  回收陈旧锁（${verdict.reason}）：pid=${holderPid}`);
      const quarantine = `${lockDir}.q-${process.pid}-${Date.now()}`;
      try {
        renameSync(lockDir, quarantine);
      } catch {
        continue;
      }
      try {
        rmSync(quarantine, { recursive: true, force: true });
      } catch {
        /* 尽力 */
      }
      continue;
    }
    // mkdir 成功：原子写入 token（临时文件 + rename，防半写被读到）
    try {
      const tmp = `${lockDir}/.token-${process.pid}`;
      writeFileSync(tmp, token, "utf-8");
      renameSync(tmp, `${lockDir}/token`);
    } catch (e) {
      try {
        rmSync(lockDir, { recursive: true, force: true });
      } catch {
        /* 尽力 */
      }
      return { ok: false, error: `lock token write failed: ${String(e)}` };
    }
    // 心跳：持有者周期刷新，供等待方判定「活着但卡死」（本次死锁场景的自愈面）
    const touchHeartbeat = () => {
      try {
        writeFileSync(heartbeatFile, String(Date.now()), "utf-8");
      } catch {
        /* 尽力：心跳失败不阻断持有 */
      }
    };
    touchHeartbeat();
    lockHeartbeatTimer = setInterval(touchHeartbeat, HEARTBEAT_INTERVAL_MS);
    if (typeof lockHeartbeatTimer.unref === "function")
      lockHeartbeatTimer.unref();
    // 释放前读回 token 校验仍是自己：被 quarantine 回收过的旧持有者退出时
    // 不得删除后来进程重建的锁
    const released = () => {
      if (lockHeartbeatTimer) {
        clearInterval(lockHeartbeatTimer);
        lockHeartbeatTimer = null;
      }
      try {
        if (readFileSync(`${lockDir}/token`, "utf-8").trim() === token) {
          rmSync(lockDir, { recursive: true, force: true });
        }
      } catch {
        /* 已被回收或内容损坏 */
      }
    };
    // process.exit() 不会执行 finally，必须挂 exit 钩子释放
    process.once("exit", released);
    return { ok: true, released };
  }
}

// ── 信号兕底清理 ──
// SIGINT/SIGTERM（Ctrl-C / kill）不会走 finally。设计为 shutdown 状态机：
// ① 捕获信号到达时的 session（activeSession 仅浏览器阶段非空）
// ② 对 runningChild 发 SIGTERM（若有），并**等其 close 后再清理**——
//    立即清理会与仍存活的子进程并发操作同一 task space（跨进程竞态）
// ③ 15s watchdog：子进程未退出则 SIGKILL 并直接清理退出
// ④ 防重入：已 shutdown 时忽略重复信号
// ⑤ 主流程（finally 关闭 / 新 heredoc）通过 shuttingDown 守卫让位给信号路径
let shuttingDown = false;
/** 定时器句柄：Bun 全局 `setTimeout` 返回 number ⇒ `NodeJS.Timeout` 与 `clearTimeout` 重载错配（TS2769）。 */
type TimerHandle = ReturnType<typeof setTimeout>;

let shutdownGrace: TimerHandle | undefined;
let shutdownFallback: TimerHandle | undefined;

// 仅跟踪已进入浏览器阶段的 session：ensure/等待锁/尚未创建时保持 null，
// 信号到达时绝不 useOrCreateTaskSpace 去新建一个空间（cleanup 失败反而制造新泄漏）
let activeSession: string | null = null;

function closeSessionSync(session: string): void {
  try {
    spawnSync(EGO_BIN, egoSpawnArgs(), {
      input:
        `const task = await useOrCreateTaskSpace(${JSON.stringify(session)})` +
        `\nconst done = await completeTaskSpace(task.id, { keep: false }); ` +
        `await ego.closeTaskSpace(); cliLog('${EGO_RESULT_PREFIX}' + JSON.stringify(done))`,
      encoding: "utf-8",
      timeout: 15000,
    });
    unregisterLease(session);
  } catch {
    /* 尽力而为 */
  }
}
function beginShutdown(code: number): void {
  if (shuttingDown) return;
  shuttingDown = true;
  const session = activeSession; // 信号到达时捕获，防 finally 清空后丢失
  const label = code === 130 ? "SIGINT" : "SIGTERM";
  log(`${label}: 开始关停`);
  if (session) touchLease(session, "killed"); // 异常关停印记（owner 死后可回收）
  let shutdownFinished = false;
  const finishShutdown = () => {
    if (shutdownFinished) return;
    shutdownFinished = true;
    clearTimeout(shutdownGrace);
    clearTimeout(shutdownFallback);
    if (session) {
      log(`${label}: 同步清理 session...`);
      closeSessionSync(session);
    }
    process.exit(code);
  };
  if (runningChild) {
    const child = runningChild;
    if (child.exitCode !== null || child.signalCode !== null) {
      // 子进程已退出（signal 与 close 之间的窗口）：直接清理
      finishShutdown();
      return;
    }
    child.once("close", finishShutdown);
    try {
      child.kill("SIGTERM");
    } catch {
      /* 已退出 */
    }
    // 15s 内未 close → 升级 SIGKILL，但仍**等 close 确认死亡**后才清理；
    // 绝不直接启动 cleanup heredoc（与仍存活的子进程并发操作同一空间）
    shutdownGrace = setTimeout(() => {
      try {
        child.kill("SIGKILL");
      } catch {
        /* 已退出 */
      }
      // 5s 兜底：仍未 close 则无法确认子进程已死，禁止清理，报告后退出
      shutdownFallback = setTimeout(() => {
        shutdownFinished = true;
        log(
          `${label}: ERROR 子进程未能确认退出，跳过 session 清理` +
            "（可能有残留 renderer，请运行 check-ego-task-spaces.sh）",
        );
        process.exit(code);
      }, 5_000);
    }, 15_000);
  } else {
    finishShutdown();
  }
}

process.on("SIGINT", () => beginShutdown(130));
process.on("SIGTERM", () => beginShutdown(143));

function delay(ms: number): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  setTimeout(resolve, ms);
  return promise;
}

// ── Helpers ──

function log(...args: unknown[]) {
  console.error("[vverify]", ...args);
}

function bail(msg: string, code: number = 1): never {
  log(`FATAL: ${msg}`);
  process.exit(code);
}

/** 在 ego task space 中执行脚本体，返回 cliLog('EGO_RESULT:' + JSON) 解析值 */
/** 当前正在运行的 ego-browser 子进程（信号处理器用于终止它，避免孤儿 heredoc） */
let runningChild: ChildProcessWithoutNullStreams | null = null;

/** 登记/刷新 task space lease（scripts/ego/lease.ts）；失败不影响主流程。
 * `--run-pid` = 本进程自身：owner（omp 会话）天级存活，被中断的运行只有 run 会死——
 * 没有它，中断留下的 lease 会被判「活跃」永不回收（僵尸空间，见 lease-liveness lib 头注）。
 * state：starting=spawn 前印记，running=操作成功，error=异常/超时/无 marker。 */
function touchLease(taskSpace: string, state: string = "running"): void {
  try {
    spawnSync(
      "bun",
      [
        LEASE_CLI,
        "touch",
        taskSpace,
        "--state",
        state,
        "--run-pid",
        String(process.pid),
      ],
      {
        timeout: 5000,
        stdio: "ignore",
      },
    );
  } catch {
    /* lease 登记失败不阻塞 ego 流程 */
  }
}

/** 注销 task space lease（close 成功后调用，防幽灵记录）；失败不影响主流程 */
function unregisterLease(taskSpace: string): void {
  try {
    spawnSync("bun", [LEASE_CLI, "unregister", taskSpace], {
      timeout: 5000,
      stdio: "ignore",
    });
  } catch {
    /* lease 注销失败不阻塞 ego 流程 */
  }
}

/** 在 ego task space 中执行脚本体，返回 cliLog('EGO_RESULT:' + JSON) 解析值。
 * async spawn 实现：事件循环保持空闲，SIGINT/SIGTERM 处理器能及时运行
 * （spawnSync 会阻塞事件循环，信号被推迟到子进程退出才处理）。 */
function egoRun(
  scriptBody: string,
  taskSpace: string,
  timeoutMs = 180_000,
): Promise<{ ok: boolean; value?: unknown; error?: string }> {
  // 关停中：快速失败，不再派生新子进程（信号路径持有清理权）
  if (shuttingDown) {
    return Promise.resolve({ ok: false, error: "shutdown in progress" });
  }
  const script = `${egoSpaceHeader(JSON.stringify(taskSpace), resolveEgoProfile(requestedProfile))}${scriptBody}\n`;
  // spawn 前印记：即使后续挂起/崩溃/异常，也留下「调用已开始」的 owner 判据
  touchLease(taskSpace, "starting");
  return new Promise((resolve) => {
    let child: ChildProcessWithoutNullStreams;
    try {
      child = spawn(EGO_BIN, egoSpawnArgs(), {
        stdio: ["pipe", "pipe", "pipe"],
      });
    } catch (e) {
      touchLease(taskSpace, "error");
      resolve({ ok: false, error: String(e).slice(0, 400) });
      return;
    }
    runningChild = child;
    let stdout = "";
    let stderr = "";
    let settled = false;
    let timeoutHit = false;
    let graceTimer: TimerHandle | undefined;
    const finish = (result: {
      ok: boolean;
      value?: unknown;
      error?: string;
    }) => {
      if (settled) return;
      settled = true;
      clearTimeout(killer);
      clearTimeout(graceTimer);
      if (runningChild === child) runningChild = null;
      resolve(result);
    };
    // 超时：先 SIGTERM 给子进程退出机会，短宽限后 SIGKILL；
    // 必须等 child close 后才 resolve——立即 resolve 会让调用方在子进程
    // 仍存活时对同一 task space 发起 cleanup，构成跨进程竞态
    const killer = setTimeout(() => {
      timeoutHit = true;
      try {
        child.kill("SIGTERM");
      } catch {
        /* 已退出 */
      }
      graceTimer = setTimeout(() => {
        try {
          child.kill("SIGKILL");
        } catch {
          /* 已退出 */
        }
      }, 5_000);
    }, timeoutMs);
    child.stdout.on("data", (d) => {
      stdout += d;
    });
    child.stderr.on("data", (d) => {
      stderr += d;
    });
    child.on("error", (e) => {
      clearTimeout(killer);
      touchLease(taskSpace, "error");
      finish({ ok: false, error: `${e.message} ${stderr.slice(-200)}`.trim() });
    });
    child.on("close", (code, signal) => {
      clearTimeout(killer);
      if (timeoutHit) {
        touchLease(taskSpace, "error");
        finish({ ok: false, error: `egoRun timeout after ${Math.round(timeoutMs / 1000)}s` });
        return;
      }
      if (code !== 0) {
        touchLease(taskSpace, "error");
        finish({
          ok: false,
          error:
            `signal=${signal ?? ""} status=${code} ${stderr.slice(-200)}`.trim(),
        });
        return;
      }
      const out = `${stdout}${stderr}`;
      const lines = out.split("\n");
      const resultLine = lines.find((l) => l.startsWith(EGO_RESULT_PREFIX));
      if (!resultLine) {
        touchLease(taskSpace, "error");
        finish({ ok: false, error: out.slice(-300) || "no EGO_RESULT marker" });
        return;
      }
      const raw = resultLine.slice(EGO_RESULT_PREFIX.length).trim();
      try {
        touchLease(taskSpace, "running");
        finish({ ok: true, value: JSON.parse(raw) });
      } catch {
        touchLease(taskSpace, "running");
        finish({ ok: true, value: raw });
      }
    });
    child.stdin.on("error", () => {
      /* 子进程提前退出时的 EPIPE */
    });
    child.stdin.end(script);
  });
}

/** 页面 JS 求值（单次 heredoc） */
async function egoEval(code: string, taskSpace: string): Promise<unknown> {
  const r = await egoRun(
    `${egoSafePreamble()}
const v = await safeJs(${JSON.stringify(code)}); cliLog('${EGO_RESULT_PREFIX}' + JSON.stringify(v ?? null))`,
    taskSpace,
  );
  return Promise.resolve(r.ok ? r.value : null);
}

/** console 错误收集：预注入（Page.addScriptToEvaluateOnNewDocument），
 * 在文档 start 注入 → 能捕获导航/启动期错误（导航后注入会漏） */
const CONSOLE_HOOK = `(() => {
  window.__aliothErrors = [];
  const origErr = console.error;
  console.error = (...a) => { window.__aliothErrors.push(a.map(x => String(x)).join(' ')); origErr.apply(console, a); };
  window.addEventListener('error', e => window.__aliothErrors.push('uncaught: ' + e.message));
  window.addEventListener('unhandledrejection', e => window.__aliothErrors.push('rejection: ' + String(e.reason)));
})()`;

/** 网络采集 hook：与 console 同批预注入（文档 start → 覆盖启动期请求）。
 * 只记录 method / URL（去 query+hash，截断 300）/ status / error；
 * **不记录 headers、body、cookie、响应内容**——证据面最小化，避免凭据进报告。
 * 单页上限 100 条，页面即使伪造 `window.__aliothNet` 也在父进程侧再次收敛。 */
const NETWORK_HOOK = `(() => {
  const MAX = 100;
  const clean = (u) => {
    try { return String(u || '').split('?')[0].split('#')[0].slice(0, 300); } catch (e) { return ''; }
  };
  const push = (e) => {
    const a = window.__aliothNet || (window.__aliothNet = []);
    if (a.length < MAX) a.push(e);
  };
  const origFetch = window.fetch;
  if (typeof origFetch === 'function') {
    window.fetch = function (input, init) {
      const url = clean(typeof input === 'string' ? input : (input && input.url));
      const method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
      return origFetch.apply(this, arguments).then(
        (res) => { if (res && res.status >= 400) push({ kind: 'http', status: res.status, method, url }); return res; },
        (err) => {
          const name = (err && err.name) || '';
          if (name !== 'AbortError') push({ kind: 'network', method, url, error: String((err && err.message) || err).slice(0, 200) });
          throw err;
        },
      );
    };
  }
  const XHR = window.XMLHttpRequest;
  if (XHR && XHR.prototype) {
    const origOpen = XHR.prototype.open;
    const origSend = XHR.prototype.send;
    XHR.prototype.open = function (method, url) {
      this.__aliothReq = { method: String(method || 'GET').toUpperCase(), url: clean(url) };
      return origOpen.apply(this, arguments);
    };
    XHR.prototype.send = function () {
      const req = this.__aliothReq || { method: 'GET', url: '' };
      this.addEventListener('error', () => push({ kind: 'network', method: req.method, url: req.url, error: 'xhr error' }));
      this.addEventListener('load', () => { if (this.status >= 400) push({ kind: 'http', status: this.status, method: req.method, url: req.url }); });
      return origSend.apply(this, arguments);
    };
  }
  window.addEventListener('error', (e) => {
    const t = e && e.target;
    const u = t && (t.src || t.href);
    if (u) push({ kind: 'resource', method: 'GET', url: clean(u) });
  }, true);
})()`;

/** 冻结样式：布局探针与截图都读终态，不读过渡中间值（2026-09-21 实测坑：
 * `className` 已到位但 `getBoundingClientRect()` 仍读到过渡起始值）。
 * 动画用「瞬时完成」而非 `animation:none`：入场动画 fill-mode:forwards 时直接禁用
 * 会把元素留在起始态（不可见），反而产出空白截图。 */
const FREEZE_JS = `(() => {
  const id = '__alioth_freeze';
  let s = document.getElementById(id);
  if (!s) { s = document.createElement('style'); s.id = id; (document.head || document.documentElement).appendChild(s); }
  s.textContent = '*,*::before,*::after{transition:none!important;animation-duration:.001s!important;animation-delay:0s!important;animation-iteration-count:1!important;caret-color:transparent!important}html{scroll-behavior:auto!important}';
  void (document.body ? document.body.offsetWidth : 0);
  return true;
})()`;

/** 单次注入同时覆盖 console 与 network（一个 CDP step，失败面单一）。
 * 两个 IIFE MUST 用显式分号分隔：`})()\n(() =>` 会被 ASI 解析成「调用前一个 IIFE 的返回值」。 */
const PAGE_HOOKS = `${CONSOLE_HOOK};\n${NETWORK_HOOK}`;

type NetworkEntry = {
  kind: 'http' | 'network' | 'resource';
  method: string;
  url: string;
  status?: number;
  error?: string;
};

/** 网络证据去重 + 形状收敛（hook 输入不可信：页面可写 window.__aliothNet）。 */
function dedupeNetwork(raw: unknown): NetworkEntry[] {
  if (!Array.isArray(raw)) return [];
  const out: NetworkEntry[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue;
    const e = item as Record<string, unknown>;
    const kind =
      e.kind === 'http' || e.kind === 'network' || e.kind === 'resource'
        ? e.kind
        : null;
    if (!kind) continue;
    const entry: NetworkEntry = {
      kind,
      method: String(e.method ?? '').slice(0, 10),
      url: String(e.url ?? '').slice(0, 300),
      ...(typeof e.status === 'number' ? { status: e.status } : {}),
      ...(typeof e.error === 'string' ? { error: e.error.slice(0, 200) } : {}),
    };
    const key = `${entry.kind}|${entry.status ?? ''}|${entry.method}|${entry.url}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(entry);
    if (out.length >= 100) break;
  }
  return out;
}

/** 硬网络错误口径（保守，防假失败）：
 * - HTTP ≥500：硬（服务端真实失败）
 * - 传输失败：仅 http(s) 页面且非 Abort 为硬（file:// 原型的相对请求天然失败）
 * - 4xx / 资源加载失败：只记录，不扣分（401 探针、favicon 404 属常态） */
function networkHard(entry: NetworkEntry, pageUrl: string | undefined): boolean {
  if (entry.kind === 'http') return (entry.status ?? 0) >= 500;
  if (entry.kind !== 'network') return false;
  if (/AbortError|ERR_ABORTED/i.test(entry.error ?? '')) return false;
  if (!pageUrl || pageUrl.startsWith('file:')) return false;
  return true;
}

/** 单档采集结果（批内逐档；形状与旧 egoCaptureViewport 返回值一致 + 重试元信息） */
type CaptureViewportResult = {
  ok: boolean;
  ready?: boolean;
  errors?: string[];
  networkErrors?: NetworkEntry[];
  layout?: ViewportSignals;
  layoutUnmeasured?: boolean;
  screenshot?: string;
  screenshotBase64?: string;
  injectId?: string;
  finalUrl?: string;
  error?: string;
  steps?: Array<{
    label: string;
    ok: boolean;
    error?: string;
    elapsedMs?: number;
  }>;
  attempts?: number;
  retried?: boolean;
};

/**
 * 多档合并采集：**一次 heredoc / 单进程**内逐档 metrics → navigate → wait → 截图。
 *
 * 为什么合并（2026-12-09 实测，ego 0.6.4.32）：每档单独 `ego-browser nodejs` 进程挂同一
 * task space 时，第 3 次 attach 后 `Page.navigate` 超时（CDP 队列堵死）；同一流程在单个
 * 进程内连跑三档正常。合并后 = 1 次 spawn 覆盖全部视口，档内重试也在同一进程完成
 * （不再二次 attach）。批内失败仍按档记录 `steps`，调用方口径不变。
 */
async function egoCaptureBatch(
  url: string,
  outDir: string,
  taskSpace: string,
  viewports: ReadonlyArray<{ label: string; w: number; h: number }>,
  attempts = 2,
): Promise<Map<string, CaptureViewportResult>> {
  const views = viewports.map((vp) => ({
    label: vp.label,
    w: vp.w,
    h: vp.h,
    path: resolve(outDir, `${vp.label}.png`),
  }));
  const script = [
    // 单源有界前置块：safeCdp / safeJs / safeGoto / boundedStep / probeWithRetry / waitReady
    // （裸调会堵死共享运行时的 CDP 有序队列——2026-09-22 全仓通道死锁的机制）
    egoSafePreamble(),
    `const VIEWS = ${JSON.stringify(views)}`,
    `const ATTEMPTS = ${attempts}`,
    `const results = []`,
    `let prevHook = undefined`,
    `for (const vp of VIEWS) {`,
    `  let res = null`,
    `  for (let attempt = 1; attempt <= ATTEMPTS; attempt++) {`,
    `    const steps = []`,
    `    await safeOpenTab('about:blank', { wait: true, timeout: 15 }, 20000)`,
    `    if (prevHook) { try { await safeCdp('Page.removeScriptToEvaluateOnNewDocument', { identifier: prevHook }, 8000) } catch {} }`,
    `    const sMetrics = await boundedStep('metrics', () => safeCdp('Emulation.setDeviceMetricsOverride', { width: vp.w, height: vp.h, deviceScaleFactor: 1, mobile: false }), 8000); if (!sMetrics.ok) steps.push(sMetrics)`,
    `    // 隐藏滚动条：否则纵向可滚动页的经典滚动条占 ~15px，clientWidth 小于视口宽，`,
    `    // 会把「布局视口」与「度量视口」错位，污染布局判据（与 element 路径同因）`,
    `    const sScroll = await boundedStep('scrollbars', () => safeCdp('Emulation.setScrollbarsHidden', { hidden: true }), 8000); if (!sScroll.ok) steps.push(sScroll)`,
    `    const sHook = await boundedStep('page-hooks', () => safeCdp('Page.addScriptToEvaluateOnNewDocument', { source: ${JSON.stringify(PAGE_HOOKS)} }), 8000); if (!sHook.ok) steps.push(sHook)`,
    `    if (sHook.ok && sHook.value && sHook.value.identifier) prevHook = sHook.value.identifier`,
    `    const sGoto = await boundedStep('goto', () => safeGoto(${JSON.stringify(url)}, { wait: true, settle: 300 }, 60000), 65000)`,
    `    const gotoOk = sGoto.ok && (!sGoto.value || sGoto.value.ok !== false)`,
    `    if (!gotoOk) steps.push({ label: 'goto', ok: false, error: (sGoto.value && sGoto.value.__safeGotoError) || sGoto.error || 'goto failed', elapsedMs: sGoto.elapsedMs })`,
    `    const r = gotoOk ? await waitReady(null, { attempts: 240, interval: 250 }) : { ready: false, value: null }`,
    `    // 冻结：过渡/动画瞬时到终态后再测量与截图（否则读到中间值，2026-09-21 实测）`,
    `    if (r.ready) { const sFreeze = await boundedStep('freeze', () => safeJs(${JSON.stringify(FREEZE_JS)}), 8000); if (!sFreeze.ok) steps.push(sFreeze) }`,
    `    await sleepP(600)`,
    `    let layout = null`,
    `    if (r.ready) layout = await probeWithRetry(${JSON.stringify(LAYOUT_PROBE)})`,
    `    // 探针未测得（3 次有界重试仍失败）⇒ 该档布局未测量，调用方 MUST 按 degraded 处理`,
    `    const layoutUnmeasured = !!r.ready && !layout`,
    `    const errors = (await probeWithRetry('(() => window.__aliothErrors || [])()', 2)) || []`,
    `    const net = (await probeWithRetry('(() => window.__aliothNet || [])()', 2)) || []`,
    `    let shot = null`,
    `    let shotBase64 = null`,
    `    if (r.ready) {`,
    `      // 截图主通道 = CDP Page.captureScreenshot（base64 经 cdp() 回传后由调用方落盘）；`,
    `      // ego 原生 captureScreenshot 在 0.6.1.13 实测挂起（30s watchdog 超时），降为兜底通道。`,
    `      // 同档重试 3 次（间隔 300ms）：首档 CDP 截图偶发瞬时失败。`,
    `      for (let cap0 = 0; cap0 < 3 && !shot; cap0++) {`,
    `        try {`,
    `          const cap = await withWatchdog(cdp('Page.captureScreenshot', { format: 'png', fromSurface: true, captureBeyondViewport: true }), 30000, 'cdp screenshot watchdog timeout')`,
    `          if (cap && cap.data) { shot = vp.path; shotBase64 = cap.data }`,
    `        } catch (e) { steps.push({ label: 'cdp-screenshot', ok: false, attempt: cap0, error: String(e) }) }`,
    `        if (!shot) await sleepP(300)`,
    `      }`,
    `      if (!shot) { try { shot = await withWatchdog(captureScreenshot(vp.path), 30000, 'screenshot watchdog timeout') } catch (e) { steps.push({ label: 'screenshot', ok: false, error: String(e) }) } }`,
    `    }`,
    `    const navInfo = await boundedStep('pageInfo', () => pageInfo(), 8000)`,
    `    const failedSteps = steps.filter((s) => !s.ok)`,
    `    const gotoFailed = failedSteps.some((s) => s.label === 'goto')`,
    `    // 与旧路径同口径：goto 失败，或未就绪且存在失败步骤 ⇒ 该档失败（仍回传已采集证据）`,
    `    const keep = !gotoFailed && (r.ready || failedSteps.length === 0)`,
    `    res = { label: vp.label, attempt, ok: keep, ready: !!r.ready, rootChildren: (r.value && r.value.rootChildren) || 0, layoutUnmeasured, errors, network: net, layout, screenshot: shot, screenshotBase64: shotBase64, injectId: (sHook.ok && sHook.value) ? sHook.value.identifier : undefined, finalUrl: (navInfo.ok && navInfo.value) ? navInfo.value.url : null, steps: failedSteps }`,
    `    if (!keep) { res.error = failedSteps.map((s) => ('step=' + s.label + ' ' + (s.error || '')).trim()).join('; ') || 'capture step failed'; continue }`,
    `    break`,
    `  }`,
    `  results.push(res)`,
    `  // 每档收尾关闭当前标签：长驻页面（地图/SSE）会把后续 Page.navigate 拖死，`,
    `  // 下一档由 openOrReuseTab 新开标签（新 renderer），与档间隔离。`,
    `  try { await closeTab() } catch {}`,
    `}`,
    `cliLog('${EGO_RESULT_PREFIX}' + JSON.stringify(results))`,
  ].join("\n");
  const r = await egoRun(script, taskSpace, 600_000);
  const out = new Map<string, CaptureViewportResult>();
  if (!r.ok) {
    for (const vp of viewports) {
      out.set(vp.label, { ok: false, error: r.error ?? "ego spawn failed" });
    }
    return out;
  }
  const list = Array.isArray(r.value)
    ? (r.value as Array<Record<string, unknown>>)
    : [];
  for (const vp of viewports) {
    const raw = list.find(
      (x) => x && typeof x === "object" && x.label === vp.label,
    );
    if (!raw) {
      out.set(vp.label, { ok: false, error: "capture result missing" });
      continue;
    }
    const attempt = typeof raw.attempt === "number" ? raw.attempt : 1;
    out.set(vp.label, {
      ok: raw.ok === true,
      ready: raw.ready === true,
      errors: Array.isArray(raw.errors) ? (raw.errors as string[]) : [],
      networkErrors: Array.isArray(raw.network)
        ? (raw.network as NetworkEntry[])
        : [],
      layout:
        raw.layout && typeof raw.layout === "object"
          ? (raw.layout as ViewportSignals)
          : undefined,
      layoutUnmeasured: raw.layoutUnmeasured === true,
      screenshot:
        typeof raw.screenshot === "string" ? raw.screenshot : undefined,
      screenshotBase64:
        typeof raw.screenshotBase64 === "string"
          ? raw.screenshotBase64
          : undefined,
      injectId: typeof raw.injectId === "string" ? raw.injectId : undefined,
      finalUrl: typeof raw.finalUrl === "string" ? raw.finalUrl : undefined,
      error: typeof raw.error === "string" ? raw.error : undefined,
      steps: Array.isArray(raw.steps)
        ? (raw.steps as CaptureViewportResult["steps"])
        : [],
      attempts: attempt,
      retried: attempt > 1 && raw.ok === true,
    });
  }
  return out;
}

/** 探活：heredoc A 探活 → heredoc B 独立清理（completeTaskSpace 必须独立 heredoc，
 * 清理失败（非 {done:true}）视为探活失败，防止孤儿 task space）。
 * 注意：probe 失败（超时/脚本崩溃）同样可能已创建空间，无论成败都必须尝试清理，
 * 否则重试循环会逐次累积孤儿空间（renderer 内存爆炸来源之一）。
 * 返回同时携带 probe 原始错误与 cleanup 错误，避免重试隐藏根因。 */
async function egoProbe(
  taskSpace: string,
): Promise<{ ok: boolean; error?: string; cleanupError?: string }> {
  const probe = await egoRun(
    // 必须先开标签页：新建 task space 无 active tab，直接 pageInfo() 报
    // 「no active tab to attach session」（ego 0.4.6.13 实测）⇒ 探活恒失败、
    // capture/verify 全被 "ego-browser not ready" 挡死。
    `${egoSafePreamble()}
await safeOpenTab('about:blank', { wait: true, timeout: 15 }, 20000); const info = await boundedStep('pageInfo', () => pageInfo(), 8000); cliLog('${EGO_RESULT_PREFIX}' + JSON.stringify({ url: info.ok && info.value ? info.value.url : null, stepOk: info.ok, stepError: info.error ?? null }))`,
    taskSpace,
  );
  const cleanup = await egoRun(
    `const done = await completeTaskSpace(task.id, { keep: false }); await ego.closeTaskSpace(); cliLog('${EGO_RESULT_PREFIX}' + JSON.stringify(done))`,
    taskSpace,
  );
  const cleanupOk =
    cleanup.ok && (cleanup.value as { done?: boolean })?.done === true;
  if (cleanupOk) unregisterLease(taskSpace);
  if (!cleanupOk) {
    return {
      ok: false,
      error: probe.error ?? "probe failed",
      cleanupError: `probe cleanup failed: ${cleanup.error ?? "not done"}`,
    };
  }
  return { ok: probe.ok, error: probe.error };
}

/** 关闭 task space 并校验 {done:true}；用于 finally 兜底清理 */
async function egoCloseTaskSpace(
  taskSpace: string,
): Promise<{ ok: boolean; error?: string }> {
  const r = await egoRun(
    `const done = await completeTaskSpace(task.id, { keep: false }); await ego.closeTaskSpace(); cliLog('${EGO_RESULT_PREFIX}' + JSON.stringify(done))`,
    taskSpace,
  );
  if (!r.ok || !(r.value as { done?: boolean })?.done) {
    return { ok: false, error: r.error ?? "task space not done" };
  }
  unregisterLease(taskSpace);
  return { ok: true };
}

/**
 * 预热导航：正式 capture/element 前先导航一次并等待就绪。
 * 慢 dev 页面（Meta Vite 冷编译首载 15-26s）首档 gotoUrl 常在等待窗口内超时，
 * 后续档因编译缓存才成功（实证：92b11817/9fb558ee 的 capture 首档失败、
 * element 复核整体失败）。预热把冷编译成本移出正式档，三档共享热缓存。
 * 预热失败不阻断：仅告警，正式档仍按原路径执行（best-effort 优化）。
 */
async function egoWarmup(
  url: string,
  taskSpace: string,
): Promise<{ ok: boolean; error?: string }> {
  const script = [
    egoSafePreamble(),
    `await safeOpenTab('about:blank', { wait: true, timeout: 15 }, 20000)`,
    `const g = await safeGoto(${JSON.stringify(url)}, { wait: true, settle: 300 }, 60000)`,
    `const r = g.ok ? await waitReady(null, { attempts: 240, interval: 250 }) : { ready: false, value: null }`,
    `cliLog('${EGO_RESULT_PREFIX}' + JSON.stringify({ warmupReady: r.ready, gotoError: g.ok ? null : g.__safeGotoError }))`,
  ].join("\n");
  const r = await egoRun(script, taskSpace);
  if (!r.ok) return { ok: false, error: r.error };
  const v = (r.value ?? {}) as {
    warmupReady?: boolean;
    gotoError?: string | null;
  };
  if (v.gotoError) return { ok: false, error: `step=goto ${v.gotoError}` };
  return { ok: v.warmupReady === true };
}

/** 等待渲染就绪（兼容调用方） */
async function waitForRender(taskSpace: string): Promise<boolean> {
  const r = await egoRun(
    `${egoSafePreamble()}
const r = await waitReady(null, { attempts: 240, interval: 250 })
cliLog('${EGO_RESULT_PREFIX}' + JSON.stringify({ ready: r.ready }))`,
    taskSpace,
  );
  return !!(r.ok && (r.value as { ready?: boolean })?.ready);
}

/** 检查原型文件类型 */
function protoTypeOf(absPath: string): {
  type: "module" | "block" | "app";
  name: string;
} {
  if (absPath.includes("/Modules/")) {
    const m = absPath.match(/\/Modules\/([^/]+)\//);
    return { type: "module" as const, name: m?.[1] ?? "unknown" };
  }
  if (absPath.includes("/Blocks/")) {
    const m = absPath.match(/\/Blocks\/([^/]+)\//);
    return { type: "block" as const, name: m?.[1] ?? "unknown" };
  }
  if (absPath.includes("/Apps/")) {
    const m = absPath.match(/\/Apps\/([^/]+)\//);
    return { type: "app" as const, name: m?.[1] ?? "unknown" };
  }
  return { type: "module" as const, name: "unknown" };
}

/** 从 html 中提取 namespace（Pre-Proc/{ns}/…） */
function namespaceOf(absPath: string): string {
  const m = absPath.match(/Pre-Proc\/([^/]+)\//);
  return m?.[1] ?? "unknown";
}

/** 从路径提取版本号 v{N} */
function versionOf(absPath: string): string {
  // 兼容两种命名：块级 b-v{N}.html / 模块级裸 v{N}.html（fleet-wz 等）——都归一为报告前缀
  const m = absPath.match(/((?:[bma]-)?v\d+)\.html$/);
  return m?.[1] ?? "unknown";
}

// ── Subcommands ──

/**
 * 列出 ego profile（v2 `profiles()`）。**不经 task space**——只读查询，无空间需创建/清理。
 * 返回 `v2: false` 表示运行时无 v2 层（0.4.x），此时 profile 选择不可用。
 */
function egoListProfiles(): {
  v2: boolean;
  profiles: Array<{ id: string; name: string; isDefault: boolean }>;
  error?: string;
} {
  try {
    const r = spawnSync(EGO_BIN, egoSpawnArgs(), {
      input: EGO_PROFILES_SCRIPT,
      encoding: "utf-8",
      timeout: 30_000,
    });
    const out = `${r.stdout ?? ""}${r.stderr ?? ""}`;
    const line = out.split("\n").find((l) => l.startsWith("EGO_PROFILES:"));
    if (!line)
      return {
        v2: false,
        profiles: [],
        error: out.slice(-200) || "no EGO_PROFILES marker",
      };
    return JSON.parse(line.slice("EGO_PROFILES:".length));
  } catch (e) {
    return { v2: false, profiles: [], error: String(e).slice(0, 200) };
  }
}

/** 版本/标识标签：Linux facade 无 --version 时回退 --doctor 首行（ensure 与 probe 共用单一实现）。 */
function readEgoVersionLabel(): string {
  let version = "";
  try {
    version = execSync(`${EGO_BIN} --version 2>&1`, {
      timeout: 5000,
      encoding: "utf-8",
    }).trim();
  } catch (e) {
    version = `unavailable: ${String(e).slice(0, 120)}`;
  }
  if (!version || /^usage:/i.test(version) || version.startsWith("unavailable:")) {
    try {
      version = execSync(`${EGO_BIN} --doctor 2>&1`, {
        timeout: 10_000,
        encoding: "utf-8",
      })
        .split("\n")[0]
        .trim();
    } catch {
      // 保留 --version 的原失败信息
    }
  }
  return version;
}

/**
 * ensure — ego-browser 可用性检查
 *
 * 用法: bun scripts/visual-verify.ts ensure
 * 输出 JSON: { status: "ok"|"fail", version?, error? }
 * 退出码: 0=OK, 1=FAIL
 */
async function cmdEnsure(): Promise<never> {
  log("◆ ensure: checking ego-browser...");

  const onPath = spawnSync("which", [EGO_BIN], { stdio: "ignore" }).status === 0;
  if (!onPath && !existsSync(`${process.env.HOME}/.local/bin/${EGO_BIN}`)) {
    const out = {
      status: "fail" as const,
      error: `ego-browser not found in PATH or ${process.env.HOME}/.local/bin/${EGO_BIN}`,
    };
    console.log(JSON.stringify(out));
    bail(out.error, 1);
  }

  // 探活：最小 heredoc（task space + pageInfo，自清理）
  // 每次尝试独立空间名（egoProbe 无条件 cleanup，不依赖同名复用语义）；
  // 命名带 pid 防并发进程碰撞
  for (let attempt = 1; attempt <= 3; attempt++) {
    const probe = await egoProbe(`alioth-ensure-${process.pid}-${Date.now()}`);
    if (probe.ok) {
      const version = readEgoVersionLabel();
      const prof = egoListProfiles();
      const out = {
        status: "ok" as const,
        version: version || "?",
        engine: "ego-browser",
        profile: resolveEgoProfile(requestedProfile) ?? null,
        profiles: prof.profiles,
        profiles_v2: prof.v2,
        ...(prof.error ? { profiles_error: prof.error } : {}),
      };
      log(`✓ OK (attempt ${attempt}/3) ${version}`);
      log(
        `  profiles: ${prof.profiles.map((p) => `${p.id}${p.isDefault ? "(默认)" : ""}`).join(", ") || "(none)"}`,
      );
      log(
        `  selected: ${out.profile ?? "(默认 profile)"}　来源: --profile > ${EGO_PROFILE_ENV}`,
      );
      console.log(JSON.stringify(out));
      process.exit(0);
    }
    log(`attempt ${attempt}/3: probe failed: ${probe.error?.slice(0, 120)}`);
    if (probe.cleanupError)
      log(`  cleanup error: ${probe.cleanupError.slice(0, 160)}`);
    await delay(3000);
  }

  const out = {
    status: "fail" as const,
    error: "ego-browser unreachable after 3 attempts",
  };
  console.log(JSON.stringify(out));
  log("diagnosis:");
  log(`  check binary:  which ego-browser`);
  log(`  version:       ego-browser --version`);
  log(`  onboarding:    ego-browser onboarding`);
  process.exit(1);
}

/** 运行时能力探针的 helper 清单。必需项缺失 = 脚本面不可用（facade 漂移）。 */
const PROBE_REQUIRED = [
  "useOrCreateTaskSpace",
  "completeTaskSpace",
  "openOrReuseTab",
  "gotoUrl",
  "js",
  "cdp",
  "cliLog",
  "snapshotText",
  "captureScreenshot",
] as const;
const PROBE_OPTIONAL = [
  "taskSpace",
  "profiles",
  "listTaskSpaces",
  "handOffTaskSpace",
  "takeOverTaskSpace",
  "waitForAgentControl",
  "siteSkills",
] as const;

/**
 * probe — 运行时能力探针（**不创建 task space**，无 lease/清理面）。
 *
 * 为什么需要：运行时 API 由 app 版本决定，skill 包版本与之独立；上游 v1.2.5 的
 * `taskSpaces.*` facade 曾在本机为 undefined。版本号门禁只看版本，看不到 facade 漂移。
 * 每次 `ego-browser upgrade` 后 MUST 跑一次。
 *
 * 输出 JSON: { status, version, helpers: {name: typeof}, missing, optional_missing }
 * 退出码: 0=必需 helper 齐备, 1=缺失/不可达
 */
function cmdProbe(): never {
  const version = readEgoVersionLabel();
  const script = `
${egoCompatPrelude()}
const typeOf = (n) => { try { return eval('typeof ' + n); } catch (e) { return 'error'; } };
const names = ${JSON.stringify([...PROBE_REQUIRED, ...PROBE_OPTIONAL])};
const helpers = {};
for (const n of names) helpers[n] = typeOf(n);
cliLog('${EGO_RESULT_PREFIX}' + JSON.stringify({ helpers }));
`;
  const r = spawnSync(EGO_BIN, egoSpawnArgs(), {
    input: script,
    encoding: "utf-8",
    timeout: 60_000,
  });
  const out = `${r.stdout ?? ""}${r.stderr ?? ""}`;
  const line = out.split("\n").find((l) => l.startsWith(EGO_RESULT_PREFIX));
  if (!line) {
    const error = (out.slice(-300) || `spawn status=${r.status}`).trim();
    console.log(JSON.stringify({ status: "fail", version, error }));
    bail(`probe failed: ${error}`, 1);
  }
  const parsed = JSON.parse(line.slice(EGO_RESULT_PREFIX.length)) as unknown;
  const asRecord = (v: unknown): Record<string, unknown> | null =>
    v && typeof v === "object" && !Array.isArray(v)
      ? (v as Record<string, unknown>)
      : null;
  const helpers = asRecord(asRecord(parsed)?.helpers) ?? {};
  const missing = PROBE_REQUIRED.filter((n) => helpers[n] !== "function");
  const optionalMissing = PROBE_OPTIONAL.filter(
    (n) => helpers[n] !== "function",
  );
  const ok = missing.length === 0;
  console.log(
    JSON.stringify({
      status: ok ? "ok" : "fail",
      version,
      helpers,
      missing,
      optional_missing: optionalMissing,
    }),
  );
  log(ok ? `✓ probe OK (${version})` : `✗ probe missing: ${missing.join(", ")}`);
  if (optionalMissing.length > 0) {
    log(`  optional missing: ${optionalMissing.join(", ")}`);
  }
  process.exit(ok ? 0 : 1);
}

/**
 * capture — 三档 viewport 截图 + console/network 捕获（ego-browser 后端）
 *
 * 用法: bun scripts/visual-verify.ts capture <url> --out <dir>
 * （task space 每 run 唯一，结束总是关闭）
 * 输出 JSON: { screenshots: [{viewport, path}], console_errors: [...], network_errors: [...],
 *             error_count: number, network_error_count: number, final_url: string|null }
 * （final_url 为最后视口导航后的实际地址，用于跨 origin 重定向检测——feedback resolve --auto-verify 依赖）
 * 退出码: 0=OK, 1=hard console/network errors 或全部截图失败
 */
async function cmdCapture(
  url: string,
  outDir: string,
  session: string,
): Promise<never> {
  log(`◆ capture: ${url}`);
  log(`  out: ${outDir}`);
  assertEgoVersion();
  mkdirSync(outDir, { recursive: true });

  // Step 0: ensure（命名带 pid 防并发碰撞）
  const probe = await egoProbe(`alioth-ensure-${process.pid}-${Date.now()}`);
  if (!probe.ok) {
    bail(
      "ego-browser not ready — run 'bun scripts/visual-verify.ts ensure' first",
      2,
    );
  }

  const screenshots: Array<{ viewport: string; path: string }> = [];
  const allErrors: Array<{
    viewport: string;
    errors: string[];
    babel_errors?: string[];
  }> = [];
  const captureMetrics: ViewportMetrics[] = [];
  const networkAll: Array<{
    viewport: string;
    entries: NetworkEntry[];
    hard: number;
  }> = [];
  let hardErrorCount = 0;
  let networkHardCount = 0;
  let finalUrl: string | undefined;
  let closeResult: { ok: boolean; error?: string } = { ok: true };

  activeSession = session;
  try {
    // 预热：慢 dev 页面（Meta Vite 冷编译）首档 gotoUrl 常超时（实证见 egoWarmup 注释）
    const warmup = await egoWarmup(url, session);
    log(
      warmup.ok
        ? "  ✓ warmup 就绪（冷编译已触发）"
        : `  ⚠ warmup 未就绪（${warmup.error ?? "timeout"}），正式档继续`,
    );
    const batch = await egoCaptureBatch(url, outDir, session, VIEWPORTS);
    for (const vp of VIEWPORTS) {
      log(`[${vp.label}] ${vp.w}x${vp.h}`);

      const ssPath = resolve(outDir, `${vp.label}.png`);
      const r: CaptureViewportResult = batch.get(vp.label) ?? {
        ok: false,
        error: "capture result missing",
      };
      if (r.retried) {
        log(`  ↻ 批内重试后成功（第 ${r.attempts} 次）`);
      }
      if (r.finalUrl) {
        finalUrl = r.finalUrl;
      }

      if (!r.ok) {
        log(`  ✗ capture failed: ${r.error ?? "unknown"}`);
        continue;
      }

      if (r.ready) {
        log(`  render ready`);
      } else {
        log(`  ⚠ render NOT ready`);
      }

      // Babel 编译错误不再过滤：单独分类并计入硬错误（Warning/Deprecation 仍为噪音）
      const filteredErrors = (r.errors ?? []).filter(
        (e) => !/Deprecation|Warning/i.test(e),
      );
      const babelErrors = (r.errors ?? []).filter((e) => /Babel err/i.test(e));
      if (filteredErrors.length > 0) {
        log(
          `  ⚠ ${filteredErrors.length} errors (babel: ${babelErrors.length})`,
        );
        hardErrorCount += filteredErrors.length;
      } else {
        log("  ✅ no errors");
      }
      allErrors.push({
        viewport: vp.label,
        errors: filteredErrors,
        babel_errors: babelErrors,
      });

      const consolePath = resolve(outDir, `console-${vp.label}.json`);
      writeFileSync(
        consolePath,
        JSON.stringify(
          {
            viewport: vp.label,
            errors: filteredErrors,
            babel_errors: babelErrors,
          },
          null,
          2,
        ),
        "utf-8",
      );

      // 网络证据：4xx / 资源失败只记录；5xx 与非 file: 页面的传输失败计硬错误
      // （口径见 networkHard：保守分类，防 401 探针/favicon 404 造成假失败）。
      const netEntries = dedupeNetwork(r.networkErrors);
      const netHard = netEntries.filter((e) =>
        networkHard(e, r.finalUrl),
      ).length;
      networkHardCount += netHard;
      networkAll.push({ viewport: vp.label, entries: netEntries, hard: netHard });
      if (netEntries.length > 0) {
        log(
          `  ⚠ ${netEntries.length} network issues (hard: ${netHard})`,
        );
      }
      writeFileSync(
        resolve(outDir, `network-${vp.label}.json`),
        JSON.stringify(
          { viewport: vp.label, entries: netEntries, hard: netHard },
          null,
          2,
        ),
        "utf-8",
      );

      if (r.ready && r.screenshot) {
        if (r.screenshotBase64) {
          mkdirSync(dirname(ssPath), { recursive: true });
          writeFileSync(ssPath, Buffer.from(r.screenshotBase64, "base64"));
        }
        screenshots.push({
          viewport: `${vp.label} ${vp.w}x${vp.h}`,
          path: ssPath,
        });
        log(`  ✓ screenshot -> ${ssPath}`);
      } else if (r.screenshot && !r.ready) {
        log(`  ✗ ${vp.label}: screenshot 存在但 render 未就绪，不计入`);
      } else {
        log(`  ✗ screenshot failed`);
      }
      if (r.layout) {
        captureMetrics.push({
          viewport: vp.label,
          width: vp.w,
          height: vp.h,
          ready: !!r.ready,
          signals: r.layout,
        });
        writeFileSync(
          resolve(outDir, `layout-${vp.label}.json`),
          JSON.stringify(
            {
              viewport: vp.label,
              w: vp.w,
              h: vp.h,
              ready: !!r.ready,
              ...r.layout,
            },
            null,
            2,
          ),
          "utf-8",
        );
      }
    }
  } finally {
    if (shuttingDown) {
      // 信号路径接管清理，避免与 closeSessionSync 并发操作同一空间
      log("shutdown 接管：跳过常规关闭");
    } else {
      // task space 每 run 唯一：任何路径（含异常）都必须关闭，防孤儿；
      // 关闭失败必须反映到退出码（completed 后 renderer 可能残留且门禁不可见）
      closeResult = await egoCloseTaskSpace(session);
      log(
        closeResult.ok
          ? "task space closed"
          : `task space close FAILED: ${closeResult.error}`,
      );
    }
    activeSession = null;
  }

  const result = {
    screenshots,
    console_errors: allErrors,
    error_count: hardErrorCount,
    network_errors: networkAll,
    network_error_count: networkHardCount,
    babel_error_count: allErrors.reduce(
      (n, vp) => n + (vp.babel_errors?.length ?? 0),
      0,
    ),
    viewport_metrics: captureMetrics,
    narrow_violations: narrowViolations(captureMetrics),
    final_url: finalUrl ?? null,
    cleanup: closeResult.ok ? "ok" : (closeResult.error ?? "failed"),
  };
  console.log(JSON.stringify(result));
  // 退出语义：console 硬错误、硬网络错误、全部截图失败 或 关闭失败 → FAIL
  process.exit(
    hardErrorCount > 0 ||
      networkHardCount > 0 ||
      screenshots.length === 0 ||
      !closeResult.ok
      ? 1
      : 0,
  );
}

/**
 * element — 元素级复核：定位元素 + bounding rect 截图
 *
 * 用法: bun scripts/visual-verify.ts element <url> --path <cssPath> --out <dir> [--expect-gone]
 * （复用 capture 的 task space 生命周期：导航 → 等 ready → 页面求值 → 截图 → 结束总是 close）
 * 输出 JSON: { found, selector, rect: {x,y,width,height}|null, screenshot: string|null, error?: string }
 *   screenshot 为 <out>/element.png（优先 CDP clip；不可用时截全视口后按 rect 裁切）
 *   --expect-gone：期望元素已消失（删除类修复的验证）。found=false = 通过；元素仍在 = 失败。
 *   默认模式（无该 flag）语义不变：found 且截图成功 = 通过。
 * 截图前先 scrollIntoView({block:'center',inline:'center'}) 居中并重新取 rect；
 * 若滚动后仍无法完整进入视口（元素大于视口），返回 found:true + screenshot:null + error，
 * 退出码 1（视为验证失败，避免 CDP clip 对越界区域静默产出空白图造成假成功）。
 * 退出码: 0=found（且截图成功）, 1=未找到或执行错误
 */
/** element/quote 共用复核生命周期：task space ensure → 预热 → 探针复核 → 必然关闭 → 退出码收口。 */
async function runElementLikeCheck(opts: {
  url: string;
  outDir: string;
  session: string;
  expectGone: boolean;
  viewport?: { width: number; height: number };
  /** 页内探针脚本行（element = 路径解析 / quote = 引文匹配） */
  probeScript: string;
  /** 复核标签（element = cssPath；quote = `quote:<exact>`）——仅日志与输出 selector 字段 */
  label: string;
}): Promise<never> {
  log(`◆ element-like: ${opts.label}`);
  log(`  url: ${opts.url}`);
  assertEgoVersion();
  log(`  expect-gone: ${opts.expectGone}`);
  log(`  out: ${opts.outDir}`);
  mkdirSync(opts.outDir, { recursive: true });

  // Step 0: ensure（命名带 pid 防并发碰撞）
  const probe = await egoProbe(`alioth-ensure-${process.pid}-${Date.now()}`);
  if (!probe.ok) {
    bail(
      "ego-browser not ready — run 'bun scripts/visual-verify.ts ensure' first",
      2,
    );
  }

  let result: { ok: boolean; out: ElementOut } = {
    ok: false,
    out: {
      found: false,
      selector: opts.label,
      matches: 0,
      rect: null,
      screenshot: null,
      error: "unknown error",
    },
  };
  let closeResult: { ok: boolean; error?: string } = { ok: true };

  activeSession = opts.session;
  try {
    // 预热：慢 dev 页面首档 gotoUrl 常超时（与 capture 同因），避免复核被冷编译误伤
    const warmup = await egoWarmup(opts.url, opts.session);
    log(
      warmup.ok
        ? "  ✓ warmup 就绪（冷编译已触发）"
        : `  ⚠ warmup 未就绪（${warmup.error ?? "timeout"}），正式复核继续`,
    );
    result = await egoElementCheck(
      opts.url,
      opts.label,
      opts.outDir,
      opts.session,
      opts.expectGone,
      opts.viewport,
      opts.probeScript,
    );
  } finally {
    if (shuttingDown) {
      // 信号路径接管清理，避免与 closeSessionSync 并发操作同一空间
      log("shutdown 接管：跳过常规关闭");
    } else {
      // 与 capture 一致：任何路径（含异常）都必须关闭，防孤儿；
      // 关闭失败必须反映到退出码（completed 后 renderer 可能残留且门禁不可见）
      closeResult = await egoCloseTaskSpace(opts.session);
      log(
        closeResult.ok
          ? "task space closed"
          : `task space close FAILED: ${closeResult.error}`,
      );
    }
    activeSession = null;
  }

  // 关闭失败视为执行错误（与 capture 退出语义一致）
  if (!closeResult.ok) {
    result.out.error = result.out.error
      ? `${result.out.error}; task space close failed: ${closeResult.error}`
      : `task space close failed: ${closeResult.error}`;
  }
  // expect-gone：期望元素已消失（删除类修复）。found=false 且无执行错误 = 通过；
  // 元素仍存在 = 失败。默认模式（expect-gone=false）语义不变。
  let failed: boolean;
  if (opts.expectGone) {
    failed = !closeResult.ok || result.out.found || !!result.out.error;
  } else {
    failed =
      !result.ok ||
      !result.out.found ||
      (result.out.found && !result.out.screenshot) ||
      !closeResult.ok;
  }
  console.log(JSON.stringify(result.out));
  process.exit(failed ? 1 : 0);
}

async function cmdElement(
  url: string,
  cssPath: string,
  outDir: string,
  session: string,
  expectGone: boolean,
  viewport?: { width: number; height: number },
): Promise<never> {
  log(`◆ element: ${url}`);
  return runElementLikeCheck({
    url,
    outDir,
    session,
    expectGone,
    viewport,
    probeScript: elementResolveScript(cssPath),
    label: cssPath,
  });
}

/**
 * quote — 文本引文复核：页内模糊匹配引文 + bounding rect 截图（第三定位腿）。
 *
 * 用法: bun scripts/visual-verify.ts quote <url> --exact <文本> [--prefix <文本>] [--suffix <文本>] --out <dir> [--expect-gone]
 * （复用 element 的 task space 生命周期与截图管线；页内匹配器 =
 *  Framework core INPAGE_QUOTE_RESOLVER_SOURCE，空白规范化两侧同规）
 * 输出 JSON: { found, selector: "quote:<exact>", matches, rect|null, screenshot|null, error? }
 *   matches = 消歧后最优级的命中数（>1 = 引文歧义，调用方不得据此判定复核通过）
 *   退出码: 0=found（且截图成功）, 1=未找到或执行错误；--expect-gone 语义与 element 一致
 */
async function cmdQuote(
  url: string,
  anchor: QuoteAnchorSpec,
  outDir: string,
  session: string,
  expectGone: boolean,
  viewport?: { width: number; height: number },
): Promise<never> {
  const label = `quote:${anchor.exact.slice(0, 40)}`;
  log(`◆ quote: ${url}`);
  return runElementLikeCheck({
    url,
    outDir,
    session,
    expectGone,
    viewport,
    probeScript: quoteResolveScript(anchor),
    label,
  });
}

/** element 子命令输出形状 */
type ElementOut = {
  found: boolean;
  selector: string;
  /** 末段选择器命中元素数（>1 = 歧义路径；0 = 未命中/边界不可下降） */
  matches: number;
  /** 边界下降失败（shadow host / iframe 不唯一或不可达） */
  boundaryBroken?: boolean;
  rect: { x: number; y: number; width: number; height: number } | null;
  screenshot: string | null;
  error?: string;
};

/** 按元素 rect 从全视口截图裁切出 element.png（sips，macOS）。
 * 元素已确保在视口内（1440x900），clamp 仅防四舍五入越界 1px。
 * 裁切失败返回 null，保留 viewport.png 作为旁证。 */
function cropElement(
  fullShot: string,
  elShot: string,
  rect: { x: number; y: number; width: number; height: number },
): string | null {
  // sips 语义（实测）：-c <H> <W>，--cropOffset <offsetY> <offsetX>（左上原点）
  const x = Math.max(0, Math.round(rect.x));
  const y = Math.max(0, Math.round(rect.y));
  const w = Math.max(1, Math.min(Math.round(rect.width), 1440 - x));
  const h = Math.max(1, Math.min(Math.round(rect.height), 900 - y));
  if (process.platform === "darwin") {
    const r = spawnSync(
      "sips",
      [
        "-c",
        String(h),
        String(w),
        "--cropOffset",
        String(y),
        String(x),
        fullShot,
        "--out",
        elShot,
      ],
      { encoding: "utf-8" },
    );
    if (r.status === 0 && existsSync(elShot)) {
      log(`  ✓ element cropped -> ${elShot} (${w}x${h}@${x},${y})`);
      return elShot;
    }
    log(
      `  ⚠ sips crop failed: ${(r.stderr ?? r.error ?? "unknown").toString().slice(0, 200)}`,
    );
  } else {
    log("  ⚠ sips unavailable (非 macOS)，无法按 rect 裁切");
  }
  return null;
}

/**
 * 单次元素复核 heredoc：导航 → 等 ready → querySelector 求值（scrollIntoView 居中后
 * 重新取 rect，校验完整进入布局视口）→ bounding rect 截图。
 * 导航前 Emulation.setScrollbarsHidden(true)：隐藏滚动条使布局视口恢复 1440x900，
 * 避免纵向滚动页滚动条压缩视口导致全宽元素被误判越界。
 * 一次 heredoc 完成（与 egoCaptureViewport 同模式）。
 * 截图策略: 优先 CDP Page.captureScreenshot clip（base64 回传父进程落盘）；
 * 不可用时 captureScreenshot 截全视口（viewport.png）再按 rect 裁切出 element.png。
 * VV_FORCE_FULL_SHOT=1 时跳过 CDP clip 强制走裁切路径（测试钩子）。
 */
async function egoElementCheck(
  url: string,
  cssPath: string,
  outDir: string,
  taskSpace: string,
  expectGone: boolean,
  viewport: { width: number; height: number } = { width: 1440, height: 900 },
  /** 页内探针行（缺省 = elementResolveScript(cssPath)；quote 子命令注入引文匹配探针） */
  probeScript?: string,
): Promise<{ ok: boolean; out: ElementOut }> {
  // 测试钩子：VV_FORCE_FULL_SHOT=1 跳过 CDP clip，强制走
  // 「全视口截图 + sips 裁切」兜底路径（验证该分支用）
  const forceFullShot = process.env.VV_FORCE_FULL_SHOT === "1";
  const elShot = resolve(outDir, "element.png");
  const fullShot = resolve(outDir, "viewport.png");
  const script = [
    // 单源有界前置块（与 capture 路径同一实现）：裸调会堵死共享运行时的 CDP 有序队列
    egoSafePreamble(),
    `await safeOpenTab('about:blank', { wait: true, timeout: 15 }, 20000)`,
    `await safeCdp('Emulation.setDeviceMetricsOverride', { width: ${viewport.width}, height: ${viewport.height}, deviceScaleFactor: 1, mobile: false })`,
    `// 隐藏滚动条：否则纵向可滚动页的经典滚动条占 ~15px，布局视口缩为 1425px，`,
    `// 1440px 全宽元素 scrollIntoView 居中后 x=-7.5 被误判为越界（原型常见固定全宽容器）`,
    `await safeCdp('Emulation.setScrollbarsHidden', { hidden: true })`,
    `const g = await safeGoto(${JSON.stringify(url)}, { wait: true, settle: 300 }, 60000)`,
    `const gotoOk = g.ok`,
    `let ready = false`,
    `for (let i = 0; gotoOk && i < 240; i++) {`,
    `  await sleepP(250)`,
    `  const st = await safeJs(\`(() => { const r = document.getElementById('root'); const b = document.getElementById('boot-skeleton'); const bootShowing = !!(b && !(b.classList.contains('removed') || getComputedStyle(b).display === 'none')); return { ready: (!!(r && r.children.length > 0 && !bootShowing)) || (!r && document.readyState === 'complete'), rootChildren: r ? r.children.length : 0, bootShowing } })()\`)`,
    `  if (st && st.ready) { ready = true; break }`,
    `}`,
    `// 渲染稳定等待：SPA 懒加载子视图（React.lazy + Suspense）在 spinner 态即满足 ready，`,
    `// 立即查询会漏报（实证：结构视图 h1 found=false）。root 签名（children 数 + 文本长度）`,
    `// 连续 3 次采样不变视为渲染完成；最多等 30s。`,
    `let prevSig = -1`,
    `let stableCount = 0`,
    `for (let i = 0; i < 120; i++) {`,
    `  await sleepP(250)`,
    `  const s2 = await safeJs(\`(() => { const r = document.getElementById('root'); return { sig: r ? r.children.length + '|' + (r.textContent || '').length : -1 } })()\`)`,
    `  const sig = s2 && typeof s2.sig === 'number' ? s2.sig : -1`,
    `  if (sig === prevSig) { stableCount++; if (stableCount >= 3) { break } } else { stableCount = 0 }`,
    `  prevSig = sig`,
    `}`,
    `await sleepP(600)`,
    // 探针脚本单源构建（element/quote 共用本管线）：cssPath/锚对象双重 JSON 编码（两级
    // cooking 吃转义的论证与 2026-10-15 反例记录）；页内解析器/引文匹配器在
    // scripts/visual-verify-element-probe.ts 与 Framework core INPAGE_*_SOURCE 单源持有，
    // 等价性由两侧测试锁定。
    probeScript ?? elementResolveScript(cssPath),
    `await sleepP(100)`,
    `let shot = null; let shotError = null`,
    `if (elInfo && elInfo.found && !elInfo.selectorError && elInfo.inViewport) {`,
    `  if (${!forceFullShot}) {`,
    `    try {`,
    `      // CDP clip 为页面坐标（getBoundingClientRect 为视口坐标）：滚动后必须加 scrollX/Y`,
    `      const c = await safeCdp('Page.captureScreenshot', { format: 'png', clip: { x: elInfo.pageRect.x, y: elInfo.pageRect.y, width: Math.max(1, elInfo.pageRect.width), height: Math.max(1, elInfo.pageRect.height), scale: 1 } })`,
    `      if (c && c.data) { shot = { kind: 'clip', data: c.data } } else { shotError = 'CDP clip 无返回数据' }`,
    `    } catch (e) { shotError = 'CDP clip failed: ' + String(e && e.message || e) }`,
    `  }`,
    `  if (!shot) {`,
    `    try {`,
    `      const full = await withWatchdog(captureScreenshot(${JSON.stringify(fullShot)}), 30000, 'screenshot watchdog timeout')`,
    `      if (full) { shot = { kind: 'full', path: ${JSON.stringify(fullShot)} } } else { shotError = (shotError ? shotError + '; ' : '') + 'captureScreenshot failed' }`,
    `    } catch (e) { shotError = (shotError ? shotError + '; ' : '') + 'captureScreenshot failed: ' + String(e && e.message || e) }`,
    `  }`,
    `}`,
    `cliLog('${EGO_RESULT_PREFIX}' + JSON.stringify({ gotoError: gotoOk ? null : g.__safeGotoError, found: !!(elInfo && elInfo.found), selectorError: elInfo && elInfo.selectorError, matches: elInfo && elInfo.matches, boundaryBroken: !!(elInfo && elInfo.boundaryBroken), boundaryMatches: elInfo ? elInfo.boundaryMatches : null, rect: elInfo && elInfo.found && !elInfo.selectorError ? elInfo.rect : null, inViewport: !!(elInfo && elInfo.inViewport), shot, shotError }))`,
  ].join("\n");
  const r = await egoRun(script, taskSpace);
  if (!r.ok) {
    return {
      ok: false,
      out: {
        found: false,
        selector: cssPath,
        matches: 0,
        rect: null,
        screenshot: null,
        error: r.error,
      },
    };
  }
  const v = (r.value ?? {}) as {
    found?: boolean;
    selectorError?: string;
    matches?: number;
    boundaryBroken?: boolean;
    boundaryMatches?: number | null;
    rect?: { x: number; y: number; width: number; height: number } | null;
    inViewport?: boolean;
    shot?:
      { kind: "clip"; data: string } | { kind: "full"; path: string } | null;
    shotError?: string;
  };
  const out: ElementOut = {
    found: v.found === true && !v.selectorError,
    selector: cssPath,
    matches: v.matches ?? (v.found === true ? 1 : 0),
    rect: v.found === true && !v.selectorError ? (v.rect ?? null) : null,
    screenshot: null,
  };
  if (v.selectorError) {
    out.error = `选择器无效: ${v.selectorError}`;
    return { ok: true, out };
  }
  if (!out.found) {
    if (v.boundaryBroken) {
      out.boundaryBroken = true;
      // 边界宿主已不存在（0 命中）⇒ 该文档/子树整体消失：
      // --expect-gone（删除类）下即通过，不算执行错误；宿主歧义（>1）无法证明消失 → 仍报错。
      const gone = v.boundaryMatches === 0;
      if (!(expectGone && gone)) {
        out.error = gone
          ? "边界路径无法下降到目标文档/子树（宿主已不存在）"
          : `边界宿主不唯一（命中 ${v.boundaryMatches ?? "?"} 个）`;
      }
    }
    return { ok: true, out };
  }
  // found 但 scrollIntoView 居中后仍未能完整进入视口（元素尺寸大于视口等）：
  // CDP clip 对越界区域会静默返回空白图（假成功），故显式报错，由调用方决定是否接受
  if (v.inViewport !== true) {
    out.error =
      "元素超出视口无法截取（scrollIntoView 居中后仍未能完整进入 1440x900 视口）";
    return { ok: true, out };
  }
  // found：产出 element.png（CDP clip 优先，裁切兜底）
  let shotPath: string | null = null;
  if (v.shot?.kind === "clip") {
    try {
      writeFileSync(elShot, Buffer.from(v.shot.data, "base64"));
      shotPath = elShot;
      log(`  ✓ element shot (CDP clip) -> ${elShot}`);
    } catch (e) {
      log(`  ⚠ element.png 落盘失败: ${String(e)}`);
    }
  } else if (v.shot?.kind === "full") {
    shotPath = cropElement(v.shot.path, elShot, out.rect!);
  }
  if (shotPath) {
    out.screenshot = shotPath;
  } else {
    out.error = `元素截图失败: ${v.shotError ?? "screenshot unavailable"}`;
  }
  return { ok: true, out };
}

/** 生成默认 6 维度评分数组 */
function defaultDimensions(
  score: number,
  viewportCount: number,
): Array<{ name: string; score: number }> {
  const lrScore = viewportCount >= 3 ? score : Math.min(score, 70);
  const baseScore = Math.min(score, 85);
  return [
    { name: "Layout", score: lrScore },
    { name: "Typography", score: baseScore },
    { name: "Color", score: baseScore },
    { name: "Responsive", score: lrScore },
    { name: "Interactive", score: baseScore },
    { name: "Content", score },
  ];
}

/** 构建 report JSON 对象（纯函数，不写盘） */
export interface DesignReportIdentity {
  host: string;
  platform: string;
  executionProfile: string;
  evidence_kind: "design";
  targetFingerprint: string;
}

/** 报告身份（与 check-design-host-surfaces 字段同名；派生唯一来源 = Task 1/5）。 */
export function designIdentityForPrototype(
  protoPath: string,
  repoRoot = resolve(import.meta.dir, ".."),
): DesignReportIdentity | null {
  try {
    const abs = resolve(repoRoot, protoPath);
    if (!existsSync(abs)) return null;
    // ns 仓档位（verify 传绝对路径）：默认 repoRoot 是平台仓根 ⇒ relative 带
    // `../Alioth-NS-*/` 前缀、不匹配 `Pre-Proc/`，身份会被误判为 null、新产物报告缺
    // 身份字段（check-design-host-surfaces R2 拦提交）。按 abs 自身的 `/Pre-Proc/`
    // 段定位所属仓根，使平台仓与 ns 仓两种档位共用同一派生形态；仓外路径仍 fail-closed。
    const givenRel = relative(repoRoot, abs).split("\\").join("/");
    const marker = abs.indexOf("/Pre-Proc/");
    const ownerRoot =
      marker > 0 && !givenRel.startsWith("Pre-Proc/")
        ? abs.slice(0, marker)
        : repoRoot;
    const rel = relative(ownerRoot, abs).split("\\").join("/");
    // 仅仓内设计产物可派生身份；外部文件/URL 不得伪造 Gateway 缺省
    if (!/^Pre-Proc\/[^/]+\/Prototypes\//.test(rel)) return null;
    const profiles = loadHostProfiles(ownerRoot);
    const target = resolveDesignTarget({ repoRoot: ownerRoot, path: abs });
    const metadata = selectPrototypeAssembly(target, profiles).metadata;
    return {
      host: metadata.host,
      platform: metadata.platform,
      executionProfile: target.executionProfile,
      evidence_kind: "design",
      targetFingerprint: metadata.targetFingerprint,
    };
  } catch {
    // 仓外 URL / 无 Host Profile 的夹具：身份不可知 ⇒ 不伪造字段（检查器按 Not verified 处理）
    return null;
  }
}

export function buildReport(
  type: string,
  ns: string,
  name: string,
  version: string,
  score: number,
  extraScreenshots?: Array<{ viewport: string; path: string }>,
  extraDimensions?: Array<{ name: string; score: number | null }>,
  evaluationMethod: "smoke-test" | "manual" | "code-level" = "manual",
  scoringInputs?: {
    hard_errors: number;
    babel_errors: number;
    base_score: number;
    ready_viewports?: number;
    narrow_violations?: number;
    signals?: Record<string, number>;
  } | null,
  layout?: { metrics: ViewportMetrics[]; violations: NarrowViolation[] } | null,
  degraded = false,
  identity?: DesignReportIdentity | null,
) {
  const typeDir =
    type === "block" ? "Blocks" : type === "app" ? "Apps" : "Modules";
  const defaultDir = `Pre-Proc/${ns}/Prototypes/${typeDir}/${name}`;
  const viewportCount = extraScreenshots?.length ?? 0;
  // 维度口径：有布局信号则信号驱动（可测维度给实分、不可测给 null）；
  // 无信号（旧调用方/人工评分）保留既有派生，避免破坏既有报告语义。
  const dimensions =
    extraDimensions ??
    (layout
      ? dimensionsFrom(layout.metrics, layout.violations)
      : defaultDimensions(score, viewportCount));
  return {
    type,
    namespace: ns,
    name,
    version,
    // 设计证据身份（Task 6）：唯一来源 = DesignTarget + Host Profile；宿主/壳变化时指纹失效。
    ...(identity
      ? {
          evidence_kind: identity.evidence_kind,
          host: identity.host,
          platform: identity.platform,
          executionProfile: identity.executionProfile,
          targetFingerprint: identity.targetFingerprint,
        }
      : {}),
    timestamp: new Date().toISOString(),
    evaluation_method: evaluationMethod,
    scoring_inputs: scoringInputs ?? null,
    verdict:
      score >= VISUAL_PASS_SCORE ? "PASS" : score >= 60 ? "REVISE" : "FAIL",
    overall_score: score,
    // 评分口径版本（raise-visual-pass-line-to-98）：判据侧对低版本报告按当前模型重算，
    // 见 layout-signals.effectiveScore。MUST 与 overall_score 同报告写入。
    scoring_version: SCORING_VERSION,
    // 证据完整性（`issue`/`fix-ego-visual-verify-hardening`）：
    // - `degraded`：本次运行是否降级（三档采集不全 / 探针未测得 / 运行时不可达）
    // - `probe_version`：**仅在真实测量过布局时**写入，供 check-visual-verify 判「探针升级后旧报告失效」
    degraded,
    ...(layout ? { probe_version: LAYOUT_PROBE_VERSION } : {}),
    weightedScore: score,
    screenshots: extraScreenshots ?? [],
    screenshots_dir: defaultDir,
    viewport_metrics: layout?.metrics ?? null,
    dimensions,
    overlayScore: null,
    gapAnalysisTable: "",
  };
}

/**
 * report — 生成 report.json
 *
 * 用法:
 *   bun scripts/visual-verify.ts report --type <module|block|app> --ns <ns> --name <name> --version <vN> --score <N> [--screenshots <json>] [--out <path>]
 */
async function cmdReport(
  type: string,
  ns: string,
  name: string,
  version: string,
  score: number,
  outPath?: string,
  extraScreenshots?: Array<{ viewport: string; path: string }>,
  extraDimensions?: Array<{ name: string; score: number }>,
): Promise<never> {
  const typeDir =
    type === "block" ? "Blocks" : type === "app" ? "Apps" : "Modules";
  const report = buildReport(
    type,
    ns,
    name,
    version,
    score,
    extraScreenshots,
    extraDimensions,
    "manual",
    undefined,
    undefined,
    false,
    designIdentityForPrototype(`Pre-Proc/${ns}/Prototypes/${typeDir}/${name}/${version}.html`),
  );
  const defaultDir = `Pre-Proc/${ns}/Prototypes/${typeDir}/${name}`;
  const reportPath = outPath ?? resolve(defaultDir, `${version}-report.json`);

  mkdirSync(dirname(reportPath), { recursive: true });
  writeFileSync(reportPath, JSON.stringify(report, null, 2), "utf-8");
  log(
    `report saved: ${reportPath} (score=${score}, verdict=${report.verdict})`,
  );
  console.log(
    JSON.stringify({ path: reportPath, verdict: report.verdict, score }),
  );
  process.exit(0);
}

/**
 * 回收历史截图目录（仅本工具命名空间 `/tmp/vv-<epoch-ms>`；默认保留 6 小时内，避免与并发运行互踩）。
 *
 * 为什么需要：该目录原本无回收——实测累积 **734 个目录 / ≈29 GB**，撑满根卷后
 * 截图 CDP 调用开始随机超时（表现为「采集不完整 ⇒ 降级」而非显式 ENOSPC），
 * 并把同期的提交门禁一并拖挂（2026-09-24 实证）。证据本体是 `<proto>-report.json`，
 * 截图只是过程产物；需要长期保留时用 `--out <dir>` 显式指定目录（本函数只清默认命名空间）。
 */
const CAPTURE_KEEP_MS = 6 * 60 * 60 * 1000;
function pruneStaleCaptureDirs(): number {
  let removed = 0;
  // 注意：macOS 的 `os.tmpdir()` 指向 `/var/folders/<…>/T`，而本工具的目录固定写在 `/tmp/vv-<ts>`
  // ⇒ 两个根都要扫（`/tmp` 为主，tmpdir 兜住其它平台/环境差异）。
  const roots = Array.from(new Set(["/tmp", tmpdir()]));
  const debug = process.env.VV_PRUNE_DEBUG === "1";
  for (const root of roots) {
    try {
      for (const name of readdirSync(root)) {
        if (!/^vv-\d+$/.test(name)) continue;
        const dir = resolve(root, name);
        try {
          const ageH = (Date.now() - statSync(dir).mtimeMs) / 3_600_000;
          if (debug) log(`  [prune] ${dir} age=${ageH.toFixed(1)}h`);
          if (ageH * 3_600_000 < CAPTURE_KEEP_MS) continue;
          rmSync(dir, { recursive: true, force: true });
          removed++;
        } catch (e) {
          // 单目录失败（权限/并发删除）不阻断本轮采集；错误可见以免「静默 0 回收」
          if (debug) log(`  [prune] ${dir} 失败: ${String(e)}`);
        }
      }
    } catch (e) {
      if (debug) log(`  [prune] 根不可读 ${root}: ${String(e)}`);
    }
  }
  if (removed > 0) {
    log(
      `  ♻️  回收历史截图目录 ${removed} 个（保留 ${CAPTURE_KEEP_MS / 3_600_000}h 内，证据以 report.json 为准）`,
    );
  }
  return removed;
}

/**
 * verify — 全自动流水线
 *
 *   ensure → capture file:// proto → report → validate
 *   如果 ego-browser 不可用: 降级为 code-level 检查并写 DEGRADED 报告
 */
async function cmdVerify(
  protoPath: string,
  manualScore?: number,
  outDir?: string,
): Promise<never> {
  assertEgoVersion();
  const absPath = resolve(protoPath);
  log(`◆ verify: ${absPath}`);
  // 与 ego 可用性解耦：历史截图必须先回收——磁盘被历史截图撑满时，采集会以「截图超时 ⇒ 降级」
  // 的形态失败（非显式 ENOSPC），此处若不先回收就会把失败原因锁在同一状态里。
  if (!outDir) pruneStaleCaptureDirs();

  if (!existsSync(absPath)) {
    bail(`prototype not found: ${absPath}`);
  }

  const ptype = protoTypeOf(absPath);
  const ns = namespaceOf(absPath);
  const ver = versionOf(absPath);

  // Step 1: ensure ego-browser（单次调用，命名带 pid 防并发碰撞）
  const probe = await egoProbe(`alioth-ensure-${process.pid}-${Date.now()}`);
  const egoOk = probe.ok;

  let score = manualScore ?? 0;
  const hasManualScore = manualScore !== undefined;
  let screenshots: Array<{ viewport: string; path: string }> = [];
  let degraded = false;
  let cleanupFailed = false;
  let hardErrorTotal = 0;
  let babelErrorTotal = 0;
  let networkHardTotal = 0;
  let networkEntryTotal = 0;
  let readyViewports = 0;
  /** 三档采集不全 / 探针未测得 ⇒ 本次运行 MUST 判降级（证据不得降级；见 change
   * `fix-ego-visual-verify-hardening`：历史降级 run 仍写 canonical 报告，冒充 REVISE 结论）。 */
  let layoutProbeUnmeasured = false;
  const captureStepFailures: string[] = [];
  /** 逐档布局信号（供评分与报告；try 外读取，故在此声明） */
  let viewportMetrics: ViewportMetrics[] = [];
  /** 命中窄屏劣化的视口 */
  let layoutViolations: NarrowViolation[] = [];
  /** 各信号最大值（落 scoring_inputs，供人工解释评分） */
  let layoutSignals: Record<string, number> | null = null;

  if (egoOk) {
    // Step 2: capture screenshots
    const captureDir = outDir ?? `/tmp/vv-${Date.now()}`;
    const fileUrl = `file://${absPath}`;
    const session = SESSION_NAME;

    activeSession = session;
    try {
      mkdirSync(captureDir, { recursive: true });
      // 与 capture/element 路径对齐：verify 原先没有预热，首档直接吃冷启动成本
      // （2026-09-16 实证：健康原型 b-v5 的 desktop 档因此固定失败，就绪档数掉到 2）。
      const warmup = await egoWarmup(fileUrl, session);
      log(
        warmup.ok
          ? "  ✓ warmup 就绪（冷启动成本已移出正式档）"
          : `  ⚠ warmup 未就绪（${warmup.error ?? "timeout"}），正式档继续（含重试）`,
      );

      const captureBatch = await egoCaptureBatch(
        fileUrl,
        captureDir,
        session,
        VIEWPORTS,
      );
      for (const vp of VIEWPORTS) {
        log(`[capture ${vp.label}] ${vp.w}x${vp.h}`);
        const ssPath = resolve(captureDir, `${vp.label}.png`);
        const r: CaptureViewportResult = captureBatch.get(vp.label) ?? {
          ok: false,
          error: "capture result missing",
        };
        if (r.retried) {
          log(`  ↻ 批内重试后成功（第 ${r.attempts} 次）`);
        }
        if (r.layoutUnmeasured) layoutProbeUnmeasured = true;
        for (const s of r.steps ?? []) {
          captureStepFailures.push(
            `${vp.label}: step=${s.label} ${s.error ?? ""}`.trim(),
          );
        }
        if (!r.ok) {
          log(`  navigate/capture failed: ${r.error}`);
          continue;
        }
        if (r.ready) readyViewports++;
        else log(`  ✗ ${vp.label}: render NOT ready — viewport 标记失败`);
        // Babel 编译错误不再过滤：单独分类并计入硬错误（Warning/Deprecation 仍为噪音）
        const hard = (r.errors ?? []).filter(
          (e) => !/Deprecation|Warning/i.test(e),
        );
        const babel = (r.errors ?? []).filter((e) => /Babel err/i.test(e));
        if (hard.length > 0)
          log(`  ⚠ ${hard.length} console errors (babel: ${babel.length})`);
        hardErrorTotal += hard.length;
        babelErrorTotal += babel.length;
        const cp = resolve(captureDir, `console-${vp.label}.json`);
        writeFileSync(
          cp,
          JSON.stringify(
            { viewport: vp.label, errors: hard, babel_errors: babel },
            null,
            2,
          ),
          "utf-8",
        );
        // 网络证据（与 capture 同口径）：硬错误并入总分，4xx/资源失败只落证据
        const netEntries = dedupeNetwork(r.networkErrors);
        const netHard = netEntries.filter((e) =>
          networkHard(e, r.finalUrl),
        ).length;
        networkEntryTotal += netEntries.length;
        networkHardTotal += netHard;
        if (netEntries.length > 0)
          log(`  ⚠ ${netEntries.length} network issues (hard: ${netHard})`);
        writeFileSync(
          resolve(captureDir, `network-${vp.label}.json`),
          JSON.stringify(
            { viewport: vp.label, entries: netEntries, hard: netHard },
            null,
            2,
          ),
          "utf-8",
        );
        if (r.layout) {
          viewportMetrics.push({
            viewport: vp.label,
            width: vp.w,
            height: vp.h,
            ready: !!r.ready,
            signals: r.layout,
          });
          writeFileSync(
            resolve(captureDir, `layout-${vp.label}.json`),
            JSON.stringify(
              {
                viewport: vp.label,
                w: vp.w,
                h: vp.h,
                ready: !!r.ready,
                ...r.layout,
              },
              null,
              2,
            ),
            "utf-8",
          );
        }
        if (r.ready && r.screenshot) {
          // CDP 通道回传 base64，需在父进程落盘（与 capture 子命令同源处理）。
          if (r.screenshotBase64) {
            mkdirSync(dirname(ssPath), { recursive: true });
            writeFileSync(ssPath, Buffer.from(r.screenshotBase64, "base64"));
          }
          screenshots.push({
            viewport: `${vp.label} ${vp.w}x${vp.h}`,
            path: ssPath,
          });
          log(`  ✓ ${ssPath}`);
        } else if (r.screenshot && !r.ready) {
          log(`  ✗ ${vp.label}: screenshot 存在但 render 未就绪，不计入`);
        }
      }

      // 评分模型 v2（`SCORING_VERSION`，100 制）：无瑕页 = 100，扣项 = 可点名机械缺陷——
      // console 硬错误每项 −5（封顶 6 项）；**窄屏布局劣化**每档 −3（封顶 4 档）；
      // 绝对布局信号 vstack −1/例、realOverlap −2/例、clipped −1/例、h_overflow −2/例（各封顶 6）；下限 60。
      // 门禁线 = `VISUAL_PASS_SCORE`（98，与判据门禁同源）。截图 <2 档 或 ready viewport <2 = 信息不足降级 70。
      // manualScore 提供时优先（人工口径不重算）。
      const violations = narrowViolations(viewportMetrics);
      layoutViolations = violations;
      layoutSignals = {
        vstack_max: viewportMetrics.reduce(
          (m, x) => Math.max(m, x.signals.vstack),
          0,
        ),
        overlap_max: viewportMetrics.reduce(
          (m, x) => Math.max(m, x.signals.realOverlap),
          0,
        ),
        h_overflow_max: viewportMetrics.reduce(
          (m, x) => Math.max(m, x.signals.hOverflow),
          0,
        ),
        clipped_max: viewportMetrics.reduce(
          (m, x) => Math.max(m, x.signals.clipped),
          0,
        ),
      };
      // 证据完整性：三档齐备是「多视口机械判据」的前提。任一档缺失、未就绪，或布局探针
      // 三次有界重试仍失败 ⇒ 本次运行 MUST 降级（canonical 报告不写、退出码 2），
      // MUST NOT 以部分证据充当通过/REVISE 结论。
      if (
        screenshots.length < VIEWPORTS.length ||
        readyViewports < VIEWPORTS.length ||
        layoutProbeUnmeasured
      ) {
        degraded = true;
        log(
          `  ✗ 采集不完整 ⇒ 判降级：截图 ${screenshots.length}/${VIEWPORTS.length}，ready ${readyViewports}/${VIEWPORTS.length}` +
            (layoutProbeUnmeasured ? "，布局探针未测得" : "") +
            (captureStepFailures.length > 0
              ? `；失败步骤: ${captureStepFailures.join(" | ")}`
              : ""),
        );
      }
      if (hasManualScore) {
        score = manualScore!;
      } else if (screenshots.length >= 2 && readyViewports >= 2) {
        score = scoreFrom({
          hardErrors: hardErrorTotal + networkHardTotal,
          violations: violations.length,
          signals: maxSignals(viewportMetrics),
        });
      } else {
        score = 70;
        log("WARN: less than 2 ready viewports captured, score degraded to 70");
      }
      if (
        !hasManualScore &&
        (hardErrorTotal + networkHardTotal > 0 || violations.length > 0)
      ) {
        const sig = maxSignals(viewportMetrics);
        log(
          `评分 v${SCORING_VERSION}: ${score}/${SCORE_BASE}（门禁线 ${VISUAL_PASS_SCORE}）` +
            ` = 基数 ${SCORE_BASE} - 硬错误 ${hardErrorTotal + networkHardTotal}×${HARD_ERROR_DEDUCTION}（封顶 ${HARD_ERROR_CAP}；console ${hardErrorTotal} + network ${networkHardTotal}）` +
            ` - 窄屏劣化 ${violations.length}×${NARROW_DEDUCTION}（封顶 ${NARROW_CAP}）` +
            ` - 绝对信号 vstack ${sig.vstack} / overlap ${sig.realOverlap} / clipped ${sig.clipped} / h_overflow ${sig.hOverflow}` +
            `, ready ${readyViewports}/3, 下限 ${SCORE_MIN}`,
        );
      }
      for (const v of violations) {
        log(
          `  ✗ 窄屏劣化 [${v.viewport}] 信号=${v.signals.join("+")} Δvstack=${v.vstackDelta} Δoverlap=${v.overlapDelta}`,
        );
      }
    } catch (e) {
      log(`capture error: ${e}, falling back to code-level check`);
      degraded = true;
    } finally {
      if (shuttingDown) {
        // 信号路径接管清理，避免与 closeSessionSync 并发操作同一空间
        log("shutdown 接管：跳过常规关闭");
      } else {
        // 与 cmdCapture 一致：任何路径（含异常）都必须关闭，防孤儿；
        // 关闭失败必须反映到退出码（completed 后 renderer 可能残留且门禁不可见）
        const closed = await egoCloseTaskSpace(session);
        cleanupFailed = !closed.ok;
        log(
          closed.ok
            ? "task space closed"
            : `task space close FAILED: ${closed.error}`,
        );
      }
      activeSession = null;
    }
  } else {
    log("ego-browser unavailable — running code-level check");
    degraded = true;
  }

  // Degradation path
  if (degraded) {
    // 二进制按**仓库根**解析（2026-09-29 修）：原为裸相对路径 `target/debug/ontology-mapping`
    // ⇒ 按 `process.cwd()` 解析，换 cwd（如 `/tmp`、组件目录）即「binary not found」并**静默降级**
    // 为兜底分（假阴性：真实 prototype-check 从未执行）。同文件其它解析均以 `import.meta.dir` 为基。
    // 落点口径见 `docs/specs/COMPILATION_GUIDE.md` target 映射（ontology-mapping = 安装式 `<repo>/target/debug/`）。
    const onMapBin = resolve(
      import.meta.dir ?? ".",
      "..",
      "target",
      "debug",
      "ontology-mapping",
    );
    if (existsSync(onMapBin)) {
      log("running ontology-mapping prototype-check...");
      try {
        const out = execSync(`${onMapBin} prototype-check "${absPath}" 2>&1`, {
          timeout: 30000,
          encoding: "utf-8",
        });
        const report = JSON.parse(out);
        const errCount = report?.summary?.errors ?? 0;
        score = manualScore ?? Math.max(60, 100 - errCount * 10);
        log(`ontology-mapping: ${errCount} errors, inferred score=${score}`);
      } catch (e) {
        log(`ontology-mapping check failed: ${String(e).slice(0, 100)}`);
        score = manualScore ?? 50;
      }
    } else {
      log(
        `ontology-mapping binary not found (${onMapBin}), using fallback score`,
      );
      score = manualScore ?? 50;
    }
  }
  // Step 3: write report.json
  // 报告位 = 原型所在目录（契约「report.json 并存到原型旁」）。此前由 ns/type/name 反拼
  // `Prototypes/{typeDir}/{name}`，对 OpenActivity 原型（`Prototypes/Open/{typeDir}/…`）
  // 会丢掉 `Open/` 段、落到非 Open 同名目录（2026-09-15 实测：报告写到
  // `Prototypes/Modules/open-activity-wz/` 并在那里建出游离目录）。
  const stdReportDir = dirname(absPath);
  const evaluationMethod = hasManualScore
    ? "manual"
    : degraded
      ? "code-level"
      : "smoke-test";
  const scoringInputs =
    !hasManualScore && !degraded
      ? {
          hard_errors: hardErrorTotal + networkHardTotal,
          babel_errors: babelErrorTotal,
          network_errors: networkHardTotal,
          network_entries: networkEntryTotal,
          base_score: SCORE_BASE,
          ready_viewports: readyViewports,
          narrow_violations: layoutViolations.length,
          ...(layoutSignals ? { signals: layoutSignals } : {}),
        }
      : null;
  const report = buildReport(
    ptype.type,
    ns,
    ptype.name,
    ver,
    score,
    screenshots.length > 0 ? screenshots : undefined,
    undefined,
    evaluationMethod,
    scoringInputs,
    viewportMetrics.length > 0
      ? { metrics: viewportMetrics, violations: layoutViolations }
      : null,
    degraded,
    designIdentityForPrototype(absPath),
  );
  const reportJson = JSON.stringify(report, null, 2);
  // 降级（ego-browser 不可达 / 采集异常）= 该层**未执行**，非通过：canonical 报告位
  // （`{ver}-report.json`，同时是调用方人工门的解除条件）只留给真实浏览器运行，
  // 降级留痕改写 `{ver}-report.degraded.json`——否则降级运行自身就会满足解除条件
  // （route-appagent-degraded-verify-human-gate D1）。
  const reportName = degraded
    ? `${ver}-report.degraded.json`
    : `${ver}-report.json`;
  const stdPath = resolve(stdReportDir, reportName);
  mkdirSync(dirname(stdPath), { recursive: true });
  writeFileSync(stdPath, reportJson, "utf-8");
  if (!degraded) {
    // visual-verify/report.json 是 `check-visual-verify.ts` 的读取位——仅真实运行写入
    const vvDir = resolve(stdReportDir, "visual-verify");
    mkdirSync(vvDir, { recursive: true });
    writeFileSync(resolve(vvDir, "report.json"), reportJson, "utf-8");
  }
  let reportPath = stdPath;
  if (outDir) {
    const altPath = resolve(outDir, reportName);
    mkdirSync(dirname(altPath), { recursive: true });
    writeFileSync(altPath, reportJson, "utf-8");
    reportPath = altPath;
  }
  log(
    `report saved: ${reportPath} (score=${score}, verdict=${report.verdict}, degraded=${degraded})`,
  );
  console.log(
    JSON.stringify({
      path: reportPath,
      verdict: report.verdict,
      score,
      degraded,
      cleanup: cleanupFailed ? "failed" : "ok",
    }),
  );

  // Step 4: run check-visual-verify.ts gate（降级运行无 canonical 报告，跳过）
  if (degraded) {
    log("◆ verify: 降级运行——跳过 canonical 门禁检查（该层未执行）");
  } else {
    log("◆ verify: checking report against gate...");
    const checkScript = resolve(
      import.meta.dir ?? ".",
      "check/check-visual-verify.ts",
    );
    if (existsSync(checkScript)) {
      // MUST NOT 用 execSync：门禁判 FAIL 时它抛异常 ⇒ 门禁自己的 FAIL 明细被
      // 「FATAL: Command failed」顶掉，调用方拿不到原因（2026-10-27 实测）。
      // 非零退出只作为**信息**打印，最终退出码由本函数末尾的 `VISUAL_PASS_SCORE` 单点决定。
      const checkResult = spawnSync("bun", [checkScript, absPath], {
        timeout: 15000,
        encoding: "utf-8",
      });
      const checkText =
        `${checkResult.stdout ?? ""}${checkResult.stderr ?? ""}`.trim();
      if (checkText) log(checkText);
      if (checkResult.status !== 0) {
        log(
          `✗ 门禁判不通过（exit=${String(checkResult.status)}）——见上方明细；本工具退出码随门禁线 ${VISUAL_PASS_SCORE}`,
        );
      }
    }
  }

  if (cleanupFailed) {
    log(
      "FATAL: task space close FAILED — 可能残留 renderer，请运行 check-ego-task-spaces.sh 并核对 renderer 进程数",
    );
    process.exit(1);
  }
  if (degraded) {
    // 退出码 2 = UNREACHABLE：调用方（AppAgent `visual_verify` 工具）据此登记人工门，
    // 而非把浏览器缺席记为通过（退出码契约见本文件头部 26 行）。
    log(
      "UNREACHABLE: ego-browser 不可达/采集失败——视觉层**未执行**，非通过（exit 2）",
    );
    process.exit(2);
  }
  // 退出码 MUST 与判据门禁同线（`VISUAL_PASS_SCORE`）：否则 90–97 分的产物这里退 0，
  // `check-visual-verify` 判 FAIL ⇒ 生成器与门禁对同一份报告给出相反结论（调用方/vv-campaign
  // 会把 REVISE 当 PASS 收下）。
  process.exit(score >= VISUAL_PASS_SCORE ? 0 : 1);
}

// ── Main ──
async function main() {
  const args = process.argv.slice(2);
  const cmd = args[0];

  // --profile <id>（capture/element/verify 通用）：task space 的 profile = cookie jar 来源
  const profileIdx = args.indexOf("--profile");
  if (profileIdx >= 0) {
    const value = args[profileIdx + 1];
    if (!value || value.startsWith("--")) {
      bail(
        "--profile 需要一个 profile id（列表: bun scripts/visual-verify.ts ensure）",
      );
    }
    requestedProfile = value;
  }

  // --ego-server-name <name>：连接独立 ego 运行时实例（多实例并存 ⇒ 并发会话隔离，
  // 免除共享锁排队与毒化传染）。等价环境变量 VV_EGO_SERVER_NAME。
  const serverIdx = args.indexOf("--ego-server-name");
  if (serverIdx >= 0) {
    const value = args[serverIdx + 1];
    if (!value || value.startsWith("--")) {
      bail("--ego-server-name 需要一个实例名（≤64 位 [A-Za-z0-9._-]）");
    }
    egoServerName = value;
  }

  if (!cmd || cmd === "--help" || cmd === "-h") {
    console.error(`Visual-Verify CLI — ego-browser 驱动的浏览器验证工具

用法:
  bun scripts/visual-verify.ts <subcommand> [options]

子命令:
  ensure                     ego-browser 可用性检查（同时列出可用 ego profile）
    — 退出码: 0=OK, 1=FAIL

  probe                      运行时能力探针（helper facade typeof；不创建 task space，升级后必跑）
    — 退出码: 0=必需 helper 齐备, 1=缺失/不可达

  prune                      回收历史截图目录（/tmp/vv-<epoch-ms>，保留 6 小时内；不依赖 ego 可用）
    — 退出码: 0=OK（JSON 输出 reclaimed 计数）

  capture / element / quote / verify 通用选项:
    --profile <id>            指定 ego profile（决定 task space 的 cookie jar —— 登录态来源）。
                              缺省用 ego 默认 profile；等价环境变量 EGO_PROFILE_ID。
                              可用 profile 列表见 ensure 输出。
    --ego-server-name <name>  连接独立 ego 运行时实例（多实例并存 ⇒ 并发会话隔离，免除共享锁
                              排队与毒化传染）。等价环境变量 VV_EGO_SERVER_NAME。

  capture <url>              three-viewport 截图 + console 捕获
    --out <dir>              输出目录（必填）
    — 退出码: 0=OK, 1=hard console errors 或全部截图失败

  element <url>              元素级复核: 定位元素 + bounding rect 截图
    --path <cssPath>         元素 CSS 选择器（必填）
    --out <dir>              输出目录（必填，截图落 <dir>/element.png）
    --expect-gone            期望元素已消失（删除类修复）：found=false 通过，元素仍在失败
    — 退出码: 0=found（且截图成功）, 1=未找到或执行错误

  quote <url>                文本引文复核: 页内模糊匹配引文（空白规范化两侧同规）+ rect 截图
    --exact <文本>           引文（必填，规范化后 <2 字符拒绝）
    --prefix <文本>          引文前上下文（可选，消歧用）
    --suffix <文本>          引文后上下文（可选，消歧用）
    --out <dir>              输出目录（必填，截图落 <dir>/element.png）
    --expect-gone            语义与 element 一致（found=false 通过）
    — 退出码: 0=found（且截图成功）, 1=未找到或执行错误

  report                     生成 report.json 并存到原型旁
    --type <module|block|app>  原型类型（必填）
    --ns <ns>                   namespace（必填）
    --name <name>               模块/Block/App 名（必填）
    --version <vN>              版本号（必填）
    --score <N>                 评分 0-100（必填）
    --out <path>                输出路径（可选，默认推到原型旁）
    — 退出码: 0

  close                      （已移除：capture/verify 结束总是关闭 task space）
    — 退出码: 0

  verify <prototype.html>    全自动流水线: ensure → capture → report → validate
    --score <N>               手动指定评分（默认: 评分模型 v2——100 制，
                              硬错误 −5/项（封顶 6）、窄屏劣化 −3/档（封顶 4）、
                              绝对信号 vstack −1 / overlap −2 / clipped −1 / h_overflow −2（各封顶 6），
                              下限 60；降级路径 50）
    --out <dir>               截图与报告输出目录
    — 退出码: 0=PASS(≥ VISUAL_PASS_SCORE=98), 1=FAIL, 2=UNREACHABLE

示例:
  bun scripts/visual-verify.ts ensure
  bun scripts/visual-verify.ts capture file:///path/to/proto.html --out /tmp/vv
  bun scripts/visual-verify.ts element http://localhost:49494 --path 'body' --out /tmp/vv-element
  bun scripts/visual-verify.ts report --type module --ns WZ --name user-mgmt --version v5 --score 95
  bun scripts/visual-verify.ts verify Pre-Proc/WZ/Prototypes/Modules/user-mgmt/m-v5.html
`);
    process.exit(0);
  }

  switch (cmd) {
    case "ensure":
      await cmdEnsure();
      break;
    case "probe":
      cmdProbe();
      break;
    case "prune": {
      // 单独可执行的截图目录回收（不依赖 ego 可用；供运维/定时任务调用）
      const reclaimed = pruneStaleCaptureDirs();
      console.log(
        JSON.stringify({ status: "ok", action: "prune-captures", reclaimed }),
      );
      process.exit(0);
    }
    case "capture": {
      const url = args[1];
      if (!url) bail("用法: capture <url> --out <dir>");
      const outIdx = args.indexOf("--out");
      const outDir = outIdx >= 0 ? resolve(args[outIdx + 1]) : "";
      if (!outDir) bail("--out <dir> 是必填项");
      const lock = await acquireLock(lockScope(`${url}\n${outDir}`));
      if (!lock.ok) bail(lock.error, 2);
      await cmdCapture(url, outDir, SESSION_NAME);
      break;
    }
    case "element": {
      const url = args[1];
      if (!url) bail("用法: element <url> --path <cssPath> --out <dir>");
      if (!/^(https?|file):\/\//.test(url))
        bail(`非法 URL: ${url}（仅支持 http/https/file 协议）`);
      const pathIdx = args.indexOf("--path");
      const cssPath = pathIdx >= 0 ? args[pathIdx + 1] : "";
      if (!cssPath) bail("--path <cssPath> 是必填项");
      const outIdx = args.indexOf("--out");
      const outDir = outIdx >= 0 ? resolve(args[outIdx + 1]) : "";
      if (!outDir) bail("--out <dir> 是必填项");
      const expectGone = args.includes("--expect-gone");
      // --viewport WxH（默认 1440x900）：把 element 的元素 rect 钉到指定档，
      // 否则窄档（768/375）的重叠/拥挤无法做 rect 级定位（capture 只给计数与无 rect 的取样）。
      const vpIdx = args.indexOf("--viewport");
      const vpRaw = vpIdx >= 0 ? args[vpIdx + 1] : "";
      const vpMatch = /^(\d+)x(\d+)$/.exec(vpRaw);
      if (vpIdx >= 0 && !vpMatch)
        bail(
          "用法: element <url> --path <cssPath> --out <dir> [--expect-gone] [--viewport 768x1024]",
        );
      const viewport = vpMatch
        ? { width: Number(vpMatch[1]), height: Number(vpMatch[2]) }
        : undefined;
      const lock = await acquireLock(lockScope(`${url}\n${outDir}`));
      if (!lock.ok) bail(lock.error, 2);
      await cmdElement(
        url,
        cssPath,
        outDir,
        SESSION_NAME,
        expectGone,
        viewport,
      );
      break;
    }
    case "quote": {
      const url = args[1];
      if (!url) bail("用法: quote <url> --exact <文本> --out <dir> [--prefix <文本>] [--suffix <文本>] [--expect-gone]");
      if (!/^(https?|file):\/\//.test(url))
        bail(`非法 URL: ${url}（仅支持 http/https/file 协议）`);
      const exactIdx = args.indexOf("--exact");
      const exact = exactIdx >= 0 ? args[exactIdx + 1] : "";
      if (!exact) bail("--exact <文本> 是必填项");
      const prefixIdx = args.indexOf("--prefix");
      const suffixIdx = args.indexOf("--suffix");
      const anchor: QuoteAnchorSpec = {
        exact,
        ...(prefixIdx >= 0 && args[prefixIdx + 1] ? { prefix: args[prefixIdx + 1] } : {}),
        ...(suffixIdx >= 0 && args[suffixIdx + 1] ? { suffix: args[suffixIdx + 1] } : {}),
      };
      const outIdx = args.indexOf("--out");
      const outDir = outIdx >= 0 ? resolve(args[outIdx + 1]) : "";
      if (!outDir) bail("--out <dir> 是必填项");
      const expectGone = args.includes("--expect-gone");
      const vpIdx = args.indexOf("--viewport");
      const vpRaw = vpIdx >= 0 ? args[vpIdx + 1] : "";
      const vpMatch = /^(\d+)x(\d+)$/.exec(vpRaw);
      if (vpIdx >= 0 && !vpMatch)
        bail(
          "用法: quote <url> --exact <文本> --out <dir> [--expect-gone] [--viewport 768x1024]",
        );
      const viewport = vpMatch
        ? { width: Number(vpMatch[1]), height: Number(vpMatch[2]) }
        : undefined;
      const lock = await acquireLock(lockScope(`${url}\n${outDir}`));
      if (!lock.ok) bail(lock.error, 2);
      await cmdQuote(
        url,
        anchor,
        outDir,
        SESSION_NAME,
        expectGone,
        viewport,
      );
      break;
    }
    case "report": {
      const getArg = (flag: string): string => {
        const idx = args.indexOf("--" + flag);
        if (idx < 0) bail(`--${flag} 是必填项`);
        return args[idx + 1];
      };
      const ptype = getArg("type");
      if (!["module", "block", "app"].includes(ptype))
        bail("--type 取值: module|block|app");
      const ns = getArg("ns");
      const name = getArg("name");
      const version = getArg("version");
      const score = parseInt(getArg("score"), 10);
      if (isNaN(score) || score < 0 || score > 100)
        bail("--score 需要 0-100 的数字");
      const ssIdx = args.indexOf("--screenshots");
      const extraScreenshots:
        Array<{ viewport: string; path: string }> | undefined =
        ssIdx >= 0 ? JSON.parse(args[ssIdx + 1]) : undefined;
      const outIdx = args.indexOf("--out");
      const outPath = outIdx >= 0 ? resolve(args[outIdx + 1]) : undefined;
      await cmdReport(
        ptype,
        ns,
        name,
        version,
        score,
        outPath,
        extraScreenshots,
      );
      break;
    }
    case "close": {
      bail("close 子命令已移除：capture/verify 结束总是关闭 task space");
      break;
    }
    case "verify": {
      const protoPath = args[1];
      if (!protoPath)
        bail("用法: verify <prototype.html> [--score N] [--out dir]");
      const scoreIdx = args.indexOf("--score");
      const manualScore =
        scoreIdx >= 0 ? parseInt(args[scoreIdx + 1], 10) : undefined;
      const outIdx = args.indexOf("--out");
      const outDir = outIdx >= 0 ? resolve(args[outIdx + 1]) : undefined;
      const lock = await acquireLock(
        lockScope(`${protoPath}\n${outDir ?? ""}`),
      );
      if (!lock.ok) bail(lock.error, 2);
      await cmdVerify(protoPath, manualScore, outDir);
      break;
    }
    default:
      bail(`未知子命令: ${cmd}。使用 --help 查看帮助。`);
  }
}

if (import.meta.main) {
  main().catch((e) => bail(String(e)));
}
