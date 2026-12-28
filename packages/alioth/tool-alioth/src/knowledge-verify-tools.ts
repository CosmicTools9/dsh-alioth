/**
 * Consumer knowledge & verification tool bridges for `tool-alioth`:
 * - `alioth_skill_ref_read`: read-only access to the manifest-whitelisted bundled
 *   knowledge pack (guard-safe: never reads arbitrary fs paths).
 * - `alioth_visual_verify`: REAL subprocess bridge to Meta `scripts/visual-verify.ts`
 *   with environment prechecks (ego-browser binary + script presence) and strict
 *   report hygiene — never fabricates PASS, never leaves a stale PASS report behind.
 * - `alioth_lint_file`: controlled `oxlint` wrapper with fixed argv (no shell string).
 *
 * Pure runner functions accept injected `run`/`fileExists`/`writeFileAtomic` so unit
 * tests exercise all branches deterministically without browsers or linters.
 * @module @dsh-alioth/tool-alioth/knowledge-verify-tools
 */

import { execFile } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import type { Context } from "@deepseek-ai/cordis";
import { defineTool } from "@deepseek-ai/dsh-tools";
import { readKnowledgeDoc } from "@dsh-alioth/skill-alioth";

interface CommandRunResult {
  readonly code: number | null;
  readonly stdout: string;
  readonly stderr: string;
}

type CommandRunner = (
  file: string,
  args: readonly string[],
  options: { readonly cwd?: string; readonly timeoutMs: number },
) => Promise<CommandRunResult>;

export interface ToolBridgeDeps {
  readonly run: CommandRunner;
  readonly fileExists: (p: string) => boolean;
  readonly writeFileAtomic: (targetPath: string, content: string) => void;
}

function defaultRun(
  file: string,
  args: readonly string[],
  options: { cwd?: string; timeoutMs: number },
): Promise<CommandRunResult> {
  return new Promise((resolve) => {
    execFile(
      file,
      [...args],
      {
        cwd: options.cwd,
        timeout: options.timeoutMs,
        maxBuffer: 16 * 1024 * 1024,
        encoding: "utf8",
      },
      (error, stdout, stderr) => {
        const numericCode =
          error !== null &&
          typeof (error as { code?: unknown }).code === "number"
            ? (error as { code: number }).code
            : null;
        resolve({
          code: error === null ? 0 : numericCode,
          stdout: String(stdout ?? ""),
          stderr:
            String(stderr ?? "") +
            (error !== null && numericCode === null
              ? `\n${String(error.message ?? error)}`
              : ""),
        });
      },
    );
  });
}

function defaultWriteFileAtomic(targetPath: string, content: string): void {
  mkdirSync(path.dirname(targetPath), { recursive: true });
  const tmp = `${targetPath}.tmp-${process.pid}`;
  writeFileSync(tmp, content, "utf8");
  renameSync(tmp, targetPath);
}

function defaultToolBridgeDeps(): ToolBridgeDeps {
  return {
    run: defaultRun,
    fileExists: (p) => existsSync(p),
    writeFileAtomic: defaultWriteFileAtomic,
  };
}

function findAncestorContaining(
  startDir: string,
  relativeProbe: string,
  fileExists: (p: string) => boolean,
): string | null {
  let cur = path.resolve(startDir);
  for (;;) {
    if (fileExists(path.join(cur, relativeProbe))) return cur;
    const parent = path.dirname(cur);
    if (parent === cur) return null;
    cur = parent;
  }
}

function tail(text: string, limit = 1500): string {
  const t = text.trim();
  return t.length <= limit ? t : t.slice(t.length - limit);
}

export interface VisualVerifyInput {
  readonly prototypePath: string;
  readonly metaRoot?: string;
  /** Provisioned contentRoot fallback when no Meta checkout ancestor contains scripts/visual-verify.ts. */
  readonly fallbackRoot?: string;
  readonly reportDir?: string;
  readonly timeoutSecs?: number;
}

export interface VisualVerifyOutcome {
  readonly ok: boolean;
  readonly verdict: string;
  readonly precheck: string;
  readonly reportWritten: boolean;
  readonly reportPath: string;
  readonly score: number;
  readonly degraded: boolean;
  readonly detail: string;
}

/**
 * Real visual verification with prechecks and stale-PASS invalidation:
 * - `reportDir` defaults to `<dirname(prototypePath)>/visual-verify` (upstream gate path).
 * - ANY non-PASS outcome (including precheck unavailable) writes an atomic non-PASS
 *   `report.json` so an older PASS report at that path can never cause a false pass.
 */
export async function runVisualVerify(
  input: VisualVerifyInput,
  deps: ToolBridgeDeps = defaultToolBridgeDeps(),
): Promise<VisualVerifyOutcome> {
  const prototypeAbs = path.resolve(input.prototypePath);
  const reportDir = path.resolve(
    input.reportDir ?? path.join(path.dirname(prototypeAbs), "visual-verify"),
  );
  const reportPath = path.join(reportDir, "report.json");

  const writeOutcome = (
    verdict: string,
    precheck: string,
    score: number,
    degraded: boolean,
    detail: string,
    exitCode: number | null,
    stdout: string,
    stderr: string,
  ): VisualVerifyOutcome => {
    const report = {
      verdict:
        verdict === "PASS" && !degraded && exitCode === 0
          ? "PASS"
          : verdict === "unavailable"
            ? "unavailable"
            : "FAIL",
      ok: verdict === "PASS" && !degraded && exitCode === 0,
      precheck,
      score,
      degraded,
      exitCode,
      prototype: prototypeAbs,
      detail,
      stdoutTail: tail(stdout, 4000),
      stderrTail: tail(stderr, 4000),
      verifiedAt: new Date().toISOString(),
    };
    let reportWritten = true;
    try {
      deps.writeFileAtomic(reportPath, `${JSON.stringify(report, null, 2)}\n`);
    } catch (e) {
      reportWritten = false;
      detail = `${detail}（写报告失败：${String(e)}）`;
    }
    return {
      ok: report.ok && reportWritten,
      verdict: report.verdict,
      precheck,
      reportWritten,
      reportPath: reportWritten ? reportPath : "",
      score,
      degraded,
      detail,
    };
  };

  // Precheck 1: prototype HTML exists.
  if (!deps.fileExists(prototypeAbs)) {
    return writeOutcome(
      "FAIL",
      "prototype-missing",
      -1,
      false,
      `原型 HTML 不存在：${prototypeAbs}`,
      null,
      "",
      "",
    );
  }

  // Precheck 2: Meta scripts/visual-verify.ts available (explicit metaRoot, ancestor walk, or provisioned contentRoot).
  const fallback =
    input.fallbackRoot !== undefined &&
    deps.fileExists(path.join(path.resolve(input.fallbackRoot), "scripts", "visual-verify.ts"))
      ? path.resolve(input.fallbackRoot)
      : null;
  const metaRoot =
    input.metaRoot !== undefined && input.metaRoot.trim() !== ""
      ? path.resolve(input.metaRoot)
      : findAncestorContaining(
          path.dirname(prototypeAbs),
          path.join("scripts", "visual-verify.ts"),
          deps.fileExists,
        ) ?? fallback;
  if (
    metaRoot === null ||
    !deps.fileExists(path.join(metaRoot, "scripts", "visual-verify.ts"))
  ) {
    return writeOutcome(
      "unavailable",
      "visual-verify-script-missing",
      -1,
      false,
      "未找到 scripts/visual-verify.ts——请在 AliothMeta checkout 工作区运行视觉验证（显式传 metaRoot 或从 Pre-Proc 工作区调用）",
      null,
      "",
      "",
    );
  }

  // Precheck 3 (declarative environment preflight): ego-browser CLI reachable before burning step tokens.
  const probe = await deps.run("ego-browser", ["--version"], {
    cwd: metaRoot,
    timeoutMs: 10_000,
  });
  let egoReady = probe.code === 0;
  let probeDetail = probe;
  if (!egoReady || /^\s*usage:/i.test(probe.stdout)) {
    // Linux facade 代际（上游 ego-lite Linux host）没有 --version 子命令（退出非零并打印 Usage）；
    // 与 Meta check-ego-version.sh 同口径回退 --doctor 的 status: ok 可诊断性判定。
    const doctor = await deps.run("ego-browser", ["--doctor"], {
      cwd: metaRoot,
      timeoutMs: 15_000,
    });
    probeDetail = doctor;
    egoReady =
      doctor.code === 0 &&
      /(^|\s)status:\s*ok(\s|$)/m.test(`${doctor.stdout}\n${doctor.stderr}`);
  }
  if (!egoReady) {
    return writeOutcome(
      "unavailable",
      "ego-browser-unavailable",
      -1,
      false,
      `环境预检未通过：ego-browser 不可用（exit=${probeDetail.code ?? "null"}）——按诚实降级处理，未伪造 PASS`,
      probeDetail.code,
      probeDetail.stdout,
      probeDetail.stderr,
    );
  }

  const timeoutMs =
    Math.max(60, Math.min(1800, Math.trunc(input.timeoutSecs ?? 420) || 420)) *
    1000;
  const result = await deps.run(
    "bun",
    ["scripts/visual-verify.ts", "verify", prototypeAbs],
    { cwd: metaRoot, timeoutMs },
  );
  const combined = `${result.stdout}\n${result.stderr}`;
  const verdictMatch = /verdict=([A-Za-z]+)/.exec(combined);
  const scoreMatch = /score=(\d+)/.exec(combined);
  const degradedMatch = /degraded=(true|false)/.exec(combined);
  const parsedVerdict = verdictMatch?.[1] ?? "UNKNOWN";
  const score =
    scoreMatch !== undefined && scoreMatch !== null
      ? Number(scoreMatch[1])
      : -1;
  const degraded = degradedMatch?.[1] === "true";
  const pass =
    result.code === 0 && parsedVerdict.toUpperCase() === "PASS" && !degraded;
  const detail = pass
    ? `visual-verify PASS score=${score}`
    : `visual-verify 未通过（exit=${result.code ?? "null"} verdict=${parsedVerdict} degraded=${degraded}）：${tail(result.stderr || result.stdout, 500)}`;
  if (pass) {
    // cmdVerify 已在同一位置写出富 canonical 报告（screenshots / dimensions /
    // scoring_inputs / viewport_metrics）；绝不能再用薄摘要覆盖，否则会把
    // `check-visual-verify.ts` 需要的证据字段冲掉。仅在 canonical 报告缺失/非 PASS 时兜底写摘要。
    try {
      const existing = JSON.parse(readFileSync(reportPath, "utf8")) as Record<string, unknown>;
      if (existing.verdict === "PASS") {
        const canonicalScore = typeof existing.score === "number" ? existing.score : score;
        return {
          ok: true,
          verdict: "PASS",
          precheck: "passed",
          reportWritten: true,
          reportPath,
          score: canonicalScore,
          degraded: false,
          detail,
        };
      }
    } catch {
      // 继续走下方兜底写出 PASS 摘要。
    }
  }
  return writeOutcome(
    pass ? "PASS" : "FAIL",
    "passed",
    score,
    degraded,
    detail,
    result.code,
    result.stdout,
    result.stderr,
  );
}

export interface LintFileInput {
  readonly filePath: string;
  readonly cwd?: string;
}

export interface LintFileOutcome {
  readonly ok: boolean;
  readonly status: string;
  readonly exitCode: number;
  readonly diagnostics: string;
}

const LINT_EXTENSIONS = new Set([".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"]);

/** Controlled linter runner: fixed oxlint binary + fixed flags, never a shell command string. */
export async function runLintFile(
  input: LintFileInput,
  deps: ToolBridgeDeps = defaultToolBridgeDeps(),
): Promise<LintFileOutcome> {
  const absFile = path.resolve(input.filePath);
  if (!LINT_EXTENSIONS.has(path.extname(absFile))) {
    return {
      ok: false,
      status: "unsupported-file-type",
      exitCode: 2,
      diagnostics: `lint_file 仅支持 JS/TS 文件：${absFile}`,
    };
  }
  if (!deps.fileExists(absFile)) {
    return {
      ok: false,
      status: "file-missing",
      exitCode: 2,
      diagnostics: `待检查文件不存在：${absFile}`,
    };
  }
  const searchStarts =
    input.cwd !== undefined && input.cwd !== ""
      ? [input.cwd, path.dirname(absFile)]
      : [path.dirname(absFile)];
  let bin: string | null = null;
  let binCwd = path.dirname(absFile);
  for (const start of searchStarts) {
    const root = findAncestorContaining(
      start,
      path.join("node_modules", ".bin", "oxlint"),
      deps.fileExists,
    );
    if (root !== null) {
      bin = path.join(root, "node_modules", ".bin", "oxlint");
      binCwd = root;
      break;
    }
  }
  if (bin === null) {
    return {
      ok: false,
      status: "linter-unavailable",
      exitCode: -1,
      diagnostics:
        "未找到 node_modules/.bin/oxlint——请在已安装依赖的工作区调用（不做未检查即通过的假成功）",
    };
  }
  const r = await deps.run(bin, ["--deny-warnings", absFile], {
    cwd: binCwd,
    timeoutMs: 60_000,
  });
  return {
    ok: r.code === 0,
    status: r.code === 0 ? "clean" : "diagnostics",
    exitCode: r.code ?? -1,
    diagnostics: tail(`${r.stdout}\n${r.stderr}`, 3000),
  };
}

export async function executeSkillRefRead(args: {
  readonly name?: string;
  readonly ref?: string;
  readonly offset?: number;
  readonly maxChars?: number;
}) {
  return readKnowledgeDoc({
    ...(args.name === undefined ? {} : { name: args.name }),
    ...(args.ref === undefined ? {} : { ref: args.ref }),
    ...(args.offset === undefined ? {} : { offset: args.offset }),
    ...(args.maxChars === undefined ? {} : { maxChars: args.maxChars }),
  });
}

export function registerKnowledgeVerifyTools(
  ctx: Context,
  workspaceRoot: string,
): void {
  const bridgeDeps = defaultToolBridgeDeps();
  const present = (title: string) => (args: unknown) => ({
    card: "generic" as const,
    title: `${title}`,
    kind: "other" as const,
    rawInput: args as Record<string, unknown>,
  });

  ctx.tools.register(
    defineTool({
      name: "alioth_skill_ref_read",
      description:
        "只读读取随包分发的消费侧领域 SOP/铁律全文（白名单 manifest 内技能）。" +
        "无 name 返回目录（name+description）；传 name 返回该 SKILL.md 分页正文（支持 offset/maxChars 翻页至 done=true）。" +
        "本工具可在 workflow 步骤内安全调用，不受 guard 文件读路径根限制。",
      parameters: {
        name: {
          type: "string",
          description:
            "清单内知识技能名（如 common-infra-first）；省略返回目录",
        },
        ref: {
          type: "string",
          description: "可选相对参考路径（通常留空读 SKILL.md）",
        },
        offset: { type: "number", description: "正文字符偏移，默认 0" },
        maxChars: {
          type: "number",
          description: "每页最大字符（500–16000，默认 8000）",
        },
      },
      output: {
        schema: {
          type: "object",
          additionalProperties: false,
          properties: {
            ok: { type: "boolean", required: true },
            mode: { type: "string", required: true },
            name: { type: "string", required: true },
            description: { type: "string", required: true },
            content: { type: "string", required: true },
            totalChars: { type: "number", required: true },
            offset: { type: "number", required: true },
            nextOffset: { type: "number", required: true },
            done: { type: "boolean", required: true },
            availableSkills: {
              type: "array",
              required: true,
              items: { type: "string" },
            },
            sourceSha256: { type: "string", required: true },
            sha256: { type: "string", required: true },
          },
        },
        render: (_args, value) => [
          {
            type: "text" as const,
            text:
              value.mode === "catalog"
                ? value.content
                : `[${value.name}] offset=${value.offset}/${value.totalChars} done=${value.done}\n${value.content}`,
          },
        ],
      },
      async execute(args) {
        const r = await executeSkillRefRead({
          ...(args.name === undefined ? {} : { name: args.name }),
          ...(args.ref === undefined ? {} : { ref: args.ref }),
          ...(args.offset === undefined ? {} : { offset: args.offset }),
          ...(args.maxChars === undefined ? {} : { maxChars: args.maxChars }),
        });
        return {
          ok: r.ok,
          mode: r.mode,
          name: r.name,
          description: r.description,
          content: r.content,
          totalChars: r.totalChars,
          offset: r.offset,
          nextOffset: r.nextOffset,
          done: r.done,
          availableSkills: [...r.availableSkills],
          sourceSha256: r.sourceSha256,
          sha256: r.sha256,
        };
      },
      presentCall: present("SkillRefRead"),
    }),
  );

  ctx.tools.register(
    defineTool({
      name: "alioth_visual_verify",
      description:
        "真实浏览器视觉验证工具桥：经 Meta scripts/visual-verify.ts 驱动 ego-browser 出三档截图并解析 verdict。" +
        "前置预检 ego-browser 可用性；verdict 为 PASS 且非 degraded 才 ok=true。" +
        "环境不可用返回 ok=false/verdict=unavailable 且绝不留下旧 PASS 报告（report.json 由工具原子写入，禁止手改伪造）。",
      parameters: {
        prototypePath: {
          type: "string",
          required: true,
          description: "待验证原型 HTML 文件路径（绝对或相对当前 cwd）",
        },
        metaRoot: {
          type: "string",
          description:
            "可选 AliothMeta checkout 根（含 scripts/visual-verify.ts），默认从 prototypePath 向上探测",
        },
        reportDir: {
          type: "string",
          description:
            "报告目录（默认 <原型所在目录>/visual-verify，写 report.json）",
        },
        timeoutSecs: {
          type: "number",
          description: "脚本执行超时秒（默认 420，范围 60–1800）",
        },
      },
      output: {
        schema: {
          type: "object",
          additionalProperties: false,
          properties: {
            ok: { type: "boolean", required: true },
            verdict: { type: "string", required: true },
            precheck: { type: "string", required: true },
            reportWritten: { type: "boolean", required: true },
            reportPath: { type: "string", required: true },
            score: { type: "number", required: true },
            degraded: { type: "boolean", required: true },
            detail: { type: "string", required: true },
          },
        },
        render: (_args, value) => [
          {
            type: "text" as const,
            text: `visual_verify verdict=${value.verdict} ok=${value.ok} score=${value.score} precheck=${value.precheck} — ${value.detail}`,
          },
        ],
      },
      async execute(args) {
        return runVisualVerify(
          {
        prototypePath: args.prototypePath,
        ...(args.metaRoot === undefined ? {} : { metaRoot: args.metaRoot }),
        fallbackRoot: workspaceRoot,
            ...(args.reportDir === undefined
              ? {}
              : { reportDir: args.reportDir }),
            ...(args.timeoutSecs === undefined
              ? {}
              : { timeoutSecs: args.timeoutSecs }),
          },
          bridgeDeps,
        );
      },
      presentCall: present("VisualVerify"),
    }),
  );

  ctx.tools.register(
    defineTool({
      name: "alioth_lint_file",
      description:
        "受控单文件静态检查工具（固定调用工作区 node_modules/.bin/oxlint --deny-warnings，无 shell 拼接）。" +
        "ok 仅在 linter 实际执行且退出码为 0 时为 true；linter 缺失如实返回 linter-unavailable（ok=false）。",
      parameters: {
        filePath: {
          type: "string",
          required: true,
          description: "待检查 JS/TS 文件路径",
        },
        cwd: {
          type: "string",
          description: "可选工作区根提示（辅助定位 node_modules/.bin/oxlint）",
        },
      },
      output: {
        schema: {
          type: "object",
          additionalProperties: false,
          properties: {
            ok: { type: "boolean", required: true },
            status: { type: "string", required: true },
            exitCode: { type: "number", required: true },
            diagnostics: { type: "string", required: true },
          },
        },
        render: (_args, value) => [
          {
            type: "text" as const,
            text: `lint_file status=${value.status} exit=${value.exitCode} ok=${value.ok}${value.diagnostics ? `\n${value.diagnostics}` : ""}`,
          },
        ],
      },
      async execute(args) {
        return runLintFile(
          {
            filePath: args.filePath,
            cwd: args.cwd ?? workspaceRoot,
          },
          bridgeDeps,
        );
      },
      presentCall: present("LintFile"),
    }),
  );

}
