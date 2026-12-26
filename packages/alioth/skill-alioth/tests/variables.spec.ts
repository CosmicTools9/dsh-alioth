import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { loadAdapter, parseAdapterDocument } from "../src/adapter.ts";
import {
  adapterTemplateVarNames,
  deriveTemplateVariables,
  describeUnresolvedVariables,
  scaffoldPreconditionError,
} from "../src/variables.ts";
import { loadRun, runMetaFor, saveRun } from "../src/workspace.ts";

const MODULE_YAML = `name: alioth-module
description: "Module prototype"
version: "3.5"
default_tools: [todo]
tracks:
  - name: 原型设计
    steps:
      - id: "1.1"
        instruction: "为 {module} 生成 module.json（模块 {module}）"
        tools: [write_file]
        inputs:
          - "Pre-Proc/{ns}/Apps/{app}/flow-plan.json"
        gates:
          - output_glob: "Pre-Proc/{ns}/Sources/Apps/Modules/{module}/module.json"
      - id: "1.2"
        instruction: "为 {module} 写原型"
        tools: [write_file]
        gates:
          - output_glob: "Pre-Proc/{ns}/Prototypes/Modules/{module}/m-v*.html"
`;

const SERVICE_YAML = `name: alioth-service
description: "API dev"
version: "2.6"
tracks:
  - name: API 开发
    steps:
      - id: "1.3"
        instruction: "cargo test -p {crate} for {service}"
        tools: [run_command]
        gates:
          - program: "cargo"
            args: ["test", "-p", "{crate}"]
            timeout_sec: 60
`;

describe("adapter template variables (upstream run_skill ensure_template_vars parity)", () => {
  it("scans raw contract surface and ignores {name} placeholders inside enriched SOP text", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "vars-adapter-"));
    await mkdir(path.join(dir, "skill-adapters"), { recursive: true });
    await writeFile(
      path.join(dir, "skill-adapters", "alioth-module.yaml"),
      MODULE_YAML,
    );
    const loaded = await loadAdapter(dir, "alioth-module.yaml");
    // Enrichment did run and appended knowledge refs like `name: "common-infra-first"`.
    expect(loaded.tracks[0]!.steps[0]!.instruction).toContain("运行时领域铁律");
    const vars = adapterTemplateVarNames(loaded);
    expect(vars).toEqual(["module", "ns", "app"]);
  });

  it("adopts flow-plan module only when exactly one candidate exists, and lets context override", async () => {
    const preProcRoot = await mkdtemp(path.join(tmpdir(), "vars-pp-"));
    const adapter = parseAdapterDocument(MODULE_YAML, "alioth-module.yaml");
    const planPath = path.join(
      preProcRoot,
      "Demo",
      "Apps",
      "shop-app",
      "flow-plan.json",
    );
    await mkdir(path.dirname(planPath), { recursive: true });
    await writeFile(
      planPath,
      JSON.stringify({ namespace: "Demo", used_modules: ["order-mgr"] }),
    );

    const single = await deriveTemplateVariables({
      adapter,
      preProcRoot,
      namespace: "Demo",
      app: "shop-app",
    });
    expect(single.ok).toBe(true);
    expect(single.variables.module).toBe("order-mgr");

    const explicit = await deriveTemplateVariables({
      adapter,
      preProcRoot,
      namespace: "Demo",
      app: "shop-app",
      context: { module: "crm", ns: "Evil" },
    });
    expect(explicit.ok).toBe(true);
    expect(explicit.variables.module).toBe("crm");
    // ns/app are authoritative and never overridden by context.
    expect(explicit.variables.ns).toBe("Demo");

    await writeFile(
      planPath,
      JSON.stringify({
        namespace: "Demo",
        used_modules: [{ module_id: "a" }, { module_id: "b" }],
      }),
    );
    const ambiguous = await deriveTemplateVariables({
      adapter,
      preProcRoot,
      namespace: "Demo",
      app: "shop-app",
    });
    expect(ambiguous.ok).toBe(false);
    expect(ambiguous.missing).toContain("module");
    const msg = describeUnresolvedVariables(ambiguous, adapter.name);
    expect(msg).toContain("a, b");
    expect(msg).toContain("context");

    // Namespace mismatch in flow-plan is ignored (upstream legacy_plan_ids guard).
    await writeFile(
      planPath,
      JSON.stringify({ namespace: "Other", used_modules: ["leaked"] }),
    );
    const crossNs = await deriveTemplateVariables({
      adapter,
      preProcRoot,
      namespace: "Demo",
      app: "shop-app",
    });
    expect(crossNs.ok).toBe(false);
  });

  it("never guesses service/crate and block 0-candidate error carries PRECONDITION_FAILED", async () => {
    const preProcRoot = await mkdtemp(path.join(tmpdir(), "vars-svc-"));
    const adapter = parseAdapterDocument(SERVICE_YAML, "alioth-service.yaml");
    const derived = await deriveTemplateVariables({
      adapter,
      preProcRoot,
      namespace: "Demo",
      app: "app",
    });
    expect(derived.ok).toBe(false);
    expect(derived.missing).toEqual(["crate", "service"]);
    const crateReady = await deriveTemplateVariables({
      adapter,
      preProcRoot,
      namespace: "Demo",
      app: "app",
      context: { service: "order", crate: "alioth-service-order" },
    });
    expect(crateReady.ok).toBe(true);

    const blockAdapter = parseAdapterDocument(
      MODULE_YAML.replaceAll("{module}", "{block}"),
      "alioth-block.yaml",
    );
    const blockMissing = await deriveTemplateVariables({
      adapter: blockAdapter,
      preProcRoot,
      namespace: "Demo",
      app: "app",
    });
    expect(blockMissing.ok).toBe(false);
    expect(describeUnresolvedVariables(blockMissing, "alioth-block")).toContain(
      "PRECONDITION_FAILED",
    );
  });

  it("checks explicit module/block scaffold preconditions only once namespace roots exist", async () => {
    const preProcRoot = await mkdtemp(path.join(tmpdir(), "vars-scaf-"));
    const adapter = parseAdapterDocument(MODULE_YAML, "alioth-module.yaml");
    const explicit = await deriveTemplateVariables({
      adapter,
      preProcRoot,
      namespace: "Demo",
      app: "app",
      context: { module: "ghost" },
    });
    expect(
      scaffoldPreconditionError({
        preProcRoot,
        namespace: "Demo",
        ...explicit,
      }),
    ).toBeNull();
    await mkdir(path.join(preProcRoot, "Demo", "Sources", "Apps", "Modules"), {
      recursive: true,
    });
    const missing = scaffoldPreconditionError({
      preProcRoot,
      namespace: "Demo",
      ...explicit,
    });
    expect(missing).toContain("PRECONDITION_FAILED");
    expect(missing).toContain("ghost");
    await mkdir(
      path.join(preProcRoot, "Demo", "Sources", "Apps", "Modules", "ghost"),
      { recursive: true },
    );
    await writeFile(
      path.join(
        preProcRoot,
        "Demo",
        "Sources",
        "Apps",
        "Modules",
        "ghost",
        "module.json",
      ),
      "{}",
    );
    expect(
      scaffoldPreconditionError({
        preProcRoot,
        namespace: "Demo",
        ...explicit,
      }),
    ).toBeNull();
  });
});

describe("runMetaFor + run state isolation", () => {
  it("isolates non-default adapters and distinct module subjects while preserving legacy default path", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "vars-run-"));
    const appAdapter = parseAdapterDocument(
      MODULE_YAML.replaceAll("{module}", "{app}"),
      "alioth-app.yaml",
    );
    const modAdapter = parseAdapterDocument(MODULE_YAML, "alioth-module.yaml");
    const defMeta = runMetaFor(
      "Demo",
      "app",
      "alioth-app.yaml",
      { ns: "Demo", app: "app" },
      "alioth-app.yaml",
    );
    expect(defMeta.scope).toBeUndefined();

    const m1Meta = runMetaFor(
      "Demo",
      "app",
      "alioth-module.yaml",
      { ns: "Demo", app: "app", module: "m1" },
      "alioth-app.yaml",
    );
    const m2Meta = runMetaFor(
      "Demo",
      "app",
      "alioth-module.yaml",
      { ns: "Demo", app: "app", module: "m2" },
      "alioth-app.yaml",
    );
    expect(m1Meta.scope).not.toBe(m2Meta.scope);

    const defRun = await loadRun(root, defMeta, appAdapter);
    await saveRun(root, defMeta, { ...defRun, completed: ["1.1"] });
    const m1Run = await loadRun(root, m1Meta, modAdapter);
    expect(m1Run.completed).toEqual([]);
    expect(m1Run.adapter.name).toBe("alioth-module");
    const legacy = JSON.parse(
      await readFile(path.join(root, "Demo", "app", "run-state.json"), "utf8"),
    );
    expect(legacy.completed).toEqual(["1.1"]);
  });
});
