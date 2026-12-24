import { describe, expect, it } from "vitest";
import {
  ADAPTER_TOOL_TO_DSH,
  MANUAL_ADAPTER_TOOLS,
} from "../../skill-alioth/src/mapping.ts";
import {
  declaredToolSurface,
  readPathsOf,
  readVerdict,
} from "../src/surface.ts";

describe("guard surface for consumer knowledge and verification bridge tools", () => {
  it("declaredToolSurface exposes alioth_skill_ref_read when step declares read_file", () => {
    const surface = declaredToolSurface(
      { defaultTools: [] } as never,
      { id: "1.1", tools: ["read_file"] } as never,
    );
    expect(surface).toContain("read");
    expect(surface).toContain("alioth_skill_ref_read");
    // Adapter tools mapped to visual_verify/lint_file bridges also flow through declaredToolSurface.
    const vSurface = declaredToolSurface(
      { defaultTools: [] } as never,
      { id: "1.2", tools: ["visual_verify", "lint_file"] } as never,
    );
    expect(vSurface).toEqual(
      expect.arrayContaining(["alioth_visual_verify", "alioth_lint_file"]),
    );
  });

  it("guard path read fence ignores manifest-whitelisted tool name (tool itself enforces whitelist)", () => {
    // readPathsOf only inspects path args of read/glob/grep/lsp tools — alioth_skill_ref_read
    // never hands filesystem paths to guard, and internally reads ONLY its manifest files.
    expect(
      readPathsOf("alioth_skill_ref_read", { name: "common-infra-first" }),
    ).toBeUndefined();
    expect(ADAPTER_TOOL_TO_DSH.read_file).toContain("alioth_skill_ref_read");
    // Standard read fence still blocks reading arbitrary skill files outside allowed roots.
    const verdict = readVerdict(
      ["/tmp/other/.agents/skills/foo/SKILL.md"],
      "Demo",
      "/work/Pre-Proc",
      "/model",
    );
    expect(verdict.ok).toBe(false);
    expect(MANUAL_ADAPTER_TOOLS.visual_verify).toBeUndefined();
  });
});
