import { mkdtemp, readFile, readdir, rm } from "node:fs/promises";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  ensureNamespaceFaces,
  provisionPrototypeRoot,
  removeProvisionedAssets,
  VENDOR_ROOT,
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

  it("declares every workspace=true dependency referenced by vendored crates", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "proto-root-deps-"));
    try {
      const contentRoot = path.join(root, "content");
      provisionPrototypeRoot(path.join(root, "data", "Pre-Proc"), contentRoot);
      const manifest = readFileSync(path.join(contentRoot, "Cargo.toml"), "utf8");
      const depsSection = manifest.split("[workspace.dependencies]")[1]!.split("\n[")[0]!;
      const declared = new Set(
        [...depsSection.matchAll(/^\s*([A-Za-z0-9_-]+)\s*=/gm)].map((m) => m[1]),
      );
      const entries = await readdir(VENDOR_ROOT, { recursive: true });
      const missing = new Set<string>();
      for (const entry of entries) {
        if (!entry.endsWith("Cargo.toml")) continue;
        const text = readFileSync(path.join(VENDOR_ROOT, entry), "utf8");
        for (const m of text.matchAll(/^\s*([A-Za-z0-9_-]+)\s*=\s*\{[^}]*workspace\s*=\s*true/gm)) {
          if (!declared.has(m[1]!)) missing.add(m[1]!);
        }
      }
      expect([...missing].sort()).toEqual([]);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });

  it("marks late-registered user namespaces as ns faces without adding Cargo.toml", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "ns-face-test-"));
    try {
      const preProcRoot = path.join(root, "Pre-Proc");
      mkdirSync(path.join(preProcRoot, "U-early", "Apps"), { recursive: true });
      provisionPrototypeRoot(preProcRoot, path.join(root, "content"));
      mkdirSync(path.join(preProcRoot, "U-late", "Apps"), { recursive: true });
      // Namespace registered AFTER provisionPrototypeRoot: workflow's per-call hook adds face.
      ensureNamespaceFaces(preProcRoot);
      expect(existsSync(path.join(preProcRoot, "U-early", "gateway-host"))).toBe(true);
      expect(existsSync(path.join(preProcRoot, "U-late", "gateway-host"))).toBe(true);
      expect(existsSync(path.join(preProcRoot, "U-late", "Cargo.toml"))).toBe(false);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
});
