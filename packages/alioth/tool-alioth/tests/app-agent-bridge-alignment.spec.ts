import { chmod, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import type { Context } from "@deepseek-ai/cordis";
import {
  executeLocalLoadSkill,
  registerAppAgentTools,
} from "../src/app-agent-tools.ts";
import { runVerifyBridge } from "../src/verify-bridge.ts";

interface ToolDefLike {
  name: string;
  execute: (
    args: Record<string, unknown>,
    exec?: unknown,
  ) => Promise<Record<string, unknown>>;
}

const cleanups: Array<() => Promise<void>> = [];
afterAll(async () => {
  for (const fn of cleanups) await fn();
});

async function writeBridgeStub(source: string): Promise<string> {
  const dir = await mkdtemp(path.join(os.tmpdir(), "bridge-align-stub-"));
  cleanups.push(() => rm(dir, { recursive: true, force: true }));
  const file = path.join(dir, "bridge.mjs");
  await writeFile(file, `#!/usr/bin/env node\n${source}\n`, "utf8");
  await chmod(file, 0o755);
  return file;
}

function captureTools(
  options: Parameters<typeof registerAppAgentTools>[1] = {},
): Map<string, ToolDefLike> {
  const map = new Map<string, ToolDefLike>();
  const fakeCtx = {
    tools: {
      register: (def: ToolDefLike) => {
        map.set(def.name, def);
        return () => {};
      },
    },
  } as unknown as Context;
  registerAppAgentTools(fakeCtx, options);
  return map;
}

describe("AppAgent bridge alignment additions", () => {
  it("load_skill answers from integrity-checked local knowledge pack without invoking bridge binary", async () => {
    const cat = await executeLocalLoadSkill({});
    expect(cat.ok).toBe(true);
    expect(cat.status).toBe("catalog");
    expect(cat.raw.available_skills).toEqual(
      expect.arrayContaining(["common-infra-first"]),
    );

    const doc = await executeLocalLoadSkill({
      name: "common-infra-first",
      offset: 0,
      max_chars: 800,
    });
    expect(doc.ok).toBe(true);
    expect(typeof doc.raw.content).toBe("string");
    expect(String(doc.raw.content).length).toBeGreaterThan(0);

    const unknown = await executeLocalLoadSkill({ name: "../../etc/passwd" });
    expect(unknown.ok).toBe(false);

    // Through the model-facing tool with a nonexistent bridge binary: still succeeds locally.
    const tools = captureTools({
      verifyBridgeBin: "/nonexistent/bridge-binary",
    });
    const res = await tools
      .get("alioth_app_agent_tool")!
      .execute({ action: "call", tool: "load_skill", params: {} });
    expect(res.ok).toBe(true);
    expect(String((res.raw as Record<string, unknown>).content)).toContain(
      "alioth-",
    );
  });

  it("decide_design_direction unattended strips model user_message_id and passes --unattended", async () => {
    const stub = await writeBridgeStub(`
import fs from 'node:fs'
const argv = process.argv.slice(2)
const pf = argv[argv.indexOf('--params-file') + 1]
const params = JSON.parse(fs.readFileSync(pf, 'utf8'))
process.stdout.write(JSON.stringify({ tool: 'pipeline', success: true, data: { echoedArgv: argv, params }, error: null }))
`);
    const tools = captureTools({ verifyBridgeBin: stub, databaseUrl: "" });
    const res = await tools.get("alioth_app_agent_tool")!.execute({
      action: "call",
      tool: "decide_design_direction",
      params: {
        user_message_id: 999999,
        interaction_mode: "human_in_loop",
        direction_id: "direction-a",
      },
      interactionMode: "unattended",
    });
    expect(res.ok).toBe(true);
    const raw = res.raw as {
      echoedArgv: string[];
      params: Record<string, unknown>;
    };
    expect(raw.echoedArgv).toContain("--unattended");
    expect(raw.echoedArgv).not.toContain("--user-message-id");
    expect(raw.params.user_message_id).toBeUndefined();
    expect(raw.params.interaction_mode).toBeUndefined();
    expect(raw.params.direction_id).toBe("direction-a");
  });

  it("decide_design_direction human_in_loop refuses without real session user message and binds real seq when present", async () => {
    const stub = await writeBridgeStub(`
import fs from 'node:fs'
const argv = process.argv.slice(2)
const pf = argv[argv.indexOf('--params-file') + 1]
const params = JSON.parse(fs.readFileSync(pf, 'utf8'))
process.stdout.write(JSON.stringify({ tool: 'pipeline', success: true, data: { echoedArgv: argv, params }, error: null }))
`);
    const tools = captureTools({ verifyBridgeBin: stub, databaseUrl: "" });
    const def = tools.get("alioth_app_agent_tool")!;
    const noSession = await def.execute({
      action: "call",
      tool: "decide_design_direction",
      params: { direction_id: "direction-a", user_message_id: 12345 },
    });
    expect(noSession.ok).toBe(false);
    expect(noSession.status).toBe("rejected");

    const withSession = await def.execute(
      {
        action: "call",
        tool: "decide_design_direction",
        params: { direction_id: "direction-a", user_message_id: 999999 },
      },
      {
        agent: {
          session: {
            readEvents: async () => [
              { type: "user/message", seq: 41 },
              { type: "assistant/message", seq: 42 },
              { type: "user/message", seq: 77 },
            ],
          },
        },
      },
    );
    expect(withSession.ok).toBe(true);
    const raw = withSession.raw as {
      echoedArgv: string[];
      params: Record<string, unknown>;
    };
    const idx = raw.echoedArgv.indexOf("--user-message-id");
    expect(idx).toBeGreaterThanOrEqual(0);
    expect(raw.echoedArgv[idx + 1]).toBe("77");
    expect(raw.echoedArgv).not.toContain("--unattended");
    expect(raw.params.user_message_id).toBeUndefined();
  });

  it("runVerifyBridge forwards databaseUrl/userMessageId and redacts DSN password on failure", async () => {
    const okStub = await writeBridgeStub(`
process.stdout.write(JSON.stringify({ tool: 'verify_artifacts', success: true, data: { echoed: process.argv.slice(2), violation_count: 0, failure_count: 0 }, error: null }))
`);
    const dsn = "postgres://bridge_user:TopSecretPw123@127.0.0.1:5432/db";
    const res = await runVerifyBridge(
      "/tmp",
      {
        tool: "verify_artifacts",
        namespace: "Demo",
        app: "app",
        databaseUrl: dsn,
        userMessageId: 88,
      },
      { binPath: okStub },
    );
    expect(res.ok).toBe(true);
    const echoed = res.data.echoed as string[];
    expect(echoed[echoed.indexOf("--database-url") + 1]).toBe(dsn);
    expect(echoed[echoed.indexOf("--user-message-id") + 1]).toBe("88");

    const failStub = await writeBridgeStub(`
process.stderr.write('connection failed at postgres://bridge_user:TopSecretPw123@127.0.0.1:5432/db password=TopSecretPw123\\n')
process.exit(1)
`);
    let caught = "";
    try {
      await runVerifyBridge(
        "/tmp",
        { tool: "verify_artifacts", namespace: "Demo", app: "app" },
        { binPath: failStub, databaseUrl: dsn },
      );
    } catch (err) {
      caught = (err as Error).message;
    }
    expect(caught).not.toBe("");
    expect(caught).not.toContain("TopSecretPw123");
  });
});
