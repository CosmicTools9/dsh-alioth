import {
  chmodSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { runVerifyBridge } from "../src/verify-bridge.ts";
import { registerModelingBridgeTools } from "../src/modeling-tools.ts";

const dirs: string[] = [];
function tmp(): string {
  const d = mkdtempSync(path.join(tmpdir(), "modeling-tools-"));
  dirs.push(d);
  return d;
}
afterEach(() => {
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});

function fakeBridgeBinary(
  dir: string,
  payload: Record<string, unknown>,
): { bin: string; argvFile: string } {
  const bin = path.join(dir, "fake-verify-bridge.sh");
  const argvFile = path.join(dir, "argv.txt");
  const script = [
    "#!/bin/sh",
    `printf '%s\\n' "$@" > ${JSON.stringify(argvFile)}`,
    `printf '%s' ${JSON.stringify(JSON.stringify(payload))}`,
    "",
  ].join("\n");
  writeFileSync(bin, script, "utf8");
  chmodSync(bin, 0o755);
  return { bin, argvFile };
}

describe("modeling tool bridge client & registration", () => {
  it("registers exactly the three modeling bridge tools", () => {
    const names: string[] = [];
    const fakeCtx = {
      tools: { register: (d: { name: string }) => names.push(d.name) },
    };
    registerModelingBridgeTools(fakeCtx as never, tmp(), {
      verifyBridgeBin: "/bin/echo",
    });
    expect(names.sort()).toEqual([
      "alioth_analyze_ontology",
      "alioth_compose_app",
      "alioth_generate_service_api",
    ]);
  });

  it("passes modeling-specific flags to bridge and computes ok from tool success", async () => {
    const dir = tmp();
    const { bin, argvFile } = fakeBridgeBinary(dir, {
      tool: "analyze_ontology",
      success: true,
      data: { flow_plan: "flow-plan.json" },
      error: null,
    });
    const v = await runVerifyBridge(
      dir,
      {
        tool: "analyze_ontology",
        namespace: "OrderNs",
        app: "order-app",
        userDescription: "订单审批",
        goal: "搭建订单应用",
        seedRequirement: "提交订单审批需求",
        catalogJson: path.join(dir, "catalog.json"),
        llmResponseFile: path.join(dir, "llm.json"),
      },
      { binPath: bin, metaRoot: dir },
    );
    expect(v.ok).toBe(true);
    const lines = readFileSync(argvFile, "utf8").trim().split("\n");
    const hasPair = (flag: string, val: string) =>
      lines.includes(flag) && lines[lines.indexOf(flag) + 1] === val;
    expect(lines).toContain("analyze_ontology");
    expect(hasPair("--user-description", "订单审批")).toBe(true);
    expect(hasPair("--seed-requirement", "提交订单审批需求")).toBe(true);
    expect(lines).toContain("--catalog-json");
    expect(lines).toContain("--llm-response-file");
  });

  it("returns ok=false when modeling tool success=false and never inherits verify_artifacts violation_count rule", async () => {
    const dir = tmp();
    const { bin } = fakeBridgeBinary(dir, {
      tool: "compose_app",
      success: false,
      data: null,
      error: "PRECONDITION_FAILED: flow-plan.json 缺失",
    });
    const v = await runVerifyBridge(
      dir,
      { tool: "compose_app", namespace: "OrderNs", app: "order-app" },
      { binPath: bin, metaRoot: dir },
    );
    expect(v.success).toBe(false);
    expect(v.ok).toBe(false);
    expect(v.error).toContain("flow-plan.json");
  });
});
