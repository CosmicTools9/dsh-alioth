import { execFileSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import type { Context } from "@deepseek-ai/cordis";
import { afterEach, describe, expect, it } from "vitest";
import {
  APP_AGENT_ALLOWED_PIPELINE_TOOLS,
  APP_AGENT_EXCLUDED_PIPELINE_TOOLS,
  registerAppAgentTools,
  resolveBridgeWorkspace,
} from "../src/app-agent-tools.ts";
import { resolveVerifyBridgeBinary } from "../src/verify-bridge.ts";

const dirs: string[] = [];
function tmp(): string {
  const d = mkdtempSync(path.join(tmpdir(), "app-agent-tools-"));
  dirs.push(d);
  return d;
}

const ENV_KEYS = [
  "APPAGENT_VERIFY_BRIDGE_ROOT",
  "ALIOTH_META_ROOT",
  "ALIOTH_DATA_ROOT",
  "ALIOTH_VERIFY_BRIDGE_BIN",
  "APPAGENT_VERIFY_BRIDGE_BIN",
] as const;
const savedEnv = new Map<string, string | undefined>(
  ENV_KEYS.map((key) => [key, process.env[key]]),
);

afterEach(() => {
  for (const key of ENV_KEYS) {
    const value = savedEnv.get(key);
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});

interface FakeTool {
  name: string;
  execute: (
    args: Record<string, unknown>,
    exec?: unknown,
  ) => Promise<Record<string, unknown>>;
}

function captureTools(): { ctx: Context; tools: Map<string, FakeTool> } {
  const tools = new Map<string, FakeTool>();
  const ctx = {
    tools: {
      register: (definition: FakeTool) => {
        tools.set(definition.name, definition);
      },
    },
  } as unknown as Context;
  return { ctx, tools };
}

interface StubCapture {
  readonly bin: string;
  readonly captureFile: string;
  read(): {
    argv: string[];
    params?: unknown;
    steps?: Array<{ tool: string; params?: Record<string, unknown> }>;
    scriptExists?: boolean;
    rootExists?: boolean;
  };
}

function makeStub(dir: string, payload: Record<string, unknown>): StubCapture {
  mkdirSync(dir, { recursive: true });
  const bin = path.join(dir, "stub-bridge.cjs");
  const captureFile = path.join(dir, "capture.json");
  const script = `#!/usr/bin/env node
const fs = require("fs");
const path = require("path");
const argv = process.argv.slice(2);
const opt = (flag) => {
  const i = argv.indexOf(flag);
  return i === -1 ? undefined : argv[i + 1];
};
const rec = { argv };
if (opt("--params-file")) rec.params = JSON.parse(fs.readFileSync(opt("--params-file"), "utf8"));
if (opt("--steps-file")) {
  const steps = JSON.parse(fs.readFileSync(opt("--steps-file"), "utf8"));
  rec.steps = steps;
  const root = opt("--root");
  rec.rootExists = fs.existsSync(root);
  const first = steps[0];
  if (first && first.params && typeof first.params.script === "string") {
    rec.scriptExists = fs.existsSync(path.join(root, first.params.script));
  }
}
fs.writeFileSync(${JSON.stringify(captureFile)}, JSON.stringify(rec));
process.stdout.write(${JSON.stringify(JSON.stringify(payload))});
`;
  writeFileSync(bin, script, "utf8");
  chmodSync(bin, 0o755);
  return {
    bin,
    captureFile,
    read: () => JSON.parse(readFileSync(captureFile, "utf8")),
  };
}

function registerWith(bin: string, metaRoot: string): Map<string, FakeTool> {
  const { ctx, tools } = captureTools();
  registerAppAgentTools(ctx, {
    verifyBridgeBin: bin,
    verifyMetaRoot: metaRoot,
  });
  return tools;
}

describe("resolveBridgeWorkspace", () => {
  it("seeds Pre-Proc and minimal Cargo.toml for isolated workspaces without overwriting existing files", () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const ws = tmp();
    const cargo = path.join(ws, "Gateway", "backend", "Cargo.toml");
    mkdirSync(path.dirname(cargo), { recursive: true });
    writeFileSync(cargo, "# user content\n", "utf8");

    expect(resolveBridgeWorkspace(ws)).toBe(ws);
    expect(existsSync(path.join(ws, "Pre-Proc"))).toBe(true);
    expect(readFileSync(cargo, "utf8")).toBe("# user content\n");

    const fresh = tmp();
    expect(resolveBridgeWorkspace(fresh)).toBe(fresh);
    expect(existsSync(path.join(fresh, "Pre-Proc"))).toBe(true);
    expect(
      readFileSync(
        path.join(fresh, "Gateway", "backend", "Cargo.toml"),
        "utf8",
      ),
    ).toContain("[workspace]");
  });

  it("respects priority: explicit → APPAGENT_VERIFY_BRIDGE_ROOT → ALIOTH_META_ROOT → ALIOTH_DATA_ROOT", () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const explicit = tmp();
    const envRoot = tmp();
    const metaRoot = tmp();
    mkdirSync(path.join(metaRoot, "Meta", "backend"), { recursive: true });
    const dataRoot = tmp();

    process.env.ALIOTH_DATA_ROOT = dataRoot;
    expect(resolveBridgeWorkspace()).toBe(
      path.join(dataRoot, "dsh-bridge-workspace"),
    );

    process.env.ALIOTH_META_ROOT = metaRoot;
    expect(resolveBridgeWorkspace()).toBe(metaRoot);
    // Real Meta checkout: helper must not create bridge skeleton inside it.
    expect(existsSync(path.join(metaRoot, "Pre-Proc"))).toBe(false);

    process.env.APPAGENT_VERIFY_BRIDGE_ROOT = envRoot;
    expect(resolveBridgeWorkspace()).toBe(envRoot);

    expect(resolveBridgeWorkspace(explicit)).toBe(explicit);
  });
});

describe("resolveVerifyBridgeBinary env compatibility", () => {
  it("accepts both ALIOTH_VERIFY_BRIDGE_BIN and APPAGENT_VERIFY_BRIDGE_BIN", () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const dir = tmp();

    process.env.APPAGENT_VERIFY_BRIDGE_BIN = "/opt/alioth-bridge/app_agent_verify_bridge";
    expect(resolveVerifyBridgeBinary(dir)).toBe("/opt/alioth-bridge/app_agent_verify_bridge");

    process.env.ALIOTH_VERIFY_BRIDGE_BIN = "/legacy/bridge";
    expect(resolveVerifyBridgeBinary(dir)).toBe("/legacy/bridge");

    expect(resolveVerifyBridgeBinary(dir, "/explicit/bridge")).toBe("/explicit/bridge");
  });
});

describe("registerAppAgentTools", () => {
  it("registers exactly the three app-agent bridge tools and keeps the exclusion list out of the whitelist", () => {
    const { ctx, tools } = captureTools();
    registerAppAgentTools(ctx);
    expect([...tools.keys()].sort()).toEqual([
      "alioth_app_agent_tool",
      "alioth_debug_trace",
      "alioth_openspec_status",
    ]);
    for (const excluded of [
      "publish",
      "rollback",
      "exec_sql",
      "ask_user",
    ]) {
      expect(APP_AGENT_EXCLUDED_PIPELINE_TOOLS).toContain(excluded);
      expect(APP_AGENT_ALLOWED_PIPELINE_TOOLS.has(excluded)).toBe(false);
    }
    expect(APP_AGENT_ALLOWED_PIPELINE_TOOLS.has("refresh_manifest")).toBe(true);
    for (const allowed of [
      "build_module",
      "build_block",
      "transfer_ontology",
      "adjudicate_coordinates",
      "verify_config",
      "verify_extensions",
      "closure_audit",
      "patch_assets",
      "record_mapping_verdict",
      "draft_requirements",
      "extract_prd_requirements",
      "lookup_model_registry",
      "schema_introspect",
      "exchange_ontology",
      "decide_design_direction",
      "request_model_change",
    ]) {
      expect(APP_AGENT_ALLOWED_PIPELINE_TOOLS.has(allowed)).toBe(true);
    }
  });

  it("degrades honestly when the bridge binary is missing (no fabricated success)", async () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const ws = tmp();
    const missing = path.join(ws, "no-such-bridge");
    const tools = registerWith(missing, ws);

    const list = await tools.get("alioth_app_agent_tool")!.execute({
      action: "list",
      metaRoot: ws,
    });
    expect(list.ok).toBe(false);
    expect(list.degraded).toBe(true);

    const openspec = await tools.get("alioth_openspec_status")!.execute({
      rootDir: ws,
      metaRoot: ws,
    });
    expect(openspec.ok).toBe(false);
    expect(openspec.degraded).toBe(true);

    const debug = await tools.get("alioth_debug_trace")!.execute({
      code: "console.log(1)",
      steps: [{ tool: "debug_eval", params: { expression: "1+1" } }],
      metaRoot: ws,
    });
    expect(debug.ok).toBe(false);
    expect(debug.degraded).toBe(true);
  });

  it("rejects non-whitelisted tools without invoking the bridge", async () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const dir = tmp();
    const stub = makeStub(dir, {
      tool: "pipeline",
      success: true,
      data: {},
      error: null,
    });
    const tools = registerWith(stub.bin, dir);

    for (const rejected of ["exec_sql", "publish", "rollback", "ask_user"]) {
      const out = await tools.get("alioth_app_agent_tool")!.execute({
        action: "call",
        tool: rejected,
        params: {},
        metaRoot: dir,
      });
      expect(out.ok).toBe(false);
      expect(out.status).toBe("rejected");
      expect(String(out.summary)).toContain(rejected);
    }
    expect(existsSync(stub.captureFile)).toBe(false);
  });

  it("calls whitelisted pipeline tools with a temp params file and cleans it up", async () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const dir = tmp();
    const stub = makeStub(dir, {
      tool: "pipeline",
      success: true,
      data: { ok: true, status: "built" },
      error: null,
    });
    const tools = registerWith(stub.bin, dir);

    const out = await tools.get("alioth_app_agent_tool")!.execute({
      action: "call",
      tool: "build_module",
      params: { goal: "订单列表" },
      metaRoot: dir,
    });
    expect(out.ok).toBe(true);
    expect(out.success).toBe(true);
    expect(out.degraded).toBe(false);

    const captured = stub.read();
    const opt = (flag: string) =>
      captured.argv[captured.argv.indexOf(flag) + 1];
    expect(opt("--tool")).toBe("pipeline");
    expect(opt("--root")).toBe(dir);
    expect(opt("--target-tool")).toBe("build_module");
    expect(opt("--namespace")).toBe("Default");
    expect(opt("--app")).toBe("app");
    expect(captured.params).toEqual({ goal: "订单列表" });
    expect(existsSync(opt("--params-file")!)).toBe(false);
  });

  it("lists and describes pipeline catalog entries through pipeline_catalog", async () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const dir = tmp();
    const stub = makeStub(dir, {
      tool: "pipeline_catalog",
      success: true,
      data: {
        tools: [{ name: "build_module", description: "x", input_schema: {} }],
      },
      error: null,
    });
    const tools = registerWith(stub.bin, dir);

    const list = await tools.get("alioth_app_agent_tool")!.execute({
      action: "list",
      metaRoot: dir,
    });
    expect(list.ok).toBe(true);
    const listed = stub.read();
    expect(listed.argv).toContain("pipeline_catalog");
    expect(listed.argv).not.toContain("--target-tool");

    const describe = await tools.get("alioth_app_agent_tool")!.execute({
      action: "describe",
      tool: "build_module",
      metaRoot: dir,
    });
    expect(describe.ok).toBe(true);
    const described = stub.read();
    expect(described.argv[described.argv.indexOf("--target-tool") + 1]).toBe(
      "build_module",
    );
  });

  it("fails closed when openspec validation is INVALID and accepts a clean validation", async () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const dir = tmp();

    const invalidStub = makeStub(path.join(dir, "invalid"), {
      tool: "openspec_status",
      success: true,
      data: { validation: "INVALID: change spec malformed" },
      error: null,
    });
    let tools = registerWith(invalidStub.bin, dir);
    const bad = await tools.get("alioth_openspec_status")!.execute({
      rootDir: dir,
      metaRoot: dir,
    });
    expect(bad.success).toBe(true);
    expect(bad.ok).toBe(false);
    expect(String(bad.summary)).toContain("INVALID");
    expect((bad.raw as Record<string, unknown>).validation).toBe(
      "INVALID: change spec malformed",
    );
    expect(invalidStub.read().params).toEqual({ validate: true });
    expect(
      invalidStub.read().argv[invalidStub.read().argv.indexOf("--root") + 1],
    ).toBe(dir);

    const okDir = tmp();
    const okStub = makeStub(path.join(dir, "ok"), {
      tool: "openspec_status",
      success: true,
      data: { validation: "valid: 2 changes" },
      error: null,
    });
    tools = registerWith(okStub.bin, okDir);
    const good = await tools.get("alioth_openspec_status")!.execute({
      rootDir: okDir,
      validate: false,
      metaRoot: okDir,
    });
    expect(good.ok).toBe(true);
    expect(okStub.read().params).toEqual({ validate: false });
  });

  it("builds the debug session with auto debug_start/debug_stop and removes the temp script", async () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const dir = tmp();
    const stub = makeStub(dir, {
      tool: "debug_session",
      success: true,
      data: {
        steps: [
          { tool: "debug_start", success: true, data: {} },
          { tool: "debug_breakpoint", success: true, data: {} },
          { tool: "debug_eval", success: true, data: { value: 2 } },
          { tool: "debug_stop", success: true, data: {} },
        ],
        cleaned_up: true,
      },
      error: null,
    });
    const tools = registerWith(stub.bin, dir);

    const out = await tools.get("alioth_debug_trace")!.execute({
      code: "const x = 1 + 1;\nconsole.log(x);\n",
      steps: [
        { tool: "debug_breakpoint", params: { file: "x.mjs", line: 2 } },
        {
          tool: "debug_eval",
          params: { session: "$SESSION", expression: "x" },
        },
      ],
      metaRoot: dir,
    });
    expect(out.ok).toBe(true);
    expect(out.degraded).toBe(false);

    const captured = stub.read();
    const steps = captured.steps!;
    expect(steps[0]!.tool).toBe("debug_start");
    expect(steps[0]!.params?.runtime).toBe("node");
    expect(String(steps[0]!.params?.script)).toMatch(
      /^Pre-Proc\/Default\/\.debug\/.+\.mjs$/,
    );
    expect(steps[steps.length - 1]!.tool).toBe("debug_stop");
    expect(steps.map((s) => s.tool)).toEqual([
      "debug_start",
      "debug_breakpoint",
      "debug_eval",
      "debug_stop",
    ]);
    expect(captured.scriptExists).toBe(true);
    // Script file is removed after the bridge call; returned JSON evidence stays.
    expect(existsSync(path.join(dir, String(steps[0]!.params?.script)))).toBe(
      false,
    );
  });

  it("marks debug trace failed when cleanup or a step fails and rejects unknown step tools", async () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const dir = tmp();
    const stub = makeStub(dir, {
      tool: "debug_session",
      success: true,
      data: {
        steps: [
          { tool: "debug_start", success: true, data: {} },
          {
            tool: "debug_breakpoint",
            success: false,
            error: "breakpoint failed",
          },
        ],
        cleaned_up: false,
      },
      error: null,
    });
    const tools = registerWith(stub.bin, dir);

    const dirty = await tools.get("alioth_debug_trace")!.execute({
      code: "console.log(1)",
      steps: [{ tool: "debug_breakpoint", params: {} }],
      metaRoot: dir,
    });
    expect(dirty.ok).toBe(false);
    expect(String(dirty.summary)).toContain("debug_breakpoint");

    rmSync(stub.captureFile, { force: true });
    const badStep = await tools.get("alioth_debug_trace")!.execute({
      code: "console.log(1)",
      steps: [{ tool: "shell_exec", params: {} }],
      metaRoot: dir,
    });
    expect(badStep.ok).toBe(false);
    expect(badStep.status).toBe("bad_request");
    expect(existsSync(stub.captureFile)).toBe(false);
  });

  it("scopes debug scripts under namespace, rejects namespace traversal and out-of-root metaRoot without touching bridge", async () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const workspaceRoot = tmp();
    const outsideRoot = tmp();
    const stub = makeStub(workspaceRoot, {
      tool: "debug_session",
      success: true,
      data: { steps: [{ tool: "debug_start", success: true, data: {} }], cleaned_up: true },
      error: null,
    });
    const { ctx, tools } = captureTools();
    registerAppAgentTools(ctx, {
      verifyBridgeBin: stub.bin,
      verifyMetaRoot: workspaceRoot,
      workspaceRoot,
    });

    const nsOut = await tools.get("alioth_debug_trace")!.execute({
      code: "console.log(1)",
      steps: [],
      namespace: "../../Outside",
      metaRoot: workspaceRoot,
    });
    expect(nsOut.ok).toBe(false);
    expect(nsOut.status).toBe("bad_request");
    expect(existsSync(path.join(workspaceRoot, "Pre-Proc", "Outside"))).toBe(false);

    const metaOut = await tools.get("alioth_debug_trace")!.execute({
      code: "console.log(1)",
      steps: [],
      metaRoot: outsideRoot,
    });
    expect(metaOut.ok).toBe(false);
    expect(metaOut.status).toBe("bad_request");
    expect(metaOut.summary).toContain("metaRoot");
    expect(existsSync(stub.captureFile)).toBe(false);
    expect(existsSync(path.join(outsideRoot, "Pre-Proc", ".debug"))).toBe(false);

    const okCustom = await tools.get("alioth_debug_trace")!.execute({
      code: "console.log(1)",
      steps: [],
      namespace: "CustomNs",
      metaRoot: workspaceRoot,
    });
    expect(okCustom.ok).toBe(true);
    const captured = stub.read();
    expect(String(captured.steps?.[0]?.params?.script)).toMatch(
      /^Pre-Proc\/CustomNs\/\.debug\/.+\.mjs$/,
    );
    expect(captured.argv).toContain("CustomNs");
    expect(captured.argv).toContain("--namespace");
  });
});

// ── real bridge integration (runs only when the binary supports new subcommands) ──

function probeRealBridge(): string | null {
  const metaRoot = process.env.ALIOTH_META_ROOT?.trim();
  const candidates = [
    process.env.ALIOTH_VERIFY_BRIDGE_BIN,
    metaRoot ? path.join(metaRoot, "Meta", "backend", "target", "release", "app_agent_verify_bridge") : undefined,
    metaRoot ? path.join(metaRoot, "Meta", "backend", "target", "debug", "app_agent_verify_bridge") : undefined,
  ].filter(
    (value): value is string => typeof value === "string" && value.length > 0,
  );
  for (const bin of candidates) {
    if (!existsSync(bin)) continue;
    try {
      const help = execFileSync(bin, ["--help"], {
        encoding: "utf8",
        timeout: 5000,
        stdio: ["ignore", "pipe", "pipe"],
      });
      if (help.includes("pipeline_catalog") && help.includes("--target-tool")) {
        return bin;
      }
    } catch {
      // Old binary / unreadable help — try next candidate.
    }
  }
  return null;
}

const realBridgeBin = probeRealBridge();

describe("real app_agent_verify_bridge integration", () => {
  it.runIf(realBridgeBin !== null)(
    "lists and describes pipeline tools via pipeline_catalog",
    async () => {
      const dir = tmp();
      const { ctx, tools } = captureTools();
      registerAppAgentTools(ctx, {
        verifyBridgeBin: realBridgeBin!,
        verifyMetaRoot: dir,
      });

      const list = await tools.get("alioth_app_agent_tool")!.execute({
        action: "list",
        metaRoot: dir,
      });
      expect(list.ok).toBe(true);
      expect(list.degraded).toBe(false);
      const raw = list.raw as {
        tools?: Array<{
          name: string;
          description: string;
          input_schema: unknown;
        }>;
      };
      expect(Array.isArray(raw.tools)).toBe(true);
      const names = (raw.tools ?? []).map((entry) => entry.name);
      expect(names).toContain("build_module");
      for (const excluded of [
        "publish",
        "rollback",
        "exec_sql",
        "ask_user",
      ]) {
        expect(names).not.toContain(excluded);
      }
      expect(names).toContain("refresh_manifest");
      const entry = raw.tools?.find((t) => t.name === "build_module");
      expect(entry?.description.length).toBeGreaterThan(0);
      expect(entry?.input_schema).toBeTruthy();

      const describe = await tools.get("alioth_app_agent_tool")!.execute({
        action: "describe",
        tool: "build_module",
        metaRoot: dir,
      });
      expect(describe.ok).toBe(true);
      const describedRaw = describe.raw as { tools?: Array<{ name: string }> };
      expect(describedRaw.tools?.map((t) => t.name)).toContain("build_module");
    },
  );
});

describe("bridge artifact landing workspace convergence", () => {
  it("resolveBridgeWorkspace prefers defaultWorkspaceRoot over env overrides, and explicit arg over defaultWorkspaceRoot", () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const explicit = tmp();
    const defaultRoot = tmp();
    const envRoot = tmp();
    process.env.APPAGENT_VERIFY_BRIDGE_ROOT = envRoot;
    process.env.ALIOTH_META_ROOT = envRoot;

    expect(resolveBridgeWorkspace(undefined, defaultRoot)).toBe(defaultRoot);
    expect(resolveBridgeWorkspace(explicit, defaultRoot)).toBe(explicit);
  });

  it("passes options.workspaceRoot (dsh Pre-Proc parent) to bridge --root even when verifyMetaRoot and APPAGENT_VERIFY_BRIDGE_ROOT point elsewhere", async () => {
    for (const key of ENV_KEYS) delete process.env[key];
    const dshWs = tmp();
    const metaDir = tmp();
    mkdirSync(path.join(metaDir, "Meta", "backend"), { recursive: true });
    const envBridgeRoot = tmp();
    process.env.APPAGENT_VERIFY_BRIDGE_ROOT = envBridgeRoot;

    const binDir = tmp();
    const argvLog = path.join(binDir, "argv.jsonl");
    const fakeBin = path.join(binDir, "fake-bridge.mjs");
    writeFileSync(
      fakeBin,
      `#!/usr/bin/env node
import { appendFileSync } from "node:fs";
appendFileSync(${JSON.stringify(argvLog)}, JSON.stringify(process.argv.slice(2)) + "\\n");
process.stdout.write(JSON.stringify({ tool: "pipeline", success: true, data: { cleaned_up: true } }));
`,
      "utf8",
    );
    chmodSync(fakeBin, 0o755);

    const { ctx, tools } = captureTools();
    registerAppAgentTools(ctx, {
      verifyBridgeBin: fakeBin,
      verifyMetaRoot: metaDir,
      workspaceRoot: dshWs,
    });

    const list = await tools.get("alioth_app_agent_tool")!.execute({
      action: "list",
    });
    expect(list.ok).toBe(true);

    const debug = await tools
      .get("alioth_debug_trace")!
      .execute({ code: "console.log(1)", steps: [{ tool: "debug_eval", params: { expression: "1" } }] });
    expect(debug.ok).toBe(true);

    const openspec = await tools.get("alioth_openspec_status")!.execute({});
    expect(openspec.ok).toBe(true);

    const recorded = readFileSync(argvLog, "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as string[]);
    expect(recorded.length).toBe(3);
    for (const args of recorded) {
      const rootIdx = args.indexOf("--root");
      expect(rootIdx).toBeGreaterThanOrEqual(0);
      expect(args[rootIdx + 1]).toBe(path.resolve(dshWs));
    }
    expect(existsSync(path.join(metaDir, "Pre-Proc"))).toBe(false);
    expect(existsSync(path.join(envBridgeRoot, "Pre-Proc"))).toBe(false);

    const explicitDir = tmp();
    await tools.get("alioth_app_agent_tool")!.execute({
      action: "list",
      metaRoot: explicitDir,
    });
    const lastArgs = JSON.parse(readFileSync(argvLog, "utf8").trim().split("\n").pop()!) as string[];
    expect(lastArgs[lastArgs.indexOf("--root") + 1]).toBe(path.resolve(explicitDir));
  });
});
