/**
 * Content-root Cargo workspace members and frontend supply-channel synchronization
 * for container / self-hosted deployments where every user namespace lives directly
 * under `<contentRoot>/Pre-Proc/<ns>` (plain directory, no external ns checkout symlink).
 *
 * Why this is needed alongside `provisionPrototypeRoot`:
 * - `run_skill` / `check-app-frontend-isolation` resolve `nsRepoOf` from
 *   `realpathSync(Pre-Proc/<ns>)` — for plain directories that is `contentRoot` itself,
 *   so `contentRoot/pnpm-workspace.yaml` and `contentRoot/pnpm-lock.yaml` are the
 *   supply-channel manifests that member / lock-importer checks read.
 * - Cargo's `-p <crate>` and `scripts/cargo-check.sh` from `contentRoot` load the root
 *   `Cargo.toml` `members` globs — which must include user service crates and must not
 *   pull in upstream baseline services whose external path deps are not vendored.
 */
import {
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { parse as parseYaml, stringify as stringifyYaml } from "yaml";

export const STAGED_FRONTEND_PACKAGES = [
  "types",
  "utils",
  "i18n",
  "api",
  "hooks",
  "ontology",
  "config",
  "components",
  "composables",
] as const;

export const DEFAULT_STAGED_FRONTEND_ROOT = "/opt/alioth-fe-ws";

/**
 * Ensure `<rootDir>/node_modules` is a real directory, never a symlink into an
 * external image tree (pnpm install would otherwise prune/rewrite the target's
 * `.modules.yaml` and `.pnpm` store). `unlinkSync` on a symlink removes ONLY the link.
 */
export function ensureRealNodeModulesDir(rootDir: string): void {
  const target = path.join(rootDir, "node_modules");
  const st = lstatOrNull(target);
  if (st !== null && st.isSymbolicLink()) unlinkSync(target);
  if (lstatOrNull(target) === null) mkdirSync(target, { recursive: true });
}

export interface ContentWorkspaceOptions {
  /** Override staged @alioth frontend package workspace (tests; default /opt/alioth-fe-ws). */
  readonly stagedFrontendRoot?: string;
}

function lstatOrNull(p: string): ReturnType<typeof lstatSync> | null {
  try {
    return lstatSync(p);
  } catch {
    return null;
  }
}

function listSubdirs(dir: string): string[] {
  if (!existsSync(dir)) return [];
  try {
    return readdirSync(dir, { withFileTypes: true })
      .filter(
        (e) =>
          (e.isDirectory() || e.isSymbolicLink()) && !e.name.startsWith("."),
      )
      .map((e) => e.name)
      .sort();
  } catch {
    return [];
  }
}

/** True when all relative `path = "…"` crate references in a Cargo.toml resolve on disk. */
function hasResolvableRelativePaths(manifestPath: string): boolean {
  let text: string;
  try {
    text = readFileSync(manifestPath, "utf8");
  } catch {
    return false;
  }
  const dir = path.dirname(manifestPath);
  for (const m of text.matchAll(/\bpath\s*=\s*"([^"]+)"/g)) {
    const rel = m[1] ?? "";
    if (!rel.startsWith(".")) continue;
    if (!existsSync(path.resolve(dir, rel))) return false;
  }
  return true;
}

/**
 * Refresh `[workspace]` `members` in `<contentRoot>/Cargo.toml` so `cargo test -p` and
 * `bash scripts/cargo-check.sh -p` from contentRoot resolve user service crates.
 * Vendored `Pre-Proc/Alioth` baseline services and crates with broken relative path
 * dependencies are omitted (otherwise Cargo refuses to load the whole workspace
 * before running `-p` for an unrelated healthy crate).
 * Only rewrites the file when the serialized content changes.
 */
export function syncContentRootCargoMembers(
  preProcRoot: string,
  contentRoot: string,
): boolean {
  const manifest = path.join(contentRoot, "Cargo.toml");
  if (!existsSync(manifest)) return false;
  const base = ["Framework/backend/*", "Gateway/backend"];
  const userMembers: string[] = [];
  for (const ns of listSubdirs(preProcRoot)) {
    if (ns === "Alioth") continue;
    const servicesDir = path.join(
      preProcRoot,
      ns,
      "Sources",
      "Apps",
      "Services",
    );
    for (const service of listSubdirs(servicesDir)) {
      const backendDir = path.join(servicesDir, service, "backend");
      const cargoToml = path.join(backendDir, "Cargo.toml");
      if (!existsSync(cargoToml) || !hasResolvableRelativePaths(cargoToml))
        continue;
      userMembers.push(
        `Pre-Proc/${ns}/Sources/Apps/Services/${service}/backend`,
      );
    }
  }
  const members = [...base, ...userMembers.sort()];
  const membersLine = `members = [${members.map((m) => JSON.stringify(m)).join(", ")}]`;

  let text = readFileSync(manifest, "utf8");
  if (/^members\s*=\s*\[[\s\S]*?\]/m.test(text)) {
    text = text.replace(/^members\s*=\s*\[[\s\S]*?\]/m, () => membersLine);
  } else {
    text = text.replace(/^(\[workspace\]\s*\n)/m, `$1${membersLine}\n`);
  }
  if (
    existsSync(path.join(preProcRoot, "Alioth")) &&
    /^exclude\s*=\s*\[[\s\S]*?\]/m.test(text)
  ) {
    text = text.replace(
      /^exclude\s*=\s*\[[\s\S]*?\]/m,
      'exclude = ["Framework/backend/.cargo"]',
    );
  }
  // Drop an explicit stale Pre-Proc/Alioth service glob from members (handled by membersLine).
  const prev = readFileSync(manifest, "utf8");
  if (prev === text) return false;
  try {
    writeFileSync(manifest, text, "utf8");
  } catch {
    // Read-only or foreign-owned manifest: report no change; cargo gate reports its own error.
    return false;
  }
  return true;
}

/** Link staged built @alioth frontend packages into contentRoot/Framework/frontend without overwriting vendor files. */
export function ensureStagedFrameworkLinks(
  contentRoot: string,
  stagedRoot = DEFAULT_STAGED_FRONTEND_ROOT,
): void {
  const stagedFe = path.join(stagedRoot, "Framework", "frontend");
  if (!existsSync(stagedFe)) return;
  const targetFe = path.join(contentRoot, "Framework", "frontend");
  mkdirSync(targetFe, { recursive: true });
  for (const pkg of STAGED_FRONTEND_PACKAGES) {
    const srcPkg = path.join(stagedFe, pkg);
    if (!existsSync(path.join(srcPkg, "package.json"))) continue;
    const destPkg = path.join(targetFe, pkg);
    const st = lstatOrNull(destPkg);
    if (st === null) {
      symlinkSync(srcPkg, destPkg, "dir");
      continue;
    }
    if (st.isSymbolicLink()) continue;
    // Existing directory from vendor: fill missing top-level entries (vite/, package.json, dist/, node_modules…).
    for (const entry of readdirSync(srcPkg)) {
      if (entry === "src" || entry.endsWith(".md")) continue;
      const srcEntry = path.join(srcPkg, entry);
      const destEntry = path.join(destPkg, entry);
      if (lstatOrNull(destEntry) === null)
        symlinkSync(
          srcEntry,
          destEntry,
          lstatSync(srcEntry).isDirectory() ? "dir" : "file",
        );
    }
  }
}

export interface FrontendSupplySyncResult {
  /** True when staged @alioth packages were available and the supply channel was materialized. */
  readonly provisioned: boolean;
  /** True when pnpm-workspace.yaml or any module package.json changed on disk. */
  readonly changed: boolean;
  readonly memberCount: number;
}

function extractStagedSection(stagedRoot: string, key: "catalog" | "allowBuilds"): Record<string, unknown> {
  const wsFile = path.join(stagedRoot, "pnpm-workspace.yaml");
  if (!existsSync(wsFile)) return {};
  try {
    const doc = parseYaml(readFileSync(wsFile, "utf8")) as Record<string, unknown> | null;
    const val = doc?.[key];
    return val && typeof val === "object" ? (val as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

/**
 * Materialize the contentRoot-owned pnpm supply channel that upstream
 * `nsRepoOf(Pre-Proc/<ns>)` resolves to when `Pre-Proc/<ns>` is a real directory:
 * - root `package.json` (private workspace root) and `pnpm-workspace.yaml` with
 *   CONCRETE relative `Pre-Proc/<ns>/…/frontend` member paths (the isolation check
 *   compares literal strings, not globs) + upstream `catalog:` versions;
 * - staged `Framework/frontend` links (for `check-namespace-frontend.ts` relative preset import);
 * - module `package.json` `@alioth/*` specs rewritten to `link:` staged package dirs
 *   (mirrors upstream `ns-frontend-workspace.ts link` `workspace:*` → `link:` conversion).
 */
function readPkgVersion(pkgJsonPath: string): string | null {
  try {
    const j = JSON.parse(readFileSync(pkgJsonPath, "utf8")) as { version?: unknown };
    return typeof j.version === "string" && j.version.trim() !== "" ? j.version.trim() : null;
  } catch {
    return null;
  }
}

export function syncContentRootFrontendSupply(
  preProcRoot: string,
  contentRoot: string,
  options: ContentWorkspaceOptions = {},
): FrontendSupplySyncResult {
  const stagedRoot = options.stagedFrontendRoot ?? DEFAULT_STAGED_FRONTEND_ROOT;
  const stagedFe = path.join(stagedRoot, "Framework", "frontend");
  if (!existsSync(stagedFe)) return { provisioned: false, changed: false, memberCount: 0 };

  ensureStagedFrameworkLinks(contentRoot, stagedRoot);

  const rootPkg = path.join(contentRoot, "package.json");
  let changed = false;
  if (lstatOrNull(rootPkg) === null) {
    writeFileSync(
      rootPkg,
      `${JSON.stringify({ name: "alioth-content-root", version: "0.0.0", private: true }, null, 2)}\n`,
    );
    changed = true;
  }
  const npmrc = path.join(contentRoot, ".npmrc");
  if (lstatOrNull(npmrc) === null) {
    writeFileSync(
      npmrc,
      "registry=https://registry.npmmirror.com\nfetch-timeout=600000\n",
    );
  }

  const members: string[] = [];
  for (const ns of listSubdirs(preProcRoot)) {
    const appsDir = path.join(preProcRoot, ns, "Sources", "Apps");
    for (const kind of ["Modules", "Blocks", "Services"] as const) {
      for (const unit of listSubdirs(path.join(appsDir, kind))) {
        const rel = `Pre-Proc/${ns}/Sources/Apps/${kind}/${unit}/frontend`;
        if (existsSync(path.join(contentRoot, rel, "package.json")))
          members.push(rel);
      }
    }
  }
  members.sort();

  const allowBuilds = extractStagedSection(stagedRoot, "allowBuilds");
  const catalog = extractStagedSection(stagedRoot, "catalog");
  // Mirror upstream allowBuilds: without it pnpm 12 strictDepBuilds fails ERR_PNPM_IGNORED_BUILDS on esbuild.
  const wsDoc: Record<string, unknown> = { packages: members };
  if (Object.keys(allowBuilds).length > 0) wsDoc.allowBuilds = allowBuilds;
  if (Object.keys(catalog).length > 0) wsDoc.catalog = catalog;
  // Pin vite and @vitejs/plugin-react to the EXACT versions linked in staged
  // @alioth/config. rolldown hard-fails BUILTIN_PLUGIN_VERSION_MISMATCH when
  // config's preset plugins come from vite/rolldown 8.4.5/1.5.1 while workspace
  // resolves a newer ^ range like vite 8.4.6 (rolldown 1.6.0).
  const viteVer = readPkgVersion(path.join(stagedFe, "config", "node_modules", "vite", "package.json"));
  const pluginReactVer = readPkgVersion(path.join(stagedFe, "config", "node_modules", "@vitejs", "plugin-react", "package.json"));
  const overrides: Record<string, string> = {};
  if (viteVer !== null) overrides.vite = viteVer;
  if (pluginReactVer !== null) overrides["@vitejs/plugin-react"] = pluginReactVer;
  if (Object.keys(overrides).length > 0) wsDoc.overrides = overrides;
  const wsText = stringifyYaml(wsDoc, { lineWidth: 0 });
  const wsFile = path.join(contentRoot, "pnpm-workspace.yaml");
  const beforeWs = existsSync(wsFile) ? readFileSync(wsFile, "utf8") : "";
  if (beforeWs !== wsText) {
    writeFileSync(wsFile, wsText, "utf8");
    changed = true;
  }

  const stagedPkgDirs = new Map<string, string>();
  for (const pkg of STAGED_FRONTEND_PACKAGES) {
    const dir = path.join(stagedFe, pkg);
    if (existsSync(path.join(dir, "package.json"))) stagedPkgDirs.set(pkg, dir);
  }

  for (const rel of members) {
    const pjPath = path.join(contentRoot, rel, "package.json");
    try {
      const pj = JSON.parse(readFileSync(pjPath, "utf8")) as Record<
        string,
        unknown
      >;
      let modified = false;
      for (const field of ["dependencies", "devDependencies"] as const) {
        const deps = pj[field];
        if (deps === null || typeof deps !== "object") continue;
        for (const [dep, spec] of Object.entries(
          deps as Record<string, unknown>,
        )) {
          if (!dep.startsWith("@alioth/")) continue;
          const short = dep.slice("@alioth/".length);
          const target = stagedPkgDirs.get(short);
          if (target === undefined) continue;
          const desired = `link:${target}`;
          if (spec !== desired) {
            (deps as Record<string, unknown>)[dep] = desired;
            modified = true;
          }
        }
      }
      if (modified) {
        writeFileSync(pjPath, `${JSON.stringify(pj, null, 2)}\n`, "utf8");
        changed = true;
      }
      // Canonical module-template/src/vite-env.d.ts: TS6/7 bundler mode raises TS2882
      // on side-effect `import "./theme.css"` without vite/client ambient types.
      const viteEnv = path.join(contentRoot, rel, "src", "vite-env.d.ts");
      if (lstatOrNull(viteEnv) === null) {
        mkdirSync(path.dirname(viteEnv), { recursive: true });
        writeFileSync(viteEnv, "/// <reference types=\"vite/client\" />\n", "utf8");
      }
    } catch {
      // Malformed package.json surfaces in gate output; never silently fabricate.
    }
  }

  return { provisioned: true, changed, memberCount: members.length };
}
