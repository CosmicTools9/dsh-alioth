import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { IRON_RULES_TEXT } from "@dsh-alioth/skill-alioth";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const VENDOR = path.join(ROOT, "packages/alioth/env-alioth/vendor");

describe("iron rules and design-direction vendor parity with AppAgent", () => {
  it("IRON_RULES_TEXT equals the four numbered lines of vendored iron_rules.md verbatim", () => {
    const raw = readFileSync(
      path.join(VENDOR, "Meta/backend/app-agent/src/skills/iron_rules.md"),
      "utf8",
    );
    const lines = raw.split(/\r?\n/).filter((line) => /^\d+\.\s/.test(line));
    expect(lines).toHaveLength(4);
    expect(IRON_RULES_TEXT).toBe(lines.join("\n"));
  });

  it("vendors scripts/visual-verify.ts and its local sibling dependency for capture-direction gates", () => {
    expect(existsSync(path.join(VENDOR, "scripts/visual-verify.ts"))).toBe(
      true,
    );
    expect(
      existsSync(path.join(VENDOR, "scripts/visual-verify-element-probe.ts")),
    ).toBe(true);
    expect(
      existsSync(
        path.join(
          VENDOR,
          "Meta/backend/app-agent/skill-adapters/scripts/capture-direction.ts",
        ),
      ),
    ).toBe(true);
  });
});
