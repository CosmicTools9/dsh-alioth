#!/usr/bin/env node
/**
 * Lightweight self-test for scripts/prepare-bridge-binary.ts.
 * Run: node scripts/test-prepare-bridge-binary.ts
 */

import assert from "node:assert/strict";
import {
  DEFAULT_OUT,
  describeBinaryStart,
  inspectElf,
  makeMinimalElfHeader,
  parseArgs,
  runSelfTest,
} from "./prepare-bridge-binary.ts";

const elf = makeMinimalElfHeader(64);
assert.notEqual(inspectElf(elf), null, "ELF64 header must be accepted");
assert.equal(
  inspectElf(elf.subarray(0, 12)),
  null,
  "truncated header must be rejected",
);

const macho = Buffer.from([
  0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
]);
assert.equal(inspectElf(macho), null, "Mach-O must be rejected");
assert.match(describeBinaryStart(macho), /^Mach-O/);
const text = Buffer.from("plain text", "utf8");
assert.equal(inspectElf(text), null, "text must be rejected");

const parsed = parseArgs(
  ["--meta-root=/tmp/meta", "--out", "/tmp/out", "--force"],
  {},
);
assert.equal(parsed.metaRoot, "/tmp/meta");
assert.equal(parsed.out, "/tmp/out");
assert.equal(parsed.force, true);
const fromEnv = parseArgs([], { ALIOTH_META_ROOT: "/env/meta" });
assert.equal(fromEnv.metaRoot, "/env/meta");
assert.equal(fromEnv.out, DEFAULT_OUT);
assert.throws(() => parseArgs(["--bogus"], {}), /未知参数/);

const code = await runSelfTest();
assert.equal(code, 0, "runSelfTest must pass");
console.log("[test-prepare-bridge-binary] OK");
