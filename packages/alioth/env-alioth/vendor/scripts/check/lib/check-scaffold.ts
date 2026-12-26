#!/usr/bin/env bun
/**
 * check-scaffold.ts — 检查脚手架（SINK / ExitSignal / 状态捕获 / 缓存报告面 / 漂移行）的**唯一实现**
 * （change `sink-check-script-scaffolding` C6）。
 *
 * 背景（审计 2026-10-29 实测）：`scripts/check/` 曾逐文件复制同一套样板——
 *   ① `class ExitSignal` + `let SINK` + `const exit`（126 份 `class ExitSignal`、125 份 `exit` 闭包）；
 *   ② 判定核的「换 SINK → 捕获 out/err/rc → 恢复」try/catch（156 处 `const saved = SINK`）；
 *   ③ `let LAST` + `predicate/report` 双钩子（async 判定核 → 同步报告面）；
 *   ④ 产物漂移门禁的 `driftLines` + 四条自测断言（metric/semantic/value-domain 三份逐字副本）。
 * 本模块把 ①②③④ 收敛为单点；各检查 MUST 引用本模块，MUST NOT 再复制样板。
 *
 * **语义契约**（= 迁移判据，逐条与旧手写面等价）：
 *   · `exit(rc)` 只抛 `ExitSignal`；`captureState` **只吞 `ExitSignal`**，其余异常原样上抛（fail-loud）。
 *   · 捕获期间 `SINK.out/err` 路由到数组；捕获结束（含异常路径 / 嵌套捕获）恒恢复现场。
 *   · `captureState` 的默认 rc = 0（判定核未 exit ⇒ 通过），与旧 `let rc = 0` 同义。
 *   · **rc 不做收窄/钳制**：`0|1|2` 的校验归基座（`assertExitStatus`，三处返回钩子），
 *     本层原样透传（旧 `ExitSignal.rc` 亦然；历史上有 `exit(3)` 的脚本）。
 *   · `cachedReport().report` 先 out 后 err（旧报告面逐字顺序），返回 `state.rc`（或调用方给的映射）；
 *     谓词未跑时打印空、返回 0（旧 `let LAST = {out:[],err:[],rc:0}` 同义）。
 *   · `driftLines` 与三份旧拷贝逐字同义（首个差异行号、缺行侧 `undefined`、上限默认 8）。
 */

import type {
  CheckContext,
  CheckIo,
  CheckReportResult,
  Violation,
} from "./check-interface";

/** 报告流写入面（与旧 `SINK` 同形；调用方自行补 `\n` 的场景不存在——本层按行追加）。 */
export interface ScaffoldSink {
  out: (line: string) => void;
  err: (line: string) => void;
}

/**
 * 判定核的退出信号（**唯一类**）：`exit(rc)` 抛出、`captureState` 捕获。
 * 类身份跨模块唯一（lib 单点）⇒ 任一检查抛出、任一捕获层都能识别。
 */
export class ExitSignal {
  constructor(readonly rc: number) {}
}

export type ExitFn = (rc: number) => never;

/** 默认 sink = 进程标准流（与旧 `process.stdout/stderr.write(l + "\n")` 逐字同义）。 */
export function defaultSink(): ScaffoldSink {
  return {
    out: (line) => process.stdout.write(`${line}\n`),
    err: (line) => process.stderr.write(`${line}\n`),
  };
}

/** `exit` 的唯一实现。 */
export const exit: ExitFn = (rc) => {
  throw new ExitSignal(rc);
};

/** 一次判定核捕获到的输出与退出码。 */
export interface CapturedState {
  readonly out: string[];
  readonly err: string[];
  readonly rc: number;
}

/**
 * 捕获判定核状态（SINK 交换的**唯一实现**）。
 *
 * `sink` 的 out/err 在 `body` 执行期间被原地重定向（调用点 `SINK.out(...)` 无需改写），
 * 结束后（含异常路径）恒恢复；`ExitSignal` 转为 `rc`，其余异常上抛。
 */
export async function captureState(
  sink: ScaffoldSink,
  body: () => Promise<void>,
): Promise<CapturedState> {
  const out: string[] = [];
  const err: string[] = [];
  const saved = { out: sink.out, err: sink.err };
  sink.out = (line) => out.push(line);
  sink.err = (line) => err.push(line);
  let rc = 0;
  try {
    await body();
  } catch (e) {
    if (!(e instanceof ExitSignal)) throw e;
    rc = e.rc;
  } finally {
    sink.out = saved.out;
    sink.err = saved.err;
  }
  return { out, err, rc };
}

/** 每模块一份脚手架（`createScaffold()` 的产物）。 */
export interface Scaffold {
  /** 稳定 sink 对象（捕获期原地换方法；MUST NOT 用新对象替换它——替换后捕获即失效）。 */
  readonly SINK: ScaffoldSink;
  readonly exit: ExitFn;
  /** 以本实例 `SINK` 为捕获目标。 */
  captureState(body: () => Promise<void>): Promise<CapturedState>;
}

/**
 * 脚手架实例工厂：**每个检查模块在顶层调用一次**
 * （`const { SINK, exit, captureState } = createScaffold();`）。
 *
 * 实例隔离 = 模块隔离：`RUN-GATES` 每门禁一进程，但单测会在一进程内 import 多个检查，
 * 共享全局 sink 会让捕获互相串扰 ⇒ 本工厂 MUST 保持「每实例一份 sink」。
 */
export function createScaffold(): Scaffold {
  const SINK = defaultSink();
  return {
    SINK,
    exit,
    captureState: (body) => captureState(SINK, body),
  };
}

/** `cachedReport` 的状态 → 进程码映射（默认 = `state.rc`）。 */
export interface CachedReportOptions<S extends CapturedState> {
  rc?: (state: S, result: CheckReportResult) => number;
}

/** `cachedReport` 产物：直接展开进 `defineCheck({...})`。 */
export interface CachedReport<S extends CapturedState> {
  predicate(ctx: CheckContext): Promise<Violation[]>;
  report(ctx: CheckContext, result: CheckReportResult, io: CheckIo): number;
  /** 最近一次判定状态（未运行 ⇒ null）——供自测 / 诊断读取。 */
  last(): S | null;
}

/**
 * 「async 判定核 → 同步报告面」的**唯一承载**（旧 `let LAST` + predicate/report 手写对的等价物）。
 *
 * 用法：`const gate = defineCheck({ id, label, ...cachedReport(() => xState()), selfTest });`
 * 判定核返回 `CapturedState` 形状（含额外字段亦可），报告面先 out 后 err、默认返回 `state.rc`。
 */
export function cachedReport<S extends CapturedState>(
  produce: (ctx: CheckContext) => S | Promise<S>,
  opts: CachedReportOptions<S> = {},
): CachedReport<S> {
  let last: S | null = null;
  return {
    predicate: async (ctx) => {
      last = await produce(ctx);
      return [];
    },
    report: (_ctx, result, io) => {
      const st = last;
      if (st === null) return 0;
      for (const line of st.out) io.out(`${line}\n`);
      for (const line of st.err) io.err(`${line}\n`);
      return opts.rc === undefined ? st.rc : opts.rc(st, result);
    },
    last: () => last,
  };
}

/** 一处差异行（提交件 vs 重生成件）。 */
export interface DriftLine {
  line: number;
  committed: string | undefined;
  generated: string | undefined;
}

/**
 * 首 N 处差异行（纯函数：提交件 vs 重生成件）。
 *
 * 产物漂移门禁（metric-index / semantic-index / value-domain-schema）的判定核与自测共用同一实现；
 * 缺行侧保留 `undefined`（报告面渲染 `(缺行)`）。
 */
export function driftLines(
  committed: readonly string[],
  generated: readonly string[],
  limit = 8,
): DriftLine[] {
  const out: DriftLine[] = [];
  for (
    let i = 0;
    i < Math.max(committed.length, generated.length) && out.length < limit;
    i += 1
  ) {
    if (committed[i] !== generated[i]) {
      out.push({
        line: i + 1,
        committed: committed[i],
        generated: generated[i],
      });
    }
  }
  return out;
}

/**
 * `driftLines` 判据自证（三份旧拷贝的四条断言逐字搬入；不一致 ⇒ 抛错 = 自测失败）。
 */
export function driftLinesSelfTest(): void {
  const eq = (a: unknown, b: unknown, label: string): void => {
    if (JSON.stringify(a) !== JSON.stringify(b)) {
      throw new Error(`driftLines 自测失败 [${label}]: ${JSON.stringify(a)}`);
    }
  };
  eq(driftLines(["a", "b"], ["a", "b"]), [], "一致 ⇒ 空");
  eq(
    driftLines(["a", "b"], ["a", "c"]),
    [{ line: 2, committed: "b", generated: "c" }],
    "单行差异定位",
  );
  eq(
    driftLines(["a"], ["a", "b"])[0]?.generated,
    "b",
    "缺行侧取重生成（undefined 语义保留）",
  );
  eq(
    driftLines(
      Array.from({ length: 40 }, (_, i) => `l${i}`),
      Array.from({ length: 40 }, (_, i) => `x${i}`),
    ).length,
    8,
    "上限 8 条",
  );
}

/**
 * 脚手架自证（`--self-test`；含负例）。
 *
 * **对抗性探针（Phase 3b 四探针，逐条有对应用例）**：
 *   · 包装层隐藏：`captureState` 只吞 `ExitSignal`——body 抛普通异常 MUST 原样上抛（不吞、不改写）；
 *   · 删除与域外事件：捕获后 sink MUST 复原（域外写入不得被静默吞进数组）；
 *   · 边界值：rc 原样透传（0 / 2 / 3 不钳制、不归一 —— 收窄归基座 `assertExitStatus`）；
 *   · 自测盲区：`cachedReport` 未跑谓词时打印空且返回 0（旧空 LAST 同义）；`driftLines` 负例（差异定位错即抛）。
 */
export async function scaffoldSelfTest(): Promise<number> {
  const assert = (cond: boolean, msg: string): void => {
    if (!cond) throw new Error(`check-scaffold 自测失败：${msg}`);
  };

  // ── 探针 1：包装层隐藏（非 ExitSignal 异常 MUST 上抛）──────────────────────
  const sink = defaultSink();
  let leaked = "";
  sink.out = (l) => {
    leaked += `OUT:${l};`;
  };
  const boom = new Error("domain-event");
  let rethrown: unknown = null;
  try {
    await captureState(sink, async () => {
      sink.out("before-throw");
      throw boom;
    });
  } catch (e) {
    rethrown = e;
  }
  assert(
    rethrown === boom,
    "非 ExitSignal 异常 MUST 原样上抛（不得吞掉/包装）",
  );

  // ── 探针 2：删除与域外事件（捕获期不外泄；捕获结束恒复原 sink）────────────
  assert(leaked === "", `捕获期间外部 sink 不得收到写入（实际 ${leaked}）`);
  sink.out("outside-1"); // 捕获**外**的写入必须直达原 sink（不得被吞进数组）
  const st = await captureState(sink, async () => {
    sink.out("o1");
    sink.err("e1");
    exit(1);
    sink.out("unreachable");
  });
  assert(
    JSON.stringify(st) === JSON.stringify({ out: ["o1"], err: ["e1"], rc: 1 }),
    `捕获内容/序 MUST 为 {out,err,rc}（实际 ${JSON.stringify(st)}）`,
  );
  sink.out("outside-2");
  assert(
    leaked === "OUT:outside-1;OUT:outside-2;",
    `捕获结束 MUST 复原 sink（实际 ${leaked}）`,
  );

  // ── 探针 3：边界值（rc 原样透传；默认 0；嵌套恢复）────────────────────────
  const rc2 = await captureState(sink, async () => exit(2));
  assert(rc2.rc === 2, "rc=2 必须原样透传");
  const rc3 = await captureState(sink, async () => exit(3));
  assert(rc3.rc === 3, "rc=3 不得被钳制/归一（收窄归基座 assertExitStatus）");
  const natural = await captureState(sink, async () => {});
  assert(
    natural.rc === 0 && natural.out.length === 0,
    "未 exit ⇒ rc=0、无输出",
  );
  const nested = await captureState(sink, async () => {
    sink.out("outer");
    const inner = await captureState(sink, async () => {
      sink.out("inner");
      exit(1);
    });
    assert(inner.out[0] === "inner" && inner.rc === 1, "嵌套捕获丢失内层状态");
    sink.out("outer-after");
    exit(2);
  });
  assert(
    JSON.stringify(nested.out) === JSON.stringify(["outer", "outer-after"]),
    `嵌套捕获外层输出错位（实际 ${JSON.stringify(nested.out)}）`,
  );
  assert(nested.rc === 2, "嵌套捕获外层 rc 错位");

  // ── 探针 4：自测盲区（缓存报告面空态 + 漂移行负例）────────────────────────
  const produced: CapturedState = { out: ["ok"], err: ["bad"], rc: 1 };
  const cached = cachedReport(() => produced);
  const lines: string[] = [];
  const io: CheckIo = {
    out: (l) => lines.push(`o:${l}`),
    err: (l) => lines.push(`e:${l}`),
  };
  const emptyCtx = {} as CheckContext;
  const emptyResult: CheckReportResult = {
    violations: [],
    fresh: [],
    grandfathered: 0,
    fail: false,
    json: false,
  };
  assert(
    cached.report(emptyCtx, emptyResult, io) === 0,
    "谓词未跑 ⇒ report MUST 返回 0",
  );
  assert(lines.length === 0, "谓词未跑 ⇒ report MUST 不打印");
  const pending = cached.predicate(emptyCtx);
  assert(pending instanceof Promise, "predicate MUST 为 async");
  await pending;
  const code = cached.report(emptyCtx, emptyResult, io);
  assert(code === 1, `report MUST 透传 state.rc（实际 ${String(code)}）`);
  assert(
    JSON.stringify(lines) === JSON.stringify(["o:ok\n", "e:bad\n"]),
    `报告面 MUST 先 out 后 err 且逐行补 \\n（实际 ${JSON.stringify(lines)}）`,
  );
  assert(cached.last() === produced, "last() MUST 返回最近一次判定状态");
  // 自定义 rc 映射（旧 `blocked && res.fail ? 1 : 0` 类语义的等价承载）
  const mapped = cachedReport(() => ({ out: [], err: [], rc: 0 }), {
    rc: (s, r) => (s.rc !== 0 ? s.rc : r.fail ? 1 : 0),
  });
  await mapped.predicate(emptyCtx);
  lines.length = 0;
  assert(
    mapped.report(emptyCtx, { ...emptyResult, fail: false }, io) === 0,
    "rc 映射：无违规 + 非 fail ⇒ 0",
  );
  assert(
    mapped.report(emptyCtx, { ...emptyResult, fail: true }, io) === 1,
    "rc 映射：fail 档 ⇒ 1",
  );

  driftLinesSelfTest();

  // 漂移行边界：limit=0 / 负 limit ⇒ 空（旧实现同义）；上限不越界
  assert(driftLines(["a"], ["b"], 0).length === 0, "limit=0 ⇒ 空");
  assert(
    driftLines(["a"], ["b"], -1).length === 0,
    "负 limit ⇒ 空（旧实现同义）",
  );
  assert(
    driftLines(
      Array.from({ length: 9 }, () => "a"),
      Array.from({ length: 9 }, () => "b"),
    ).length === 8,
    "默认上限 8",
  );

  return 0;
}

if (import.meta.main && process.argv.includes("--self-test")) {
  process.exit(await scaffoldSelfTest());
}
