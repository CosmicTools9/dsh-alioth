import { spawnSync } from "node:child_process";
import {
  chmodSync,
  readdirSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  buildEntityProvenanceEntry,
  buildModelRequestBundle,
  deliverModelRequestsOverHttp,
  listMissingLocalProvenance,
  provenanceLedgerPath,
  readEntityProvenanceLedger,
  reconcileLandedProvenance,
  recordEntityProvenance,
  type EntityProvenanceEntry,
  type ModelRequestDocument,
} from "../src/index.ts";

const dirs: string[] = [];
function tempDir(tag: string): string {
  const d = mkdtempSync(path.join(tmpdir(), `provenance-${tag}-`));
  dirs.push(d);
  return d;
}
afterEach(() => {
  while (dirs.length > 0) rmSync(dirs.pop()!, { recursive: true, force: true });
});

const BASE_NOW = "2026-12-24T00:00:00Z";

function makeEntry(
  table: string,
  name: string,
  inherits: string[] = ["zc_id_object"],
): EntityProvenanceEntry {
  return buildEntityProvenanceEntry(
    {
      table: `isahl.${table}`,
      name,
      inherits,
      fields: [
        {
          name: "title_text",
          category: "scalar",
          dataType: "varchar",
          title: "标题",
          required: true,
        },
        {
          name: "amount",
          category: "scalar",
          dataType: "numeric",
          required: false,
        },
        {
          name: "link",
          category: "reference",
          dataType: "bigint",
          reference: { targetTable: "isahl.zc_id_object" },
          required: true,
        },
        { name: "calc_col", category: "computed", dataType: "numeric" },
      ],
    },
    { nowIso: BASE_NOW, createdBy: "user-1" },
  );
}

describe("entity provenance mapping", () => {
  it("maps FieldCreate polarity, display_name and whitelist types conservatively", () => {
    const e = makeEntry("zc_id_demo", "示例实体");
    expect(e.table).toBe("zc_id_demo");
    expect(e.collection.schema).toBe("isahl");
    expect(e.collection.inherits).toEqual(["zc_id_object"]);

    const [title, amount, link] = e.fieldPayloads;
    expect(title!).toMatchObject({
      field_type: "text",
      is_nullable: false,
      display_name: "标题",
      collection_id: "zc_id_demo",
    });
    expect(amount!).toMatchObject({
      field_type: "decimal",
      is_nullable: true,
      display_name: "amount",
    });
    expect(link).toEqual({
      collection_id: "zc_id_demo",
      name: "link",
      display_name: "link",
      field_type: "reference",
      is_nullable: false,
      reference_config: {
        target_table: "zc_id_object",
        local_key: "link",
      },
    });
    expect(e.unmappedFields).toHaveLength(1);
    expect(e.unmappedFields[0]!.name).toBe("calc_col");
  });

  it("exports junction reference_config without local_key", () => {
    const e = buildEntityProvenanceEntry(
      {
        table: "isahl.zc_id_junction_demo",
        name: "多对多示例",
        inherits: [],
        fields: [
          {
            name: "tags",
            category: "reference",
            dataType: "bigint",
            title: "标签",
            reference: {
              targetTable: "isahl.zc_id_tag",
              junctionTable: " isahl.rel_entity_tag ",
              localKey: "ignored_fk",
            },
          },
        ],
      },
      { nowIso: BASE_NOW, createdBy: "user-1" },
    );
    expect(e.fieldPayloads).toEqual([
      {
        collection_id: "zc_id_junction_demo",
        name: "tags",
        display_name: "标签",
        field_type: "reference",
        is_nullable: true,
        reference_config: {
          target_table: "zc_id_tag",
          junction_table: "isahl.rel_entity_tag",
        },
      },
    ]);
  });

  it("puts reference without targetTable into unmappedFields instead of payload", () => {
    const e = buildEntityProvenanceEntry(
      {
        table: "isahl.zc_id_missing_target",
        name: "缺目标示例",
        inherits: [],
        fields: [
          {
            name: "broken_link",
            category: "reference",
            dataType: "bigint",
            reference: { targetTable: "  " },
          },
        ],
      },
      { nowIso: BASE_NOW, createdBy: "user-1" },
    );
    expect(e.fieldPayloads).toEqual([]);
    expect(e.unmappedFields).toEqual([
      {
        name: "broken_link",
        reason:
          "reference 字段缺 targetTable，无法构造 Meta reference_config，需模型中心人工设计",
      },
    ]);
  });

  it("persists ledger atomically across read/write cycles (survives external reset)", async () => {
    const file = provenanceLedgerPath(tempDir("ledger"));
    const entry = makeEntry("zc_id_demo", "示例实体");
    await recordEntityProvenance(file, entry);
    const loaded = await readEntityProvenanceLedger(file);
    expect(loaded.entries).toHaveLength(1);
    expect(loaded.entries[0]!.table).toBe("zc_id_demo");
    // Simulate meta_collections DROP+recreate (ledger file is independent of DB schema).
    const localTables = new Set<string>();
    expect(listMissingLocalProvenance(loaded, localTables)).toEqual([
      "zc_id_demo",
    ]);
    const reconciled = reconcileLandedProvenance(
      loaded,
      new Set(["zc_id_demo"]),
    );
    expect(reconciled.entries[0]!.status).toBe("landed-upstream");
  });
});

describe("buildModelRequestBundle", () => {
  it("exports ONLY referenced tables, emits valid proposed documents and topological order", () => {
    const parent = makeEntry("zc_id_parent_demo", "父实体", []);
    // parent of parent uses standard physical root
    const parentFixed: EntityProvenanceEntry = {
      ...parent,
      inherits: ["zc_id_object"],
      collection: { ...parent.collection, inherits: ["zc_id_object"] },
    };
    const child = makeEntry("zc_id_child_demo", "子实体", [
      "zc_id_parent_demo",
    ]);
    const unrelated = makeEntry("zc_id_secret_other", "别的应用实体");

    const bundle = buildModelRequestBundle({
      entries: [child, unrelated, parentFixed],
      referencedTables: ["isahl.zc_id_child_demo", "zc_id_parent_demo"],
      knownParentTables: new Set(["zc_id_object"]),
      nowIso: BASE_NOW,
    });
    const manifest = JSON.parse(
      bundle.files[".planning/model-requests/manifest.json"]!,
    ) as { applyOrder: string[] };
    expect(JSON.stringify(bundle.files)).not.toContain("zc_id_secret_other");

    const docs = Object.entries(bundle.files)
      .filter(([k]) => k.endsWith(".json") && !k.endsWith("manifest.json"))
      .map(([, v]) => JSON.parse(v) as ModelRequestDocument);
    for (const d of docs) {
      expect(d.status).toBe("proposed");
      expect(d.created_at).toBe(BASE_NOW);
      expect(d.updated_at).toBe(BASE_NOW);
      expect("execution" in d).toBe(false);
      if (d.kind === "field") {
        const fp = d.payload as { collection_id: string; name: string };
        expect(d.target).toBe(`${fp.collection_id}.${fp.name}`);
      }
    }
    const tableIds = manifest.applyOrder.filter((id) => id.endsWith("-T"));
    expect(tableIds[0]).toBe(
      docs.find((d) => d.kind === "table" && d.target === "zc_id_parent_demo")!
        .id,
    );
  });

  it("moves entries with unknown inheritance parents to blockedRequests (D4)", () => {
    const orphan = makeEntry("zc_id_orphan", "孤儿实体", [
      "no-such-parent-table-xyz",
    ]);
    const bundle = buildModelRequestBundle({
      entries: [orphan],
      referencedTables: ["zc_id_orphan"],
      knownParentTables: new Set(["zc_id_object"]),
      nowIso: BASE_NOW,
    });
    expect(bundle.manifest.applyOrder).toEqual([]);
    expect(bundle.manifest.blockedRequests).toHaveLength(1);
    expect(bundle.manifest.blockedRequests[0]!.missingParents).toEqual([
      "no-such-parent-table-xyz",
    ]);
  });

  it("skips tables already present in remote Meta meta_collections", () => {
    const e = makeEntry("zc_id_already", "已存在");
    const bundle = buildModelRequestBundle({
      entries: [e],
      referencedTables: ["zc_id_already"],
      existingRemoteTables: new Set(["zc_id_already"]),
      nowIso: BASE_NOW,
    });
    expect(bundle.manifest.applyOrder).toEqual([]);
    expect(bundle.manifest.skippedExistingTables).toEqual(["zc_id_already"]);
  });
});

describe("bundled import-model-requests.mjs live precheck", () => {
  it("skips tables existing in target Meta and writes new proposed JSON idempotently without overwriting conflicts", () => {
    const existing = makeEntry("zc_id_existing", "远端已有");
    const fresh = makeEntry("zc_id_fresh", "远端未有");
    const bundle = buildModelRequestBundle({
      entries: [existing, fresh],
      referencedTables: ["zc_id_existing", "zc_id_fresh"],
      knownParentTables: new Set(["zc_id_object"]),
      nowIso: BASE_NOW,
    });
    const extractDir = tempDir("bundle");
    for (const [rel, content] of Object.entries(bundle.files)) {
      const p = path.join(extractDir, rel);
      mkdirSync(path.dirname(p), { recursive: true });
      writeFileSync(p, content);
    }
    const fakeBin = tempDir("psql-bin");
    const psqlPath = path.join(fakeBin, "psql");
    writeFileSync(psqlPath, '#!/bin/sh\nprintf "zc_id_existing\\nzc_id_object\\n"\n', {
      mode: 0o755,
    });
    chmodSync(psqlPath, 0o755);

    const targetDir = tempDir("meta-target");
    const importer = path.join(
      extractDir,
      ".planning",
      "model-requests",
      "import-model-requests.mjs",
    );
    const env = {
      ...process.env,
      PATH: `${fakeBin}:${process.env.PATH ?? ""}`,
    };
    const run1 = spawnSync(
      process.execPath,
      [
        importer,
        "--target-dir",
        targetDir,
        "--database-url",
        "postgres://ro@127.0.0.1:5432/meta",
      ],
      { encoding: "utf8", env },
    );
    expect(run1.status).toBe(0);
    const out1 = JSON.parse(run1.stdout) as {
      written: string[];
      skippedExisting: string[];
      skippedFieldsOfExisting: string[];
    };
    expect(out1.skippedExisting).toHaveLength(1);
    expect(out1.skippedFieldsOfExisting.length).toBeGreaterThan(0);
    expect(out1.written).toHaveLength(4); // 1 fresh table + its 3 mappable field payloads

    const metaReqDir = path.join(targetDir, ".planning", "model-requests");
    const files = readdirSync(metaReqDir);
    expect(files).toHaveLength(out1.written.length);
    for (const f of files) {
      const doc = JSON.parse(
        readFileSync(path.join(metaReqDir, f), "utf8"),
      ) as ModelRequestDocument;
      expect(doc.target).not.toContain("zc_id_existing");
      expect(doc.status).toBe("proposed");
    }

    // Second run is idempotent (no differing overwrites, same written set because dest exists -> skipped).
    const run2 = spawnSync(
      process.execPath,
      [
        importer,
        "--target-dir",
        targetDir,
        "--database-url",
        "postgres://ro@127.0.0.1:5432/meta",
      ],
      { encoding: "utf8", env },
    );
    expect(run2.status).toBe(0);
    expect(readdirSync(metaReqDir).sort()).toEqual(files.sort());
  });

  it("holds back table requests whose physical parent is not registered in target meta_collections", () => {
    const child = buildEntityProvenanceEntry(
      { table: "zc_id_child_of_unreg", name: "缺登记父表子实体", inherits: ["zc_id_parent_not_in_meta"], fields: [] },
      { nowIso: BASE_NOW },
    );
    const bundle = buildModelRequestBundle({
      entries: [child],
      referencedTables: [child.table],
      knownParentTables: new Set(["zc_id_parent_not_in_meta"]),
      nowIso: BASE_NOW,
    });
    expect(bundle.manifest.applyOrder.length).toBe(1);

    const extractDir = tempDir("bundle-missparent");
    for (const [rel, content] of Object.entries(bundle.files)) {
      const p = path.join(extractDir, rel);
      mkdirSync(path.dirname(p), { recursive: true });
      writeFileSync(p, content);
    }
    const fakeBin = tempDir("psql-only-root");
    const psqlPath = path.join(fakeBin, "psql");
    writeFileSync(psqlPath, '#!/bin/sh\necho "zc_id_object"\n', { mode: 0o755 });
    chmodSync(psqlPath, 0o755);
    const targetDir = tempDir("meta-missparent-target");
    const r = spawnSync(
      process.execPath,
      [path.join(extractDir, ".planning", "model-requests", "import-model-requests.mjs"), "--target-dir", targetDir, "--database-url", "postgres://ro@127.0.0.1/meta"],
      { encoding: "utf8", env: { ...process.env, PATH: `${fakeBin}:${process.env.PATH ?? ""}` } },
    );
    expect(r.status).toBe(0);
    const out = JSON.parse(r.stdout) as { written: string[]; skippedMissingParents: { table: string; missingParents: string[] }[] };
    expect(out.written).toEqual([]);
    expect(out.skippedMissingParents[0]?.table).toBe("zc_id_child_of_unreg");
    expect(out.skippedMissingParents[0]?.missingParents).toEqual(["zc_id_parent_not_in_meta"]);
  });

  it("refuses to run without a precheck DSN unless --no-db-precheck is explicit", () => {
    const extractDir = tempDir("bundle-noprecheck");
    const bundle = buildModelRequestBundle({
      entries: [],
      referencedTables: [],
      nowIso: BASE_NOW,
    });
    for (const [rel, content] of Object.entries(bundle.files)) {
      const p = path.join(extractDir, rel);
      mkdirSync(path.dirname(p), { recursive: true });
      writeFileSync(p, content);
    }
    const r = spawnSync(
      process.execPath,
      [
        path.join(
          extractDir,
          ".planning",
          "model-requests",
          "import-model-requests.mjs",
        ),
        "--target-dir",
        tempDir("t"),
      ],
      {
        encoding: "utf8",
        env: { ...process.env, META_READONLY_DATABASE_URL: "" },
      },
    );
    expect(r.status).toBe(2);
  });
});

describe("deliverModelRequestsOverHttp", () => {
  it("posts CreateModelRequest only, handles idempotent 409 via GET, never touches apply/land/decision", async () => {
    const e = makeEntry("zc_id_demo_http", "HTTP 测试");
    const { files } = buildModelRequestBundle({
      entries: [e],
      referencedTables: [e.table],
      nowIso: BASE_NOW,
    });
    const docs = Object.entries(files)
      .filter(([k]) => k.endsWith(".json") && !k.endsWith("manifest.json"))
      .map(([, v]) => JSON.parse(v) as ModelRequestDocument);

    const urls: string[] = [];
    const fetchMock = vi.fn(
      async (input: string | URL | Request, init?: RequestInit) => {
        const url = String(input);
        urls.push(url);
        const id = url.split("/").pop()!;
        if (init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as Record<string, unknown>;
          expect(body).not.toHaveProperty("status");
          expect(body).not.toHaveProperty("created_at");
          expect(url.endsWith("/api/meta/model-requests")).toBe(true);
          // Simulate first doc created fresh, rest already present from earlier delivery
          return url && id !== "" && docs[0]!.id === body.id
            ? new Response("{}", { status: 201 })
            : new Response('{"error_code":"REQUEST_EXISTS"}', { status: 409 });
        }
        return new Response(
          JSON.stringify({
            id,
            target: docs.find((d) => d.id === id)?.target,
            kind: docs.find((d) => d.id === id)?.kind,
          }),
          { status: 200 },
        );
      },
    ) as unknown as typeof fetch;

    const res = await deliverModelRequestsOverHttp({
      baseUrl: "http://meta.local:4949/",
      token: "tok-secret-123",
      requests: docs,
      fetchImpl: fetchMock,
    });
    expect(res.created).toEqual([docs[0]!.id]);
    expect(res.alreadyPresent).toHaveLength(docs.length - 1);
    for (const u of urls) {
      expect(u).not.toMatch(/\/(apply|land|decision)$/);
    }
  });

  it("fails on 409 id collision with different target rather than silently treating as present", async () => {
    const doc: ModelRequestDocument = {
      id: "MC-OMP-test-T",
      title: "t",
      target: "zc_id_a",
      kind: "table",
      evidence: "e",
      requested_by: "u",
      payload: {
        table_name: "zc_id_a",
        name: "a",
        inherits: ["zc_id_object"],
        schema: "isahl",
      },
      status: "proposed",
      created_at: BASE_NOW,
      updated_at: BASE_NOW,
    };
    const fetchMock = vi.fn(async (_url: unknown, init?: RequestInit) =>
      init?.method === "POST"
        ? new Response("", { status: 409 })
        : new Response(
            JSON.stringify({ target: "zc_id_other", kind: "table" }),
            { status: 200 },
          ),
    ) as unknown as typeof fetch;
    await expect(
      deliverModelRequestsOverHttp({
        baseUrl: "http://meta.local:4949",
        token: "t",
        requests: [doc],
        fetchImpl: fetchMock,
      }),
    ).rejects.toThrow(/collision/);
  });
});
