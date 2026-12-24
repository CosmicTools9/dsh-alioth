/**
 * Consumption-side entity provenance ledger and Meta `ModelRequest` export bridge.
 *
 * `alioth_entity_write` registers entities on existing physical tables in the LOCAL dsh
 * registry (`isahl_meta`) only; those rows never travel inside `Pre-Proc` files and are
 * never auto-applied to Meta. This module records their origin in a JSON ledger under
 * `dataRoot` (surviving `resetRegistry`, which drops DB schemas only), maps them to Meta's
 * official `ModelRequest` (`CollectionCreate` / `FieldCreate` payloads, `status: proposed`,
 * no `execution` SQL), and emits either a source-package `.planning/model-requests/` bundle
 * (with a live `TABLE_EXISTS` precheck importer script) or an explicit HTTP delivery to
 * `POST /api/meta/model-requests` (never `/apply` or `/land`).
 */

import { createHash } from "node:crypto";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import path from "node:path";
import type { EntitySpec, FieldSpec } from "./entity-validate.ts";
import { PHYSICAL_TABLE_PARENTS } from "./entity-validate.ts";

type ProvenanceStatus = "pending" | "landed-upstream";

export interface CollectionCreatePayload {
  readonly table_name: string;
  readonly name: string;
  readonly description?: string;
  readonly inherits: readonly string[];
  readonly schema: "isahl";
}

export interface FieldCreatePayload {
  readonly collection_id: string;
  readonly name: string;
  readonly display_name: string;
  readonly field_type: string;
  readonly is_nullable: boolean;
  readonly reference_config?: {
    readonly target_table: string;
    readonly local_key?: string;
    readonly junction_table?: string;
  };
}

interface UnmappedProvenanceField {
  readonly name: string;
  readonly reason: string;
}

export interface EntityProvenanceEntry {
  readonly id: string;
  readonly table: string;
  readonly name: string;
  readonly inherits: readonly string[];
  readonly category?: string;
  readonly collection: CollectionCreatePayload;
  readonly fieldPayloads: readonly FieldCreatePayload[];
  readonly unmappedFields: readonly UnmappedProvenanceField[];
  /** Original validated spec retained so local rows can be re-registered after registry resets. */
  readonly spec: EntitySpec;
  readonly namespace: string | null;
  readonly createdBy: string;
  readonly createdAt: string;
  readonly specHash: string;
  readonly status: ProvenanceStatus;
  readonly exportedRequestIds: readonly string[];
}

export interface EntityProvenanceLedger {
  readonly version: 1;
  readonly entries: readonly EntityProvenanceEntry[];
}

export interface ModelRequestDocument {
  readonly id: string;
  readonly title: string;
  readonly target: string;
  readonly kind: "table" | "field";
  readonly evidence: string;
  readonly requested_by: string;
  readonly payload: CollectionCreatePayload | FieldCreatePayload;
  readonly status: "proposed";
  readonly created_at: string;
  readonly updated_at: string;
}

interface BlockedModelRequest {
  readonly entryId: string;
  readonly table: string;
  readonly reason: string;
  readonly missingParents: readonly string[];
}

export interface ModelRequestBundleManifest {
  readonly version: 1;
  readonly generatedAt: string;
  readonly applyOrder: readonly string[];
  readonly blockedRequests: readonly BlockedModelRequest[];
  readonly skippedExistingTables: readonly string[];
  readonly unmappedFields: readonly {
    readonly table: string;
    readonly name: string;
    readonly reason: string;
  }[];
  readonly idempotencyPrecheck: {
    readonly note: string;
    readonly sql: string;
  };
}

export function bareTableName(table: string): string {
  let t = table.trim();
  if (t.startsWith("isahl.")) t = t.slice("isahl.".length);
  return t.replaceAll('"', "");
}

export function provenanceLedgerPath(dataRoot: string): string {
  return path.join(dataRoot, "entity-provenance.json");
}

function fieldTypeForDataType(dataType: string): string | null {
  switch (dataType.trim().toLowerCase()) {
    case "int8":
    case "bigint":
    case "bigserial":
    case "int8range":
      return "bigint";
    case "int2":
    case "int4":
    case "integer":
    case "int":
    case "smallint":
    case "serial":
      return "integer";
    case "numeric":
    case "decimal":
    case "float4":
    case "float8":
    case "real":
      return "decimal";
    case "bool":
    case "boolean":
      return "boolean";
    case "timestamp":
    case "timestamptz":
    case "timestamp with time zone":
    case "timestamp without time zone":
      return "timestamp";
    case "date":
      return "date";
    case "jsonb":
    case "json":
      return "jsonb";
    case "_text":
    case "_varchar":
    case "text[]":
    case "array":
      return "array";
    case "text":
    case "varchar":
    case "character varying":
    case "char":
    case "uuid":
    case "bpchar":
      return "text";
    default:
      return null;
  }
}

function mapFieldPayload(
  table: string,
  field: FieldSpec,
): { payload: FieldCreatePayload | null; reason: string | null } {
  if (field.category === "computed" || field.category === "auto") {
    return {
      payload: null,
      reason: `字段类别 ${field.category} 无直接 FieldCreate 映射，需模型中心人工设计`,
    };
  }
  if (field.category === "reference") {
    // Explicitly emit Meta ReferenceConfig so normalize_reference_field_type can
    // normalize it to m2o (local_key) or m2n (junction_table) at /land time.
    const target = field.reference?.targetTable
      ? bareTableName(field.reference.targetTable).trim()
      : "";
    if (target === "") {
      return {
        payload: null,
        reason:
          "reference 字段缺 targetTable，无法构造 Meta reference_config，需模型中心人工设计",
      };
    }
    const base = {
      collection_id: table,
      name: field.name,
      display_name: field.title?.trim() || field.name,
      field_type: "reference",
      is_nullable: !(field.required ?? false),
    };
    const junctionTable = field.reference?.junctionTable?.trim();
    return {
      payload: junctionTable
        ? {
            ...base,
            reference_config: { target_table: target, junction_table: junctionTable },
          }
        : {
            ...base,
            reference_config: {
              target_table: target,
              local_key: field.reference?.localKey?.trim() || field.name,
            },
          },
      reason: null,
    };
  }
  const mappedType = fieldTypeForDataType(field.dataType);
  if (mappedType === null) {
    return {
      payload: null,
      reason: `dataType "${field.dataType}" 不在安全 FieldCreate.field_type 白名单`,
    };
  }
  return {
    payload: {
      collection_id: table,
      name: field.name,
      display_name: field.title?.trim() || field.name,
      field_type: mappedType,
      is_nullable: !(field.required ?? false),
    },
    reason: null,
  };
}

/** Build one provenance ledger entry (pure; performs no I/O). */
export function buildEntityProvenanceEntry(
  spec: EntitySpec,
  options?: {
    readonly category?: string;
    readonly namespace?: string | null;
    readonly createdBy?: string;
    readonly nowIso?: string;
  },
): EntityProvenanceEntry {
  const table = bareTableName(spec.table);
  const specHash = createHash("sha256")
    .update(
      JSON.stringify({
        table,
        name: spec.name,
        inherits: spec.inherits,
        fields: spec.fields,
      }),
    )
    .digest("hex");
  const fieldPayloads: FieldCreatePayload[] = [];
  const unmappedFields: UnmappedProvenanceField[] = [];
  for (const field of spec.fields) {
    const mapped = mapFieldPayload(table, field);
    if (mapped.payload !== null) fieldPayloads.push(mapped.payload);
    else
      unmappedFields.push({
        name: field.name,
        reason: mapped.reason ?? "unmapped",
      });
  }
  const collection: CollectionCreatePayload = {
    table_name: table,
    name: spec.name,
    ...(options?.category !== undefined && options.category.trim() !== ""
      ? { description: options.category }
      : {}),
    inherits: spec.inherits.map(bareTableName),
    schema: "isahl",
  };
  return {
    id: `EP-${specHash.slice(0, 12)}`,
    table,
    name: spec.name,
    inherits: collection.inherits,
    ...(options?.category !== undefined ? { category: options.category } : {}),
    collection,
    fieldPayloads,
    unmappedFields,
    spec: { ...spec, table, inherits: collection.inherits },
    namespace: options?.namespace ?? null,
    createdBy: options?.createdBy ?? "dsh-alioth",
    createdAt: options?.nowIso ?? new Date().toISOString(),
    specHash,
    status: "pending",
    exportedRequestIds: [],
  };
}

function isNodeErrorCode(error: unknown, code: string): boolean {
  return (
    error !== null &&
    typeof error === "object" &&
    "code" in error &&
    error.code === code
  );
}

export async function readEntityProvenanceLedger(
  filePath: string,
): Promise<EntityProvenanceLedger> {
  let raw: string;
  try {
    raw = await readFile(filePath, "utf8");
  } catch (error) {
    if (isNodeErrorCode(error, "ENOENT")) return { version: 1, entries: [] };
    throw error;
  }
  const parsed = JSON.parse(raw) as EntityProvenanceLedger;
  if (
    parsed === null ||
    typeof parsed !== "object" ||
    parsed.version !== 1 ||
    !Array.isArray(parsed.entries)
  ) {
    throw new Error(
      `entity provenance ledger at ${filePath} has invalid shape (expected version 1 entries[])`,
    );
  }
  return parsed;
}

export async function writeEntityProvenanceLedger(
  filePath: string,
  ledger: EntityProvenanceLedger,
): Promise<void> {
  await mkdir(path.dirname(filePath), { recursive: true });
  const tmp = path.join(
    path.dirname(filePath),
    `.${path.basename(filePath)}.${process.pid}.${Date.now()}.tmp`,
  );
  await writeFile(tmp, `${JSON.stringify(ledger, null, 2)}\n`, { mode: 0o600 });
  await rename(tmp, filePath);
}

/** Upsert by `table`; identical specHash preserves creation/export metadata, changed spec resets to pending. */
export async function recordEntityProvenance(
  filePath: string,
  entry: EntityProvenanceEntry,
): Promise<EntityProvenanceEntry> {
  const ledger = await readEntityProvenanceLedger(filePath);
  const existing = ledger.entries.find((e) => e.table === entry.table);
  const merged: EntityProvenanceEntry =
    existing !== undefined && existing.specHash === entry.specHash
      ? {
          ...entry,
          id: existing.id,
          createdAt: existing.createdAt,
          exportedRequestIds: existing.exportedRequestIds,
          status: existing.status,
        }
      : entry;
  const nextEntries =
    existing === undefined
      ? [...ledger.entries, merged]
      : ledger.entries.map((e) => (e.table === entry.table ? merged : e));
  await writeEntityProvenanceLedger(filePath, {
    version: 1,
    entries: nextEntries,
  });
  return merged;
}

/** Pure: mark entries whose tables already exist in a remote Meta registry as `landed-upstream`. */
export function reconcileLandedProvenance(
  ledger: EntityProvenanceLedger,
  remoteExistingTables: ReadonlySet<string>,
): EntityProvenanceLedger {
  return {
    version: 1,
    entries: ledger.entries.map((e) =>
      e.status !== "landed-upstream" &&
      (remoteExistingTables.has(e.table) ||
        remoteExistingTables.has(bareTableName(e.table)))
        ? { ...e, status: "landed-upstream" as const }
        : e,
    ),
  };
}

/** Pure: pending ledger tables currently missing from local `meta_collections` (e.g. after `resetRegistry`). */
export function listMissingLocalProvenance(
  ledger: EntityProvenanceLedger,
  localExistingTables: ReadonlySet<string>,
): readonly string[] {
  return ledger.entries
    .filter((e) => e.status === "pending" && !localExistingTables.has(e.table))
    .map((e) => e.table);
}

function topoSortTables(
  entries: readonly EntityProvenanceEntry[],
): EntityProvenanceEntry[] {
  const byTable = new Map(entries.map((e) => [e.table, e] as const));
  const done = new Set<string>();
  const visiting = new Set<string>();
  const out: EntityProvenanceEntry[] = [];
  const visit = (entry: EntityProvenanceEntry): void => {
    if (done.has(entry.table) || visiting.has(entry.table)) return;
    visiting.add(entry.table);
    for (const parent of entry.inherits.map(bareTableName)) {
      const p = byTable.get(parent);
      if (p !== undefined) visit(p);
    }
    visiting.delete(entry.table);
    done.add(entry.table);
    out.push(entry);
  };
  for (const entry of [...entries].sort((a, b) =>
    a.table.localeCompare(b.table),
  ))
    visit(entry);
  return out;
}

/**
 * Build `.planning/model-requests/` export files + manifest for ONLY the app's referenced tables.
 * Unreferenced ledger entries are NEVER included (prevents cross-app/cross-tenant leakage).
 */
export function buildModelRequestBundle(options: {
  readonly entries: readonly EntityProvenanceEntry[];
  readonly referencedTables: readonly string[];
  readonly knownParentTables?: ReadonlySet<string>;
  readonly existingRemoteTables?: ReadonlySet<string>;
  readonly nowIso?: string;
}): {
  readonly files: Record<string, string>;
  readonly manifest: ModelRequestBundleManifest;
} {
  const nowIso = options.nowIso ?? new Date().toISOString();
  const knownParents =
    options.knownParentTables ?? new Set(PHYSICAL_TABLE_PARENTS.keys());
  const referenced = new Set(options.referencedTables.map(bareTableName));
  const candidateByTable = new Map<string, EntityProvenanceEntry>();
  for (const e of options.entries) {
    if (e.status !== "landed-upstream" && referenced.has(e.table))
      candidateByTable.set(e.table, e);
  }

  const blockedRequests: BlockedModelRequest[] = [];
  const skippedExistingTables: string[] = [];
  const unmappedFields: { table: string; name: string; reason: string }[] = [];
  const activeEntries: EntityProvenanceEntry[] = [];
  for (const entry of candidateByTable.values()) {
    if (options.existingRemoteTables?.has(entry.table) === true) {
      skippedExistingTables.push(entry.table);
      continue;
    }
    const missingParents = entry.inherits
      .map(bareTableName)
      .filter(
        (parent) =>
          !candidateByTable.has(parent) &&
          !knownParents.has(parent) &&
          options.existingRemoteTables?.has(parent) !== true,
      );
    if (missingParents.length > 0) {
      blockedRequests.push({
        entryId: entry.id,
        table: entry.table,
        reason: `继承父表未在已知物理基表或目标 Meta meta_collections 中登记：${missingParents.join(", ")}`,
        missingParents,
      });
      continue;
    }
    activeEntries.push(entry);
    for (const f of entry.unmappedFields) {
      unmappedFields.push({
        table: entry.table,
        name: f.name,
        reason: f.reason,
      });
    }
  }

  const files: Record<string, string> = {};
  const applyOrder: string[] = [];
  for (const entry of topoSortTables(activeEntries)) {
    const tableId = `MC-OMP-${entry.specHash.slice(0, 10)}-T`;
    const tableReq: ModelRequestDocument = {
      id: tableId,
      title: `外部消费侧实体登记：${entry.name}（${entry.table}）`,
      target: entry.table,
      kind: "table",
      evidence: `dsh-alioth alioth_entity_write 本地实体登记（specHash=${entry.specHash}）；目标为既有物理表 ${entry.table}，不改 isahl DDL；inherits=[${entry.inherits.join(", ")}]`,
      requested_by: `external-omp:${entry.createdBy}`,
      payload: entry.collection,
      status: "proposed",
      created_at: nowIso,
      updated_at: nowIso,
    };
    files[`.planning/model-requests/${tableId}.json`] =
      `${JSON.stringify(tableReq, null, 2)}\n`;
    applyOrder.push(tableId);

    entry.fieldPayloads.forEach((fp, index) => {
      const fieldId = `MC-OMP-${entry.specHash.slice(0, 10)}-F${index}`;
      const fieldDoc: ModelRequestDocument = {
        id: fieldId,
        title: `外部消费侧字段登记：${entry.table}.${fp.name}`,
        target: `${entry.table}.${fp.name}`,
        kind: "field",
        evidence: `外部实体 ${entry.table} 的字段声明（is_nullable=${String(fp.is_nullable)}；reference 目标与物理列对应请模型中心核对）`,
        requested_by: `external-omp:${entry.createdBy}`,
        payload: fp,
        status: "proposed",
        created_at: nowIso,
        updated_at: nowIso,
      };
      files[`.planning/model-requests/${fieldId}.json`] =
        `${JSON.stringify(fieldDoc, null, 2)}\n`;
      applyOrder.push(fieldId);
    });
  }

  const manifest: ModelRequestBundleManifest = {
    version: 1,
    generatedAt: nowIso,
    applyOrder,
    blockedRequests,
    skippedExistingTables,
    unmappedFields,
    idempotencyPrecheck: {
      note: "先以只读方式查询目标 Meta isahl_meta.meta_collections 排除已存在 table_name（已存在表不重复提 table 申请，其字段申请也留给人工核对），再将 proposed JSON 原子写入 <Meta>/.planning/model-requests/。永不自动执行 /apply 或 /land。",
      sql: "SET default_transaction_read_only = on; SET statement_timeout = '30s'; SELECT table_name FROM isahl_meta.meta_collections",
    },
  };
  files[".planning/model-requests/manifest.json"] =
    `${JSON.stringify(manifest, null, 2)}\n`;
  files[".planning/model-requests/import-model-requests.mjs"] =
    IMPORT_MODEL_REQUESTS_SCRIPT;
  return { files, manifest };
}

/** Exact `CreateModelRequest` POST body for Meta `POST /api/meta/model-requests`. */
export function toCreateModelRequestBody(
  doc: ModelRequestDocument,
): Record<string, unknown> {
  return {
    id: doc.id,
    title: doc.title,
    target: doc.target,
    kind: doc.kind,
    evidence: doc.evidence,
    requested_by: doc.requested_by,
    payload: doc.payload,
  };
}

export interface HttpDeliveryResult {
  readonly created: readonly string[];
  readonly alreadyPresent: readonly string[];
}

/**
 * Explicit HTTP delivery to Meta `POST /api/meta/model-requests` (`proposed` only).
 * On 409 (deterministic id already exists) verifies via GET that target/kind match, else fails.
 * NEVER calls `/decision`, `/apply`, or `/land`. Token is never echoed in error text.
 */
export async function deliverModelRequestsOverHttp(options: {
  readonly baseUrl: string;
  readonly token: string;
  readonly requests: readonly ModelRequestDocument[];
  readonly fetchImpl?: typeof fetch;
}): Promise<HttpDeliveryResult> {
  const fetchFn = options.fetchImpl ?? fetch;
  const u = new URL(options.baseUrl);
  let pathname = u.pathname;
  while (pathname.endsWith("/")) pathname = pathname.slice(0, -1);
  if (!pathname.endsWith("/api/meta/model-requests"))
    pathname = `${pathname}/api/meta/model-requests`;
  u.pathname = pathname;
  u.search = "";
  u.hash = "";
  const base = u.toString().replace(/\/$/, "");
  const headers = {
    Authorization: `Bearer ${options.token}`,
    "Content-Type": "application/json",
  };
  const created: string[] = [];
  const alreadyPresent: string[] = [];
  for (const doc of options.requests) {
    const res = await fetchFn(base, {
      method: "POST",
      headers,
      body: JSON.stringify(toCreateModelRequestBody(doc)),
    });
    if (res.status === 201 || res.status === 200) {
      created.push(doc.id);
      continue;
    }
    if (res.status === 409) {
      const check = await fetchFn(`${base}/${encodeURIComponent(doc.id)}`, {
        method: "GET",
        headers: {
          Authorization: options.token === "" ? "" : `Bearer ${options.token}`,
        },
      });
      if (check.ok) {
        const existing = (await check.json()) as {
          target?: unknown;
          kind?: unknown;
        };
        if (existing.target === doc.target && existing.kind === doc.kind) {
          alreadyPresent.push(doc.id);
          continue;
        }
        throw new Error(
          `ModelRequest id collision with different target/kind on Meta: ${doc.id}`,
        );
      }
    }
    throw new Error(
      `POST model-request ${doc.id} failed with HTTP ${res.status} (not applying or landing)`,
    );
  }
  return { created, alreadyPresent };
}

/** Self-contained Node ESM importer shipped inside the source package. Zero npm imports. */
const IMPORT_MODEL_REQUESTS_SCRIPT = `#!/usr/bin/env node
// Import external ModelRequest JSON files into <AliothMeta>/.planning/model-requests/ with a
// live read-only TABLE_EXISTS precheck. Writes proposed JSON files ONLY — never runs SQL DDL/DML,
// never calls Meta /apply or /land.
import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const selfDir = path.dirname(fileURLToPath(import.meta.url))
const argv = process.argv.slice(2)
const flag = (name) => {
  const i = argv.indexOf(name)
  return i >= 0 ? argv[i + 1] : undefined
}
const targetDir = flag('--target-dir') ?? process.cwd()
const dbUrl = flag('--database-url') ?? process.env.META_READONLY_DATABASE_URL ?? ''
const allowNoDb = argv.includes('--no-db-precheck')
if (!allowNoDb && dbUrl === '') {
  console.error('Refusing import without a read-only precheck DSN (--database-url or META_READONLY_DATABASE_URL). Pass --no-db-precheck only after manual TABLE_EXISTS review.')
  process.exit(2)
}
const manifest = JSON.parse(fs.readFileSync(path.join(selfDir, 'manifest.json'), 'utf8'))
const existing = new Set()
if (dbUrl !== '') {
  const sql = "SET default_transaction_read_only = on; SET statement_timeout = '30s'; SELECT table_name FROM isahl_meta.meta_collections"
  const psql = spawnSync('psql', [dbUrl, '-X', '-At', '-v', 'ON_ERROR_STOP=1', '-c', sql], { encoding: 'utf8', env: process.env })
  if (psql.status !== 0) {
    console.error('psql TABLE_EXISTS precheck failed:', (psql.stderr || '').slice(-500))
    process.exit(3)
  }
  for (const line of (psql.stdout || '').split('\\n')) {
    const t = line.trim()
    if (t !== '') existing.add(t)
  }
}
const destDir = path.join(targetDir, '.planning', 'model-requests')
fs.mkdirSync(destDir, { recursive: true })
const skippedExistingTables = new Set(manifest.skippedExistingTables || [])
const written = []
const skippedExisting = []
const skippedFieldsOfExisting = []
const skippedMissingParents = []
const skippedChildOfSkipped = new Set()
const presentTables = new Set(existing)
for (const id of manifest.applyOrder) {
  const src = path.join(selfDir, id + '.json')
  if (!fs.existsSync(src)) continue
  const raw = fs.readFileSync(src, 'utf8')
  const doc = JSON.parse(raw)
  if (doc.status !== 'proposed' || typeof doc.created_at !== 'string' || typeof doc.updated_at !== 'string') {
    console.error('Invalid ModelRequest document (requires proposed + created_at/updated_at):', id)
    process.exit(4)
  }
  if (doc.kind === 'table') {
    if (existing.has(doc.payload.table_name)) {
      skippedExistingTables.add(doc.payload.table_name)
      skippedExisting.push(doc.id)
      skippedChildOfSkipped.add(doc.payload.table_name)
      continue
    }
    if (skippedChildOfSkipped.has(doc.payload.table_name)) {
      skippedMissingParents.push({ id: doc.id, table: doc.payload.table_name, reason: 'ancestor table skipped' })
      skippedChildOfSkipped.add(doc.payload.table_name)
      continue
    }
    const missingParents = (Array.isArray(doc.payload.inherits) ? doc.payload.inherits : []).map(String).filter(p => !presentTables.has(p))
    if (missingParents.length > 0) {
      skippedMissingParents.push({ id: doc.id, table: doc.payload.table_name, missingParents })
      skippedChildOfSkipped.add(doc.payload.table_name)
      continue
    }
    presentTables.add(doc.payload.table_name)
  }
  if (doc.kind === 'field' && skippedChildOfSkipped.has(doc.payload.collection_id)) {
    skippedFieldsOfExisting.push(doc.id)
    continue
  }
  const dest = path.join(destDir, doc.id + '.json')
  if (fs.existsSync(dest)) {
    if (fs.readFileSync(dest, 'utf8') !== raw) {
      console.error('Refusing to overwrite differing existing ModelRequest:', dest)
      process.exit(5)
    }
    continue
  }
  const tmp = dest + '.tmp-' + process.pid
  fs.writeFileSync(tmp, raw)
  fs.renameSync(tmp, dest)
  written.push(doc.id)
}
console.log(JSON.stringify({ written, skippedExisting, skippedFieldsOfExisting, skippedMissingParents, blockedRequests: (manifest.blockedRequests || []).map(b => b.table) }, null, 2))
`;
