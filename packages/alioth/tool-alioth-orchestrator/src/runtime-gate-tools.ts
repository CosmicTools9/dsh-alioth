/**
 * Model-facing runtime verification & control tools plus the publish runtime gate.
 * Reuses `@dsh-alioth/verify-alioth` pure runtime contract (canonical/degraded mutex,
 * token fail-closed handling, runtime-control client) — zero rule duplication.
 */

import type { Context } from "@deepseek-ai/cordis";
import { defineTool } from "@deepseek-ai/dsh-tools";
import {
  buildRuntimeVerify,
  createRuntimeControl,
  writeRuntimeVerify,
  type RuntimeControlClient,
  type RuntimeControlConfig,
  type RuntimeFailureKind,
  type RuntimeProbe,
  type RuntimeVerdict,
  type RuntimeVerifyDoc,
} from "@dsh-alioth/verify-alioth";

export interface RuntimeControlToolOptions {
  readonly url?: string;
  readonly token?: string;
  readonly tokenFile?: string;
  readonly insecureTls?: boolean;
}

interface ControlDeps {
  readonly makeClient?: (config: RuntimeControlConfig) => RuntimeControlClient;
}

function buildClient(
  opts: RuntimeControlToolOptions,
  deps: ControlDeps,
): RuntimeControlClient | { error: string } {
  const url = opts.url?.trim() ?? "";
  if (!url) {
    return {
      error:
        "runtime-control URL 未配置（传 url 参数、config.runtimeControlUrl 或环境 ALIOTH_RUNTIME_CONTROL_URL）——诚实拒绝，不伪造控制面响应",
    };
  }
  const cfg: RuntimeControlConfig = {
    url,
    ...(opts.token ? { token: opts.token } : {}),
    ...(opts.tokenFile ? { tokenFile: opts.tokenFile } : {}),
    ...(opts.insecureTls !== undefined
      ? { insecureTls: opts.insecureTls }
      : {}),
    timeoutMs: 15_000,
  };
  return deps.makeClient ? deps.makeClient(cfg) : createRuntimeControl(cfg);
}

export interface ControlVerbResult {
  readonly ok: boolean;
  readonly outcome: string;
  readonly status: number;
  readonly detail: string;
  readonly bodyText: string;
}

export async function runRuntimeControlVerb(
  args: {
    readonly action: "list" | "start" | "status" | "logs" | "stop" | "routes";
    readonly key?: string;
    readonly tail?: number;
    readonly startBody?: {
      readonly ns: string;
      readonly label?: string;
      readonly image?: string;
    };
    readonly url?: string;
  },
  opts: RuntimeControlToolOptions = {},
  deps: ControlDeps = {},
): Promise<ControlVerbResult> {
  const client = buildClient(
    { ...opts, ...(args.url !== undefined ? { url: args.url } : {}) },
    deps,
  );
  if ("error" in client) {
    return {
      ok: false,
      outcome: "unavailable",
      status: 0,
      detail: client.error,
      bodyText: "",
    };
  }
  let res;
  switch (args.action) {
    case "list":
      res = await client.list();
      break;
    case "start": {
      if (!args.startBody?.ns) {
        return {
          ok: false,
          outcome: "unprocessable",
          status: 422,
          detail: "action=start 需要 startBody.ns（目标命名空间）",
          bodyText: "",
        };
      }
      res = await client.start(args.startBody);
      break;
    }
    case "status":
      if (!args.key) {
        return {
          ok: false,
          outcome: "unprocessable",
          status: 422,
          detail: "action=status 需要 key",
          bodyText: "",
        };
      }
      res = await client.status(args.key);
      break;
    case "logs":
      if (!args.key) {
        return {
          ok: false,
          outcome: "unprocessable",
          status: 422,
          detail: "action=logs 需要 key",
          bodyText: "",
        };
      }
      res = await client.logs(args.key, args.tail ?? 200);
      break;
    case "stop":
      if (!args.key) {
        return {
          ok: false,
          outcome: "unprocessable",
          status: 422,
          detail: "action=stop 需要 key",
          bodyText: "",
        };
      }
      res = await client.stop(args.key);
      break;
    case "routes":
      res = await client.routes();
      break;
  }
  const text = res.text || JSON.stringify(res.body ?? null);
  return {
    ok: res.outcome === "ok",
    outcome: res.outcome,
    status: res.status ?? 0,
    detail: res.detail.slice(0, 1500),
    bodyText: text.slice(0, 6000),
  };
}

type FetchProbe = (
  url: string,
  timeoutMs: number,
) => Promise<{ status: number }>;

const defaultFetchProbe: FetchProbe = async (url, timeoutMs) => {
  const r = await fetch(url, { signal: AbortSignal.timeout(timeoutMs) });
  return { status: r.status };
};

interface RuntimeVerifyDeps {
  readonly fetchProbe?: FetchProbe;
  readonly makeClient?: (config: RuntimeControlConfig) => RuntimeControlClient;
}

export interface RuntimeVerifyFlowResult {
  readonly ok: boolean;
  readonly verdict: string;
  readonly passed: boolean;
  readonly degraded: boolean;
  readonly reportPath: string;
  readonly failureKind: string;
  readonly failures: readonly string[];
  readonly probes: readonly {
    url: string;
    status: number;
    durationMs: number;
  }[];
}

function classifyControlFailure(outcome: string): {
  verdict: RuntimeVerdict;
  kind: RuntimeFailureKind;
} {
  if (
    outcome === "unavailable" ||
    outcome === "timeout" ||
    outcome === "error"
  ) {
    return {
      verdict: "environment_unreachable",
      kind: outcome === "error" ? "environment" : "environment",
    };
  }
  if (outcome === "unauthorized")
    return { verdict: "environment_unreachable", kind: "auth" };
  if (outcome === "capability")
    return { verdict: "environment_unreachable", kind: "capability" };
  return { verdict: "failed", kind: "artifact" };
}

export async function runRuntimeVerifyFlow(
  input: {
    readonly preProcRoot: string;
    readonly namespace: string;
    readonly app: string;
    readonly probeUrls: readonly string[];
    readonly containerKey?: string;
    readonly image?: string;
    readonly startBody?: {
      readonly ns: string;
      readonly label?: string;
      readonly image?: string;
    };
    readonly cleanup?: boolean;
    readonly timeoutMs?: number;
  },
  opts: RuntimeControlToolOptions = {},
  deps: RuntimeVerifyDeps = {},
): Promise<RuntimeVerifyFlowResult> {
  const timeoutMs = Math.min(30_000, Math.max(2_000, input.timeoutMs ?? 8_000));
  const startedAt = new Date().toISOString();
  const t0 = Date.now();
  const appDir = `${input.preProcRoot.replace(/\/+$/, "")}/${input.namespace}/Apps/${input.app}`;
  const failures: string[] = [];
  const probes: { url: string; status: number; durationMs: number }[] = [];
  const fetchProbe = deps.fetchProbe ?? defaultFetchProbe;
  const controlUrl = opts.url ?? "";

  let verdict: RuntimeVerdict = "ready";
  let failureKind: RuntimeFailureKind | null = null;
  let containerKey = input.containerKey ?? "";
  let cleanupRan = false;
  let cleanupOk: boolean | null = null;
  let cleanupDetail = "no container started by this run";
  let startedByUs = false;

  const clientWrap = buildClient(
    opts,
    deps.makeClient ? { makeClient: deps.makeClient } : {},
  );
  const client = "error" in clientWrap ? null : clientWrap;

  if (input.startBody !== undefined) {
    if (!client) {
      verdict = "environment_unreachable";
      failureKind = "environment";
      failures.push(
        input.startBody
          ? `容器启动跳过：${(clientWrap as { error: string }).error}`
          : "no control client",
      );
    } else {
      const s = await client.start(input.startBody);
      if (s.outcome !== "ok") {
        const cf = classifyControlFailure(s.outcome);
        verdict = cf.verdict;
        failureKind = cf.kind;
        failures.push(
          `runtime-control start outcome=${s.outcome}: ${s.detail.slice(0, 300)}`,
        );
      } else {
        startedByUs = true;
        const body = s.body as Record<string, unknown> | null;
        const keyCandidate =
          body?.["key"] ??
          body?.["id"] ??
          input.startBody.label ??
          input.startBody.ns;
        containerKey =
          typeof keyCandidate === "string" ? keyCandidate : input.startBody.ns;
      }
    }
  }

  if (verdict === "ready") {
    if (input.probeUrls.length === 0) {
      verdict = "environment_unreachable";
      failureKind = "environment";
      failures.push(
        "未提供 probeUrls（运行健康探针 URL），无真实探针不得判 ready",
      );
    } else {
      let httpResponses = 0;
      for (const url of input.probeUrls) {
        const p0 = Date.now();
        try {
          const r = await fetchProbe(url, timeoutMs);
          probes.push({ url, status: r.status, durationMs: Date.now() - p0 });
          httpResponses += 1;
          if (!(r.status >= 200 && r.status < 300)) {
            failures.push(`probe ${url} → HTTP ${r.status}`);
          }
        } catch (e) {
          probes.push({ url, status: 0, durationMs: Date.now() - p0 });
          failures.push(
            `probe ${url} 网络不可达：${e instanceof Error ? e.message : String(e)}`,
          );
        }
      }
      const allOk = probes.every((p) => p.status >= 200 && p.status < 300);
      if (!allOk) {
        verdict =
          httpResponses === 0 && !startedByUs
            ? "environment_unreachable"
            : "failed";
        failureKind = verdict === "failed" ? "artifact" : "environment";
      }
    }
  }

  if (startedByUs && client && input.cleanup !== false) {
    cleanupRan = true;
    const st = await client.stop(containerKey);
    cleanupOk = st.outcome === "ok";
    cleanupDetail = `${st.outcome}: ${st.detail.slice(0, 200)}`;
    if (!cleanupOk) {
      failures.push(`容器清理失败（未确认 down）：${cleanupDetail}`);
      if (verdict === "ready") {
        verdict = "failed";
        failureKind = "environment";
      }
    }
  }

  const rtProbes: RuntimeProbe[] = probes.map((p) => ({
    url: p.url,
    via: "host",
    status: p.status > 0 ? p.status : null,
    duration_ms: p.durationMs,
  }));
  const doc: RuntimeVerifyDoc = buildRuntimeVerify({
    namespace: input.namespace,
    app: input.app,
    verdict,
    container: containerKey,
    engine: input.startBody ? "runtime-control" : "host-probe",
    endpoint: input.probeUrls[0] ?? "",
    image: input.image ?? input.startBody?.image ?? null,
    probes: rtProbes,
    failures,
    cleanup: { ran: cleanupRan, ok: cleanupOk, detail: cleanupDetail },
    failure_kind: verdict === "ready" ? null : failureKind,
    duration_ms: Date.now() - t0,
    started_at: startedAt,
    ...(controlUrl ? { logs_cmd: `runtime-control logs ${containerKey}` } : {}),
  } as Parameters<typeof buildRuntimeVerify>[0]);

  const written = await writeRuntimeVerify(appDir, doc);
  return {
    ok: written.unlocksGate && verdict === "ready",
    verdict,
    passed: doc.passed,
    degraded: doc.degraded,
    reportPath: written.canonical ?? written.degraded ?? "",
    failureKind: doc.failure_kind ?? "",
    failures: doc.failures,
    probes: probes.map((p) => ({
      url: p.url,
      status: p.status,
      durationMs: p.durationMs,
    })),
  };
}

const controlToolOptionsFromConfig = (config: {
  runtimeControlUrl?: string | undefined;
  runtimeControlToken?: string | undefined;
  runtimeControlTokenFile?: string | undefined;
}): RuntimeControlToolOptions => ({
  ...( (config.runtimeControlUrl || process.env.ALIOTH_RUNTIME_CONTROL_URL)
    ? { url: (config.runtimeControlUrl || process.env.ALIOTH_RUNTIME_CONTROL_URL) as string }
    : {}),
  ...(config.runtimeControlToken ? { token: config.runtimeControlToken } : {}),
  ...(config.runtimeControlTokenFile
    ? { tokenFile: config.runtimeControlTokenFile }
    : {}),
});

export function registerRuntimeGateTools(
  ctx: Context,
  preProcRoot: string,
  config: {
    readonly runtimeControlUrl?: string;
    readonly runtimeControlToken?: string;
    readonly runtimeControlTokenFile?: string;
  },
): void {
  const defaultOpts = controlToolOptionsFromConfig(config);
  const present = (label: string) => (args: Record<string, unknown>) => ({
    card: "generic" as const,
    title: `${label} ${String(args.app ?? args.action ?? "")}`,
    kind: "other" as const,
    rawInput: args,
  });

  ctx.tools.register(
    defineTool({
      name: "alioth_runtime_control",
      description:
        "真实调用 Alioth 容器控制面（runtime-control：list/start/status/logs/stop/routes）。" +
        "未配置 URL 或 token 失败时诚实返回 ok=false，绝不伪造容器运行状态。token 绝不回显。",
      parameters: {
        action: {
          type: "string",
          enum: ["list", "start", "status", "logs", "stop", "routes"],
          required: true,
        },
        key: {
          type: "string",
          description: "容器 key（status/logs/stop 必填）",
        },
        tail: { type: "number", description: "logs 尾部行数（默认 200）" },
        startBody: {
          type: "object",
          description: "action=start 的启动参数（至少含 ns）",
          additionalProperties: true,
          properties: {
            ns: { type: "string" },
            label: { type: "string" },
            image: { type: "string" },
          },
        },
        url: {
          type: "string",
          description: "可选覆盖控制面 URL（默认读部署 config/env）",
        },
      },
      output: {
        schema: {
          type: "object",
          additionalProperties: false,
          properties: {
            ok: { type: "boolean", required: true },
            outcome: { type: "string", required: true },
            status: { type: "number", required: true },
            detail: { type: "string", required: true },
            bodyText: { type: "string", required: true },
          },
        },
        render: (_args, v) => [
          {
            type: "text" as const,
            text: `runtime-control ${v.outcome} (status=${v.status}): ${v.detail}\n${v.bodyText}`,
          },
        ],
      },
      async execute(args) {
        return runRuntimeControlVerb(
          {
            action: args.action as
              "list" | "start" | "status" | "logs" | "stop" | "routes",
            ...(args.key === undefined ? {} : { key: args.key }),
            ...(args.tail === undefined ? {} : { tail: args.tail }),
            ...(args.startBody === undefined
              ? {}
              : {
                  startBody: {
                    ns: String(
                      (args.startBody as Record<string, unknown>)["ns"] ?? "",
                    ),
                    ...((args.startBody as Record<string, unknown>)["label"] !==
                    undefined
                      ? {
                          label: String(
                            (args.startBody as Record<string, unknown>)[
                              "label"
                            ],
                          ),
                        }
                      : {}),
                    ...((args.startBody as Record<string, unknown>)["image"] !==
                    undefined
                      ? {
                          image: String(
                            (args.startBody as Record<string, unknown>)[
                              "image"
                            ],
                          ),
                        }
                      : {}),
                  },
                }),
            ...(args.url === undefined ? {} : { url: args.url }),
          },
          defaultOpts,
        );
      },
      presentCall: present("RuntimeControl"),
    }),
  );

  ctx.tools.register(
    defineTool({
      name: "alioth_runtime_verify",
      description:
        "执行真实运行期验证并落 canonical runtime-verify.json（只有所有 probeUrls 实测 2xx 才写 verdict=ready 并解除发布前置门）。" +
        "可选经 runtime-control 先 start 容器验证完再 stop 收尾；环境不可达写互斥的 .degraded.json 且 ok=false，绝不冒充 ready。",
      parameters: {
        namespace: { type: "string", required: true },
        app: {
          type: "string",
          required: true,
          description: "App code（对应 Pre-Proc/{ns}/Apps/{app}）",
        },
        probeUrls: {
          type: "array",
          required: true,
          items: { type: "string" },
          description: "健康/页面探针 URL（至少一个且全部 2xx 才 ready）",
        },
        containerKey: { type: "string" },
        image: { type: "string" },
        startBody: {
          type: "object",
          additionalProperties: true,
          properties: {
            ns: { type: "string" },
            label: { type: "string" },
            image: { type: "string" },
          },
          description:
            "可选：先经 runtime-control 启动容器（必须配置控制面 URL），验证后自动 stop 清理",
        },
        cleanup: {
          type: "boolean",
          description: "start 后是否执行 stop 收尾（默认 true）",
        },
        timeoutMs: {
          type: "number",
          description: "单探针超时毫秒（默认 8000，2000–30000）",
        },
      },
      output: {
        schema: {
          type: "object",
          additionalProperties: false,
          properties: {
            ok: { type: "boolean", required: true },
            verdict: { type: "string", required: true },
            passed: { type: "boolean", required: true },
            degraded: { type: "boolean", required: true },
            reportPath: { type: "string", required: true },
            failureKind: { type: "string", required: true },
            failures: {
              type: "array",
              required: true,
              items: { type: "string" },
            },
            probeCount: { type: "number", required: true },
          },
        },
        render: (_args, v) => [
          {
            type: "text" as const,
            text: `runtime-verify verdict=${v.verdict} ok=${v.ok} degraded=${v.degraded} probes=${v.probeCount} report=${v.reportPath}${v.failures.length ? "\n" + v.failures.join("\n") : ""}`,
          },
        ],
      },
      async execute(args) {
        const startBodyRaw = args.startBody as
          Record<string, unknown> | undefined;
        const r = await runRuntimeVerifyFlow(
          {
            preProcRoot,
            namespace: args.namespace,
            app: args.app,
            probeUrls: Array.isArray(args.probeUrls)
              ? args.probeUrls.map(String)
              : [],
            ...(args.containerKey === undefined
              ? {}
              : { containerKey: args.containerKey }),
            ...(args.image === undefined ? {} : { image: args.image }),
            ...(startBodyRaw === undefined
              ? {}
              : {
                  startBody: {
                    ns: String(startBodyRaw["ns"] ?? ""),
                    ...(startBodyRaw["label"] !== undefined
                      ? { label: String(startBodyRaw["label"]) }
                      : {}),
                    ...(startBodyRaw["image"] !== undefined
                      ? { image: String(startBodyRaw["image"]) }
                      : {}),
                  },
                }),
            ...(args.cleanup === undefined ? {} : { cleanup: args.cleanup }),
            ...(args.timeoutMs === undefined
              ? {}
              : { timeoutMs: args.timeoutMs }),
          },
          defaultOpts,
        );
        return {
          ok: r.ok,
          verdict: r.verdict,
          passed: r.passed,
          degraded: r.degraded,
          reportPath: r.reportPath,
          failureKind: r.failureKind,
          failures: [...r.failures],
          probeCount: r.probes.length,
        };
      },
      presentCall: present("RuntimeVerify"),
    }),
  );
}

