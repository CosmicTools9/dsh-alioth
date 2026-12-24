import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  buildEntityProvenanceEntry,
  provenanceLedgerPath,
  writeEntityProvenanceLedger,
} from "@dsh-alioth/skill-alioth";
import {
  collectSourcePackage,
  isSourcePackagePath,
} from "../src/source-package.ts";
import { collectModelRequestPackageExtras } from "../src/model-request-extras.ts";
import { isPrototypePath, prototypeUrl } from "../src/prototypes.ts";
import { appPrototypeRel, prototypePreviewUrl } from "@dsh-alioth/skill-alioth";

const dirs: string[] = [];
function tempDir(tag: string): string {
  const d = mkdtempSync(path.join(tmpdir(), `srcpkg-mr-${tag}-`));
  dirs.push(d);
  return d;
}
afterEach(() => {
  while (dirs.length > 0) rmSync(dirs.pop()!, { recursive: true, force: true });
});

describe("prototype preview URL single source", () => {
  it("console prototypeUrl equals skill helper and decoded path passes isPrototypePath", () => {
    const rel = appPrototypeRel("Demo", "shop");
    const url = prototypeUrl(rel);
    expect(url).toBe(prototypePreviewUrl(rel));
    const decodedRel = decodeURIComponent(url.slice("/preview/".length));
    expect(decodedRel).toBe(rel);
    expect(isPrototypePath(decodedRel)).toBe(true);
  });
});

describe("source-package model-request attachments", () => {
  it("allowlist permits only .planning/model-requests json/mjs files and enforces byte cap on extras", async () => {
    expect(isSourcePackagePath(".planning/model-requests/MC-1.json")).toBe(
      true,
    );
    expect(
      isSourcePackagePath(".planning/model-requests/import-model-requests.mjs"),
    ).toBe(true);
    expect(isSourcePackagePath(".planning/model-requests/evil.sql")).toBe(
      false,
    );
    expect(isSourcePackagePath(".planning/secrets.json")).toBe(false);
    expect(isSourcePackagePath(".planning/model-requests/nested/x.json")).toBe(
      false,
    );

    const appDir = tempDir("app");
    writeFileSync(path.join(appDir, "app.json"), '{"code":"a"}');
    await expect(
      collectSourcePackage(appDir, "a", 10, {
        ".planning/model-requests/a.json": '{"long":"1234567890"}',
      }),
    ).rejects.toThrow(/over the 10 byte cap/);
  });

  it("collectModelRequestPackageExtras attaches only entities referenced by this app (zero cross-app leak)", async () => {
    const root = tempDir("root");
    const appDir = path.join(root, "Pre-Proc", "Demo", "Apps", "shop-app");
    mkdirSync(appDir, { recursive: true });
    writeFileSync(path.join(appDir, "app.json"), '{"code":"shop-app"}');
    writeFileSync(
      path.join(appDir, "flow-plan.json"),
      JSON.stringify({ knownEntities: ["zc_id_order_entity"] }),
    );

    const dataRoot = tempDir("data");
    const mine = buildEntityProvenanceEntry({
      table: "zc_id_order_entity",
      name: "订单实体",
      inherits: ["zc_id_object"],
      fields: [],
    });
    const theirs = buildEntityProvenanceEntry({
      table: "zc_id_secret_hr",
      name: "薪酬机密实体",
      inherits: ["zc_id_object"],
      fields: [],
    });
    await writeEntityProvenanceLedger(provenanceLedgerPath(dataRoot), {
      version: 1,
      entries: [mine, theirs],
    });

    const { extras, manifest } = await collectModelRequestPackageExtras(
      appDir,
      dataRoot,
    );
    expect(manifest).not.toBeNull();
    const serialized = JSON.stringify(extras);
    expect(serialized).toContain("zc_id_order_entity");
    expect(serialized).not.toContain("zc_id_secret_hr");
    expect(serialized).not.toContain("薪酬机密实体");

    // Full package integration: entries appear inside zip with <appCode>/ prefix and pass allowlist
    const pkg = await collectSourcePackage(
      appDir,
      "shop-app",
      undefined,
      extras,
    );
    expect(
      pkg.entries.some((e) =>
        e.name.startsWith("shop-app/.planning/model-requests/"),
      ),
    ).toBe(true);
  });

  it("returns zero extras when app has no flow-plan references (fail-closed)", async () => {
    const root = tempDir("no-ref");
    const appDir = path.join(root, "Apps", "empty-app");
    mkdirSync(appDir, { recursive: true });
    const dataRoot = tempDir("data2");
    const e = buildEntityProvenanceEntry({
      table: "zc_id_a",
      name: "A",
      inherits: ["zc_id_object"],
      fields: [],
    });
    await writeEntityProvenanceLedger(provenanceLedgerPath(dataRoot), {
      version: 1,
      entries: [e],
    });
    const res = await collectModelRequestPackageExtras(appDir, dataRoot);
    expect(res.extras).toEqual({});
    expect(res.manifest).toBeNull();
  });
});
