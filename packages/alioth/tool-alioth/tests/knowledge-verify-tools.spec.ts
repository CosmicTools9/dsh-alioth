import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import type { Context } from "@deepseek-ai/cordis";
import {
  executeSkillRefRead,
  registerKnowledgeVerifyTools,
  runLintFile,
  runVisualVerify,
  type ToolBridgeDeps,
} from "../src/knowledge-verify-tools.ts";

describe("registerKnowledgeVerifyTools wiring", () => {
  it("registers exactly the three bridge tools and executes knowledge read end-to-end", async () => {
    const registered: { name: string; execute: (args: Record<string, unknown>) => Promise<Record<string, unknown>> }[] = [];
    const fakeCtx = {
      tools: {
        register: (t: { name: string }) => {
          registered.push(t as never);
        },
      },
    } as unknown as Context;
    registerKnowledgeVerifyTools(fakeCtx, "/virtual/ws");
    expect(registered.map((t) => t.name).sort()).toEqual([
      "alioth_lint_file",
      "alioth_skill_ref_read",
      "alioth_visual_verify",
    ]);
    const refTool = registered.find((t) => t.name === "alioth_skill_ref_read");
    const out = await refTool?.execute({ name: "common-infra-first" });
    expect(out?.ok).toBe(true);
    expect(String(out?.content)).toContain("ReferenceSelect");
  });
});

function memoryDeps(opts: {
  existing: Record<string, string>;
  script: (
    file: string,
    args: readonly string[],
    cwd?: string,
  ) => Promise<{ code: number | null; stdout: string; stderr: string }>;
}) {
  const calls: { file: string; args: readonly string[]; cwd?: string | undefined }[] = [];
  const deps: ToolBridgeDeps = {
    fileExists: (p) =>
      Object.prototype.hasOwnProperty.call(opts.existing, p) || existsSync(p),
    writeFileAtomic: (target, content) => {
      opts.existing[target] = content;
    },
    run: async (file, args, o) => {
      calls.push({ file, args, cwd: o.cwd });
      return opts.script(file, args, o.cwd);
    },
  };
  return { deps, calls };
}

describe("executeSkillRefRead", () => {
  it("reads catalog and paginates full skill documents with provenance hashes", async () => {
    const cat = await executeSkillRefRead({});
    expect(cat.mode).toBe("catalog");
    expect(cat.content).toContain("common-infra-first");

    let offset = 0;
    let full = "";
    for (let i = 0; i < 30; i++) {
      const p = await executeSkillRefRead({
        name: "common-infra-first",
        offset,
        maxChars: 900,
      });
      full += p.content;
      offset = p.nextOffset;
      expect(p.sourceSha256).toMatch(/^[0-9a-f]{64}$/);
      expect(p.sha256).toMatch(/^[0-9a-f]{64}$/);
      if (p.done) break;
    }
    expect(full).toContain("ReferenceSelect");
    await expect(
      executeSkillRefRead({ name: "not-a-skill" }),
    ).rejects.toThrow();
  });
});

describe("runVisualVerify real-bridge contract and stale-PASS hygiene", () => {
  it("prechecks ego-browser and overwrites any stale PASS report with non-PASS unavailable verdict", async () => {
    const reportPath = path.resolve("/virtual/proto/visual-verify/report.json");
    const existing: Record<string, string> = {
      "/virtual/proto/a.html": "<html/>",
      "/meta/scripts/visual-verify.ts": "// script",
      [reportPath]: JSON.stringify({ verdict: "PASS", score: 99 }),
    };
    const { deps, calls } = memoryDeps({
      existing,
      script: async (file) => {
        if (file === "ego-browser")
          return { code: 1, stdout: "", stderr: "ego daemon not running" };
        return { code: 0, stdout: "", stderr: "" };
      },
    });
    const r = await runVisualVerify(
      { prototypePath: "/virtual/proto/a.html", metaRoot: "/meta" },
      deps,
    );
    expect(r.ok).toBe(false);
    expect(r.verdict).toBe("unavailable");
    expect(r.precheck).toBe("ego-browser-unavailable");
    expect(r.reportWritten).toBe(true);
    expect(r.reportPath).toBe(reportPath);
    // Stale PASS must be gone — gate reading /verdict == "PASS" fails honestly.
    const onDisk = JSON.parse(existing[reportPath] ?? "{}") as {
      verdict: string;
    };
    expect(onDisk.verdict).not.toBe("PASS");
    // Never ran the visual script when precheck failed.
    expect(calls.some((c) => c.file === "bun")).toBe(false);
  });

  it("accepts Linux facade ego-browser via --doctor status: ok when --version prints Usage", async () => {
    const root = mkdtempSync(path.join(tmpdir(), "vv-linux-doctor-"));
    const metaRoot = path.join(root, "MetaCheckout");
    mkdirSync(path.join(metaRoot, "scripts"), { recursive: true });
    writeFileSync(path.join(metaRoot, "scripts", "visual-verify.ts"), "// stub");
    const proto = path.join(root, "a.html");
    writeFileSync(proto, "<html/>");
    const calls: string[][] = [];
    const deps: ToolBridgeDeps = {
      fileExists: (p) => existsSync(p),
      writeFileAtomic: (target, content) => {
        mkdirSync(path.dirname(target), { recursive: true });
        writeFileSync(target, content);
      },
      run: async (file, args) => {
        calls.push([file, ...args]);
        if (file === "ego-browser" && args[0] === "--version") {
          return { code: 2, stdout: "Usage:\n  ego-browser <<'JS'", stderr: "" };
        }
        if (file === "ego-browser" && args[0] === "--doctor") {
          return { code: 0, stdout: "ego-browser doctor (linux host)\n  status: ok\n", stderr: "" };
        }
        return { code: 0, stdout: "verdict=PASS score=95 degraded=false cleanup=ok", stderr: "" };
      },
    };
    const pass = await runVisualVerify({ prototypePath: proto, metaRoot }, deps);
    expect(pass.ok).toBe(true);
    expect(pass.precheck).toBe("passed");
    expect(pass.verdict).toBe("PASS");
    expect(calls[0]).toEqual(["ego-browser", "--version"]);
    expect(calls[1]).toEqual(["ego-browser", "--doctor"]);
    expect(calls[2]?.[0]).toBe("bun");
    rmSync(root, { recursive: true, force: true });
  });

  it("rejects Linux facade ego-browser when --doctor does not report status: ok", async () => {
    const root = mkdtempSync(path.join(tmpdir(), "vv-linux-doctor-bad-"));
    const metaRoot = path.join(root, "MetaCheckout");
    mkdirSync(path.join(metaRoot, "scripts"), { recursive: true });
    writeFileSync(path.join(metaRoot, "scripts", "visual-verify.ts"), "// stub");
    const proto = path.join(root, "a.html");
    writeFileSync(proto, "<html/>");
    const { deps, calls } = memoryDeps({
      existing: { [proto]: "<html/>" },
      script: async (file, args) => {
        if (file === "ego-browser" && args[0] === "--version") {
          return { code: 2, stdout: "Usage:", stderr: "" };
        }
        if (file === "ego-browser" && args[0] === "--doctor") {
          return { code: 0, stdout: "status: error", stderr: "" };
        }
        return { code: 0, stdout: "verdict=PASS score=99", stderr: "" };
      },
    });
    const r = await runVisualVerify({ prototypePath: proto, metaRoot }, deps);
    expect(r.ok).toBe(false);
    expect(r.precheck).toBe("ego-browser-unavailable");
    expect(calls.some((c) => c.file === "bun")).toBe(false);
    rmSync(root, { recursive: true, force: true });
  });

  it("returns unavailable (never fake PASS) when scripts/visual-verify.ts is absent", async () => {
    const existing: Record<string, string> = { "/tmp/p.html": "<html/>" };
    const { deps } = memoryDeps({
      existing,
      script: async () => ({ code: 0, stdout: "", stderr: "" }),
    });
    const r = await runVisualVerify({ prototypePath: "/tmp/p.html" }, deps);
    expect(r.ok).toBe(false);
    expect(r.precheck).toBe("visual-verify-script-missing");
    expect(r.verdict).toBe("unavailable");
  });

  it("writes PASS only on real exit 0 + verdict=PASS non-degraded, uses argv not shell, and degrades never pass", async () => {
    const root = mkdtempSync(path.join(tmpdir(), "vv-bridge-"));
    const metaRoot = path.join(root, "MetaCheckout");
    mkdirSync(path.join(metaRoot, "scripts"), { recursive: true });
    writeFileSync(
      path.join(metaRoot, "scripts", "visual-verify.ts"),
      "// stub",
    );
    const proto = path.join(root, "a.html");
    writeFileSync(proto, "<html/>");

    let scriptOut = "verdict=PASS score=92 degraded=false cleanup=ok";
    let scriptCode = 0;
    const calls: string[][] = [];
    const deps: ToolBridgeDeps = {
      fileExists: (p) => existsSync(p),
      writeFileAtomic: (target, content) => {
        mkdirSync(path.dirname(target), { recursive: true });
        writeFileSync(target, content);
      },
      run: async (file, args) => {
        calls.push([file, ...args]);
        if (file === "ego-browser")
          return { code: 0, stdout: "0.6.0", stderr: "" };
        return { code: scriptCode, stdout: scriptOut, stderr: "" };
      },
    };

    const pass = await runVisualVerify(
      { prototypePath: proto, metaRoot },
      deps,
    );
    expect(pass.ok).toBe(true);
    expect(pass.verdict).toBe("PASS");
    expect(pass.score).toBe(92);
    const reportFile = pass.reportPath;
    expect(JSON.parse(readFileSync(reportFile, "utf8"))).toMatchObject({
      verdict: "PASS",
      ok: true,
    });
    expect(calls[1]).toEqual([
      "bun",
      "scripts/visual-verify.ts",
      "verify",
      path.resolve(proto),
    ]);

    // Degraded output must NEVER leave a PASS report even if script prints PASS.
    scriptOut = "verdict=PASS score=50 degraded=true";
    const degraded = await runVisualVerify(
      { prototypePath: proto, metaRoot },
      deps,
    );
    expect(degraded.ok).toBe(false);
    expect(JSON.parse(readFileSync(reportFile, "utf8")).verdict).not.toBe(
      "PASS",
    );

    // Failing exit overwrites with FAIL.
    scriptOut = "verdict=FAIL score=10 degraded=false";
    scriptCode = 1;
    const fail = await runVisualVerify(
      { prototypePath: proto, metaRoot },
      deps,
    );
    expect(fail.ok).toBe(false);
    expect(fail.verdict).toBe("FAIL");
    expect(JSON.parse(readFileSync(reportFile, "utf8")).verdict).toBe("FAIL");
  });
});

describe("runVisualVerify canonical report preservation", () => {
  it("keeps cmdVerify rich canonical report intact on PASS instead of overwriting it", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "vv-canonical-"));
    try {
      const html = path.join(dir, "m-v3.html");
      writeFileSync(html, "<html><body>ok</body></html>");
      const reportPath = path.join(dir, "visual-verify", "report.json");
      mkdirSync(path.dirname(reportPath), { recursive: true });
      const rich = JSON.stringify({ verdict: "PASS", score: 99, screenshots: ["desktop.png", "tablet.png", "mobile.png"] });
      writeFileSync(reportPath, rich);
      const deps: ToolBridgeDeps = {
        fileExists: existsSync,
        writeFileAtomic: (target, content) => writeFileSync(target, content, "utf8"),
        run: async (cmd) =>
          cmd === "ego-browser"
            ? { code: 0, stdout: "0.6", stderr: "" }
            : { code: 0, stdout: "report saved (score=99, verdict=PASS, degraded=false)", stderr: "" },
      };
      const fakeMetaRoot = path.join(dir, "MetaCheckout");
      mkdirSync(path.join(fakeMetaRoot, "scripts"), { recursive: true });
      writeFileSync(path.join(fakeMetaRoot, "scripts", "visual-verify.ts"), "// fixture\n", "utf8");
      const r = await runVisualVerify({ prototypePath: html, metaRoot: fakeMetaRoot, reportDir: path.dirname(reportPath) }, deps);
      expect(r.ok).toBe(true);
      expect(r.score).toBe(99);
      const after = JSON.parse(readFileSync(reportPath, "utf8")) as { screenshots?: unknown[] };
      expect(after.screenshots).toHaveLength(3);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("runLintFile controlled linter bridge", () => {
  it("runs fixed argv on local oxlint and propagates exit code honestly", async () => {
    const existing: Record<string, string> = {
      "/work/node_modules/.bin/oxlint": "bin",
      "/work/src/a.ts": "code",
    };
    let exitCode = 0;
    const { deps, calls } = memoryDeps({
      existing,
      script: async () => ({
        code: exitCode,
        stdout: "found 0 warnings",
        stderr: "",
      }),
    });
    const ok = await runLintFile({ filePath: "/work/src/a.ts" }, deps);
    expect(ok.ok).toBe(true);
    expect(ok.status).toBe("clean");
    expect(calls[0]?.file).toBe(path.resolve("/work/node_modules/.bin/oxlint"));
    expect(calls[0]?.args).toEqual([
      "--deny-warnings",
      path.resolve("/work/src/a.ts"),
    ]);
    expect(calls[0]?.cwd).toBe(path.resolve("/work"));

    exitCode = 1;
    const bad = await runLintFile({ filePath: "/work/src/a.ts" }, deps);
    expect(bad.ok).toBe(false);
    expect(bad.status).toBe("diagnostics");
    expect(bad.exitCode).toBe(1);
  });

  it("returns linter-unavailable without invoking runner when binary absent or extension unsupported", async () => {
    const { deps, calls } = memoryDeps({
      existing: { "/work/a.ts": "code" },
      script: async () => ({ code: 0, stdout: "", stderr: "" }),
    });
    const missing = await runLintFile({ filePath: "/work/a.ts" }, deps);
    expect(missing.ok).toBe(false);
    expect(missing.status).toBe("linter-unavailable");
    expect(calls.length).toBe(0);

    const badExt = await runLintFile({ filePath: "/work/a.png" }, deps);
    expect(badExt.ok).toBe(false);
    expect(badExt.status).toBe("unsupported-file-type");
    expect(calls.length).toBe(0);
  });
});
