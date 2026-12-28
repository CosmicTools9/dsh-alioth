import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { readFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { apply } from "../src/index.ts";
import type { ScaffoldOpenHandle } from "../src/scaffold-entity-verify.ts";
import {
  maskDatabaseUrl,
  runBridgeGenerate,
  verifyCargoCompile,
} from "../src/gen-bridge.ts";

const cleanups: string[] = [];
function makeDir(tag: string): string {
  const dir = mkdtempSync(path.join(tmpdir(), `tool-alioth-bridge-${tag}-`));
  cleanups.push(dir);
  return dir;
}
afterEach(() => {
  while (cleanups.length > 0) {
    const dir = cleanups.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

/** Write a Node stub executable for ontology-gen-bridge. */
function writeStubBinary(body: string): string {
  const dir = makeDir("stub");
  const file = path.join(dir, "fake-bridge.mjs");
  writeFileSync(file, `#!/usr/bin/env node\n${body}\n`, { mode: 0o755 });
  chmodSync(file, 0o755);
  return file;
}

function mountTool(
  preProcRoot: string,
  extraConfig: Record<string, unknown> = {},
) {
  const tools = new Map<
    string,
    { execute: (args: never, exec: unknown) => Promise<unknown> }
  >();
  const fakeCtx = {
    tools: {
      register: (def: {
        name: string;
        execute: (args: never, exec: unknown) => Promise<unknown>;
      }) => tools.set(def.name, def),
    },
    get: () => undefined,
  };
  apply(fakeCtx as never, {
    preProcRoot,
    approvalMode: "bypass",
    scaffoldOpenRefHandle: (async () => ({
      query: async () => ({
        rows: [
          { table_schema: "isahl", table_name: "zc_id_demo-item" },
          { table_schema: "isahl", table_name: "zc_id_object" },
        ],
      }),
      close: async () => {},
    })) as unknown as ScaffoldOpenHandle,
    ...extraConfig,
  });
  return tools.get("alioth_sources_scaffold")!;
}

describe("gen-bridge client", () => {
  it("masks database credentials without leaking query params", () => {
    const masked = maskDatabaseUrl(
      "postgres://user:topsecret@127.0.0.1:5432/alioth?sslmode=require",
    );
    expect(masked).toBe("postgres://127.0.0.1:5432/alioth");
    expect(masked).not.toContain("topsecret");
  });

  it("invokes ontology-gen-bridge with DATABASE_URL env (never argv) and reads its report", async () => {
    const dsn = "postgres://ro:secret-pw@127.0.0.1:5432/refdb";
    const binaryPath = writeStubBinary(`
      import fs from 'node:fs'
      import path from 'node:path'
      const argv = process.argv.slice(2)
      if (argv.includes(${JSON.stringify(dsn)})) { console.error('DSN in argv!'); process.exit(9) }
      const dsnNeverCheck = process.env.DATABASE_URL
      if (dsnNeverCheck !== ${JSON.stringify(dsn)}) { console.error('missing DATABASE_URL env'); process.exit(8) }
      const svc = argv[argv.indexOf('--service') + 1]
      const rep = argv[argv.indexOf('--json-report') + 1]
      fs.mkdirSync(path.join(svc, 'backend', 'src'), { recursive: true })
      fs.writeFileSync(path.join(svc, 'backend', 'src', 'lib.rs'), '// generated')
      fs.writeFileSync(rep, JSON.stringify({
        service: 'inv', crate_name: 'demo-service-inv', out_dir: path.join(svc, 'backend'),
        written: ['src/lib.rs'], skipped_handwritten: [], entity_count: 1,
        enriched_field_count: 3, legs: ['module'], model_version: '10.0.0', workspace_synced: true
      }))
    `);
    const root = makeDir("run");
    const serviceDir = path.join(
      root,
      "Pre-Proc",
      "Demo",
      "Sources",
      "Apps",
      "Services",
      "inv",
    );
    const report = await runBridgeGenerate({
      binaryPath,
      modelSchemaDatabaseUrl: dsn,
      serviceDir,
      writeAll: true,
    });
    expect(report.crate_name).toBe("demo-service-inv");
    expect(report.enriched_field_count).toBe(3);
    expect(existsSync(path.join(serviceDir, "backend", "src", "lib.rs"))).toBe(
      true,
    );
  });

  it("redacts DSN and password from bridge failure stderr", async () => {
    const dsn = "postgres://ro:supersecretpw@127.0.0.1:5432/refdb";
    const binaryPath = writeStubBinary(`
      console.error('connection failed for ' + process.env.DATABASE_URL)
      process.exit(3)
    `);
    const root = makeDir("fail");
    const serviceDir = path.join(root, "svc");
    let caught: unknown;
    try {
      await runBridgeGenerate({
        binaryPath,
        modelSchemaDatabaseUrl: dsn,
        serviceDir,
        writeAll: true,
      });
    } catch (error) {
      caught = error;
    }
    expect(caught).toBeInstanceOf(Error);
    const msg = (caught as Error).message;
    expect(msg).toContain("exit 3");
    expect(msg).not.toContain("supersecretpw");
    expect(msg).not.toContain(dsn);
  });
});

describe("verifyCargoCompile policy (D2)", () => {
  it("mode off skips explicitly; if-available outside Meta checkout reports skipped honestly; required fails", async () => {
    // Isolate from process.env.ALIOTH_META_ROOT left behind by other suites in
    // the same worker: without isolation `required` resolves that fake checkout
    // and spawns a stub cargo-check script instead of taking the non-Meta path.
    const prevMetaRoot = process.env.ALIOTH_META_ROOT;
    delete process.env.ALIOTH_META_ROOT;
    try {
      const dir = makeDir("plain");
      expect(
        (await verifyCargoCompile(dir, "demo-service-x", "off")).status,
      ).toBe("skipped");
      const ifAvail = await verifyCargoCompile(
        dir,
        "demo-service-x",
        "if-available",
      );
      expect(ifAvail.status).toBe("skipped");
      expect(ifAvail.detail).toContain("not inside AliothMeta");
      await expect(
        verifyCargoCompile(dir, "demo-service-x", "required"),
      ).rejects.toThrow(/cargoVerify=required/);
    } finally {
      if (prevMetaRoot === undefined) delete process.env.ALIOTH_META_ROOT;
      else process.env.ALIOTH_META_ROOT = prevMetaRoot;
    }
  });
});

describe("alioth_sources_scaffold bridge integration", () => {
  const entity = {
    name: "Item",
    table: "isahl.zc_id_demo-item",
    inherits: "zc_id_object",
  };

  it("zero-entity services write contract service.json without needing bridge config", async () => {
    const root = makeDir("zero");
    const preProc = path.join(root, "Pre-Proc");
    const tool = mountTool(preProc);
    const result = (await tool.execute(
      {
        namespace: "Demo",
        services: [{ id: "empty-svc", domain: "demo", layer: 1, entities: [] }],
      } as never,
      { callId: "c1" },
    )) as { files: string[]; summary: string };
    expect(
      existsSync(
        path.join(
          preProc,
          "Demo",
          "Sources",
          "Apps",
          "Services",
          "empty-svc",
          "service.json",
        ),
      ),
    ).toBe(true);
    expect(result.summary).toContain("contract-only");
  });

  it("fails before writing any files when bridge binary or reference DSN is missing", async () => {
    const root = makeDir("preflight");
    const preProc = path.join(root, "Pre-Proc");
    mkdirSync(path.join(root, "Framework", "backend", "common"), {
      recursive: true,
    });
    mkdirSync(path.join(root, "Framework", "backend", "crud"), {
      recursive: true,
    });
    writeFileSync(
      path.join(root, "Framework", "backend", "common", "Cargo.toml"),
      '[package]\nname="common"',
    );
    writeFileSync(
      path.join(root, "Framework", "backend", "crud", "Cargo.toml"),
      '[package]\nname="crud"',
    );
    const tool = mountTool(preProc, {
      modelSchemaDatabaseUrl: "postgres://ro@127.0.0.1:5432/refdb",
    });
    await expect(
      tool.execute(
        {
          namespace: "Demo",
          services: [
            { id: "inv", domain: "demo", layer: 1, entities: [entity] },
          ],
        } as never,
        { callId: "c1" },
      ),
    ).rejects.toThrow(/binaryPath not configured/);
    expect(
      existsSync(
        path.join(
          preProc,
          "Demo",
          "Sources",
          "Apps",
          "Services",
          "inv",
          "service.json",
        ),
      ),
    ).toBe(false);
  });

  it("invokes stub bridge for entity services and never writes a mount-only TS lib.rs", async () => {
    const root = makeDir("e2e-stub");
    const preProc = path.join(root, "Pre-Proc");
    mkdirSync(path.join(root, "Framework", "backend", "common"), {
      recursive: true,
    });
    mkdirSync(path.join(root, "Framework", "backend", "crud"), {
      recursive: true,
    });
    writeFileSync(
      path.join(root, "Framework", "backend", "common", "Cargo.toml"),
      '[package]\nname="common"',
    );
    writeFileSync(
      path.join(root, "Framework", "backend", "crud", "Cargo.toml"),
      '[package]\nname="crud"',
    );
    const binaryPath = writeStubBinary(`
      import fs from 'node:fs'
      import path from 'node:path'
      const argv = process.argv.slice(2)
      const svc = argv[argv.indexOf('--service') + 1]
      const rep = argv[argv.indexOf('--json-report') + 1]
      fs.mkdirSync(path.join(svc, 'backend', 'src'), { recursive: true })
      fs.writeFileSync(path.join(svc, 'backend', 'src', 'lib.rs'), '// bridge lib')
      fs.writeFileSync(rep, JSON.stringify({
        service: 'inv', crate_name: 'demo-service-inv', out_dir: path.join(svc, 'backend'),
        written: ['src/lib.rs'], skipped_handwritten: [], entity_count: 1,
        enriched_field_count: 5, legs: ['module'], model_version: '10.0.0', workspace_synced: true
      }))
    `);
    const tool = mountTool(preProc, {
      genBridgeBin: binaryPath,
      modelSchemaDatabaseUrl: "postgres://ro@127.0.0.1:5432/refdb",
      cargoVerify: "off",
    });
    const result = (await tool.execute(
      {
        namespace: "Demo",
        services: [
          {
            id: "inv",
            domain: "demo",
            layer: 1,
            entities: [entity],
          },
        ],
      } as never,
      { callId: "c1" },
    )) as { files: string[]; summary: string };

    expect(result.files).toContain(
      "Sources/Apps/Services/inv/backend/src/lib.rs",
    );
    expect(result.summary).toContain("bridge generated");
    expect(
      await readFile(
        path.join(
          preProc,
          "Demo",
          "Sources",
          "Apps",
          "Services",
          "inv",
          "backend",
          "src",
          "lib.rs",
        ),
        "utf8",
      ),
    ).toBe("// bridge lib");
    expect(existsSync(path.join(preProc, "Demo", "Cargo.toml"))).toBe(true);
  });

  it("rejects fabricated entity table or inherits before writing any files", async () => {
    const root = makeDir("fake-table");
    const preProc = path.join(root, "Pre-Proc");
    mkdirSync(path.join(root, "Framework", "backend", "common"), {
      recursive: true,
    });
    mkdirSync(path.join(root, "Framework", "backend", "crud"), {
      recursive: true,
    });
    writeFileSync(
      path.join(root, "Framework", "backend", "common", "Cargo.toml"),
      '[package]\nname="common"',
    );
    writeFileSync(
      path.join(root, "Framework", "backend", "crud", "Cargo.toml"),
      '[package]\nname="crud"',
    );
    const binaryPath = writeStubBinary("console.log('should not run')");
    const tool = mountTool(preProc, {
      genBridgeBin: binaryPath,
      modelSchemaDatabaseUrl: "postgres://ro@127.0.0.1:5432/refdb",
      cargoVerify: "off",
      scaffoldOpenRefHandle: (async () => ({
        query: async () => ({
          rows: [{ table_schema: "isahl", table_name: "zc_id_object" }],
        }),
        close: async () => {},
      })) as unknown as ScaffoldOpenHandle,
    });
    await expect(
      tool.execute(
        {
          namespace: "Demo",
          services: [
            {
              id: "inv",
              domain: "demo",
              layer: 1,
              entities: [
                {
                  name: "Item",
                  table: "isahl.zc_id_demo-item",
                  inherits: "isahl.zc_id",
                },
              ],
            },
          ],
        } as never,
        { callId: "c-fake" },
      ),
    ).rejects.toThrow(/在参考库中不存在/);
    expect(existsSync(path.join(preProc, "Demo"))).toBe(false);
  });
});
