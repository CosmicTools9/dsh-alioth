import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  listSourceFiles,
  stageDockerBuildContext,
} from "../../../../scripts/docker-build.mjs";

const repoRoot = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
  "..",
  "..",
  "..",
);

const tmpDirs: string[] = [];
function tmpDir(prefix: string): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  tmpDirs.push(dir);
  return dir;
}

afterEach(() => {
  for (const dir of tmpDirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

function initGitRepo(dir: string, files: Record<string, string>): void {
  mkdirSync(dir, { recursive: true });
  execFileSync("git", ["-C", dir, "init", "-q"]);
  for (const [rel, content] of Object.entries(files)) {
    const full = path.join(dir, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, content, "utf8");
  }
  execFileSync("git", ["-C", dir, "add", "-A"]);
}

describe("docker-build.mjs context staging", () => {
  it("stages tracked + non-ignored source files while excluding .git, target dirs, node_modules and gitignored local .cargo config", () => {
    const base = tmpDir("docker-stage-test-");
    const dsh = path.join(base, "dsh-alioth");
    const harness = path.join(base, "deepseek-harness");
    const meta = path.join(base, "AliothMeta");

    for (const [dir, pkg] of [
      [dsh, '{"name":"dsh"}'],
      [harness, '{"name":"harness"}'],
    ] as const) {
      initGitRepo(dir, {
        "package.json": pkg,
        ".gitignore": "node_modules/\n",
      });
      mkdirSync(path.join(dir, "node_modules", "x"), { recursive: true });
      writeFileSync(path.join(dir, "node_modules", "x", "a.js"), "junk");
    }
    initGitRepo(meta, {
      ".gitignore": "/target/\n.cargo/\n",
      ".cargo/config.toml": "local-mirror-should-not-leak",
      "rust-toolchain.toml": '[toolchain]\nchannel = "1.100.1"\n',
      "Meta/backend/Cargo.toml": "[package]\nname = 'app-agent'\n",
    });
    // Uncommitted local edit (not yet git-added) must be staged for docker builds from dirty checkout.
    writeFileSync(
      path.join(meta, "Meta/backend/new-uncommitted.rs"),
      "fn main() {}\n",
    );
    mkdirSync(path.join(meta, "Meta/backend/target/debug"), {
      recursive: true,
    });
    writeFileSync(
      path.join(meta, "Meta/backend/target/debug/app_agent_verify_bridge"),
      "huge-binary",
    );

    expect(listSourceFiles(meta)).toContain("Meta/backend/new-uncommitted.rs");
    expect(listSourceFiles(meta)).not.toContain(".cargo/config.toml");

    const contextDir = path.join(base, "ctx");
    const counts = stageDockerBuildContext({
      dshRoot: dsh,
      harnessRoot: harness,
      metaRoot: meta,
      contextDir,
      withoutEgoLite: true,
    });

    expect(counts.meta).toBeGreaterThanOrEqual(3);
    expect(counts.egoLite).toBe(0);
    expect(
      JSON.parse(
        readFileSync(path.join(contextDir, "ego-lite", ".dsh-ego-lite.json"), "utf8"),
      ).enabled,
    ).toBe(false);
    expect(
      existsSync(
        path.join(contextDir, "AliothMeta", "Meta", "backend", "Cargo.toml"),
      ),
    ).toBe(true);
    expect(
      existsSync(
        path.join(
          contextDir,
          "AliothMeta",
          "Meta",
          "backend",
          "new-uncommitted.rs",
        ),
      ),
    ).toBe(true);
    expect(existsSync(path.join(contextDir, "AliothMeta", ".git"))).toBe(false);
    expect(
      existsSync(path.join(contextDir, "AliothMeta", ".cargo", "config.toml")),
    ).toBe(false);
    expect(
      existsSync(
        path.join(contextDir, "AliothMeta", "Meta", "backend", "target"),
      ),
    ).toBe(false);
    expect(
      existsSync(path.join(contextDir, "dsh-alioth", "node_modules")),
    ).toBe(false);
    expect(
      existsSync(path.join(contextDir, "deepseek-harness", "package.json")),
    ).toBe(true);
    const dockerignore = readFileSync(
      path.join(contextDir, ".dockerignore"),
      "utf8",
    );
    expect(dockerignore).not.toContain("target-*");
    const targetSrc = path.join(meta, "packages/client/target-key.ts");
    mkdirSync(path.dirname(targetSrc), { recursive: true });
    writeFileSync(targetSrc, "export const k = 1;\n", "utf8");
    expect(listSourceFiles(meta)).toContain("packages/client/target-key.ts");
  });

  it("stages non-git source directories (e.g. extracted archive) without requiring .git and excluding .cargo/.git/target dirs", () => {
    const base = tmpDir("docker-nongit-");
    const meta = path.join(base, "meta-archive");
    mkdirSync(path.join(meta, ".git"), { recursive: true });
    writeFileSync(path.join(meta, ".git", "config"), "token=super-secret-token");
    mkdirSync(path.join(meta, ".cargo"), { recursive: true });
    writeFileSync(path.join(meta, ".cargo", "config.toml"), "local");
    mkdirSync(path.join(meta, "target-bridge-linux", "release"), { recursive: true });
    writeFileSync(path.join(meta, "target-bridge-linux", "release", "bin"), "elf");
    mkdirSync(path.join(meta, "Meta", "backend"), { recursive: true });
    writeFileSync(path.join(meta, "Meta", "backend", "Cargo.toml"), "[package]\nname='app-agent'\n");

    expect(listSourceFiles(meta)).toEqual(["Meta/backend/Cargo.toml"]);
    const files = stageDockerBuildContext({
      dshRoot: (() => { const d = path.join(base, "dsh"); mkdirSync(d); writeFileSync(path.join(d, "package.json"), "{}"); return d; })(),
      harnessRoot: (() => { const d = path.join(base, "hw"); mkdirSync(d); writeFileSync(path.join(d, "package.json"), "{}"); return d; })(),
      metaRoot: meta,
      contextDir: path.join(base, "ctx"),
      withoutEgoLite: true,
    });
    expect(files.meta).toBe(1);
    expect(existsSync(path.join(base, "ctx", "AliothMeta", "Meta", "backend", "Cargo.toml"))).toBe(true);
    expect(existsSync(path.join(base, "ctx", "AliothMeta", ".git"))).toBe(false);
    expect(existsSync(path.join(base, "ctx", "AliothMeta", ".cargo"))).toBe(false);
  });

  it("stages Linux ego-lite runtime by default and rewrites host paths to /opt/ego-lite", () => {
    const base = tmpDir("docker-ego-stage-");
    const dsh = path.join(base, "dsh-alioth");
    const harness = path.join(base, "deepseek-harness");
    const meta = path.join(base, "AliothMeta");
    for (const d of [dsh, harness]) {
      mkdirSync(d, { recursive: true });
      writeFileSync(path.join(d, "package.json"), "{}");
    }
    mkdirSync(path.join(meta, "Meta", "backend"), { recursive: true });
    writeFileSync(path.join(meta, "Meta", "backend", "Cargo.toml"), "[package]\nname='app-agent'\n");

    const egoHome = path.join(base, "ego-lite-src");
    mkdirSync(path.join(egoHome, "chromium-root", "usr", "lib", "chromium"), { recursive: true });
    mkdirSync(path.join(egoHome, "deps-root"), { recursive: true });
    mkdirSync(path.join(egoHome, "ego-lite", "package", "ego-browser", "dist", "out"), { recursive: true });
    writeFileSync(path.join(egoHome, "chromium-root", "usr", "lib", "chromium", "chromium"), "elf");
    writeFileSync(path.join(egoHome, "ego-lite", "package", "ego-browser", "dist", "out", "index.js"), "js");
    writeFileSync(path.join(egoHome, "ld-library-path"), `${egoHome}/deps-root/lib\n`);
    writeFileSync(path.join(egoHome, "fonts.conf"), `<fontconfig><dir>${egoHome}/fonts-root</dir><cachedir>${egoHome}/cache</cachedir></fontconfig>\n`);

    const contextDir = path.join(base, "ctx");
    const counts = stageDockerBuildContext({ dshRoot: dsh, harnessRoot: harness, metaRoot: meta, contextDir, egoLiteHome: egoHome });
    expect(counts.egoLite).toBe(1);
    const ld = readFileSync(path.join(contextDir, "ego-lite", "ld-library-path"), "utf8");
    const fonts = readFileSync(path.join(contextDir, "ego-lite", "fonts.conf"), "utf8");
    expect(ld).toBe("/opt/ego-lite/deps-root/lib\n");
    expect(fonts).toContain("/opt/ego-lite/fonts-root");
    expect(fonts).not.toContain("<cachedir>");
    expect(fonts).not.toContain(egoHome);
  });

  it("fails fast when AliothMeta source tree is missing or incomplete", () => {
    const base = tmpDir("docker-stage-bad-");
    const dsh = path.join(base, "dsh-alioth");
    const harness = path.join(base, "deepseek-harness");
    mkdirSync(dsh);
    mkdirSync(harness);
    writeFileSync(path.join(dsh, "package.json"), "{}");
    writeFileSync(path.join(harness, "package.json"), "{}");

    expect(() =>
      stageDockerBuildContext({
        dshRoot: dsh,
        harnessRoot: harness,
        metaRoot: path.join(base, "missing-meta"),
        contextDir: path.join(base, "ctx"),
      }),
    ).toThrow(/AliothMeta/);
  });
});

describe("Dockerfile bridge auto-build and workspace root contract", () => {
  const dockerfile = readFileSync(path.join(repoRoot, "Dockerfile"), "utf8");
  const dockerCheck = readFileSync(
    path.join(repoRoot, "scripts/docker-check.sh"),
    "utf8",
  );

  it("compiles bridge binary in a mandatory bookworm bridge-build stage and copies it unconditionally into runtime", () => {
    expect(dockerfile).toContain(
      "ARG RUST_BUILDER_IMAGE=rust:1.100.1-slim-bookworm",
    );
    expect(dockerfile).toContain("FROM ${RUST_BUILDER_IMAGE} AS bridge-build");
    expect(dockerfile).toContain("COPY AliothMeta/ /alioth-meta/");
    expect(dockerfile).toContain(
      "build --release --locked -p app-agent --bin app_agent_verify_bridge",
    );
    expect(dockerfile).toContain(
      "COPY --from=bridge-build /usr/local/bin/app_agent_verify_bridge /opt/alioth-bridge/app_agent_verify_bridge",
    );
    expect(dockerfile).not.toContain("COPY dsh-alioth/docker/bridge/");
    expect(dockerfile).not.toContain("/data/bridge-workspace");
  });

  it("pins persistent ALIOTH_PRE_PROC_ROOT=/data/Pre-Proc so bridge --root resolves to /data (same tree as dsh Pre-Proc)", () => {
    expect(dockerfile).toContain("ALIOTH_PRE_PROC_ROOT=/data/Pre-Proc");
    expect(dockerfile).toContain(
      "APPAGENT_VERIFY_BRIDGE_BIN=/opt/alioth-bridge/app_agent_verify_bridge",
    );
    expect(dockerfile).not.toMatch(/APPAGENT_VERIFY_BRIDGE_ROOT=/);
    expect(dockerCheck).toContain("app_agent_verify_bridge is not executable");
    expect(dockerCheck).toContain("pipeline_catalog");
  });
});
