// ns-local-structure 单测：清单解析（TABLE 行才豁免；COLUMN 行不得被当表）
import { describe, expect, it } from "bun:test";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  NS_LOCAL_MANIFEST,
  loadNsLocalTables,
  nsLocalManifestPaths,
  parseNsLocalTables,
} from "./ns-local-structure";

function seedManifest(root: string, ns: string, body: string): void {
  const dir = join(root, "Pre-Proc", ns, "docs", "model-patches");
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "ns-local-structure.tsv"), body);
}

describe("parseNsLocalTables", () => {
  it("只收 TABLE 行，剥 isahl. 前缀；注释/表头/空行忽略", () => {
    const text = [
      "# ns-local-structure v1 — MAT / mat（生成物；勿手改）",
      "# kind\ttable\tname",
      "",
      "TABLE\tisahl.zc_id_esc-stock-threshold\t",
      "TABLE\tisahl.zc_id_esc-stock-movement",
      "COLUMN\tisahl.zc_id_orde-ahbl\tqk_ata",
    ].join("\n");
    expect(parseNsLocalTables(text)).toEqual([
      "zc_id_esc-stock-threshold",
      "zc_id_esc-stock-movement",
    ]);
  });

  it("COLUMN/INDEX/CONSTRAINT 行的表名不得进入豁免集", () => {
    const text = [
      "COLUMN\tisahl.zc_id_shared\tqk_new",
      "INDEX\tisahl.zc_id_shared\tidx_x",
      "CONSTRAINT\tisahl.zc_id_shared\tck_x",
    ].join("\n");
    expect(parseNsLocalTables(text)).toEqual([]);
  });
});

describe("loadNsLocalTables", () => {
  it("跨 ns 合并去重；无清单目录返回空集", () => {
    const root = mkdtempSync(join(tmpdir(), "ns-local-"));
    seedManifest(root, "MAT", "TABLE\tisahl.zc_id_esc-stock-threshold\t\n");
    seedManifest(
      root,
      "WZ",
      "TABLE\tisahl.zc_id_esc-stock-threshold\t\nTABLE\tisahl.zc_id_wz-local\t\n",
    );
    const tables = loadNsLocalTables(root);
    expect([...tables].sort()).toEqual([
      "zc_id_esc-stock-threshold",
      "zc_id_wz-local",
    ]);

    const empty = mkdtempSync(join(tmpdir(), "ns-local-empty-"));
    expect(loadNsLocalTables(empty).size).toBe(0);
    expect(nsLocalManifestPaths(empty)).toEqual([]);
  });

  it("清单只出现在部分 ns 时，仅返回存在的路径", () => {
    const root = mkdtempSync(join(tmpdir(), "ns-local-partial-"));
    seedManifest(root, "MAT", "TABLE\tisahl.zc_id_esc-media\t\n");
    mkdirSync(join(root, "Pre-Proc", "SE"), { recursive: true });
    const paths = nsLocalManifestPaths(root);
    expect(paths).toHaveLength(1);
    expect(paths[0]!.endsWith(join("Pre-Proc", "MAT", NS_LOCAL_MANIFEST))).toBe(
      true,
    );
  });
});
