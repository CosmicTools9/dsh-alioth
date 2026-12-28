#!/usr/bin/env node
/**
 * Single entrypoint to build the dsh-alioth container image with the Linux
 * `app_agent_verify_bridge` binary automatically compiled inside the image.
 *
 * Why this script exists:
 *   `Dockerfile` has a mandatory `bridge-build` stage that runs `COPY AliothMeta/`.
 *   Docker `COPY` requires sources to live inside the build context, and the
 *   Dockerfile also needs sibling `deepseek-harness/` and `dsh-alioth/`. Building
 *   from a parent checkout directly would tar unrelated sibling projects (or
 *   multi-GB target/node_modules dirs). This script stages ONLY clean source
 *   files (`git ls-files -co --exclude-standard`, excluding `.git`, `node_modules`,
 *   `target*`, local gitignored `.cargo/`) of the three trees into a temporary
 *   build context, runs `docker build` on it, and always removes the temp context.
 *
 * No git credentials are written into any image layer: AliothMeta sources come
 * from a local checkout (`--meta-root`, `$ALIOTH_META_ROOT`, or sibling
 * `../AliothMeta`) or from an explicit clone step performed on the host.
 *
 * Usage:
 *   node scripts/docker-build.mjs [--tag dsh-alioth:local] [--meta-root <path>]
 *                                 [--harness-root <path>] [--keep-context] [-- <extra docker build args>]
 *   node scripts/docker-build.mjs --self-test
 */

import { execFileSync, spawnSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const REPO_ROOT = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
);

const EXCLUDED_DIR_NAMES = new Set([".git", ".cargo", "node_modules"]);

function isExcludedDirName(name) {
  return EXCLUDED_DIR_NAMES.has(name) || name === "target" || name.startsWith("target-");
}

function isExcludedRelPath(relPath) {
  const segments = relPath.split("/");
  return segments.slice(0, -1).some((segment) => isExcludedDirName(segment));
}

function walkNonGitTree(rootDir, currentRel = "", acc = []) {
  const entries = readdirSync(path.join(rootDir, currentRel), { withFileTypes: true });
  for (const entry of entries) {
    const rel = currentRel ? `${currentRel}/${entry.name}` : entry.name;
    if (entry.isDirectory()) {
      if (isExcludedDirName(entry.name)) continue;
      walkNonGitTree(rootDir, rel, acc);
    } else if (entry.isFile() && !isExcludedRelPath(rel)) {
      acc.push(rel);
    }
  }
  return acc;
}

export function listSourceFiles(repoDir, cwdName = "git") {
  const isGit = (() => {
    try {
      const out = execFileSync(
        cwdName,
        ["-C", repoDir, "rev-parse", "--is-inside-work-tree"],
        { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] },
      ).trim();
      return out === "true";
    } catch {
      return false;
    }
  })();
  if (!isGit) {
    // Non-git directory (e.g. source archive / git archive export): plain walk,
    // still excluding .git, .cargo, node_modules and target* directories.
    return walkNonGitTree(repoDir).sort();
  }
  const out = execFileSync(
    cwdName,
    ["-C", repoDir, "ls-files", "-z", "-co", "--exclude-standard"],
    { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 },
  );
  return out
    .split("\0")
    .filter((rel) => rel.length > 0 && !isExcludedRelPath(rel))
    .filter((rel) => {
      try {
        return statSync(path.join(repoDir, rel)).isFile();
      } catch {
        return false;
      }
    });
}

export function stageSourceTree(sourceDir, destDir) {
  const files = listSourceFiles(sourceDir);
  for (const rel of files) {
    const from = path.join(sourceDir, rel);
    const to = path.join(destDir, rel);
    mkdirSync(path.dirname(to), { recursive: true });
    cpSync(from, to);
  }
  return files.length;
}

/**
 * Stage the Linux ego-lite browser runtime (Chromium + library closure + fonts +
 * ego-lite package) into the build context as `ego-lite/` for `/opt/ego-lite`.
 * Rewrites host-specific absolute paths in `ld-library-path` and `fonts.conf` so
 * the bundle runs from `/opt/ego-lite` regardless of where it was installed.
 */
export function stageEgoLite(egoLiteHome, destDir) {
  const srcRoot = path.resolve(egoLiteHome);
  const required = [
    "chromium-root",
    "deps-root",
    path.join("ego-lite", "package", "ego-browser", "dist", "out", "index.js"),
  ];
  for (const rel of required) {
    if (!existsSync(path.join(srcRoot, rel))) {
      throw new Error(
        `ego-lite runtime 不完整（缺 ${rel}）：${srcRoot}——请先按 ego-browser Linux host 安装，或显式传 --without-ego-lite 跳过浏览器后端`,
      );
    }
  }
  mkdirSync(destDir, { recursive: true });
  for (const dir of ["chromium-root", "deps-root", "fonts-root"]) {
    const from = path.join(srcRoot, dir);
    if (existsSync(from)) {
      cpSync(from, path.join(destDir, dir), { recursive: true });
    }
  }
  mkdirSync(path.join(destDir, "ego-lite"), { recursive: true });
  cpSync(
    path.join(srcRoot, "ego-lite", "package"),
    path.join(destDir, "ego-lite", "package"),
    { recursive: true },
  );

  const ldPath = readFileSync(path.join(srcRoot, "ld-library-path"), "utf8");
  writeFileSync(
    path.join(destDir, "ld-library-path"),
    ldPath.split(srcRoot).join("/opt/ego-lite"),
    "utf8",
  );
  const rawFonts = readFileSync(path.join(srcRoot, "fonts.conf"), "utf8");
  const fontsConf = rawFonts
    .split(srcRoot)
    .join("/opt/ego-lite")
    .replace(/\s*<cachedir>[^<]*<\/cachedir>/g, "");
  writeFileSync(path.join(destDir, "fonts.conf"), fontsConf, "utf8");
  return destDir;
}

export function stageDockerBuildContext({
  dshRoot,
  harnessRoot,
  metaRoot,
  contextDir,
  egoLiteHome = process.env.EGO_LITE_HOME?.trim() || path.join(os.homedir(), ".local", "opt", "ego-lite"),
  withoutEgoLite = false,
}) {
  for (const [label, dir] of [
    ["dsh-alioth", dshRoot],
    ["deepseek-harness", harnessRoot],
    ["AliothMeta", metaRoot],
  ]) {
    if (!existsSync(path.join(dir, "package.json")) && label !== "AliothMeta") {
      throw new Error(`${label} checkout 无效（缺 package.json）：${dir}`);
    }
    if (label === "AliothMeta" && !existsSync(path.join(dir, "Meta", "backend", "Cargo.toml"))) {
      throw new Error(`AliothMeta checkout 无效（缺 Meta/backend/Cargo.toml）：${dir}`);
    }
  }

  mkdirSync(contextDir, { recursive: true });
  const counts = {
    dsh: stageSourceTree(dshRoot, path.join(contextDir, "dsh-alioth")),
    harness: stageSourceTree(harnessRoot, path.join(contextDir, "deepseek-harness")),
    meta: stageSourceTree(metaRoot, path.join(contextDir, "AliothMeta")),
  };
  // staging 已物理剔除 target* 目录；切勿在 .dockerignore 写 `**/target-*`——
  // Docker 的 `*` 匹配文件名全字符（含扩展名），会把 `target-key.ts` 这类源码一并过滤掉。
  writeFileSync(
    path.join(contextDir, ".dockerignore"),
    // ego-lite staged bundle must keep its chromium/fonts and inner node_modules
    // (ego-browser dist may ship runtime deps under package/node_modules).
    ["**/.git", "dsh-alioth/**/node_modules", "deepseek-harness/**/node_modules", "AliothMeta/**/node_modules", "**/.cargo", ""].join("\n"),
    "utf8",
  );
  mkdirSync(path.join(contextDir, "ego-lite"), { recursive: true });
  writeFileSync(
    path.join(contextDir, "ego-lite", ".dsh-ego-lite.json"),
    JSON.stringify({ enabled: !withoutEgoLite }) + "\n",
    "utf8",
  );
  counts.egoLite = 0;
  if (!withoutEgoLite) {
    stageEgoLite(egoLiteHome, path.join(contextDir, "ego-lite"));
    counts.egoLite = 1;
  }
  return counts;
}

export function parseCliArgs(argv) {
  const opts = {
    dshRoot: REPO_ROOT,
    metaRoot: process.env.ALIOTH_META_ROOT?.trim() || path.resolve(REPO_ROOT, "..", "AliothMeta"),
    harnessRoot: process.env.DEEPSEEK_HARNESS_ROOT?.trim() || path.resolve(REPO_ROOT, "..", "deepseek-harness"),
    egoLiteHome: process.env.EGO_LITE_HOME?.trim() || path.join(os.homedir(), ".local", "opt", "ego-lite"),
    withoutEgoLite: false,
    tag: "dsh-alioth:local",
    keepContext: false,
    selfTest: false,
    extraDockerArgs: [],
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--") {
      opts.extraDockerArgs.push(...argv.slice(i + 1));
      break;
    }
    if (arg === "--keep-context") opts.keepContext = true;
    else if (arg === "--self-test") opts.selfTest = true;
    else if (arg === "--without-ego-lite") opts.withoutEgoLite = true;
    else if (arg === "--meta-root" || arg === "--harness-root" || arg === "--ego-lite-home" || arg === "--tag" || arg === "--dsh-root") {
      const value = argv[i + 1];
      if (!value || value.startsWith("--")) throw new Error(`${arg} 需要一个值`);
      i += 1;
      if (arg === "--meta-root") opts.metaRoot = path.resolve(value);
      else if (arg === "--harness-root") opts.harnessRoot = path.resolve(value);
      else if (arg === "--ego-lite-home") opts.egoLiteHome = path.resolve(value);
      else if (arg === "--tag") opts.tag = value;
      else opts.dshRoot = path.resolve(value);
    } else {
      throw new Error(`未知参数：${arg}（可放在 -- 之后传给 docker build）`);
    }
  }
  return opts;
}

function selfTest() {
  const base = mkdtempSync(path.join(os.tmpdir(), "docker-build-selftest-"));
  try {
    const repo = path.join(base, "repo");
    mkdirSync(path.join(repo, "target", "debug"), { recursive: true });
    mkdirSync(path.join(repo, ".cargo"), { recursive: true });
    writeFileSync(path.join(repo, "tracked.txt"), "ok");
    writeFileSync(path.join(repo, "target", "debug", "blob"), "x");
    writeFileSync(path.join(repo, ".cargo", "config.toml"), "local");
    writeFileSync(path.join(repo, ".gitignore"), "target/\n.cargo/\n");
    execFileSync("git", ["-C", repo, "init", "-q"]);
    execFileSync("git", ["-C", repo, "add", ".gitignore", "tracked.txt"]);
    const files = listSourceFiles(repo);
    if (!files.includes("tracked.txt") || files.some((f) => f.startsWith("target/") || f.startsWith(".cargo/"))) {
      throw new Error(`self-test 失败：过滤结果异常 ${JSON.stringify(files)}`);
    }

    // ego-lite staging: path rewrites + incomplete-bundle refusal
    const egoHome = path.join(base, "ego-home-src");
    const egoDist = path.join(egoHome, "ego-lite", "package", "ego-browser", "dist", "out");
    mkdirSync(path.join(egoHome, "chromium-root", "usr", "lib", "chromium"), { recursive: true });
    mkdirSync(path.join(egoHome, "deps-root"), { recursive: true });
    mkdirSync(egoDist, { recursive: true });
    writeFileSync(path.join(egoHome, "chromium-root", "usr", "lib", "chromium", "chromium"), "bin");
    writeFileSync(path.join(egoDist, "index.js"), "// bundle");
    writeFileSync(path.join(egoHome, "ld-library-path"), `${egoHome}/deps-root/lib\n`);
    writeFileSync(
      path.join(egoHome, "fonts.conf"),
      `<fontconfig>\n  <dir>${egoHome}/fonts-root</dir>\n  <cachedir>${egoHome}/font-cache</cachedir>\n</fontconfig>\n`,
    );
    const egoDest = path.join(base, "ctx", "ego-lite");
    stageEgoLite(egoHome, egoDest);
    const rewrittenLd = readFileSync(path.join(egoDest, "ld-library-path"), "utf8");
    const rewrittenFonts = readFileSync(path.join(egoDest, "fonts.conf"), "utf8");
    if (
      rewrittenLd !== "/opt/ego-lite/deps-root/lib\n" ||
      !rewrittenFonts.includes("/opt/ego-lite/fonts-root") ||
      rewrittenFonts.includes("<cachedir>") ||
      rewrittenFonts.includes(egoHome)
    ) {
      throw new Error(`self-test 失败：ego-lite 路径重写异常 ${rewrittenLd} / ${rewrittenFonts}`);
    }
    const parsed = parseCliArgs(["--without-ego-lite"]);
    if (parsed.withoutEgoLite !== true || parsed.egoLiteHome !== optsDefaultEgoHome()) {
      throw new Error(`self-test 失败：parseCliArgs --without-ego-lite 结果异常 ${JSON.stringify(parsed)}`);
    }
    console.log("docker-build.mjs self-test OK");
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
}

function optsDefaultEgoHome() {
  return process.env.EGO_LITE_HOME?.trim() || path.join(os.homedir(), ".local", "opt", "ego-lite");
}

function main() {
  const opts = parseCliArgs(process.argv.slice(2));
  if (opts.selfTest) {
    selfTest();
    return;
  }
  const tmpBase = mkdtempSync(path.join(os.tmpdir(), "dsh-docker-context-"));
  const contextDir = path.join(tmpBase, "ctx");
  try {
    const counts = stageDockerBuildContext({
      dshRoot: opts.dshRoot,
      harnessRoot: opts.harnessRoot,
      metaRoot: opts.metaRoot,
      contextDir,
      egoLiteHome: opts.egoLiteHome,
      withoutEgoLite: opts.withoutEgoLite,
    });
    console.log(
      `[docker-build] staged context: dsh=${counts.dsh} files, harness=${counts.harness} files, AliothMeta=${counts.meta} files (from ${opts.metaRoot}), egoLite=${counts.egoLite ? "bundled" : "disabled"}`,
    );
    let gitCommit = "";
    try {
      gitCommit = execFileSync("git", ["-C", opts.dshRoot, "rev-parse", "HEAD"], {
        encoding: "utf8",
      }).trim();
    } catch {
      gitCommit = "unknown";
    }
    const buildArgs = [
      "build",
      "-f",
      path.join(contextDir, "dsh-alioth", "Dockerfile"),
      "-t",
      opts.tag,
      "--build-arg",
      `GIT_COMMIT=${gitCommit}`,
      "--build-arg",
      `EGO_LITE_ENABLED=${opts.withoutEgoLite ? "0" : "1"}`,
      ...opts.extraDockerArgs,
      contextDir,
    ];
    console.log(`[docker-build] docker ${buildArgs.join(" ")}`);
    const res = spawnSync("docker", buildArgs, { stdio: "inherit" });
    if (res.status !== 0) {
      process.exitCode = res.status ?? 1;
    }
  } finally {
    if (!opts.keepContext) {
      rmSync(tmpBase, { recursive: true, force: true });
    } else {
      console.log(`[docker-build] kept build context at ${contextDir}`);
    }
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
