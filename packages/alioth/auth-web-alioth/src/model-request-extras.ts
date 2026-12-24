/**
 * Bridge the app-scoped entity references to provenance ModelRequest attachments for
 * `collectSourcePackage` — never leaks unrelated ledger entries of other apps/users.
 */

import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import path from "node:path";
import type { Context } from "@deepseek-ai/cordis";
import {
  buildModelRequestBundle,
  provenanceLedgerPath,
  readEntityProvenanceLedger,
  type ModelRequestBundleManifest,
} from "@dsh-alioth/skill-alioth";

/** Resolve provenance dataRoot from `ctx.aliothEnv.dataRoot()` when mounted, else env/default. */
export function resolveProvenanceDataRoot(ctx: Context): string {
  const env: unknown = ctx.get("aliothEnv");
  if (
    env !== null &&
    typeof env === "object" &&
    "dataRoot" in env &&
    typeof env.dataRoot === "function"
  ) {
    const root = env.dataRoot();
    if (typeof root === "string" && root !== "") return root;
  }
  return (
    process.env.ALIOTH_DATA_ROOT ??
    path.join(
      process.env.XDG_DATA_HOME ?? path.join(homedir(), ".local", "share"),
      "dsh-alioth",
    )
  );
}

/** Referenced entity tables/names declared in this app's own `flow-plan.json`. */
async function appReferencedEntityKeys(
  appDir: string,
): Promise<readonly string[]> {
  const raw = await readFile(path.join(appDir, "flow-plan.json"), "utf8").catch(
    () => null,
  );
  if (raw === null) return [];
  const plan: unknown = JSON.parse(raw);
  if (typeof plan !== "object" || plan === null || Array.isArray(plan)) return [];
  const known = "knownEntities" in plan
    ? plan.knownEntities
    : ("known_entities" in plan ? plan.known_entities : undefined);
  if (!Array.isArray(known)) return [];
  return known.filter(
    (item): item is string => typeof item === "string" && item.trim() !== "",
  );
}

/**
 * Build the `.planning/model-requests/` attachments for one app download.
 * Only ledger entries matching the app's own referenced entities are included;
 * an app with no determinable references gets ZERO provenance attachments (fail-closed).
 */
export async function collectModelRequestPackageExtras(
  appDir: string,
  dataRoot: string,
): Promise<{
  readonly extras: Record<string, string>;
  readonly manifest: ModelRequestBundleManifest | null;
}> {
  const refs = await appReferencedEntityKeys(appDir);
  if (refs.length === 0) return { extras: {}, manifest: null };
  const refSet = new Set(refs);
  const ledger = await readEntityProvenanceLedger(
    provenanceLedgerPath(dataRoot),
  );
  const matchedTables = ledger.entries
    .filter((e) => refSet.has(e.table) || refSet.has(e.name))
    .map((e) => e.table);
  if (matchedTables.length === 0) return { extras: {}, manifest: null };
  const bundle = buildModelRequestBundle({
    entries: ledger.entries,
    referencedTables: matchedTables,
  });
  return { extras: bundle.files, manifest: bundle.manifest };
}
