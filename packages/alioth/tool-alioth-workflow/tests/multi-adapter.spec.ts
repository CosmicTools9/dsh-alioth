import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { Context } from "@deepseek-ai/cordis";
import PersistedSessionDataService from "@deepseek-ai/dsh-session-data-persisted";
import SessionProjectionRegistry from "@deepseek-ai/dsh-session-projection";
import SystemPrompt from "@deepseek-ai/dsh-system-prompt";
import ToolRuntime from "@deepseek-ai/dsh-tools";
import * as NativeToolRegistry from "@deepseek-ai/dsh-tool-registry-native";
import { ToolCallId } from "@deepseek-ai/dsh-llm";
import * as envAlioth from "@dsh-alioth/env-alioth";
import { RunScopeResolver } from "@dsh-alioth/guard-alioth";
import {
  createTestDatabase,
  type TestDatabase,
} from "../../env-alioth/tests/test-db.ts";
import * as workflow from "../src/index.ts";

const APP_YAML = `name: alioth-app
description: "App track"
version: "2.8"
tracks:
  - name: AppTrack
    steps:
      - id: "a1"
        instruction: "write app.json"
        tools: [write_file]
        gates:
          - output_glob: "Pre-Proc/{ns}/Apps/{app}/app.json"
`;

const MODULE_YAML = `name: alioth-module
description: "Module track"
version: "3.5"
tracks:
  - name: ModTrack
    steps:
      - id: "m1"
        phase: plan
        instruction: "brief for {module}"
        tools: [write_file]
        gates:
          - output_glob: "Pre-Proc/{ns}/Prototypes/Modules/{module}/brief.md"
      - id: "m2"
        phase: apply
        instruction: "module.json for {module}"
        tools: [write_file]
        gates:
          - output_glob: "Pre-Proc/{ns}/Sources/Apps/Modules/{module}/module.json"
`;

const SCHEMA_DDL = `
CREATE TYPE isahl_meta.collection_type AS ENUM ('table', 'view');
CREATE TABLE isahl_meta.meta_collections (table_name text NOT NULL PRIMARY KEY, name text NOT NULL);
`;

let ctx: Context;
let testDb: TestDatabase;
let modelDir: string;
let dataRoot: string;
let preProcRoot: string;
let contentRoot: string;
let counter = 0;
const disposers: Array<() => Promise<void>> = [];
const signal = new AbortController().signal;

async function call(name: string, args: unknown) {
  const batch = await ctx.tools.execute({
    calls: [
      {
        type: "tool-call",
        id: ToolCallId(`multi-${++counter}`),
        name,
        arguments: JSON.stringify(args),
      },
    ],
    signal,
  });
  return batch.results[0]!.result;
}

function okValue(
  result: { isError?: boolean; error?: { message: string }; value?: unknown },
): Record<string, unknown> {
  if (result.isError) throw new Error(result.error?.message ?? "tool failed");
  return result.value as Record<string, unknown>;
}

beforeAll(async () => {
  testDb = await createTestDatabase("wf-multi");
  modelDir = await mkdtemp(path.join(tmpdir(), "wf-multi-model-"));
  dataRoot = await mkdtemp(path.join(tmpdir(), "wf-multi-data-"));
  preProcRoot = await mkdtemp(path.join(tmpdir(), "wf-multi-pp-"));
  contentRoot = await mkdtemp(path.join(tmpdir(), "wf-multi-content-"));
  await mkdir(path.join(modelDir, "backend", "ddl"), { recursive: true });
  await mkdir(path.join(modelDir, "skill-adapters"), { recursive: true });
  await mkdir(path.join(modelDir, "Pre-Proc", "Alioth", "_schema"), {
    recursive: true,
  });
  await writeFile(
    path.join(modelDir, "backend", "ddl", "002_isahl_meta_schema.sql"),
    SCHEMA_DDL,
  );
  await writeFile(
    path.join(modelDir, "skill-adapters", "alioth-app.yaml"),
    APP_YAML,
  );
  await writeFile(
    path.join(modelDir, "skill-adapters", "alioth-module.yaml"),
    MODULE_YAML,
  );
  await writeFile(
    path.join(modelDir, "skill-adapters", "_runtime.yaml"),
    "allowed_programs:\n  - bun\n",
  );
  await writeFile(
    path.join(modelDir, "Pre-Proc", "Alioth", "_schema", "a.schema.json"),
    "{}\n",
  );
  await writeFile(
    path.join(modelDir, "backend", "lib.rs"),
    'pub const ALIOTH_MODEL_VERSION: &str = "10.0.0";\n',
  ).catch(() => {});
  const versionDir = path.join(
    modelDir,
    "backend",
    "vendor",
    "alioth-gen",
    "src",
  );
  await mkdir(versionDir, { recursive: true });
  await writeFile(
    path.join(versionDir, "lib.rs"),
    'pub static ALIOTH_MODEL_VERSION: LazyLock<String> = LazyLock::new(|| "10.0.0".to_string());\n',
  );

  ctx = new Context();
  await ctx.plugin(PersistedSessionDataService);
  await ctx.plugin(SessionProjectionRegistry);
  await ctx.plugin(SystemPrompt);
  await ctx.plugin(ToolRuntime);
  await ctx.plugin(NativeToolRegistry);
  const env = await ctx.plugin(envAlioth, {
    modelSource: modelDir,
    dataRoot,
    databaseUrl: testDb.url,
  });
  disposers.push(() => env.dispose());
  const wf = await ctx.plugin(workflow, { preProcRoot, contentRoot });
  disposers.push(() => wf.dispose());
}, 120_000);

afterAll(async () => {
  for (const dispose of disposers.reverse()) await dispose().catch(() => {});
  await testDb?.dispose();
  for (const dir of [modelDir, dataRoot, preProcRoot, contentRoot])
    await rm(dir, { recursive: true, force: true });
});

describe("multi-adapter workflow bridge (run_skill parity)", () => {
  it("lists all adapters in info and introspects bare adapter stems", async () => {
    const all = okValue(await call("alioth_workflow_info", {}));
    expect(all.adapter).toBe("alioth-app.yaml");
    expect(
      (all.availableAdapters as Array<{ file: string }>).map((a) => a.file),
    ).toEqual(["alioth-app.yaml", "alioth-module.yaml"]);
    const mod = okValue(
      await call("alioth_workflow_info", { adapter: "alioth-module" }),
    );
    expect(mod.adapter).toBe("alioth-module.yaml");
    expect((mod.tracks as Array<{ id: string }>)[0]!.id).toBe("ModTrack");
  });

  it("rejects traversal/unknown adapters and derives module from flow-plan only when unique", async () => {
    const bad = await call("alioth_workflow_step", {
      namespace: "Demo",
      app: "shop-app",
      adapter: "../escape",
    });
    expect(bad.isError).toBe(true);
    const missing = await call("alioth_workflow_step", {
      namespace: "Demo",
      app: "shop-app",
      adapter: "alioth-compose",
    });
    expect(missing.isError).toBe(true);
    if (missing.isError)
      expect(missing.error.message).toContain("alioth-app.yaml");

    const planDir = path.join(preProcRoot, "Demo", "Apps", "shop-app");
    await mkdir(planDir, { recursive: true });
    await writeFile(
      path.join(planDir, "flow-plan.json"),
      JSON.stringify({ namespace: "Demo", used_modules: ["crm", "order"] }),
    );
    const ambiguous = await call("alioth_workflow_step", {
      namespace: "Demo",
      app: "shop-app",
      adapter: "alioth-module",
    });
    expect(ambiguous.isError).toBe(true);
    if (ambiguous.isError) {
      expect(ambiguous.error.message).toContain("gate-unresolved-template-var");
      expect(ambiguous.error.message).toContain("crm, order");
    }

    await writeFile(
      path.join(planDir, "flow-plan.json"),
      JSON.stringify({ namespace: "Demo", used_modules: ["crm"] }),
    );
    const unique = okValue(
      await call("alioth_workflow_step", {
        namespace: "Demo",
        app: "shop-app",
        adapter: "alioth-module",
      }),
    );
    expect(unique.stepId).toBe("m1");
    expect((unique.variables as Record<string, string>).module).toBe("crm");
  });

  it("keeps parallel adapter/subject runs isolated and shares identical scope with guard", async () => {
    // Default run on shop-app starts at a1.
    const defBefore = okValue(
      await call("alioth_workflow_step", {
        namespace: "Demo",
        app: "shop-app",
      }),
    );
    expect(defBefore.stepId).toBe("a1");

    const args = {
      namespace: "Demo",
      app: "shop-app",
      adapter: "alioth-module",
      context: { module: "order" },
    };
    const modStep = okValue(await call("alioth_workflow_step", args));
    expect(modStep.stepId).toBe("m1");
    expect(modStep.planWriteGlobs).toEqual([
      "Pre-Proc/Demo/Prototypes/Modules/order/brief.md",
    ]);

    // Guard resolves the SAME run + step from the observed workflow call args.
    const guardScope = new RunScopeResolver({
      modelDir: async () => modelDir,
      workflowRoot: () => path.join(dataRoot, "workflows"),
      adapter: "alioth-app.yaml",
      preProcRoot: () => preProcRoot,
      onDegrade: (_s, _k, reason) => {
        throw new Error(`unexpected guard degrade: ${reason}`);
      },
    });
    guardScope.observeCall("s-guard", "alioth_workflow_step", args);
    const scope = await guardScope.activeScope("s-guard");
    expect(scope?.stepId).toBe("m1");
    expect(scope?.planWriteGlobs).toEqual([
      "Pre-Proc/Demo/Prototypes/Modules/order/brief.md",
    ]);
    expect(scope?.phase).toBe("plan");

    // Guard runs on module call args for another module → different planWriteGlobs.
    guardScope.observeCall("s-guard-2", "alioth_workflow_step", {
      ...args,
      context: { module: "crm" },
    });
    const scope2 = await guardScope.activeScope("s-guard-2");
    expect(scope2?.planWriteGlobs).toEqual([
      "Pre-Proc/Demo/Prototypes/Modules/crm/brief.md",
    ]);

    const briefDir = path.join(
      preProcRoot,
      "Demo",
      "Prototypes",
      "Modules",
      "order",
    );
    await mkdir(briefDir, { recursive: true });
    await writeFile(path.join(briefDir, "brief.md"), "plan");
    const done = okValue(await call("alioth_workflow_complete", args));
    expect(done).toMatchObject({
      finished: false,
      completedStep: "m1",
      nextStep: "m2",
    });

    // Default run still on a1 — module run did not overwrite run-state.json.
    const defAfter = okValue(
      await call("alioth_workflow_step", {
        namespace: "Demo",
        app: "shop-app",
      }),
    );
    expect(defAfter.stepId).toBe("a1");
    const modNow = okValue(await call("alioth_workflow_step", args));
    expect(modNow.stepId).toBe("m2");
  });
});
