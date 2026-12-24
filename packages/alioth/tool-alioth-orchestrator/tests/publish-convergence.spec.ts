import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { appPrototypeRel, prototypePreviewUrl } from "@dsh-alioth/skill-alioth";
import { apply } from "../src/index.ts";
import {
  composeCommandTail,
  runMetaDeploy,
  type MetaCommandRunner,
} from "../src/meta-deploy.ts";

describe("composeCommandTail", () => {
  it("keeps real stdout error visible even when trailing stderr warnings exceed the budget", () => {
    const stdout = "step 1 ok\n❌ 共享前端包构建失败: @alioth/components\nmore error detail";
    const stderr = `${"w".repeat(12000)}\nwarning-tail-marker`;
    const tail = composeCommandTail(stdout, stderr);
    expect(tail.length).toBeLessThanOrEqual(4000);
    expect(tail).toContain("❌ 共享前端包构建失败: @alioth/components");
    expect(tail).toContain("more error detail");
    expect(tail).toContain("[stderr tail]");
    expect(tail).toContain("warning-tail-marker");
  });
});

const dirs: string[] = [];
function tempDir(tag: string): string {
  const d = mkdtempSync(path.join(tmpdir(), `pub-conv-${tag}-`));
  dirs.push(d);
  return d;
}
afterEach(() => {
  while (dirs.length > 0) rmSync(dirs.pop()!, { recursive: true, force: true });
});

function makeFakeMetaRoot(tag: string): {
  metaRoot: string;
  preProcRoot: string;
} {
  const metaRoot = tempDir(tag);
  for (const rel of [
    "scripts/build-ns.sh",
    "scripts/deploy/release-to-namespace.sh",
    "scripts/gateway/restart.sh",
  ]) {
    const p = path.join(metaRoot, rel);
    mkdirSync(path.dirname(p), { recursive: true });
    writeFileSync(p, "#!/bin/sh\nexit 0\n");
  }
  const preProcRoot = path.join(metaRoot, "Pre-Proc");
  mkdirSync(preProcRoot, { recursive: true });
  const binDir = path.join(metaRoot, "Deploy", "Demo", "bin");
  mkdirSync(binDir, { recursive: true });
  writeFileSync(path.join(binDir, "Demo-server"), "ORIGINAL-BINARY");
  return { metaRoot, preProcRoot };
}

describe("previewUrl single source", () => {
  it("emits the console /preview/Pre-Proc/... route and never the dead /apps/... path", () => {
    const rel = appPrototypeRel("Demo", "shop");
    expect(rel).toBe("Pre-Proc/Demo/Apps/shop/prototype.html");
    expect(prototypePreviewUrl(rel)).toBe(
      "/preview/Pre-Proc/Demo/Apps/shop/prototype.html",
    );
    expect(prototypePreviewUrl(rel)).not.toContain("/apps/");
  });
});

describe("runMetaDeploy orchestration", () => {
  it("runs build → release → restart in order with locked timeouts when preProcRoot matches Meta", async () => {
    const { metaRoot, preProcRoot } = makeFakeMetaRoot("ok");
    const calls: {
      script: string;
      args: readonly string[];
      timeoutMs: number;
    }[] = [];
    const runner: MetaCommandRunner = async (script, args, _cwd, timeoutMs) => {
      calls.push({ script, args, timeoutMs });
      return { ok: true, code: 0, outputTail: "" };
    };
    const res = await runMetaDeploy(
      { metaRoot, preProcRoot, namespace: "Demo" },
      runner,
    );
    expect(res.steps).toHaveLength(3);
    expect(calls.map((c) => c.script)).toEqual([
      "scripts/build-ns.sh",
      "scripts/deploy/release-to-namespace.sh",
      "scripts/gateway/restart.sh",
    ]);
    expect(calls[0]?.args).toEqual(["Demo", "release"]);
    expect(calls[0]?.timeoutMs).toBe(600_000);
    expect(calls[1]?.timeoutMs).toBe(300_000);
    expect(calls[2]?.timeoutMs).toBe(120_000);
  });

  it("refuses when preProcRoot points outside Meta checkout Pre-Proc (no cross-tree deploy)", async () => {
    const { metaRoot } = makeFakeMetaRoot("outside");
    const otherProc = tempDir("other-preproc");
    let ran = 0;
    await expect(
      runMetaDeploy(
        { metaRoot, preProcRoot: otherProc, namespace: "Demo" },
        async () => {
          ran += 1;
          return { ok: true, code: 0, outputTail: "" };
        },
      ),
    ).rejects.toThrow(/must be the Meta checkout Pre-Proc tree/);
    expect(ran).toBe(0);
  });

  it("restores .prev binary and restarts once more when restart fails", async () => {
    const { metaRoot, preProcRoot } = makeFakeMetaRoot("rollback");
    let restartCount = 0;
    const runner: MetaCommandRunner = async (script) => {
      if (script === "scripts/gateway/restart.sh") {
        restartCount += 1;
        // Simulate first restart failing after release overwrote the live binary
        if (restartCount === 1) {
          writeFileSync(
            path.join(metaRoot, "Deploy", "Demo", "bin", "Demo-server"),
            "BROKEN-NEW-BINARY",
          );
          return { ok: false, code: 1, outputTail: "health check timed out" };
        }
      }
      return { ok: true, code: 0, outputTail: "" };
    };
    await expect(
      runMetaDeploy({ metaRoot, preProcRoot, namespace: "Demo" }, runner),
    ).rejects.toThrow(/rollback: restored \.prev binary/);
    expect(restartCount).toBe(2);
    expect(
      readFileSync(
        path.join(metaRoot, "Deploy", "Demo", "bin", "Demo-server"),
        "utf8",
      ),
    ).toBe("ORIGINAL-BINARY");
  });
});

function mountPublishTool(config: Record<string, unknown>) {
  const registered = new Map<
    string,
    { execute: (args: never, exec: unknown) => Promise<unknown> }
  >();
  const fakeCtx = {
    tools: {
      register: (d: {
        name: string;
        execute: (args: never, exec: unknown) => Promise<unknown>;
      }) => registered.set(d.name, d),
    },
    get: () => undefined,
  };
  apply(fakeCtx as never, { preProcRoot: "/tmp/fake-preproc", ...config });
  return registered.get("alioth_publish")!;
}

describe("alioth_publish policy gates (no DB side effects before gates)", () => {
  it("requires confirmed: true before any preconditions work", async () => {
    const tool = mountPublishTool({});
    await expect(
      tool.execute(
        { namespace: "Demo", app: "x", confirmed: false } as never,
        {},
      ),
    ).rejects.toThrow(/confirmed must be true/);
  });

  it("blocks meta-deploy under online artifact deployment policy even when model requests meta-deploy", async () => {
    const tool = mountPublishTool({ publishMode: "artifact" });
    await expect(
      tool.execute(
        {
          namespace: "Demo",
          app: "x",
          confirmed: true,
          mode: "meta-deploy",
        } as never,
        {},
      ),
    ).rejects.toThrow(/meta-deploy disabled by deployment policy/);
  });
});
