import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import type { PgHandle } from "@dsh-alioth/env-alioth";
import {
  ensureModelSchemaRefDatabase,
  splitDdlStatements,
} from "../src/model-schema-ref.ts";

/** In-memory Postgres cluster model: database name → set of `schema.table` names. */
class FakeCluster {
  readonly dbs = new Map<string, Set<string>>();
  readonly executed: string[] = [];
  createCounter = 0;
  failCreate = false;

  openHandle: (url: string) => Promise<PgHandle> = async (url) => {
    const dbName =
      decodeURIComponent(new URL(url).pathname.slice(1)) || "postgres";
    if (!this.dbs.has(dbName)) this.dbs.set(dbName, new Set());
    const tables = this.dbs.get(dbName) as Set<string>;
    const handle = {
      query: async (text: string, values?: readonly unknown[]) => {
        if (text.includes("information_schema.tables")) {
          const count = [...tables].filter((t) =>
            t.startsWith("isahl."),
          ).length;
          return { rows: [{ n: count }] };
        }
        if (text.startsWith("SELECT 1 FROM pg_database")) {
          const target = String(values?.[0] ?? "");
          return { rows: this.dbs.has(target) ? [{ "?column?": 1 }] : [] };
        }
        if (text.startsWith("CREATE DATABASE")) {
          if (this.failCreate) {
            const err = new Error(
              "permission denied to create database",
            ) as Error & { code?: string };
            err.code = "42501";
            throw err;
          }
          const name = text.match(/"([^"]+)"/)?.[1] ?? "";
          this.createCounter++;
          this.dbs.set(name, new Set());
          return { rows: [] };
        }
        const m = text.match(/CREATE TABLE\s+isahl\.([a-zA-Z0-9_]+)/);
        if (m) {
          this.executed.push(m[1] as string);
          tables.add(`isahl.${m[1]}`);
        }
        return { rows: [] };
      },
      close: async () => {},
    };
    return handle as unknown as PgHandle;
  };
}

const cleanups: Array<() => Promise<void>> = [];
afterAll(async () => {
  for (const fn of cleanups) await fn();
});

async function tempModelDir(with002 = true): Promise<string> {
  const dir = await mkdtemp(path.join(tmpdir(), "ref-db-model-"));
  cleanups.push(() => rm(dir, { recursive: true, force: true }));
  await writeFile(
    path.join(dir, "001_schema.sql"),
    "CREATE SCHEMA IF NOT EXISTS isahl;\n",
  );
  if (with002) {
    await writeFile(
      path.join(dir, "002_isahl_tables.sql"),
      "CREATE TABLE isahl.t_alpha (id int);\nCREATE TABLE isahl.t_beta (note text DEFAULT 'a;b'::text);\n",
    );
  }
  return dir;
}

describe("splitDdlStatements", () => {
  it("splits on statement semicolons while preserving semicolons inside strings and comments", () => {
    const sql =
      "-- comment with ; semicolon\nSET x = 1;\nCREATE TABLE t (v text DEFAULT 'a;b;''c');\n-- tail ;\n";
    const parts = splitDdlStatements(sql);
    expect(parts).toHaveLength(2);
    expect(parts[1]).toContain("'a;b;''c'");
  });

  it("keeps dollar-quoted scripts intact", () => {
    expect(
      splitDdlStatements(
        "CREATE FUNCTION f() RETURNS void AS $$ BEGIN; END $$; SELECT 1;",
      ),
    ).toHaveLength(1);
  });
});

describe("ensureModelSchemaRefDatabase", () => {
  it("reuses a DSN that already carries physical isahl tables without touching DDL", async () => {
    const modelDir = await tempModelDir();
    const cluster = new FakeCluster();
    cluster.dbs.set("ref", new Set(["isahl.orders", "isahl.users"]));
    const res = await ensureModelSchemaRefDatabase({
      adminDatabaseUrl: "postgres://u@127.0.0.1:5432/ref",
      modelDir,
      openHandle: cluster.openHandle,
    });
    expect(res.mode).toBe("existing-db");
    expect(res.tableCount).toBe(2);
    expect(cluster.executed).toEqual([]);
    expect(cluster.dbs.has("ref_model_ref")).toBe(false);
  });

  it("creates a separate <db>_model_ref DB on the instance and loads snapshot DDL without mutating the registry DB", async () => {
    const modelDir = await tempModelDir();
    const cluster = new FakeCluster();
    cluster.dbs.set("dsh_alioth", new Set());
    const adminUrl = "postgres://u@127.0.0.1:5432/dsh_alioth";
    const first = await ensureModelSchemaRefDatabase({
      adminDatabaseUrl: adminUrl,
      modelDir,
      openHandle: cluster.openHandle,
    });
    expect(first.mode).toBe("provisioned-ref");
    expect(first.databaseUrl.endsWith("/dsh_alioth_model_ref")).toBe(true);
    expect(first.tableCount).toBe(2);
    expect(cluster.dbs.get("dsh_alioth")?.size).toBe(0);
    expect(cluster.dbs.get("dsh_alioth_model_ref")?.size).toBe(2);

    // Second call (and concurrent siblings) reuses in-flight / already-populated ref DB with zero re-apply.
    const appliedBefore = cluster.executed.length;
    const second = await ensureModelSchemaRefDatabase({
      adminDatabaseUrl: adminUrl,
      modelDir,
      openHandle: cluster.openHandle,
    });
    expect(second.tableCount).toBe(2);
    expect(cluster.executed.length).toBe(appliedBefore);
  });

  it("fails clearly when 002 SQL is absent or CREATE DATABASE is unauthorized, without caching failures", async () => {
    const modelDir = await tempModelDir(false);
    const cluster = new FakeCluster();
    cluster.dbs.set("reg", new Set());
    await expect(
      ensureModelSchemaRefDatabase({
        adminDatabaseUrl: "postgres://u@127.0.0.1:5432/reg",
        modelDir,
        openHandle: cluster.openHandle,
      }),
    ).rejects.toThrow("002_isahl_tables.sql");

    // Failure must not poison cache: supplying DDL afterwards succeeds on retry with same key.
    await writeFile(
      path.join(modelDir, "002_isahl_tables.sql"),
      "CREATE TABLE isahl.after_retry (id int);\n",
    );
    const retry = await ensureModelSchemaRefDatabase({
      adminDatabaseUrl: "postgres://u@127.0.0.1:5432/reg",
      modelDir,
      openHandle: cluster.openHandle,
    });
    expect(retry.tableCount).toBe(1);

    const locked = new FakeCluster();
    locked.dbs.set("reg_locked", new Set());
    locked.failCreate = true;
    await expect(
      ensureModelSchemaRefDatabase({
        adminDatabaseUrl: "postgres://u@127.0.0.1:5432/reg_locked",
        modelDir,
        openHandle: locked.openHandle,
      }),
    ).rejects.toThrow("permission denied");
    locked.failCreate = false;
    const recovered = await ensureModelSchemaRefDatabase({
      adminDatabaseUrl: "postgres://u@127.0.0.1:5432/reg_locked",
      modelDir,
      openHandle: locked.openHandle,
    });
    expect(recovered.tableCount).toBe(1);
  });
});
