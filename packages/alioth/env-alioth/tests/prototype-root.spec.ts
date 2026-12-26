import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  provisionPrototypeRoot,
  removeProvisionedAssets,
} from "../src/prototype-root.ts";

describe("provisionPrototypeRoot standalone content root", () => {
  it("materializes reference docs and a Cargo workspace manifest with workspace.lints.cargo", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "proto-root-test-"));
    try {
      const preProcRoot = path.join(root, "data", "Pre-Proc");
      const contentRoot = path.join(root, "content");
      provisionPrototypeRoot(preProcRoot, contentRoot);
      const manifest = await readFile(
        path.join(contentRoot, "Cargo.toml"),
        "utf8",
      );
      expect(manifest).toContain("[workspace.lints.cargo]");
      expect(manifest).toContain('unused_workspace_dependencies = "allow"');
      expect(manifest).toContain("[workspace.package]");
      // Adapter reference_paths (`docs/specs/...`) must exist on disk in contentRoot.
      expect(
        await readFile(
          path.join(contentRoot, "docs/specs/BLOCK_SCHEMA.md"),
          "utf8",
        ),
      ).toContain("BLOCK");
      removeProvisionedAssets(contentRoot);
      await expect(
        readFile(path.join(contentRoot, "docs/specs/BLOCK_SCHEMA.md"), "utf8"),
      ).rejects.toThrow();
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
});
