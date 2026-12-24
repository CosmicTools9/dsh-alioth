/**
 * Deterministic Rust service codegen bridge client (`ontology-gen-bridge`).
 *
 * The dsh tool layer never writes Service crate code itself and never falls back to an
 * empty TypeScript shell: it invokes the Meta-sanctioned `ontology-gen-bridge` binary in
 * native `--service` mode (`service.json` → `MappingOutput` → measured-column enrichment
 * → `mapping_output_to_spec` → `generate_all_legs`) and reads back an atomic JSON report.
 *
 * Credential safety: the reference-schema DSN travels ONLY via child-process env
 * (`DATABASE_URL`), never on argv, and error text is redacted against the DSN/password.
 */

import { execFile } from "node:child_process";
import { existsSync, statSync } from "node:fs";
import { readFile, unlink } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import { tmpdir } from "node:os";
import path from "node:path";

export type CargoVerifyMode = "required" | "if-available" | "off";

export interface BridgeReport {
  readonly service: string;
  readonly crate_name: string | null;
  readonly out_dir: string;
  readonly written: readonly string[];
  readonly skipped_handwritten: readonly string[];
  readonly entity_count: number;
  readonly enriched_field_count: number;
  readonly legs: readonly string[];
  readonly model_version: string;
  readonly workspace_synced: boolean;
}

export interface CargoVerifyResult {
  readonly status: "passed" | "skipped";
  readonly detail: string;
}

/** Strip credentials/query from a Postgres URL for safe logging (URL parser, no regex). */
export function maskDatabaseUrl(raw: string): string {
  try {
    const u = new URL(raw);
    const port = u.port === "" ? "" : `:${u.port}`;
    return `${u.protocol}//${u.hostname}${port}${u.pathname}`;
  } catch {
    return "<unparseable-database-url>";
  }
}

function redactSecrets(text: string, secrets: readonly string[]): string {
  let out = text;
  for (const secret of secrets) {
    if (secret === "") continue;
    out = out.split(secret).join("***");
  }
  return out;
}

function tail(text: string, maxChars = 3000): string {
  return text.length <= maxChars ? text : text.slice(text.length - maxChars);
}

/** Walk upward to find the Framework backend workspace carrying common + crud crates. */
export function findFrameworkBackend(startDir: string): string | null {
  let cur = path.resolve(startDir);
  for (;;) {
    const candidate = path.join(cur, "Framework", "backend");
    if (
      existsSync(path.join(candidate, "common", "Cargo.toml")) &&
      existsSync(path.join(candidate, "crud", "Cargo.toml"))
    ) {
      return candidate;
    }
    const parent = path.dirname(cur);
    if (parent === cur) return null;
    cur = parent;
  }
}

/** Locate an AliothMeta checkout root carrying `scripts/cargo-check.sh` (D2 compile context). */
function findMetaWorkspaceRoot(startDir: string): string | null {
  let cur = path.resolve(startDir);
  for (;;) {
    if (
      existsSync(path.join(cur, "scripts", "cargo-check.sh")) &&
      existsSync(path.join(cur, "Framework", "backend"))
    ) {
      return cur;
    }
    const parent = path.dirname(cur);
    if (parent === cur) return null;
    cur = parent;
  }
}

export interface RunBridgeInput {
  readonly binaryPath: string;
  readonly modelSchemaDatabaseUrl: string;
  readonly serviceDir: string;
  readonly writeAll: boolean;
  readonly timeoutMs?: number;
}

interface ExecOutcome {
  readonly code: number;
  readonly stdout: string;
  readonly stderr: string;
}

async function execCapture(
  file: string,
  args: readonly string[],
  options: {
    readonly env?: NodeJS.ProcessEnv;
    readonly cwd?: string;
    readonly timeoutMs: number;
  },
): Promise<ExecOutcome> {
  const { promise, resolve } = Promise.withResolvers<ExecOutcome>();
  execFile(
    file,
    [...args],
    {
      env: options.env,
      cwd: options.cwd,
      timeout: options.timeoutMs,
      killSignal: "SIGKILL",
      maxBuffer: 16 * 1024 * 1024,
      shell: false,
    },
    (error, stdout, stderr) => {
      const out = String(stdout ?? "");
      const err = String(stderr ?? "");
      if (error === null) {
        resolve({ code: 0, stdout: out, stderr: err });
        return;
      }
      const code = typeof error.code === "number" ? error.code : 1;
      resolve({
        code,
        stdout: out,
        stderr: `${err}${err === "" ? "" : "\n"}${error.message}`,
      });
    },
  );
  return promise;
}

/** Invoke `ontology-gen-bridge` for one service directory and verify its JSON report. */
export async function runBridgeGenerate(
  input: RunBridgeInput,
): Promise<BridgeReport> {
  const { binaryPath, modelSchemaDatabaseUrl, serviceDir, writeAll } = input;
  if (!existsSync(binaryPath) || !statSync(binaryPath).isFile()) {
    throw new Error(
      `alioth_sources_scaffold: ontology-gen-bridge binary not found at ${binaryPath} — ` +
        "build it in AliothMeta with `cargo build --release --manifest-path Meta/backend/Cargo.toml -p ontology-gen-bridge` " +
        "and set ALIOTH_GEN_BRIDGE_BIN",
    );
  }
  const reportPath = path.join(
    tmpdir(),
    `ogb-report-${process.pid}-${randomUUID()}.json`,
  );
  const args = [
    "--service",
    serviceDir,
    "--strict-tables",
    "--json-report",
    reportPath,
  ];
  if (writeAll) args.push("--write-all");

  try {
    const outcome = await execCapture(binaryPath, args, {
      env: { ...process.env, DATABASE_URL: modelSchemaDatabaseUrl },
      timeoutMs: input.timeoutMs ?? 120_000,
    });
    if (outcome.code !== 0) {
      const clean = redactSecrets(tail(outcome.stderr || outcome.stdout), [
        modelSchemaDatabaseUrl,
      ]);
      throw new Error(
        `alioth_sources_scaffold: ontology-gen-bridge failed (exit ${outcome.code}) for ${serviceDir}: ${clean.trim()}`,
      );
    }
    let report: BridgeReport;
    try {
      report = JSON.parse(await readFile(reportPath, "utf8")) as BridgeReport;
    } catch (error) {
      throw new Error(
        `alioth_sources_scaffold: bridge did not produce a readable JSON report (${String(error)})`,
      );
    }
    if (
      path.resolve(report.out_dir) !== path.resolve(serviceDir, "backend") ||
      !Array.isArray(report.written)
    ) {
      throw new Error(
        `alioth_sources_scaffold: bridge report out_dir mismatch for ${serviceDir}`,
      );
    }
    return report;
  } finally {
    await unlink(reportPath).catch(() => {});
  }
}

async function commandAvailable(cmd: string): Promise<boolean> {
  const r = await execCapture(cmd, ["--version"], { timeoutMs: 10_000 });
  return r.code === 0;
}

/**
 * Optional compile verification of generated service crates.
 *
 * Policy (locked decision D2): compilation runs ONLY inside a real AliothMeta checkout via
 * `bash scripts/cargo-check.sh -p <crate>` so the platform's Cargo `[patch.crates-io]` and
 * `vendor/` forks apply. Outside a Meta checkout `required` fails and `if-available` reports
 * an honest `skipped`. Once `cargo-check.sh` actually runs, a non-zero exit ALWAYS fails.
 */
export async function verifyCargoCompile(
  outDir: string,
  crateName: string,
  mode: CargoVerifyMode,
  cargoTimeoutMs = 600_000,
): Promise<CargoVerifyResult> {
  if (mode === "off") return { status: "skipped", detail: "cargoVerify=off" };
  const metaRoot =
    findMetaWorkspaceRoot(outDir) ??
    (process.env.ALIOTH_META_ROOT !== undefined
      ? findMetaWorkspaceRoot(process.env.ALIOTH_META_ROOT)
      : null);
  if (metaRoot === null) {
    if (mode === "required") {
      throw new Error(
        "alioth_sources_scaffold: cargoVerify=required but artifacts are not inside an AliothMeta checkout (scripts/cargo-check.sh not found)",
      );
    }
    return {
      status: "skipped",
      detail:
        "not inside AliothMeta checkout (scripts/cargo-check.sh unavailable); code generated but not cargo-checked",
    };
  }
  if (!(await commandAvailable("cargo"))) {
    if (mode === "required") {
      throw new Error(
        "alioth_sources_scaffold: cargoVerify=required but cargo toolchain is not installed",
      );
    }
    return {
      status: "skipped",
      detail:
        "cargo toolchain unavailable; code generated but not cargo-checked",
    };
  }
  const script = path.join(metaRoot, "scripts", "cargo-check.sh");
  const r = await execCapture("bash", [script, "-p", crateName], {
    cwd: metaRoot,
    env: process.env,
    timeoutMs: cargoTimeoutMs,
  });
  if (r.code !== 0) {
    throw new Error(
      `alioth_sources_scaffold: cargo check failed for ${crateName}:\n${tail(r.stderr || r.stdout).trim()}`,
    );
  }
  return {
    status: "passed",
    detail: `bash scripts/cargo-check.sh -p ${crateName}`,
  };
}
