/**
 * DubheShell.tsx — DubheAgent 原型壳（prototype-only 适配器）。
 *
 * 对齐生产 `DubheAgent/frontend/src/framework/DubheShell.tsx` 的宿主语义：
 * 工作区导航由注册表派生、标准态保留侧栏、`shell: "command"` 为无侧栏 + 悬浮入口 AI 指挥抽屉
 * （对齐生产 `AiCommandDock`：入口按钮右上悬浮、面板默认收起可展开，不占工作区 flex 宽度）。
 * 本文件只服务离线设计产物，不依赖生产路由、认证、i18n 或 registry；生产前端 MUST NOT 导入。
 *
 * App 源默认导出 AppLayout 并使用 `DubheShell`；Module/Block 源经裸标识符
 * `alioth-prototype-shell` 导入 Gateway 形入口，由本文件的兼容导出（`GatewayShell` /
 * `Navigation` / `registerModuleAccent` 等）映射到 Dubhe 壳语义。壳变体（standard/command）
 * 由构建期 `__ALIOTH_DUBHE_COMMAND__` define 注入，源文件不猜宿主。
 */
import { useState } from "react";
import type { ReactNode } from "react";

export interface DubheNavItem {
  id: string;
  label: string;
  /** 图标占位（设计稿沿用文字/字母标记，不引入 lucide-react）。 */
  marker?: string;
}

export interface DubheNavGroup {
  label?: string;
  items: DubheNavItem[];
}

export interface DubheModuleTab {
  id: string;
  label: string;
  active?: boolean;
}

export interface DubheShellProps {
  brand: string;
  /** 品牌方块文字；缺省取 brand 首字符。 */
  brandMark?: string;
  navGroups: DubheNavGroup[];
  activeId: string;
  onSelect?: (id: string) => void;
  moduleTabs?: DubheModuleTab[];
  onModuleTabChange?: (id: string) => void;
  /** `standard` = 侧栏工作区；`command` = 无侧栏 + 悬浮 AI 指挥抽屉（默认收起）。 */
  mode?: "standard" | "command";
  userName?: string;
  children: ReactNode;
}

function cn(...values: Array<string | false | null | undefined>): string {
  return values.filter(Boolean).join(" ");
}

function markOf(value: string): string {
  return value.trim().charAt(0).toUpperCase();
}

/** 侧栏：标准模式使用；command 模式不得渲染。 */
export function DubheSidebar({
  navGroups,
  activeId,
  onSelect,
}: Pick<DubheShellProps, "navGroups" | "activeId" | "onSelect">) {
  return (
    <aside
      data-slot="dubhe-sidebar"
      className="hidden dubhe-shell-w-232 shrink-0 flex-col border-r border-border bg-card md:flex"
    >
      <nav className="flex flex-1 flex-col gap-4 overflow-y-auto px-3 py-4">
        {navGroups.map((group, groupIndex) => (
          <div key={group.label ?? groupIndex}>
            {group.label ? (
              <div className="px-2 pb-1 text-[10px] font-bold uppercase tracking-[0.06em] text-muted-foreground/60">
                {group.label}
              </div>
            ) : null}
            <div className="flex flex-col gap-0.5">
              {group.items.map((item) => {
                const active = item.id === activeId;
                return (
                  <button
                    key={item.id}
                    type="button"
                    onClick={() => onSelect?.(item.id)}
                    className={cn(
                      "flex items-center gap-2.5 rounded-md px-2.5 py-2 text-left text-sm transition-colors",
                      active
                        ? "bg-primary/10 font-semibold text-primary"
                        : "text-muted-foreground hover:bg-accent hover:text-foreground",
                    )}
                    aria-current={active ? "page" : undefined}
                  >
                    <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md bg-foreground/5 text-[11px] font-bold">
                      {item.marker ?? markOf(item.label)}
                    </span>
                    <span className="truncate">{item.label}</span>
                  </button>
                );
              })}
            </div>
          </div>
        ))}
      </nav>
    </aside>
  );
}

/**
 * 壳专用尺寸工具类内聚：不写入共享 prototype-base.css，避免单壳工具类变更使全 ns 历史原型的内嵌 CSS 哈希过期。
 */
const DUBHE_SHELL_UTILITY_CSS = `
.dubhe-shell-w-232{width:232px}
.dubhe-shell-h-72{height:72px}
.dubhe-shell-w-360{width:360px}
.dubhe-shell-max-w-40{max-width:10rem}
.dubhe-shell-dock-max-w{max-width:calc(100vw - 2rem)}
`;

/** AI 指挥 Dock：仅 command 模式挂载（组件常驻、入口按钮悬浮、面板默认收起可展开）。 */
export function DubheCommandDock() {
  const [command, setCommand] = useState("");
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-expanded={open}
        aria-controls="ai-command-dock"
        className={cn(
          "fixed right-4 top-20 z-40 flex h-12 shrink-0 items-center justify-center whitespace-nowrap rounded-full px-4 text-sm font-medium shadow-lg",
          open
            ? "bg-secondary text-secondary-foreground"
            : "bg-primary text-primary-foreground",
        )}
      >
        AI 指挥
      </button>
      <aside
        id="ai-command-dock"
        data-slot="ai-command-dock"
        aria-label="AI 指挥 Dock"
        aria-hidden={!open}
        className={cn(
          "fixed bottom-4 right-4 top-36 z-40 dubhe-shell-w-360 dubhe-shell-dock-max-w flex-col gap-3 overflow-hidden rounded-[10px] border border-border bg-card p-4 shadow-2xl",
          open ? "flex" : "hidden",
        )}
      >
        <div className="text-sm font-semibold">AI 指挥</div>
        <textarea
          rows={6}
          className="resize-none rounded-md border border-input bg-background p-3 text-sm"
          style={{ minHeight: "8rem" }}
          placeholder="向 DubheAgent 下达指挥…"
          value={command}
          onChange={(event) => setCommand(event.target.value)}
        />
        <button
          type="button"
          className="rounded-md bg-primary px-4 py-2 text-sm font-medium text-primary-foreground"
        >
          执行指挥
        </button>
        <div className="text-xs text-muted-foreground">
          指挥结果按工作区上下文回流，不形成第二套业务状态。
        </div>
      </aside>
    </>
  );
}

export function DubheShell({
  brand,
  brandMark,
  navGroups,
  activeId,
  onSelect,
  moduleTabs,
  onModuleTabChange,
  mode = "standard",
  userName,
  children,
}: DubheShellProps) {
  const command = mode === "command";
  return (
    <div
      className="flex h-screen min-h-0 w-full bg-background text-foreground"
      data-dubhe-mode={mode}
    >
      <style data-dubhe-shell-css="">{DUBHE_SHELL_UTILITY_CSS}</style>
      {command ? null : (
        <DubheSidebar
          navGroups={navGroups}
          activeId={activeId}
          onSelect={onSelect}
        />
      )}
      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        <header className="flex dubhe-shell-h-72 shrink-0 items-center justify-between border-b border-border bg-background px-5">
          <div className="flex min-w-0 items-center gap-3">
            <span className="flex h-8 w-8 items-center justify-center rounded-lg bg-primary text-sm font-bold text-primary-foreground">
              {brandMark ?? markOf(brand)}
            </span>
            <span className="truncate text-sm font-semibold">{brand}</span>
            {command ? (
              <span className="hidden shrink-0 whitespace-nowrap rounded-md bg-primary/10 px-2 py-0.5 text-[11px] font-medium text-primary sm:inline-flex">
                指挥模式
              </span>
            ) : null}
          </div>
          <div className="flex items-center gap-2 text-xs text-muted-foreground">
            {userName ? (
              <span className="hidden dubhe-shell-max-w-40 truncate md:inline">{userName}</span>
            ) : null}
            <span className="flex h-7 w-7 items-center justify-center rounded-md bg-primary/10 text-[11px] font-bold text-primary">
              {markOf(userName ?? "D")}
            </span>
          </div>
        </header>
        {moduleTabs && moduleTabs.length > 0 ? (
          <nav
            aria-label="应用模块"
            className="flex shrink-0 items-center gap-1 overflow-x-auto border-b border-border bg-background px-4 py-2"
          >
            {moduleTabs.map((tab) => (
              <button
                key={tab.id}
                type="button"
                onClick={() => onModuleTabChange?.(tab.id)}
                className={cn(
                  "whitespace-nowrap rounded-md px-3 py-1.5 text-[13px] font-medium transition-colors",
                  tab.active
                    ? "bg-background text-foreground shadow-tab"
                    : "text-muted-foreground hover:bg-accent",
                )}
                aria-current={tab.active ? "page" : undefined}
              >
                {tab.label}
              </button>
            ))}
          </nav>
        ) : null}
        <main className="flex min-w-0 flex-1 flex-col overflow-hidden bg-muted/30">
          {children}
        </main>
      </div>
      {command ? <DubheCommandDock /> : null}
    </div>
  );
}

/* ────────────────────────────────────────────────────────────────
   Module/Block 兼容面（Gateway 形入口）
   ────────────────────────────────────────────────────────────────
   模块原型统一从裸标识符 `alioth-prototype-shell` 导入壳入口；构建期该别名按
   Host Profile 指向本适配器。以下导出保持与 Gateway 同名同形的签名，把
   Gateway 形 props 映射为 Dubhe 壳语义：
   - 壳变体只在构建期可知（esbuild `--define:__ALIOTH_DUBHE_COMMAND__`），
     源文件 MUST NOT 猜宿主的 command/standard。
   - Gateway 专属面（TopBar / WorkspaceDock 触发器 / Footer / 菜单模式）不在
     Dubhe 独立预览承诺范围；嵌入生产由 Dubhe 宿主壳负责。
  本文件只服务离线设计产物，生产前端 MUST NOT 导入。 */

declare const __ALIOTH_DUBHE_COMMAND__: boolean | undefined;

const moduleAccents = new Map<string, string>();

/** 与 Gateway `registerModuleAccent` 同名：记录模块辨识色（Dubhe 壳按工作区品牌取色）。 */
export function registerModuleAccent(moduleId: string, accent: string): void {
  moduleAccents.set(moduleId, accent);
}

/** 已登记模块辨识色（设计调试用；Dubhe 壳不接管全局 --primary）。 */
export function moduleAccentFor(moduleId: string): string | undefined {
  return moduleAccents.get(moduleId);
}

/* Gateway 形类型（与 gateway-shell 同名同形，供模块源类型导入）。 */
export interface NavItemDef {
  id: string;
  label: string;
  icon?: string;
  badge?: number;
}

export interface NavGroup {
  label?: string;
  icon?: string;
  items: NavItemDef[];
}

export interface ModuleTab {
  id: string;
  label: string;
  icon?: string;
  active?: boolean;
}

export interface WorkspaceTrigger {
  id: string;
  title: string;
  icon?: string;
  badge?: number;
}

export interface User {
  name: string;
  email?: string;
  role?: string;
  avatar?: string;
}

function toDubheNavGroups(groups: NavGroup[] | undefined): DubheNavGroup[] {
  return (groups ?? []).map((group) => ({
    label: group.label,
    items: (group.items ?? []).map((item) => ({
      id: item.id,
      label: item.label,
      marker: item.label.trim().charAt(0).toUpperCase(),
    })),
  }));
}

export interface GatewayShellProps {
  brand: string;
  brandIcon?: string;
  moduleTabs?: ModuleTab[];
  breadcrumbs?: unknown;
  searchPlaceholder?: string;
  triggers?: WorkspaceTrigger[];
  user?: User;
  onTrigger?: (id: string) => void;
  navGroups?: NavGroup[];
  activeId?: string;
  collapsed?: boolean;
  onSelect?: (id: string) => void;
  onToggle?: () => void;
  activeWorkspace?: string | null;
  onWorkspaceClose?: () => void;
  onModuleTabChange?: (id: string) => void;
  workspaceTitle?: string;
  workspaceChildren?: ReactNode;
  rootClass?: string;
  children: ReactNode;
  footerBrand?: string;
  footerVersion?: string;
  footerLinks?: unknown;
  showAccent?: boolean;
  hideNavigation?: boolean;
  hideFooter?: boolean;
  noContentScroll?: boolean;
  hideWorkspaceDock?: boolean;
  menuMode?: string;
  collapsedShowText?: boolean;
  accentModuleId?: string;
}

/** Gateway 形壳入口 → Dubhe 壳（标准/command 由构建期 Profile define 决定）。 */
export function GatewayShell(props: GatewayShellProps) {
  const command =
    typeof __ALIOTH_DUBHE_COMMAND__ !== "undefined" && __ALIOTH_DUBHE_COMMAND__;
  const navGroups = toDubheNavGroups(props.navGroups);
  return (
    <DubheShell
      brand={props.brand}
      navGroups={navGroups}
      activeId={props.activeId ?? navGroups[0]?.items[0]?.id ?? ""}
      onSelect={props.onSelect}
      moduleTabs={(props.moduleTabs ?? []).map((tab) => ({
        id: tab.id,
        label: tab.label,
        active: tab.active,
      }))}
      onModuleTabChange={props.onModuleTabChange}
      mode={command ? "command" : "standard"}
      userName={props.user?.name}
    >
      {props.children}
    </DubheShell>
  );
}

/** Gateway `Navigation` 签名 → Dubhe 侧栏（固定展开；折叠不是 Dubhe 宿主语义）。 */
export function Navigation({
  groups,
  activeId,
  onSelect,
}: {
  groups: NavGroup[];
  activeId: string;
  collapsed?: boolean;
  onSelect: (id: string) => void;
  onToggle?: () => void;
  mobileOpen?: boolean;
  onMobileClose?: () => void;
  brand?: string;
  brandIcon?: string;
  showGroupTitles?: boolean;
}) {
  return (
    <DubheSidebar
      navGroups={toDubheNavGroups(groups)}
      activeId={activeId}
      onSelect={onSelect}
    />
  );
}

/** Gateway `WorkspaceDock` 签名 → 右侧 dock 容器（仅 active 时展开）。 */
export function WorkspaceDock({
  active,
  title,
  onClose,
  children,
}: {
  active: boolean;
  title: string;
  onClose: () => void;
  children?: ReactNode;
}) {
  return (
    <aside
      data-slot="dubhe-workspace-dock"
      aria-hidden={!active}
      className={cn(
        "hidden shrink-0 overflow-hidden border-l border-border bg-card transition-all duration-300 md:flex",
        active ? "w-80" : "w-0 border-l-0",
      )}
    >
      <div className="flex h-full w-80 shrink-0 flex-col">
        <div className="flex h-14 shrink-0 items-center justify-between border-b border-border px-4">
          <span className="text-sm font-semibold text-foreground">{title}</span>
          <button
            type="button"
            onClick={onClose}
            className="flex h-7 w-7 items-center justify-center rounded-md bg-transparent text-muted-foreground"
            title="关闭"
          >
            ×
          </button>
        </div>
        <div className="flex-1 overflow-y-auto p-4">{children}</div>
      </div>
    </aside>
  );
}

export default DubheShell;
