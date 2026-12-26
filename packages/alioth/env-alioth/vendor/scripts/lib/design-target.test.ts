import { describe, expect, it } from "bun:test";
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { loadHostProfiles, resolveDesignTarget } from "./design-target";

const repoRoot = path.resolve(import.meta.dirname, "../..");
const canonicalProfiles = path.join(
  repoRoot,
  ".agents",
  "skills",
  "alioth-design",
  "references",
  "host-profiles.json",
);

function appFixture(declaration: Record<string, unknown>): {
  repoRoot: string;
  path: string;
} {
  const root = mkdtempSync(path.join(tmpdir(), "design-target-"));
  const appDir = path.join(root, "Pre-Proc", "Acme", "Apps", "hq");
  mkdirSync(appDir, { recursive: true });
  const declarationPath = path.join(appDir, "app.json");
  writeFileSync(declarationPath, JSON.stringify(declaration));
  const profileTarget = path.join(
    root,
    ".agents",
    "skills",
    "alioth-design",
    "references",
    "host-profiles.json",
  );
  mkdirSync(path.dirname(profileTarget), { recursive: true });
  copyFileSync(canonicalProfiles, profileTarget);
  return { repoRoot: root, path: declarationPath };
}

describe("resolveDesignTarget", () => {
  it("无路径、声明或显式宿主时默认 Gateway App", () => {
    expect(resolveDesignTarget({ repoRoot })).toEqual({
      level: "app",
      runtime: "web",
      appWebHost: "gateway",
      executionProfile: "gateway",
    });
  });

  it("仅有需求文本时派生 Module、Block 与 App 层级", () => {
    expect(
      resolveDesignTarget({ repoRoot, requirement: "设计订单 Module 模块" })
        .level,
    ).toBe("module");
    expect(
      resolveDesignTarget({ repoRoot, requirement: "设计表单 Block 组件" })
        .level,
    ).toBe("block");
    expect(
      resolveDesignTarget({ repoRoot, requirement: "设计 App 应用导航" }).level,
    ).toBe("app");
  });

  it("Web Module 的 screens 子目录不构成 native-screen", () => {
    expect(
      resolveDesignTarget({
        repoRoot,
        path: "Pre-Proc/Acme/Sources/Apps/Modules/orders/screens",
      }),
    ).toEqual({
      level: "module",
      runtime: "web",
      appWebHost: "gateway",
      executionProfile: "gateway",
    });
  });

  it("Gateway Module 名 android/ios 下的 screens 仍是 Web Module", () => {
    for (const name of ["android", "ios"])
      expect(
        resolveDesignTarget({
          repoRoot,
          path: `Pre-Proc/Acme/Sources/Apps/Modules/${name}/screens`,
          platform: "web",
        }),
      ).toEqual({
        level: "module",
        runtime: "web",
        appWebHost: "gateway",
        executionProfile: "gateway",
      });
  });

  it("普通 Gateway Module 名为 Open 时不误选 OpenActivity", () => {
    expect(
      resolveDesignTarget({
        repoRoot,
        path: "Pre-Proc/Acme/Sources/Apps/Modules/Open",
      }),
    ).toEqual({
      level: "module",
      runtime: "web",
      appWebHost: "gateway",
      executionProfile: "gateway",
    });
  });

  it("Open 与 Prototypes/Open 路径优先派生 OpenActivity，并保留层级", () => {
    expect(
      resolveDesignTarget({
        repoRoot,
        path: "Pre-Proc/Acme/Sources/Open/Modules/orders",
      }),
    ).toEqual({
      level: "module",
      runtime: "web",
      appWebHost: "openactivity",
      executionProfile: "openactivity",
    });
    expect(
      resolveDesignTarget({
        repoRoot,
        path: "Pre-Proc/Acme/Prototypes/Open/Blocks/order-form",
      }),
    ).toEqual({
      level: "block",
      runtime: "web",
      appWebHost: "openactivity",
      executionProfile: "openactivity",
    });
  });

  it("Open/Apps 声明与 Prototypes/Open/Apps 原型面都解析为 OpenActivity App", () => {
    const fixture = appFixture({});
    mkdirSync(
      path.join(fixture.repoRoot, "Pre-Proc", "Acme", "Open", "Apps", "desk"),
      { recursive: true },
    );
    writeFileSync(
      path.join(
        fixture.repoRoot,
        "Pre-Proc",
        "Acme",
        "Open",
        "Apps",
        "desk",
        "app.json",
      ),
      JSON.stringify({ namespace: "Acme", config: { modules: [] } }),
    );
    for (const target of [
      "Pre-Proc/Acme/Open/Apps/desk",
      "Pre-Proc/Acme/Prototypes/Open/Apps/desk/llm-tsx/app.tsx",
    ]) {
      expect(
        resolveDesignTarget({ repoRoot: fixture.repoRoot, path: target }),
      ).toEqual({
        level: "app",
        runtime: "web",
        appWebHost: "openactivity",
        executionProfile: "openactivity",
      });
    }
  });

  it("拒绝非 canonical host/shell 声明：openactivity、显式 standard、非 Open 的 --host openactivity", () => {
    expect(() => resolveDesignTarget(appFixture({ host: "openactivity" }))).toThrow(
      "app.json#host 未知宿主",
    );
    expect(() => resolveDesignTarget(appFixture({ shell: "standard" }))).toThrow(
      "app.json#shell 未知壳",
    );
    const fixture = appFixture({});
    expect(() =>
      resolveDesignTarget({ repoRoot: fixture.repoRoot, host: "openactivity" }),
    ).toThrow("input.host=openactivity 不支持");
  });

  it("OA 路径要求 host 省略或 gateway；声明 dubhe-agent 必须冲突", () => {
    const fixture = appFixture({});
    const oaDir = path.join(
      fixture.repoRoot,
      "Pre-Proc",
      "Acme",
      "Open",
      "Apps",
      "desk",
    );
    mkdirSync(oaDir, { recursive: true });
    const declaration = path.join(oaDir, "app.json");
    writeFileSync(declaration, JSON.stringify({ host: "dubhe-agent" }));
    expect(() =>
      resolveDesignTarget({
        repoRoot: fixture.repoRoot,
        path: "Pre-Proc/Acme/Prototypes/Open/Apps/desk",
      }),
    ).toThrow("Open 路径要求 app.json 省略 host 或 host=gateway");
    writeFileSync(declaration, JSON.stringify({ host: "gateway" }));
    expect(
      resolveDesignTarget({
        repoRoot: fixture.repoRoot,
        path: "Pre-Proc/Acme/Prototypes/Open/Apps/desk",
      }),
    ).toEqual({
      level: "app",
      runtime: "web",
      appWebHost: "openactivity",
      executionProfile: "openactivity",
    });
  });

  it("staged declaration 决定宿主：首次 compose 无正式 app.json 也按 Dubhe 构建目标", () => {
    const fixture = appFixture({});
    rmSync(fixture.path, { force: true });
    const staged = path.join(
      fixture.repoRoot,
      "Pre-Proc",
      "Acme",
      "Apps",
      ".hq.staging",
      "app.json",
    );
    mkdirSync(path.dirname(staged), { recursive: true });
    writeFileSync(staged, JSON.stringify({ host: "dubhe-agent", shell: "command" }));
    expect(
      resolveDesignTarget({
        repoRoot: fixture.repoRoot,
        path: "Pre-Proc/Acme/Prototypes/Apps/hq/llm-tsx/app.tsx",
        declaration: staged,
      }),
    ).toEqual({
      level: "app",
      runtime: "web",
      appWebHost: "dubhe-agent",
      executionProfile: "dubhe-command",
    });
  });

  it("宿主变更 recompose：staged declaration 覆盖正式位置旧 gateway 声明", () => {
    const fixture = appFixture({ host: "gateway" });
    const staged = path.join(
      fixture.repoRoot,
      "Pre-Proc",
      "Acme",
      "Apps",
      ".hq.recompose",
      "app.json",
    );
    mkdirSync(path.dirname(staged), { recursive: true });
    writeFileSync(staged, JSON.stringify({ host: "dubhe-agent" }));
    expect(
      resolveDesignTarget({
        repoRoot: fixture.repoRoot,
        path: "Pre-Proc/Acme/Prototypes/Apps/hq/llm-tsx/app.tsx",
        declaration: staged,
      }),
    ).toEqual({
      level: "app",
      runtime: "web",
      appWebHost: "dubhe-agent",
      executionProfile: "dubhe-agent",
    });
    expect(() =>
      resolveDesignTarget({
        repoRoot: fixture.repoRoot,
        path: "Pre-Proc/Acme/Prototypes/Apps/hq/llm-tsx/app.tsx",
        declaration: "Pre-Proc/Acme/Apps/.missing/app.json",
      }),
    ).toThrow("显式声明文件不存在");
  });

  it("Dubhe standard 与 command 从 app.json 派生", () => {
    expect(
      resolveDesignTarget(appFixture({ host: "dubhe-agent" })),
    ).toEqual({
      level: "app",
      runtime: "web",
      appWebHost: "dubhe-agent",
      executionProfile: "dubhe-agent",
    });
    expect(
      resolveDesignTarget(
        appFixture({ host: "dubhe-agent", shell: "command" }),
      ),
    ).toEqual({
      level: "app",
      runtime: "web",
      appWebHost: "dubhe-agent",
      executionProfile: "dubhe-command",
    });
  });

  it("显式 native-screen 需求在 Android 与 iOS 上保留屏幕层级", () => {
    for (const platform of ["android", "ios"] as const)
      expect(
        resolveDesignTarget({ repoRoot, requirement: "native-screen", platform }),
      ).toEqual({
        level: "native-screen",
        runtime: platform,
        appWebHost: "none",
        executionProfile: platform,
      });
  });

  it("Dubhe 混合 App 显式请求 Android/iOS 时保留 Web 身份且不继承 command", () => {
    const fixture = appFixture({ host: "dubhe-agent", shell: "command" });
    expect(resolveDesignTarget({ ...fixture, platform: "android" })).toEqual({
      level: "app",
      runtime: "android",
      appWebHost: "dubhe-agent",
      executionProfile: "android",
    });
    expect(resolveDesignTarget({ ...fixture, platform: "ios" })).toEqual({
      level: "app",
      runtime: "ios",
      appWebHost: "dubhe-agent",
      executionProfile: "ios",
    });
  });

  it("原生路径与 native-screen 需求无需 Web 壳", () => {
    expect(
      resolveDesignTarget({
        repoRoot,
        path: "Pre-Proc/Acme/Apps/field/android/screens/login",
      }),
    ).toEqual({
      level: "native-screen",
      runtime: "android",
      appWebHost: "none",
      executionProfile: "android",
    });
    expect(
      resolveDesignTarget({ repoRoot, requirement: "设计 iOS 原生页面" }),
    ).toEqual({
      level: "native-screen",
      runtime: "ios",
      appWebHost: "none",
      executionProfile: "ios",
    });
  });
});

describe("resolveDesignTarget 非法组合", () => {
  it("拒绝 schema 同集的非法 host/shell 声明", () => {
    for (const host of ["unknown", null, "", 42])
      expect(() => resolveDesignTarget(appFixture({ host }))).toThrow(
        "app.json#host",
      );
    for (const shell of ["sidebar", null, 42])
      expect(() =>
        resolveDesignTarget(appFixture({ host: "dubhe-agent", shell })),
      ).toThrow("app.json#shell");
    expect(() =>
      resolveDesignTarget(appFixture({ host: "gateway", shell: "command" })),
    ).toThrow("app.json#host=gateway 与 app.json#shell=command 冲突");
    expect(() => resolveDesignTarget(appFixture({ shell: "command" }))).toThrow(
      "app.json#shell=command 要求 app.json#host=dubhe-agent",
    );
  });

  it("拒绝 native-screen+Web 与 Module/Block+native", () => {
    expect(() =>
      resolveDesignTarget({
        repoRoot,
        path: "Pre-Proc/Acme/Apps/field/android/screens/login",
        platform: "web",
      }),
    ).toThrow("native-screen + runtime=web");
    expect(() =>
      resolveDesignTarget({
        repoRoot,
        requirement: "native-screen 页面",
        platform: "web",
      }),
    ).toThrow("native-screen + runtime=web");
    for (const kind of ["Modules", "Blocks"])
      expect(() =>
        resolveDesignTarget({
          repoRoot,
          path: `Pre-Proc/Acme/Sources/Apps/${kind}/orders`,
          platform: "android",
        }),
      ).toThrow(`${kind === "Modules" ? "module" : "block"} + native`);
  });

  it("显式宿主与路径或 App 声明冲突时指出双方来源", () => {
    expect(() =>
      resolveDesignTarget({
        ...appFixture({ host: "dubhe-agent" }),
        host: "gateway",
      }),
    ).toThrow("input.host=gateway 与 app.json#host=dubhe-agent 冲突");
    expect(() =>
      resolveDesignTarget({
        repoRoot,
        path: "Pre-Proc/Acme/Prototypes/Open/Apps/desk",
        host: "gateway",
      }),
    ).toThrow("input.host=gateway 与 path Open=openactivity 冲突");
  });

  it("解析目标时损坏或缺 evidenceProfile 的 Profile 不得回退", () => {
    const missingRoot = mkdtempSync(path.join(tmpdir(), "target-no-profiles-"));
    expect(() => resolveDesignTarget({ repoRoot: missingRoot })).toThrow(
      "host-profiles.json",
    );

    const fixture = appFixture({});
    const profilePath = path.join(
      fixture.repoRoot,
      ".agents",
      "skills",
      "alioth-design",
      "references",
      "host-profiles.json",
    );
    const profiles = loadHostProfiles();
    profiles.gateway.evidenceProfile = "";
    writeFileSync(profilePath, JSON.stringify(profiles));
    expect(() => resolveDesignTarget(fixture)).toThrow(
      "gateway.evidenceProfile",
    );
  });
});

describe("loadHostProfiles", () => {
  it("加载六个执行 Profile 及唯一资产指针", () => {
    const profiles = loadHostProfiles();
    expect(Object.keys(profiles).sort()).toEqual(
      [
        "android",
        "dubhe-agent",
        "dubhe-command",
        "gateway",
        "ios",
        "openactivity",
      ].sort(),
    );
    expect(profiles.gateway).toEqual({
      skillOwner: "alioth-design",
      productionShell: "Gateway/frontend/src/App.tsx",
      prototypeAdapter:
        ".agents/skills/alioth-design/references/gateway-shell.tsx",
      evidenceProfile: "web-gateway",
    });
    expect(profiles.openactivity.productionShell).toBe(
      "Framework/frontend/activity-shell/src/index.tsx",
    );
    expect(profiles["dubhe-command"].prototypeAdapter).toBe(
      ".agents/skills/alioth-design/references/DubheShell.tsx",
    );
    expect(profiles.android.skillOwner).toBe("alioth-mobile");
    expect(profiles.ios.skillOwner).toBe("alioth-mobile");
  });

  it("损坏 JSON 与未知键带来源 fail-loud", () => {
    const root = mkdtempSync(path.join(tmpdir(), "host-profiles-"));
    const references = path.join(
      root,
      ".agents",
      "skills",
      "alioth-design",
      "references",
    );
    mkdirSync(references, { recursive: true });
    const profilePath = path.join(references, "host-profiles.json");
    writeFileSync(profilePath, "{broken");
    expect(() => loadHostProfiles(root)).toThrow(profilePath);

    writeFileSync(
      profilePath,
      JSON.stringify({
        gateway: {
          skillOwner: "alioth-design",
          productionShell: "Gateway/frontend/src/App.tsx",
          prototypeAdapter: "gateway-shell.tsx",
          evidenceProfile: "web-gateway",
          unexpected: true,
        },
      }),
    );
    expect(() => loadHostProfiles(root)).toThrow("gateway.unexpected");
  });
});

describe("resolveDesignTarget 从所属 App 派生 Module/Block 宿主", () => {
  function ownershipFixture(
    apps: Array<{
      code: string;
      declaration: Record<string, unknown>;
      modules: string[];
    }>,
    options: {
      modules?: Array<{ id: string; blocks: string[] }>;
      blocks?: Array<{ id: string; ownerModule?: string }>;
    } = {},
  ): string {
    const root = mkdtempSync(path.join(tmpdir(), "design-target-owner-"));
    const profileTarget = path.join(
      root,
      ".agents",
      "skills",
      "alioth-design",
      "references",
      "host-profiles.json",
    );
    mkdirSync(path.dirname(profileTarget), { recursive: true });
    copyFileSync(canonicalProfiles, profileTarget);
    for (const app of apps) {
      const dir = path.join(root, "Pre-Proc", "Acme", "Apps", app.code);
      mkdirSync(dir, { recursive: true });
      writeFileSync(
        path.join(dir, "app.json"),
        JSON.stringify({ ...app.declaration, config: { modules: app.modules } }),
      );
    }
    for (const module of options.modules ?? []) {
      const dir = path.join(
        root,
        "Pre-Proc",
        "Acme",
        "Sources",
        "Apps",
        "Modules",
        module.id,
      );
      mkdirSync(dir, { recursive: true });
      writeFileSync(
        path.join(dir, "module.json"),
        JSON.stringify({
          id: module.id,
          blockAssembly: { blocks: module.blocks.map((id) => ({ id })) },
        }),
      );
    }
    for (const block of options.blocks ?? []) {
      const dir = path.join(
        root,
        "Pre-Proc",
        "Acme",
        "Sources",
        "Apps",
        "Blocks",
        block.id,
      );
      mkdirSync(dir, { recursive: true });
      writeFileSync(
        path.join(dir, "block.json"),
        JSON.stringify({
          id: block.id,
          ...(block.ownerModule
            ? { sharing: { ownerModule: block.ownerModule } }
            : {}),
        }),
      );
    }
    return root;
  }

  it("Dubhe command App 的 Module 与 Block 继承宿主", () => {
    const fixtureRoot = ownershipFixture(
      [
        {
          code: "v-command",
          declaration: { host: "dubhe-agent", shell: "command" },
          modules: ["v-command"],
        },
      ],
      { modules: [{ id: "v-command", blocks: ["cockpit"] }] },
    );
    expect(
      resolveDesignTarget({
        repoRoot: fixtureRoot,
        path: "Pre-Proc/Acme/Prototypes/Modules/v-command/llm-tsx/module.tsx",
      }),
    ).toEqual({
      level: "module",
      runtime: "web",
      appWebHost: "dubhe-agent",
      executionProfile: "dubhe-command",
    });
    expect(
      resolveDesignTarget({
        repoRoot: fixtureRoot,
        path: "Pre-Proc/Acme/Prototypes/Blocks/cockpit/llm-tsx/block.tsx",
      }),
    ).toEqual({
      level: "block",
      runtime: "web",
      appWebHost: "dubhe-agent",
      executionProfile: "dubhe-command",
    });
    expect(
      resolveDesignTarget({
        repoRoot: fixtureRoot,
        path: "Pre-Proc/Acme/Sources/Apps/Modules/v-command/frontend/src/index.ts",
      }).executionProfile,
    ).toBe("dubhe-command");
  });

  it("Block 归属经 block.json#sharing.ownerModule 回退", () => {
    const fixtureRoot = ownershipFixture(
      [
        {
          code: "knowledge",
          declaration: { host: "dubhe-agent" },
          modules: ["corpus"],
        },
      ],
      { blocks: [{ id: "corpus-table", ownerModule: "Acme/corpus" }] },
    );
    expect(
      resolveDesignTarget({
        repoRoot: fixtureRoot,
        path: "Pre-Proc/Acme/Prototypes/Blocks/corpus-table/llm-tsx/block.tsx",
      }),
    ).toEqual({
      level: "block",
      runtime: "web",
      appWebHost: "dubhe-agent",
      executionProfile: "dubhe-agent",
    });
  });

  it("Gateway App 的 Module 与无归属 Module 保持 Gateway", () => {
    const fixtureRoot = ownershipFixture(
      [{ code: "hq", declaration: {}, modules: ["orders"] }],
      { modules: [{ id: "orders", blocks: [] }] },
    );
    expect(
      resolveDesignTarget({
        repoRoot: fixtureRoot,
        path: "Pre-Proc/Acme/Prototypes/Modules/orders/llm-tsx/module.tsx",
      }).executionProfile,
    ).toBe("gateway");
    expect(
      resolveDesignTarget({
        repoRoot: fixtureRoot,
        path: "Pre-Proc/Acme/Prototypes/Modules/orphan/llm-tsx/module.tsx",
      }).executionProfile,
    ).toBe("gateway");
  });

  it("同一 Module 归属多个宿主声明不同的 App 时 fail-loud", () => {
    const fixtureRoot = ownershipFixture(
      [
        { code: "a-dubhe", declaration: { host: "dubhe-agent" }, modules: ["shared"] },
        { code: "z-gateway", declaration: {}, modules: ["shared"] },
      ],
      { modules: [{ id: "shared", blocks: [] }] },
    );
    expect(() =>
      resolveDesignTarget({
        repoRoot: fixtureRoot,
        path: "Pre-Proc/Acme/Prototypes/Modules/shared/llm-tsx/module.tsx",
      }),
    ).toThrow("归属多个 App 且宿主声明冲突");
  });

  it("归属声明损坏时 fail-loud，不回退 Gateway", () => {
    const fixtureRoot = ownershipFixture([
      { code: "hq", declaration: {}, modules: ["orders"] },
    ]);
    writeFileSync(
      path.join(fixtureRoot, "Pre-Proc", "Acme", "Apps", "hq", "app.json"),
      "{broken",
    );
    expect(() =>
      resolveDesignTarget({
        repoRoot: fixtureRoot,
        path: "Pre-Proc/Acme/Prototypes/Modules/orders/llm-tsx/module.tsx",
      }),
    ).toThrow("声明文件不可解析");
  });
});
