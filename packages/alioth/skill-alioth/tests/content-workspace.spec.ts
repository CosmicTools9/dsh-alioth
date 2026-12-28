import {
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { parse as parseYaml } from "yaml";
import {
  syncContentRootCargoMembers,
  syncContentRootFrontendSupply,
} from "../src/content-workspace.ts";

const roots: string[] = [];
afterEach(() => {
  for (const r of roots.splice(0)) rmSync(r, { recursive: true, force: true });
});

function tempRoot(prefix: string): string {
  const d = mkdtempSync(path.join(tmpdir(), prefix));
  roots.push(d);
  return d;
}

describe("syncContentRootCargoMembers", () => {
  it("includes healthy user service crates and skips Alioth baseline and broken path-dep crates without touching workspace.package", () => {
    const root = tempRoot("cargo-sync-");
    const preProc = path.join(root, "Pre-Proc");
    const writeManifest = (rel: string, body: string) => {
      const dir = path.join(preProc, rel);
      mkdirSync(dir, { recursive: true });
      writeFileSync(path.join(dir, "Cargo.toml"), body);
    };
    writeManifest(
      "U-alice/Sources/Apps/Services/books/backend",
      '[package]\nname = "books-svc"\n',
    );
    writeManifest(
      "U-alice/Sources/Apps/Services/bad/backend",
      '[package]\nname = "bad-svc"\n[dependencies]\ncommon = { path = "../../../../Framework/backend/common" }\n',
    );
    writeManifest(
      "Alioth/Sources/Apps/Services/terminal/backend",
      '[package]\nname = "term"\n',
    );
    mkdirSync(path.join(preProc, "Alioth"), { recursive: true });

    writeFileSync(
      path.join(root, "Cargo.toml"),
      '[workspace]\nresolver = "2"\nmembers = ["Framework/backend/*", "Gateway/backend", "Pre-Proc/Alioth/Sources/Apps/Services/*/backend"]\nexclude = ["Pre-Proc/Demo/**"]\n\n[workspace.package]\nedition = "2021"\n',
    );

    expect(syncContentRootCargoMembers(preProc, root)).toBe(true);
    const text = readFileSync(path.join(root, "Cargo.toml"), "utf8");
    expect(text).toContain(
      "Pre-Proc/U-alice/Sources/Apps/Services/books/backend",
    );
    expect(text).not.toContain("bad-svc"); // (not serialized) — verify via members array below
    expect(text).toContain('edition = "2021"');
    expect(text).not.toContain("Pre-Proc/Alioth/Sources");
    expect(text).not.toContain("Sources/Apps/Services/bad/backend");

    // Idempotent second run must not report a change.
    expect(syncContentRootCargoMembers(preProc, root)).toBe(false);
  });
});

describe("syncContentRootFrontendSupply", () => {
  it("writes concrete member paths, catalog and @alioth link specs, links staged packages, and is idempotent", () => {
    const root = tempRoot("fe-supply-");
    const staged = path.join(root, "staged-fe");
    for (const p of ["api", "components", "composables", "config"]) {
      mkdirSync(path.join(staged, "Framework", "frontend", p, "dist"), {
        recursive: true,
      });
      writeFileSync(
        path.join(staged, "Framework", "frontend", p, "package.json"),
        JSON.stringify({ name: `@alioth/${p}` }),
      );
    }
    writeFileSync(
      path.join(staged, "pnpm-workspace.yaml"),
      "packages:\n  - Framework/frontend/*\ncatalog:\n  react: ^19.3.1\n  vite: ^8.4.5\n",
    );

    const preProc = path.join(root, "Pre-Proc");
    const feDir = path.join(
      preProc,
      "U-bob",
      "Sources",
      "Apps",
      "Modules",
      "book",
      "frontend",
    );
    mkdirSync(feDir, { recursive: true });
    writeFileSync(
      path.join(feDir, "package.json"),
      JSON.stringify({
        name: "@alioth/book-frontend",
        dependencies: { "@alioth/api": "workspace:*", react: "catalog:" },
      }),
    );

    // Existing vendor-shaped config dir (no vite/ symlink yet) must get missing top-level entries linked.
    mkdirSync(path.join(root, "Framework", "frontend", "config"), {
      recursive: true,
    });

    const r1 = syncContentRootFrontendSupply(preProc, root, {
      stagedFrontendRoot: staged,
    });
    expect(r1.provisioned).toBe(true);
    expect(r1.changed).toBe(true);
    expect(r1.memberCount).toBe(1);

    const ws = parseYaml(
      readFileSync(path.join(root, "pnpm-workspace.yaml"), "utf8"),
    ) as { packages: string[]; catalog: Record<string, string> };
    expect(ws.packages).toEqual([
      "Pre-Proc/U-bob/Sources/Apps/Modules/book/frontend",
    ]);
    expect(ws.catalog.react).toBe("^19.3.1");

    const pj = JSON.parse(
      readFileSync(path.join(feDir, "package.json"), "utf8"),
    );
    expect(pj.dependencies["@alioth/api"]).toBe(
      `link:${staged}/Framework/frontend/api`,
    );
    expect(pj.dependencies.react).toBe("catalog:");
    expect(existsSync(path.join(root, "package.json"))).toBe(true);
    expect(
      lstatSync(
        path.join(root, "Framework", "frontend", "api"),
      ).isSymbolicLink(),
    ).toBe(true);
    expect(
      existsSync(
        path.join(root, "Framework", "frontend", "config", "package.json"),
      ),
    ).toBe(true);

    // Repeat call with unchanged inputs reports no change (prevents redundant 900s pnpm install per gate).
    const r2 = syncContentRootFrontendSupply(preProc, root, {
      stagedFrontendRoot: staged,
    });
    expect(r2.changed).toBe(false);
  });
});
