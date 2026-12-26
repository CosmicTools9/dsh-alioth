/**
 * shell-icon-fallback.test.ts — 共享壳图标回退（规约 `block-schema#prototype-shell-icon-fallback`）
 *
 * 静态渲染 `alioth-design/references/gateway-shell.tsx`，不依赖浏览器。壳在模块顶层读取
 * `window.SvgIcon` / `window.ICONS` ⇒ 先挂桩再动态导入；两个场景各要一份不同的 `window`，
 * 以查询串区分取两个独立模块实例。桩池的键集取真实原型图标池（`readIconPool`），
 * 壳顶栏的图标键全部命中，回退只发生在被测导航项上。
 *
 * 用法: bun test scripts/lib/shell-icon-fallback.test.ts
 */

import { describe, expect, it, mock } from "bun:test";
import { createRequire } from "node:module";
import path from "node:path";
import { FALLBACK_ICON, readIconPool } from "./icon-pool";

const repoRoot = path.resolve(import.meta.dirname, "../..");
const shellSource = path.join(
  repoRoot,
  ".agents/skills/alioth-design/references/gateway-shell.tsx",
);
// 与 references/tsconfig.json 的 paths 同源：共享壳的 react 运行时取 Framework 组件工作区
const reactRuntime = path.join(
  repoRoot,
  "Framework/frontend/components/node_modules",
);
const requireRuntime = createRequire(import.meta.url);
for (const specifier of [
  "react",
  "react/jsx-runtime",
  "react/jsx-dev-runtime",
  "react-dom",
  "react-dom/server",
]) {
  mock.module(specifier, () => requireRuntime(path.join(reactRuntime, specifier)));
}

const React = requireRuntime(path.join(reactRuntime, "react")) as {
  createElement: (type: unknown, props: Record<string, unknown>) => unknown;
};
const { renderToStaticMarkup } = requireRuntime(
  path.join(reactRuntime, "react-dom/server"),
) as { renderToStaticMarkup: (node: unknown) => string };

const LABEL = "SAP 导入";
const POOL_KEYS = [...readIconPool(repoRoot)].filter((key) => key !== FALLBACK_ICON);
/** 顶栏品牌图标与「命中」场景各取一枚池内键（与缺省图标不同）。 */
const [BRAND_ICON, HIT_ICON] = POOL_KEYS;

/** 挂 `window` 桩：图标池 = 真实池键集（值用键名，便于在输出里辨认）；`withIcon` 控制是否注册图标组件。 */
function mountWindow(withIcon: boolean) {
  (globalThis as { window?: unknown }).window = {
    location: {
      pathname: "/",
      href: "http://localhost/",
      origin: "http://localhost",
      search: "",
      hash: "",
    },
    ICONS: Object.fromEntries(
      [FALLBACK_ICON, ...POOL_KEYS].map((key) => [key, key]),
    ),
    ...(withIcon
      ? {
          SvgIcon: (props: { html: string; size?: number }) =>
            React.createElement("svg", { "data-icon": props.html }),
        }
      : {}),
  };
}

type ShellModule = {
  GatewayShell: (props: Record<string, unknown>) => unknown;
};

async function loadShell(variant: string): Promise<ShellModule> {
  return (await import(`${shellSource}?${variant}`)) as ShellModule;
}

function renderNav(shell: ShellModule, icon: string): string {
  return renderToStaticMarkup(
    React.createElement(shell.GatewayShell, {
      brand: "品牌",
      brandIcon: BRAND_ICON,
      navGroups: [{ label: "作业台", items: [{ id: "nav-a", label: LABEL, icon }] }],
      activeId: "nav-a",
      onSelect: () => {},
      hideWorkspaceDock: true,
      hideFooter: true,
      children: null,
    }),
  );
}

/** 各 `<button>` 的文本内容（按文档顺序，含后代文本节点）。 */
async function buttonTexts(html: string): Promise<string[]> {
  const out: string[][] = [];
  let current: string[] = [];
  await new HTMLRewriter()
    .on("button", {
      element() {
        current = [];
        out.push(current);
      },
      text(text) {
        current.push(text.text);
      },
    })
    .transform(new Response(html))
    .text();
  return out.map((parts) => parts.join(""));
}

describe("共享壳图标回退", () => {
  it("图标键池内缺位 ⇒ 回退缺省图标，导航按钮文本逐字等于标签", async () => {
    mountWindow(true);
    const html = renderNav(await loadShell("icon-component-registered"), "not-in-pool");
    expect(html).toContain(`data-icon="${FALLBACK_ICON}"`);
    expect(html).not.toContain("•");
    expect(await buttonTexts(html)).toContain(LABEL);
  });

  it("图标键命中 ⇒ 渲染该图标，不回退", async () => {
    mountWindow(true);
    const html = renderNav(await loadShell("icon-component-registered-hit"), HIT_ICON);
    expect(html).toContain(`data-icon="${HIT_ICON}"`);
    expect(html).not.toContain("•");
    expect(await buttonTexts(html)).toContain(LABEL);
  });

  it("图标组件未注册 ⇒ 尺寸占位，文本为空", async () => {
    mountWindow(false);
    const html = renderNav(await loadShell("icon-component-missing"), HIT_ICON);
    expect(html).not.toContain("data-icon=");
    expect(html).toContain('aria-hidden="true"');
    expect(html).toContain("width:16px;height:16px");
    expect(html).not.toContain("•");
    expect(await buttonTexts(html)).toContain(LABEL);
  });
});
