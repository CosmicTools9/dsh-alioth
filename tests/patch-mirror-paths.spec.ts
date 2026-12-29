import { describe, expect, it } from "vitest";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
);
const workspaceYaml = readFileSync(
  path.join(repoRoot, "pnpm-workspace.yaml"),
  "utf8",
);
const siblingHarness = path.resolve(repoRoot, "..", "deepseek-harness");

function extractPatchedDependencies(
  src: string,
): Array<{ key: string; target: string }> {
  const out: Array<{ key: string; target: string }> = [];
  const lines = src.split("\n");
  const start = lines.findIndex((l) => l === "patchedDependencies:");
  if (start < 0) return out;
  for (const line of lines.slice(start + 1)) {
    if (line.trim() === "") continue;
    if (!line.startsWith("  ")) break;
    const m = /^ {2}(.+?):\s*(\S+)\s*$/.exec(line);
    if (m) {
      out.push({
        key: m[1]!.replace(/^['"]|['"]$/g, ""),
        target: m[2]!,
      });
    }
  }
  return out;
}

describe("harness patch and link-override paths", () => {
  const patches = extractPatchedDependencies(workspaceYaml);
  const linkTargets = [
    ...workspaceYaml.matchAll(/:\s*'(link:\.\.\/deepseek-harness\/[^']+)'/g),
  ].map((m) => m[1]!.slice(5));

  it("patch keys match their patch filename version when both embed a version", () => {
    for (const { key, target } of patches) {
      const keyVer = key.match(/@([0-9][^@]*)$/)?.[1];
      const fileVer = path.basename(target).match(/@([0-9][^@]*)\.patch$/)?.[1];
      if (keyVer && fileVer) {
        expect(fileVer, `patch key ${key} vs ${target}`).toBe(keyVer);
      }
    }
  });

  // CI (harness-boot action) checks out harness at ../deepseek-harness; local
  // sibling checkouts get the same guard, while standalone checkouts skip it.
  // Guards against declaring patches/links from a different harness generation
  // (e.g. pi-ai@1.11.0 patch path on a harness pin that only carries 1.3.0).
  it.skipIf(!existsSync(path.join(siblingHarness, "patches")))(
    "every declared patch and link override resolves in the sibling harness checkout",
    () => {
      for (const { key, target } of patches) {
        const resolved = target.startsWith("../deepseek-harness")
          ? path.resolve(repoRoot, target)
          : path.resolve(repoRoot, target);
        expect(existsSync(resolved), `${key} → ${target} missing`).toBe(true);
      }
      for (const target of linkTargets) {
        expect(
          existsSync(path.resolve(repoRoot, target)),
          `override target ${target} missing in sibling harness`,
        ).toBe(true);
      }
    },
  );
});
