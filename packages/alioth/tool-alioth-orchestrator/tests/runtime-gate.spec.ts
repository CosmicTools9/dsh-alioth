import {
  existsSync,
  mkdtempSync,
  rmSync,
  mkdirSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  buildRuntimeVerify,
  runtimeVerificationSatisfied,
  writeRuntimeVerify,
} from "@dsh-alioth/verify-alioth";
import { apply } from "../src/index.ts";
import {
  runRuntimeControlVerb,
  runRuntimeVerifyFlow,
} from "../src/runtime-gate-tools.ts";

const dirs: string[] = [];
function tmp(): string {
  const d = mkdtempSync(path.join(tmpdir(), "runtime-gate-"));
  dirs.push(d);
  return d;
}
afterEach(() => {
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});

function mountPublish(preProcRoot: string, config: Record<string, unknown>) {
  const registered = new Map<
    string,
    {
      execute: (
        args: Record<string, unknown>,
        exec: unknown,
      ) => Promise<unknown>;
    }
  >();
  const fakeCtx = {
    tools: {
      register: (d: {
        name: string;
        execute: (args: never, exec: unknown) => Promise<unknown>;
      }) => registered.set(d.name, d as never),
    },
    get: () => undefined,
  };
  apply(
    fakeCtx as never,
    { preProcRoot, publishMode: "artifact", ...config } as never,
  );
  return registered.get("alioth_publish")!;
}

describe("runtime verify pure flow", () => {
  it("writes canonical ready only when all probes return 2xx, and replaces degraded files", async () => {
    const root = tmp();
    const appDir = path.join(root, "Ns", "Apps", "app-a");
    mkdirSync(appDir, { recursive: true });
    await writeRuntimeVerify(
      appDir,
      buildRuntimeVerify({
        namespace: "Ns",
        app: "app-a",
        verdict: "environment_unreachable",
      }),
    );
    expect(existsSync(path.join(appDir, "runtime-verify.degraded.json"))).toBe(
      true,
    );

    const r = await runRuntimeVerifyFlow(
      {
        preProcRoot: root,
        namespace: "Ns",
        app: "app-a",
        probeUrls: ["http://app.local/health", "http://app.local/"],
      },
      {},
      { fetchProbe: async () => ({ status: 200 }) },
    );
    expect(r.ok).toBe(true);
    expect(r.verdict).toBe("ready");
    expect(existsSync(path.join(appDir, "runtime-verify.degraded.json"))).toBe(
      false,
    );
    expect(await runtimeVerificationSatisfied(appDir)).toBe(true);
  });

  it("marks non-2xx probe as failed and network-unreachable as degraded, never ready", async () => {
    const root = tmp();
    const bad = await runRuntimeVerifyFlow(
      {
        preProcRoot: root,
        namespace: "Ns",
        app: "bad",
        probeUrls: ["http://x/health"],
      },
      {},
      { fetchProbe: async () => ({ status: 503 }) },
    );
    expect(bad.ok).toBe(false);
    expect(bad.verdict).toBe("failed");
    expect(bad.reportPath.endsWith("runtime-verify.json")).toBe(true);

    const down = await runRuntimeVerifyFlow(
      {
        preProcRoot: root,
        namespace: "Ns",
        app: "down",
        probeUrls: ["http://x/health"],
      },
      {},
      {
        fetchProbe: async () => {
          throw new Error("connect ECONNREFUSED");
        },
      },
    );
    expect(down.ok).toBe(false);
    expect(down.verdict).toBe("environment_unreachable");
    expect(down.reportPath.endsWith("runtime-verify.degraded.json")).toBe(true);
  });

  it("start via runtime-control runs cleanup stop and reflects start failure kind", async () => {
    const root = tmp();
    const stopped: string[] = [];
    const okClient = {
      start: async () => ({
        outcome: "ok",
        status: 200,
        body: { key: "k1" },
        text: "",
        detail: "started",
      }),
      stop: async (key: string) => {
        stopped.push(key);
        return {
          outcome: "ok",
          status: 200,
          body: {},
          text: "",
          detail: "stopped",
        };
      },
    };
    const r = await runRuntimeVerifyFlow(
      {
        preProcRoot: root,
        namespace: "Ns",
        app: "started",
        probeUrls: ["http://c/health"],
        startBody: { ns: "Demo" },
      },
      { url: "http://control.local" },
      {
        fetchProbe: async () => ({ status: 200 }),
        makeClient: () => okClient as never,
      },
    );
    expect(r.ok).toBe(true);
    expect(stopped).toEqual(["k1"]);

    const failClient = {
      start: async () => ({
        outcome: "unavailable",
        status: 503,
        body: null,
        text: "",
        detail: "engine down",
      }),
    };
    const fail = await runRuntimeVerifyFlow(
      {
        preProcRoot: root,
        namespace: "Ns",
        app: "sfail",
        probeUrls: [],
        startBody: { ns: "Demo" },
      },
      { url: "http://control.local" },
      { makeClient: () => failClient as never },
    );
    expect(fail.verdict).toBe("environment_unreachable");
    expect(fail.failureKind).toBe("environment");
  });

  it("runtime-control verb refuses honestly when control URL unconfigured", async () => {
    const r = await runRuntimeControlVerb({ action: "list" }, { url: "" });
    expect(r.ok).toBe(false);
    expect(r.outcome).toBe("unavailable");
  });
});

describe("alioth_publish runtime verification precondition gate", () => {
  it("blocks before manifest write when runtime-verify.json missing or degraded, and passes once ready", async () => {
    const preRoot = path.join(tmp(), "Pre-Proc");
    const appDir = path.join(preRoot, "Ns", "Apps", "app-g");
    mkdirSync(appDir, { recursive: true });
    const tool = mountPublish(preRoot, { requireRuntimeVerify: true });

    await expect(
      tool.execute(
        { namespace: "Ns", app: "app-g", confirmed: true } as never,
        {},
      ),
    ).rejects.toThrow(/runtime verification gate not satisfied.*missing/);
    expect(existsSync(path.join(appDir, "pipeline_manifest.json"))).toBe(false);

    await writeRuntimeVerify(
      appDir,
      buildRuntimeVerify({
        namespace: "Ns",
        app: "app-g",
        verdict: "environment_unreachable",
      }),
    );
    await expect(
      tool.execute(
        { namespace: "Ns", app: "app-g", confirmed: true } as never,
        {},
      ),
    ).rejects.toThrow(/observed=degraded:environment_unreachable/);

    await writeRuntimeVerify(
      appDir,
      buildRuntimeVerify({ namespace: "Ns", app: "app-g", verdict: "ready" }),
    );
    // 已通过 runtime 门：进入后续 app 模块预检（app.json 不存在而报后续错误，错误不再含 runtime gate）。
    const err = await tool
      .execute({ namespace: "Ns", app: "app-g", confirmed: true } as never, {})
      .then(() => "")
      .catch((e: unknown) => String(e));
    expect(err).not.toContain("runtime verification gate");
  });

  it("explicit tool arg requireRuntimeVerify=true overrides default config false", async () => {
    const preRoot = path.join(tmp(), "Pre-Proc");
    const tool = mountPublish(preRoot, { requireRuntimeVerify: false });
    await expect(
      tool.execute(
        {
          namespace: "Ns",
          app: "arg",
          confirmed: true,
          requireRuntimeVerify: true,
        } as never,
        {},
      ),
    ).rejects.toThrow(/runtime verification gate not satisfied/);
  });
});
