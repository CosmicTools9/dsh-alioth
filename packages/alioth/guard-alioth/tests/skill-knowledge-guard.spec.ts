import {
  missingToolSurface,
  parseAdapterDocument,
} from "@dsh-alioth/skill-alioth";
import { describe, expect, it } from "vitest";
import {
  ADAPTER_TOOL_TO_DSH,
  MANUAL_ADAPTER_TOOLS,
} from "../../skill-alioth/src/mapping.ts";
import {
  declaredToolSurface,
  readPathsOf,
  readVerdict,
  toolSurfaceVerdict,
} from "../src/surface.ts";

describe("guard surface for consumer knowledge and verification bridge tools", () => {
  it("declaredToolSurface exposes alioth_skill_ref_read when step declares read_file", () => {
    const surface = declaredToolSurface(
      { defaultTools: [] } as never,
      { id: "1.1", tools: ["read_file"] } as never,
    );
    expect(surface).toContain("read");
    expect(surface).toContain("alioth_skill_ref_read");
    const vSurface = declaredToolSurface(
      { defaultTools: [] } as never,
      { id: "1.2", tools: ["visual_verify", "lint_file"] } as never,
    );
    expect(vSurface).toEqual(
      expect.arrayContaining(["alioth_visual_verify", "alioth_lint_file"]),
    );
  });

  it("toolSurfaceVerdict never blocks alioth_* meta bridge tools even in a zero-declared-tool step", () => {
    // Locks in META_TOOL_PREFIX exemption (surface.ts:182): steps WITHOUT these names
    // in adapter YAML `tools:` still pass guard's tool-surface gate — no YAML vocabulary change needed.
    for (const name of [
      "alioth_skill_ref_read",
      "alioth_visual_verify",
      "alioth_lint_file",
    ]) {
      expect(toolSurfaceVerdict(name, []).ok, name).toBe(true);
      expect(toolSurfaceVerdict(name, ["write"]).ok, name).toBe(true);
    }
    expect(toolSurfaceVerdict("non_alioth_unknown_tool", []).ok).toBe(false);
  });

  it("workflow step mapping reports zero missingTools when bridge tools are registered", () => {
    const adapter = parseAdapterDocument(
      [
        "name: bridge-probe",
        "description: probe",
        'version: "1.0"',
        "tracks:",
        "  - name: T",
        "    steps:",
        '      - id: "1.1"',
        '        instruction: "read and verify"',
        "        tools: [read_file, visual_verify, lint_file]",
        "        gates: []",
      ].join("\n"),
      "bridge-probe.yaml",
    );
    const step = adapter.tracks[0]?.steps[0];
    const registered = new Set([
      "read",
      "alioth_skill_ref_read",
      "alioth_visual_verify",
      "alioth_lint_file",
    ]);
    expect(missingToolSurface(adapter, registered)).toEqual([]);
    const harnessTools = (step?.tools ?? [])
      .flatMap((tool) => ADAPTER_TOOL_TO_DSH[tool] ?? [])
      .filter((name) => registered.has(name));
    expect(harnessTools).toEqual(
      expect.arrayContaining([
        "alioth_skill_ref_read",
        "alioth_visual_verify",
        "alioth_lint_file",
      ]),
    );
  });

  it("guard path read fence ignores manifest-whitelisted tool name (tool itself enforces whitelist)", () => {
    expect(
      readPathsOf("alioth_skill_ref_read", { name: "common-infra-first" }),
    ).toBeUndefined();
    expect(ADAPTER_TOOL_TO_DSH.read_file).toContain("alioth_skill_ref_read");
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
