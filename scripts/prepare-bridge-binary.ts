#!/usr/bin/env node
/**
 * Prepare a standalone Linux `app_agent_verify_bridge` binary (for host/non-Docker
 * runs via APPAGENT_VERIFY_BRIDGE_BIN). Container images built via Dockerfile
 * already compile this binary automatically in the `bridge-build` stage — use
 * `node scripts/docker-build.mjs` to build the image with zero manual pre-steps.
 *
 * Usage:
 *   node scripts/prepare-bridge-binary.ts [--meta-root <AliothMeta path>] [--out <path>] [--force]
 *   node scripts/prepare-bridge-binary.ts --from-linux-binary <path>
 *   node scripts/prepare-bridge-binary.ts --verify-artifact <path>
 *   node scripts/prepare-bridge-binary.ts --self-test
 *
 * Defaults:
 *   --meta-root   $ALIOTH_META_ROOT, else <dsh repo>/../AliothMeta
 *   --out         <os tmpdir>/dsh-alioth/bridge/app_agent_verify_bridge (standalone host use;
 *                 Dockerfile never reads this file — it compiles its own bridge in-stage)
 *
 * Build environments:
 *   - Linux host with cargo on PATH: native `cargo build --release --locked` into a
 *     dedicated target dir (<metaRoot>/Meta/backend/target-bridge-linux).
 *   - macOS / other host: Linux build in Docker using `rust:<channel>-slim-bookworm`,
 *     where `<channel>` is read from `<metaRoot>/rust-toolchain.toml` (override the
 *     image with `BRIDGE_RUST_IMAGE`). bookworm is pinned because the dsh runtime
 *     base `node:24.20-slim` is Debian bookworm (glibc 2.36); a trixie-built binary
 *     (glibc 2.41) fails with `GLIBC_2.xx not found` inside the runtime image. Cargo registry/git caches are mounted read-only and
 *     a dedicated named volume holds the Linux target dir.
 */

import { spawnSync, type SpawnSyncReturns } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import {
  chmodSync,
  closeSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  readSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT_PATH = fileURLToPath(import.meta.url);
export const REPO_ROOT = path.resolve(path.dirname(SCRIPT_PATH), "..");
export const DEFAULT_OUT = path.join(
  tmpdir(),
  "dsh-alioth",
  "bridge",
  "app_agent_verify_bridge",
);
const DEFAULT_META_ROOT = path.resolve(REPO_ROOT, "..", "AliothMeta");
export const MIN_BRIDGE_BYTES = 1_000_000;
const TARGET_VOLUME = "alioth-bridge-linux-cargo-target";
const CARGO_HOME_VOLUME = "alioth-bridge-linux-cargo-home";
const CRATE = "app-agent";
const BIN = "app_agent_verify_bridge";
const ELF_MAGIC = [0x7f, 0x45, 0x4c, 0x46] as const;

export interface CliOptions {
  metaRoot: string;
  out: string;
  force: boolean;
  fromLinuxBinary: string | null;
  verifyArtifact: string | null;
  selfTest: boolean;
  help: boolean;
}

export interface ElfInfo {
  elfClass: number;
  dataEncoding: number;
  type: number;
  machine: number;
}

export interface ArtifactReport {
  ok: boolean;
  reason: string | null;
  size: number;
  sha256: string;
  elf: ElfInfo | null;
}

const USAGE = `Usage: prepare-bridge-binary.ts [options]

Options:
  --meta-root <path>          AliothMeta checkout (default: $ALIOTH_META_ROOT or ../AliothMeta)
  --out <path>                Output binary path (standalone host use; default: <tmpdir>/dsh-alioth/bridge/app_agent_verify_bridge)
  --force                     Rebuild even when a valid Linux binary already exists at --out
  --from-linux-binary <path>  Install an already-built Linux binary at --out (no build)
  --verify-artifact <path>    Validate that a file is a Linux ELF executable and print size/sha256
  --self-test                 Run built-in ELF/artifact checks without touching the repo
  --help, -h                  Show this help

Environment:
  ALIOTH_META_ROOT           Default AliothMeta checkout path
  BRIDGE_RUST_IMAGE          Docker builder image (default: rust:<channel>-slim-bookworm, bookworm glibc matches node:24.20-slim)
  BRIDGE_CARGO_TARGET_DIR    Native Linux build target dir override
`;

function needValue(
  argv: readonly string[],
  index: number,
  flag: string,
): string {
  const value = argv[index + 1];
  if (value === undefined || value.startsWith("--")) {
    throw new Error(`${flag} 需要一个值`);
  }
  return value;
}

export function parseArgs(
  argv: readonly string[],
  env: NodeJS.ProcessEnv = process.env,
): CliOptions {
  let metaRoot: string | null = null;
  let out: string | null = null;
  let force = false;
  let fromLinuxBinary: string | null = null;
  let verifyArtifact: string | null = null;
  let selfTest = false;
  let help = false;

  for (let i = 0; i < argv.length; i += 1) {
    const raw = argv[i]!;
    const eq = raw.indexOf("=");
    const flag = eq > 0 ? raw.slice(0, eq) : raw;
    const inline = eq > 0 ? raw.slice(eq + 1) : null;
    const takeValue = (): string => {
      if (inline !== null) {
        if (inline === "") throw new Error(`${flag} 需要一个值`);
        return inline;
      }
      const value = needValue(argv, i, flag);
      i += 1;
      return value;
    };
    switch (flag) {
      case "--help":
      case "-h":
        help = true;
        break;
      case "--force":
        force = true;
        break;
      case "--self-test":
        selfTest = true;
        break;
      case "--meta-root":
        metaRoot = takeValue();
        break;
      case "--out":
        out = takeValue();
        break;
      case "--from-linux-binary":
        fromLinuxBinary = takeValue();
        break;
      case "--verify-artifact":
        verifyArtifact = takeValue();
        break;
      default:
        throw new Error(`未知参数：${raw}（使用 --help 查看用法）`);
    }
  }

  const envMetaRoot = env.ALIOTH_META_ROOT?.trim();
  const resolvedMetaRoot = path.resolve(
    metaRoot ??
      (envMetaRoot !== undefined && envMetaRoot !== ""
        ? envMetaRoot
        : DEFAULT_META_ROOT),
  );
  return {
    metaRoot: resolvedMetaRoot,
    out: out !== null ? path.resolve(out) : DEFAULT_OUT,
    force,
    fromLinuxBinary,
    verifyArtifact,
    selfTest,
    help,
  };
}

/** Parse an ELF64 little-endian header; returns null for anything else. */
export function inspectElf(bytes: Uint8Array): ElfInfo | null {
  if (bytes.length < 20) return null;
  for (let i = 0; i < ELF_MAGIC.length; i += 1) {
    if (bytes[i] !== ELF_MAGIC[i]) return null;
  }
  const elfClass = bytes[4]!;
  const dataEncoding = bytes[5]!;
  if (elfClass !== 2 || dataEncoding !== 1) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return {
    elfClass,
    dataEncoding,
    type: view.getUint16(16, true),
    machine: view.getUint16(18, true),
  };
}

export function describeBinaryStart(bytes: Uint8Array): string {
  if (
    bytes.length >= 4 &&
    bytes[0] === 0xcf &&
    bytes[1] === 0xfa &&
    bytes[2] === 0xed &&
    bytes[3] === 0xfe
  ) {
    return "Mach-O (64-bit little-endian)";
  }
  if (
    bytes.length >= 4 &&
    bytes[0] === 0xca &&
    bytes[1] === 0xfe &&
    bytes[2] === 0xba &&
    bytes[3] === 0xbe
  ) {
    return "Mach-O universal/fat";
  }
  if (
    bytes.length >= 4 &&
    bytes[0] === 0xfe &&
    bytes[1] === 0xed &&
    bytes[2] === 0xfa &&
    bytes[3] === 0xcf
  ) {
    return "Mach-O (64-bit big-endian)";
  }
  if (bytes.length >= 2 && bytes[0] === 0x23 && bytes[1] === 0x21)
    return "script (#!)";
  return "unknown/non-ELF";
}

function readHeadBytes(filePath: string, length = 64): Uint8Array {
  const fd = openSync(filePath, "r");
  try {
    const buffer = Buffer.alloc(length);
    const bytesRead = readSync(fd, buffer, 0, length, 0);
    return buffer.subarray(0, bytesRead);
  } finally {
    closeSync(fd);
  }
}

async function sha256File(filePath: string): Promise<string> {
  const hash = createHash("sha256");
  const { promise, resolve, reject } = Promise.withResolvers<void>();
  const stream = createReadStream(filePath);
  stream.on("data", (chunk) => hash.update(chunk));
  stream.on("end", () => resolve());
  stream.on("error", (err) => reject(err));
  await promise;
  return hash.digest("hex");
}

export function isValidLinuxBinary(
  filePath: string,
  minBytes = MIN_BRIDGE_BYTES,
): boolean {
  try {
    const stat = statSync(filePath);
    if (!stat.isFile() || stat.size < minBytes) return false;
    const head = readHeadBytes(filePath, 64);
    return inspectElf(head) !== null;
  } catch {
    return false;
  }
}

export async function verifyArtifact(
  filePath: string,
  requireMinSize = false,
): Promise<ArtifactReport> {
  const stat = statSync(filePath);
  const head = readHeadBytes(filePath, 64);
  const elf = inspectElf(head);
  const sha256 = await sha256File(filePath);
  if (elf === null) {
    return {
      ok: false,
      reason: `不是 Linux ELF 可执行文件（检测到：${describeBinaryStart(head)}）`,
      size: stat.size,
      sha256,
      elf: null,
    };
  }
  if (requireMinSize && stat.size < MIN_BRIDGE_BYTES) {
    return {
      ok: false,
      reason: `ELF 文件过小（${stat.size} 字节 < ${MIN_BRIDGE_BYTES} 字节），疑似占位文件`,
      size: stat.size,
      sha256,
      elf,
    };
  }
  return { ok: true, reason: null, size: stat.size, sha256, elf };
}

export function extractRustChannel(metaRoot: string): string {
  const toolchainPath = path.join(metaRoot, "rust-toolchain.toml");
  if (!existsSync(toolchainPath)) {
    throw new Error(
      `未找到 ${toolchainPath}（AliothMeta 工具链 pin 的唯一来源）`,
    );
  }
  const content = readFileSync(toolchainPath, "utf8");
  const match = /^\s*channel\s*=\s*"([^"]+)"/m.exec(content);
  const channel = match?.[1]?.trim();
  if (channel === undefined || channel === "") {
    throw new Error(`${toolchainPath} 中未找到 [toolchain].channel = "..."`);
  }
  return channel;
}

function formatReport(report: ArtifactReport): string {
  const elf = report.elf;
  const elfText =
    elf === null
      ? "non-ELF"
      : `ELF64 little-endian type=${elf.type} machine=${elf.machine}`;
  return `size=${report.size} bytes sha256=${report.sha256} (${elfText})`;
}

interface InstallOptions {
  requireMinSize?: boolean;
}

/** Validate a built binary and install it atomically at `out` (mode 0755). */
export async function installBinary(
  sourcePath: string,
  outPath: string,
  options: InstallOptions = {},
): Promise<ArtifactReport> {
  const requireMinSize = options.requireMinSize ?? true;
  if (!existsSync(sourcePath)) {
    throw new Error(`源二进制不存在：${sourcePath}`);
  }
  const sourceReport = await verifyArtifact(sourcePath, requireMinSize);
  if (!sourceReport.ok) {
    throw new Error(
      `拒绝安装 ${sourcePath}：${sourceReport.reason ?? "校验失败"}`,
    );
  }
  mkdirSync(path.dirname(outPath), { recursive: true });
  const tmpPath = `${outPath}.tmp-${process.pid}`;
  try {
    copyFileSync(sourcePath, tmpPath);
    chmodSync(tmpPath, 0o755);
    renameSync(tmpPath, outPath);
  } catch (err) {
    rmSync(tmpPath, { force: true });
    throw err;
  }
  const finalReport = await verifyArtifact(outPath, requireMinSize);
  if (!finalReport.ok) {
    rmSync(outPath, { force: true });
    throw new Error(
      `安装后校验失败 ${outPath}：${finalReport.reason ?? "未知原因"}`,
    );
  }
  return finalReport;
}

function runTool(
  command: string,
  args: readonly string[],
  options: { cwd?: string; env?: NodeJS.ProcessEnv } = {},
): SpawnSyncReturns<Buffer> {
  return spawnSync(command, [...args], {
    cwd: options.cwd,
    env: options.env ?? process.env,
    stdio: ["ignore", "inherit", "inherit"],
  });
}

function toolAvailable(command: string, versionArg = "--version"): boolean {
  const res = spawnSync(command, [versionArg], { stdio: "ignore" });
  return res.status === 0;
}

function buildNativeLinux(metaRoot: string): string {
  if (!toolAvailable("cargo")) {
    throw new Error("Linux 主机上未找到 cargo，无法本地编译桥二进制");
  }
  const backendDir = path.join(metaRoot, "Meta", "backend");
  const manifestPath = path.join(backendDir, "Cargo.toml");
  if (!existsSync(manifestPath)) {
    throw new Error(`未找到 Cargo manifest：${manifestPath}`);
  }
  const targetDir =
    process.env.BRIDGE_CARGO_TARGET_DIR?.trim() ||
    path.join(backendDir, "target-bridge-linux");
  console.log(
    `[prepare-bridge] 宿主编译（Linux）：cargo build --release --locked -p ${CRATE} --bin ${BIN}`,
  );
  console.log(`[prepare-bridge] CARGO_TARGET_DIR=${targetDir}`);
  const res = runTool(
    "cargo",
    ["build", "--release", "--locked", "-p", CRATE, "--bin", BIN],
    { cwd: backendDir, env: { ...process.env, CARGO_TARGET_DIR: targetDir } },
  );
  if (res.status !== 0) {
    throw new Error(`cargo build 失败（退出码 ${res.status ?? "signal"}）`);
  }
  return path.join(targetDir, "release", BIN);
}

function buildInDocker(metaRoot: string): string {
  if (!toolAvailable("docker", "info")) {
    throw new Error(
      "未找到可用的 Docker 守护进程；Linux 二进制构建需要 Docker（或使用 --from-linux-binary）",
    );
  }
  const channel = extractRustChannel(metaRoot);
  // 默认钉 bookworm 基底：dsh 运行镜像 node:24.20-slim 为 Debian bookworm（glibc 2.36），
  // 若用浮动的 rust:<ver>-slim（trixie, glibc 2.41）编出的二进制在运行容器会报 GLIBC_2.xx not found。
  const image = process.env.BRIDGE_RUST_IMAGE?.trim() || `rust:${channel}-slim-bookworm`;
  const cargoHome =
    process.env.CARGO_HOME?.trim() || path.join(homedir(), ".cargo");
  const registryDir = path.join(cargoHome, "registry");
  const dockerArgs: string[] = [
    "run",
    "--rm",
    "-v",
    `${metaRoot}:/src:ro`,
    "-v",
    `${TARGET_VOLUME}:/linux-target`,
    "-v",
    `${CARGO_HOME_VOLUME}:/usr/local/cargo`,
  ];
  // 直接使用可写 named volume 承担 Cargo 主目录与 registry 缓存（不叠加宿主只读 registry 挂载，避免 Cargo 写锁文件失败）。
  dockerArgs.push(
    "-e",
    "CARGO_TARGET_DIR=/linux-target",
  );
  const rustupToolchain = process.env.BRIDGE_RUSTUP_TOOLCHAIN?.trim();
  if (rustupToolchain) {
    dockerArgs.push("-e", `RUSTUP_TOOLCHAIN=${rustupToolchain}`);
  }
  // trigger-registry/build.rs 编译期会调 psql（只读 SELECT meta_collections；非零退出/空结果走官方空图 WARN 分支）。
  // 容器内 apt-get 拉 Debian 源常卡死；改为在 /tmp/bridge-bin 放一个立即 exit 1 的 psql 占位脚本（毫秒级就绪），
  // 让 build.rs 走官方空图容错分支编译。构建环境无数据库连接（BUILD_DATABASE_URL 指向回环死端口），绝不接触任何真实库。
  dockerArgs.push(
    "-e",
    "BUILD_DATABASE_URL=postgres://postgres@127.0.0.1:1/bridge_build_offline",
    "-w",
    "/src/Meta/backend",
    image,
    "bash",
    "-c",
    "mkdir -p /tmp/bridge-bin && printf '#!/bin/sh\\nexit 1\\n' > /tmp/bridge-bin/psql && chmod +x /tmp/bridge-bin/psql && export PATH=/tmp/bridge-bin:$PATH && exec /usr/local/cargo/bin/cargo --config 'source.crates-io.replace-with=\"rsproxy-sparse\"' --config 'source.rsproxy-sparse.registry=\"sparse+https://rsproxy.cn/index/\"' build --release --locked -p app-agent --bin app_agent_verify_bridge",
  );

  console.log(
    `[prepare-bridge] Docker 构建（Linux）：image=${image} channel=${channel}`,
  );
  console.log(
    `[prepare-bridge] 目标卷=${TARGET_VOLUME}，registry 只读缓存=${existsSync(registryDir) ? registryDir : "（不存在）"}`,
  );
  const res = runTool("docker", dockerArgs);
  if (res.status !== 0) {
    throw new Error(
      `docker 内 cargo build 失败（退出码 ${res.status ?? "signal"}）`,
    );
  }
  return `/linux-target/release/${BIN}`;
}

/** Copy a file out of the Linux cargo target volume into a host temp path. */
function extractFromDockerVolume(
  image: string,
  containerPath: string,
  destPath: string,
): void {
  mkdirSync(path.dirname(destPath), { recursive: true });
  const fd = openSync(destPath, "w", 0o755);
  try {
    const res = spawnSync(
      "docker",
      [
        "run",
        "--rm",
        "--entrypoint",
        "cat",
        "-v",
        `${TARGET_VOLUME}:/linux-target:ro`,
        image,
        containerPath,
      ],
      { stdio: ["ignore", fd, "inherit"] },
    );
    if (res.status !== 0) {
      throw new Error(
        `从 Docker 卷复制 ${containerPath} 失败（退出码 ${res.status ?? "signal"}）`,
      );
    }
  } finally {
    closeSync(fd);
  }
  chmodSync(destPath, 0o755);
}

async function cmdVerifyArtifact(filePath: string): Promise<number> {
  const resolved = path.resolve(filePath);
  if (!existsSync(resolved)) {
    console.error(`[prepare-bridge] 文件不存在：${resolved}`);
    return 1;
  }
  const report = await verifyArtifact(resolved, false);
  if (!report.ok) {
    console.error(
      `[prepare-bridge] verify-artifact 失败：${resolved} — ${report.reason ?? "未知原因"} ${formatReport(report)}`,
    );
    return 1;
  }
  console.log(
    `[prepare-bridge] verify-artifact 通过：${resolved} — ${formatReport(report)}`,
  );
  return 0;
}

async function cmdFromBinary(
  sourcePath: string,
  outPath: string,
): Promise<number> {
  const resolvedSource = path.resolve(sourcePath);
  const report = await installBinary(resolvedSource, outPath, {
    requireMinSize: true,
  });
  console.log(
    `[prepare-bridge] 已从 ${resolvedSource} 安装 Linux 桥二进制到 ${outPath}`,
  );
  console.log(`[prepare-bridge] ${formatReport(report)}`);
  return 0;
}

export function makeMinimalElfHeader(totalBytes = 64): Buffer {
  const buf = Buffer.alloc(totalBytes);
  buf[0] = 0x7f;
  buf[1] = 0x45;
  buf[2] = 0x4c;
  buf[3] = 0x46;
  buf[4] = 2; // ELFCLASS64
  buf[5] = 1; // ELFDATA2LSB
  buf[6] = 1; // EV_CURRENT
  buf.writeUInt16LE(3, 16); // ET_DYN (PIE)
  buf.writeUInt16LE(183, 18); // EM_AARCH64
  return buf;
}

export async function runSelfTest(): Promise<number> {
  const failures: string[] = [];
  const check = (name: string, condition: boolean): void => {
    if (!condition) failures.push(name);
  };

  const elfHead = makeMinimalElfHeader(64);
  check("valid ELF64 header accepted", inspectElf(elfHead) !== null);
  check("truncated ELF rejected", inspectElf(elfHead.subarray(0, 16)) === null);
  const macho = Buffer.from([
    0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
  ]);
  check("Mach-O rejected", inspectElf(macho) === null);
  check("Mach-O described", describeBinaryStart(macho).startsWith("Mach-O"));
  const text = Buffer.from("#!/bin/sh\necho hi\n", "utf8");
  check("text rejected", inspectElf(text) === null);

  const tmpDir = path.join(
    path.dirname(fileURLToPath(import.meta.url)),
    `.tmp-prepare-bridge-selftest-${process.pid}`,
  );
  mkdirSync(tmpDir, { recursive: true });
  try {
    const smallElf = path.join(tmpDir, "small-elf");
    const bigElf = path.join(tmpDir, "big-elf");
    const machoFile = path.join(tmpDir, "macho");
    const textFile = path.join(tmpDir, "text.sh");
    const big = Buffer.alloc(MIN_BRIDGE_BYTES + 16);
    elfHead.copy(big, 0);
    writeFileSync(bigElf, big);
    writeFileSync(smallElf, elfHead);
    writeFileSync(machoFile, macho);
    writeFileSync(textFile, text);

    const bigReport = await verifyArtifact(bigElf, true);
    check(
      "big ELF artifact accepted",
      bigReport.ok && bigReport.size > MIN_BRIDGE_BYTES,
    );
    check("sha256 is 64 hex chars", /^[0-9a-f]{64}$/.test(bigReport.sha256));
    const smallReport = await verifyArtifact(smallElf, true);
    check("small ELF rejected when min size required", !smallReport.ok);
    const smallOkReport = await verifyArtifact(smallElf, false);
    check(
      "small ELF accepted by verify-artifact (no size rule)",
      smallOkReport.ok,
    );
    const machoReport = await verifyArtifact(machoFile, false);
    check("Mach-O artifact rejected", !machoReport.ok);
    const textReport = await verifyArtifact(textFile, false);
    check("text artifact rejected", !textReport.ok);

    let installRejectedSmall = false;
    try {
      await installBinary(smallElf, path.join(tmpDir, "out-small"));
    } catch {
      installRejectedSmall = true;
    }
    check("installBinary rejects undersized ELF", installRejectedSmall);

    const outPath = path.join(tmpDir, "out-bin");
    const installed = await installBinary(bigElf, outPath, {
      requireMinSize: true,
    });
    check("installBinary installs valid ELF", installed.ok);
    const mode = statSync(outPath).mode & 0o777;
    check("installed binary is executable (0755)", (mode & 0o111) === 0o111);
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }

  if (failures.length > 0) {
    console.error(
      `[prepare-bridge] self-test 失败：\n  - ${failures.join("\n  - ")}`,
    );
    return 1;
  }
  console.log(
    "[prepare-bridge] self-test 通过（ELF/Mach-O/文本判定、大小下限、sha256、原子安装权限）",
  );
  return 0;
}

export async function main(
  argv: readonly string[] = process.argv.slice(2),
  env: NodeJS.ProcessEnv = process.env,
): Promise<number> {
  let options: CliOptions;
  try {
    options = parseArgs(argv, env);
  } catch (err) {
    console.error(
      `[prepare-bridge] 参数错误：${err instanceof Error ? err.message : String(err)}`,
    );
    console.error(USAGE);
    return 1;
  }
  if (options.help) {
    console.log(USAGE);
    return 0;
  }
  if (options.selfTest) {
    return runSelfTest();
  }
  if (options.verifyArtifact !== null) {
    try {
      return await cmdVerifyArtifact(options.verifyArtifact);
    } catch (err) {
      console.error(
        `[prepare-bridge] verify-artifact 异常：${err instanceof Error ? err.message : String(err)}`,
      );
      return 1;
    }
  }
  if (options.fromLinuxBinary !== null) {
    try {
      return await cmdFromBinary(options.fromLinuxBinary, options.out);
    } catch (err) {
      console.error(
        `[prepare-bridge] 安装失败：${err instanceof Error ? err.message : String(err)}`,
      );
      return 1;
    }
  }

  if (!options.force && existsSync(options.out)) {
    const existing = await verifyArtifact(options.out, true);
    if (existing.ok) {
      console.log(
        `[prepare-bridge] 已存在 Linux 桥二进制，跳过编译：${options.out}`,
      );
      console.log(`[prepare-bridge] ${formatReport(existing)}`);
      return 0;
    }
    console.warn(
      `[prepare-bridge] 已有产物不是可用的 Linux ELF（${existing.reason ?? "校验失败"}），重新构建：${options.out}`,
    );
  }

  try {
    if (process.platform === "linux" && toolAvailable("cargo")) {
      const built = buildNativeLinux(options.metaRoot);
      const report = await installBinary(built, options.out, {
        requireMinSize: true,
      });
      console.log(`[prepare-bridge] 编译完成并安装到 ${options.out}`);
      console.log(`[prepare-bridge] ${formatReport(report)}`);
      return 0;
    }
    const channel = extractRustChannel(options.metaRoot);
    const image = env.BRIDGE_RUST_IMAGE?.trim() || `rust:${channel}-slim-bookworm`;
    const containerBinary = buildInDocker(options.metaRoot);
    const tmpExtract = `${options.out}.extract-${process.pid}`;
    try {
      extractFromDockerVolume(image, containerBinary, tmpExtract);
      const report = await installBinary(tmpExtract, options.out, {
        requireMinSize: true,
      });
      console.log(`[prepare-bridge] Docker 编译完成并安装到 ${options.out}`);
      console.log(`[prepare-bridge] ${formatReport(report)}`);
    } finally {
      rmSync(tmpExtract, { force: true });
    }
    return 0;
  } catch (err) {
    console.error(
      `[prepare-bridge] 构建失败：${err instanceof Error ? err.message : String(err)}`,
    );
    return 1;
  }
}

const invokedPath =
  process.argv[1] !== undefined ? path.resolve(process.argv[1]) : "";
if (invokedPath === SCRIPT_PATH) {
  main().then(
    (code) => {
      process.exitCode = code;
    },
    (err: unknown) => {
      console.error(
        `[prepare-bridge] 未捕获错误：${err instanceof Error ? (err.stack ?? err.message) : String(err)}`,
      );
      process.exitCode = 1;
    },
  );
}
