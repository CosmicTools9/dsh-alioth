"use strict";
var AliothGatewayShell = (() => {
  var __create = Object.create;
  var __defProp = Object.defineProperty;
  var __getOwnPropDesc = Object.getOwnPropertyDescriptor;
  var __getOwnPropNames = Object.getOwnPropertyNames;
  var __getProtoOf = Object.getPrototypeOf;
  var __hasOwnProp = Object.prototype.hasOwnProperty;
  var __require = /* @__PURE__ */ ((x) => typeof require !== "undefined" ? require : typeof Proxy !== "undefined" ? new Proxy(x, {
    get: (a, b) => (typeof require !== "undefined" ? require : a)[b]
  }) : x)(function(x) {
    if (typeof require !== "undefined") return require.apply(this, arguments);
    throw Error('Dynamic require of "' + x + '" is not supported');
  });
  var __export = (target, all) => {
    for (var name in all)
      __defProp(target, name, { get: all[name], enumerable: true });
  };
  var __copyProps = (to, from, except, desc) => {
    if (from && typeof from === "object" || typeof from === "function") {
      for (let key of __getOwnPropNames(from))
        if (!__hasOwnProp.call(to, key) && key !== except)
          __defProp(to, key, { get: () => from[key], enumerable: !(desc = __getOwnPropDesc(from, key)) || desc.enumerable });
    }
    return to;
  };
  var __toESM = (mod, isNodeMode, target) => (target = mod != null ? __create(__getProtoOf(mod)) : {}, __copyProps(
    // If the importer is in node compatibility mode or this is not an ESM
    // file that has been converted to a CommonJS file using a Babel-
    // compatible transform (i.e. "__esModule" has not been set), then set
    // "default" to the CommonJS "module.exports" for node compatibility.
    isNodeMode || !mod || !mod.__esModule ? __defProp(target, "default", { value: mod, enumerable: true }) : target,
    mod
  ));
  var __toCommonJS = (mod) => __copyProps(__defProp({}, "__esModule", { value: true }), mod);

  // ../AliothMeta/.agents/skills/alioth-design/references/gateway-shell.tsx
  var gateway_shell_exports = {};
  __export(gateway_shell_exports, {
    ActionGroup: () => ActionGroup,
    Breadcrumbs: () => Breadcrumbs,
    Footer: () => Footer,
    GatewayShell: () => GatewayShell,
    IconRail: () => IconRail,
    MENU_MODES: () => MENU_MODES,
    MainNav: () => MainNav,
    MenuModePicker: () => MenuModePicker,
    MenuModeSwatch: () => MenuModeSwatch,
    ModuleTabs: () => ModuleTabs,
    NavDrawer: () => NavDrawer,
    NavItem: () => NavItem,
    NavPills: () => NavPills,
    Navigation: () => Navigation,
    SearchSlot: () => SearchSlot,
    SecondaryNavColumn: () => SecondaryNavColumn,
    SidebarFoot: () => SidebarFoot,
    TopBar: () => TopBar,
    UserMenu: () => UserMenu,
    WorkspaceDock: () => WorkspaceDock,
    default: () => gateway_shell_default,
    moduleAccentStyleFor: () => moduleAccentStyleFor,
    registerModuleAccent: () => registerModuleAccent
  });
  var import_react = __require("react");
  var React = __toESM(__require("react"));
  var ReactDOM = __toESM(__require("react-dom"));
  var import_jsx_runtime = __require("react/jsx-runtime");
  function cn(...inputs) {
    return inputs.filter(Boolean).join(" ");
  }
  function hslContrastOf(l, h, s, other) {
    const rgb = (ll) => {
      const sn = s / 100;
      const ln = ll / 100;
      const k = (n) => (n + h / 30) % 12;
      const al = sn * Math.min(ln, 1 - ln);
      const f = (n) => ln - al * Math.max(-1, Math.min(k(n) - 3, Math.min(9 - k(n), 1)));
      return [f(0), f(8), f(4)];
    };
    const lum = ([r, g, b]) => {
      const f = (c) => c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
      return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
    };
    const [la, lb] = [lum(rgb(l)), lum(other)];
    const [hi, lo] = la > lb ? [la, lb] : [lb, la];
    return (hi + 0.05) / (lo + 0.05);
  }
  function accentTriplet(accent) {
    const m = /^(\d+(?:\.\d+)?)\s+(\d+(?:\.\d+)?)%\s+(\d+(?:\.\d+)?)%$/.exec(
      accent.trim()
    );
    return m ? [parseFloat(m[1]), parseFloat(m[2]), parseFloat(m[3])] : null;
  }
  function primaryForegroundFor(accent) {
    const triplet = accentTriplet(accent);
    if (!triplet) return "0 0% 100%";
    const [h, s, l] = triplet;
    const white = [1, 1, 1];
    const base = hslContrastOf(l, h, s, white);
    if (base >= 4.5) return "0 0% 100%";
    for (let L = l - 1; L >= 0; L -= 1)
      if (hslContrastOf(l, h, s, hslRgb(L, h, s)) >= 5) return `${h} ${s}% ${L}%`;
    return "0 0% 0%";
  }
  function hslRgb(l, h, s) {
    const sn = s / 100;
    const ln = l / 100;
    const k = (n) => (n + h / 30) % 12;
    const al = sn * Math.min(ln, 1 - ln);
    const f = (n) => ln - al * Math.max(-1, Math.min(k(n) - 3, Math.min(9 - k(n), 1)));
    return [f(0), f(8), f(4)];
  }
  function primaryTextFor(accent) {
    const m = /^(\d+(?:\.\d+)?)\s+(\d+(?:\.\d+)?)%\s+(\d+(?:\.\d+)?)%$/.exec(
      accent.trim()
    );
    if (!m) return accent;
    const [h, s, l] = [parseFloat(m[1]), parseFloat(m[2]), parseFloat(m[3])];
    const white = [1, 1, 1];
    if (hslContrastOf(l, h, s, white) >= 4.5) return accent;
    for (let L = l - 1; L >= 0; L -= 1)
      if (hslContrastOf(L, h, s, white) >= 5) return `${h} ${s}% ${L}%`;
    return `${h} ${s}% 0%`;
  }
  function registerModuleAccent(moduleId, accent) {
    if (typeof window === "undefined") return;
    const host = window;
    host.__MODULE_ACCENT__ = accent;
    host.__MODULE_ACCENTS__ = {
      ...host.__MODULE_ACCENTS__ ?? {},
      [moduleId]: accent
    };
  }
  function moduleAccentStyleFor(moduleId) {
    if (typeof window === "undefined") return {};
    const host = window;
    const accent = moduleId ? host.__MODULE_ACCENTS__?.[moduleId] : host.__MODULE_ACCENT__;
    if (typeof accent !== "string" || !accent.trim()) return {};
    return {
      "--primary": accent,
      "--ring": accent,
      "--primary-foreground": primaryForegroundFor(accent),
      "--primary-text": primaryTextFor(accent)
    };
  }
  var SvgIcon = window.SvgIcon;
  var ICONS = window.ICONS || {};
  var FALLBACK_ICON = "layout";
  function icon(key, size = 16) {
    const html = ICONS[key] || ICONS[FALLBACK_ICON];
    if (SvgIcon && html) return /* @__PURE__ */ (0, import_jsx_runtime.jsx)(SvgIcon, { html, size });
    return /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
      "span",
      {
        "aria-hidden": "true",
        style: { display: "inline-block", width: size, height: size }
      }
    );
  }
  var MENU_MODES = [
    { id: "sidebar", label: "\u5355\u680F\u83DC\u5355", hint: "\u5355\u5217\u4FA7\u680F\uFF0C\u6241\u5E73\u5BFC\u822A\u9879" },
    {
      id: "category",
      label: "\u5206\u7C7B\u5BFC\u822A",
      hint: "\u5206\u7C7B\u5217\uFF08\u5355\u5F00\u624B\u98CE\u7434\uFF1A\u70B9\u51FB\u5206\u7EC4\u5934\u5207\u6362\uFF09"
    },
    { id: "dual", label: "\u53CC\u680F\u83DC\u5355", hint: "\u56FE\u6807\u680F + \u4E8C\u7EA7\u5217" },
    { id: "top", label: "\u9876\u90E8\u83DC\u5355", hint: "\u5BFC\u822A\u9879\u5185\u8054\u9876\u680F" },
    { id: "grouped", label: "\u5206\u7EC4\u83DC\u5355", hint: "\u4FA7\u680F\u5E26\u5206\u7EC4\u6807\u9898" },
    { id: "topDual", label: "\u9876\u680F\u53CC\u884C", hint: "\u9876\u680F\u7B2C\u4E8C\u884C\u627F\u8F7D\u5BFC\u822A" }
  ];
  function Logo({
    icon: iconKey,
    brand,
    showAppName,
    pageTitle
  }) {
    const displayText = showAppName || pageTitle || brand;
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
      "a",
      {
        href: "#",
        className: cn(
          // 品牌块 MUST 在窄屏可压缩：`shrink-0` 使其无法让位给右簇，实测 375px 顶栏
          // 左簇（品牌链接盒）与移动动作按钮几何互叠（Δoverlap=12）。改为 `min-w-0`
          // 保留 `w-60` 的桌面宽度对齐（与 240px 侧栏同宽），空间不足时按 flex 收缩；
          // 品牌标签自身是 `hidden sm:inline` + `truncate`，窄屏只剩图标即不再吃宽度。
          "flex items-center gap-2.5 transition-colors hover:opacity-80 overflow-hidden no-underline min-w-0",
          showAppName && "w-60"
        ),
        title: "\u8FD4\u56DE Gateway",
        children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
            "svg",
            {
              className: "w-7 h-7 text-primary shrink-0",
              viewBox: "0 0 32 32",
              fill: "none",
              children: [
                /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
                  "path",
                  {
                    d: "M4 28V14C4 8.477 8.477 4 14 4H18C23.523 4 28 8.477 28 14V28",
                    stroke: "currentColor",
                    strokeWidth: "2.2",
                    strokeLinecap: "round",
                    strokeLinejoin: "round"
                  }
                ),
                /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
                  "path",
                  {
                    d: "M12 28V20C12 17.791 13.791 16 16 16C18.209 16 20 17.791 20 20V28",
                    stroke: "currentColor",
                    strokeWidth: "2.2",
                    strokeLinecap: "round",
                    strokeLinejoin: "round"
                  }
                ),
                /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
                  "path",
                  {
                    d: "M16 10V13",
                    stroke: "currentColor",
                    strokeWidth: "2",
                    strokeLinecap: "round"
                  }
                ),
                /* @__PURE__ */ (0, import_jsx_runtime.jsx)("circle", { cx: "16", cy: "7", r: "1.5", fill: "currentColor" })
              ]
            }
          ),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "text-lg font-bold hidden sm:inline truncate", children: displayText })
        ]
      }
    );
  }
  function ModuleTabs({
    tabs,
    onTabClick
  }) {
    const [open, setOpen] = React.useState(false);
    if (!tabs || tabs.length === 0) return null;
    const active = tabs.find((t) => t.active) ?? tabs[0];
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
      "div",
      {
        className: "relative flex items-center min-w-16",
        "data-testid": "scroll-tabs",
        children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "lg:hidden min-w-0", children: [
            /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
              "button",
              {
                type: "button",
                "aria-haspopup": "menu",
                "aria-expanded": open,
                onClick: () => setOpen((v) => !v),
                className: "flex w-full max-w-full min-w-0 items-center gap-1.5 px-2.5 py-2 rounded-md text-sm font-medium text-foreground hover:bg-accent transition-colors",
                children: [
                  active.icon && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4 shrink-0", children: icon(active.icon) }),
                  /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "truncate max-w-64", children: active.label }),
                  /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-3.5 h-3.5 shrink-0", children: icon("chevronDown", 14) })
                ]
              }
            ),
            open && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
              "div",
              {
                role: "menu",
                className: "absolute left-0 top-full z-30 mt-1 max-h-72 overflow-y-auto rounded-lg border border-border bg-popover py-1 shadow-md",
                children: tabs.map((t) => /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
                  "button",
                  {
                    type: "button",
                    role: "menuitem",
                    "aria-current": t.active ? "page" : void 0,
                    onClick: () => {
                      setOpen(false);
                      onTabClick && onTabClick(t.id);
                    },
                    className: cn(
                      "flex w-full items-center gap-2 px-3 py-2 text-left text-sm whitespace-nowrap hover:bg-accent",
                      t.active ? "bg-primary/10 text-primary font-semibold" : "text-foreground"
                    ),
                    children: [
                      t.icon && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4 shrink-0", children: icon(t.icon) }),
                      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { children: t.label })
                    ]
                  },
                  t.id
                ))
              }
            )
          ] }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
            "div",
            {
              role: "tablist",
              "aria-label": "\u6A21\u5757\u5BFC\u822A",
              className: "hidden lg:flex items-center gap-0.5 min-w-0 overflow-x-auto hide-scrollbar",
              children: tabs.map((t) => {
                const isActive = !!t.active;
                return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
                  "button",
                  {
                    onClick: () => onTabClick && onTabClick(t.id),
                    role: "tab",
                    "aria-selected": isActive,
                    "data-tab-active": isActive,
                    className: cn(
                      "relative flex items-center gap-1.5 px-3 py-1.5 text-sm font-medium rounded-t-lg transition-all duration-150 whitespace-nowrap",
                      isActive ? "text-foreground bg-background shadow-tab border-x border-t border-border z-10 before:absolute before:bottom-[-1px] before:left-[6px] before:right-[6px] before:h-[2px] before:bg-primary before:rounded-t-[1px]" : "text-muted-foreground hover:bg-accent/60 border-b border-transparent"
                    ),
                    title: t.label,
                    children: [
                      t.icon && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4 shrink-0", children: icon(t.icon) }),
                      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { children: t.label })
                    ]
                  },
                  t.id
                );
              })
            }
          )
        ]
      }
    );
  }
  function Breadcrumbs({ crumbs }) {
    if (!crumbs || crumbs.length === 0) return null;
    return /* @__PURE__ */ (0, import_jsx_runtime.jsx)("nav", { className: "hidden sm:flex items-center gap-1.5 text-sm min-w-0 whitespace-nowrap", children: crumbs.map((c, i) => /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("span", { className: "flex items-center gap-1.5 min-w-0", children: [
      i > 0 && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "text-muted-foreground/50", children: "/" }),
      i === crumbs.length - 1 ? /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "text-foreground font-medium truncate", children: c.label }) : /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
        "a",
        {
          href: c.href || "#",
          className: "text-muted-foreground hover:text-foreground no-underline",
          children: c.label
        }
      )
    ] }, i)) });
  }
  function SearchSlot({ placeholder }) {
    const [expanded, setExpanded] = (0, import_react.useState)(false);
    const [value, setValue] = (0, import_react.useState)("");
    const resolvedPlaceholder = placeholder || "\u641C\u7D22\u5E94\u7528\u3001\u6A21\u5757...";
    if (expanded) {
      return /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "absolute left-0 right-0 top-full bg-card border-b p-3 shadow-lg z-50 md:static md:w-72 md:bg-transparent md:border-0 md:p-0 md:shadow-none", children: /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "relative w-full", children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
          "input",
          {
            type: "search",
            autoFocus: true,
            placeholder: resolvedPlaceholder,
            className: "w-full h-10 pl-3 pr-9 rounded-lg border bg-muted/50 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary/20 focus:border-primary/30 transition-colors md:h-9 md:pr-3",
            value,
            onChange: (e) => setValue(e.target.value)
          }
        ),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
          "button",
          {
            type: "button",
            onClick: () => setExpanded(false),
            className: "absolute right-3 top-1/2 -translate-y-1/2 p-1 rounded hover:bg-accent md:hidden",
            "aria-label": "\u5173\u95ED\u641C\u7D22",
            children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4", children: icon("x", 16) })
          }
        )
      ] }) });
    }
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(import_jsx_runtime.Fragment, { children: [
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "relative w-72 hidden lg:block", children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
        "input",
        {
          type: "search",
          placeholder: resolvedPlaceholder,
          className: "w-full h-9 pl-3 pr-3 rounded-lg border bg-muted/50 text-sm text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-primary/40 focus:bg-background transition-colors",
          value,
          onChange: (e) => setValue(e.target.value)
        }
      ) }),
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
        "button",
        {
          type: "button",
          onClick: () => setExpanded(true),
          className: "lg:hidden w-9 h-9 rounded-lg flex items-center justify-center text-muted-foreground hover:bg-accent hover:text-accent-foreground transition-colors",
          "aria-label": "\u641C\u7D22",
          title: "\u641C\u7D22",
          children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4", children: icon("search", 16) })
        }
      )
    ] });
  }
  function ActionGroup({
    triggers,
    onTrigger
  }) {
    const [isDark, setDark] = (0, import_react.useState)(
      typeof document !== "undefined" && document.documentElement.classList.contains("dark")
    );
    const isHome = typeof window !== "undefined" && window.location.pathname === "/";
    const toggleTheme = (0, import_react.useCallback)(() => {
      const next = !isDark;
      document.documentElement.classList.toggle("dark", next);
      setDark(next);
    }, [isDark]);
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "flex items-center gap-3", children: [
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
        "a",
        {
          href: "/",
          className: cn(
            "relative w-9 h-9 rounded-lg flex items-center justify-center transition-colors",
            isHome ? "bg-primary/10 text-primary" : "text-muted-foreground hover:bg-accent hover:text-accent-foreground"
          ),
          title: "\u5DE5\u4F5C\u53F0",
          "aria-label": "\u5DE5\u4F5C\u53F0",
          children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4", children: icon("layoutDashboard") })
        }
      ),
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
        "button",
        {
          type: "button",
          onClick: toggleTheme,
          className: "hidden sm:flex w-9 h-9 rounded-lg items-center justify-center text-muted-foreground hover:bg-accent hover:text-accent-foreground transition-colors cursor-pointer border-none bg-transparent",
          title: isDark ? "\u5207\u6362\u5230\u6D45\u8272" : "\u5207\u6362\u5230\u6DF1\u8272",
          children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4", children: icon(isDark ? "sun" : "moon") })
        }
      ),
      triggers.length > 0 && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "hidden md:flex items-center gap-3", children: triggers.map((t) => /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
        "button",
        {
          type: "button",
          onClick: () => onTrigger?.(t.id),
          className: "relative w-9 h-9 rounded-lg flex items-center justify-center text-muted-foreground hover:bg-accent hover:text-accent-foreground transition-colors cursor-pointer border-none bg-transparent",
          title: t.title,
          children: [
            /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4", children: icon(t.icon) }),
            t.pendingCount || t.unreadCount ? /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "absolute -top-0.5 -right-0.5 min-w-4 h-4 rounded-full bg-destructive text-destructive-foreground text-[8px] leading-none flex items-center justify-center font-bold px-1 border-2 border-card", children: t.unreadCount || t.pendingCount }) : null
          ]
        },
        t.id
      )) })
    ] });
  }
  function UserMenu({
    user,
    onLogout
  }) {
    const [open, setOpen] = (0, import_react.useState)(false);
    const ref = (0, import_react.useRef)(null);
    const initial = (user?.name || "U").charAt(0).toUpperCase();
    (0, import_react.useEffect)(() => {
      if (!open) return void 0;
      const handleClick = (e) => {
        if (ref.current && !ref.current.contains(e.target))
          setOpen(false);
      };
      document.addEventListener("mousedown", handleClick);
      return () => document.removeEventListener("mousedown", handleClick);
    }, [open]);
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "relative", ref, children: [
      /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
        "button",
        {
          type: "button",
          onClick: () => setOpen((p) => !p),
          className: cn(
            "flex items-center gap-1.5 cursor-pointer border-none bg-transparent p-1 rounded-lg transition-colors hover:bg-accent",
            open && "bg-accent"
          ),
          "aria-label": "\u7528\u6237\u83DC\u5355",
          "aria-expanded": open,
          children: [
            /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "w-7 h-7 rounded-md bg-primary/10 flex items-center justify-center shrink-0", children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "text-xs font-bold text-primary", children: initial }) }),
            /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
              "span",
              {
                className: cn(
                  "w-3 h-3 text-muted-foreground transition-transform",
                  open && "rotate-180"
                ),
                children: icon("chevronDown", 12)
              }
            )
          ]
        }
      ),
      open && /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "absolute right-0 top-full mt-1 w-56 rounded-lg border bg-card shadow-lg py-1 z-50 max-w-[calc(100vw-1rem)]", children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "px-3 py-2 border-b border-border", children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("p", { className: "text-sm font-medium truncate", children: user?.name ?? "\u7528\u6237" }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("p", { className: "text-xs text-muted-foreground truncate", children: user?.email ?? "" })
        ] }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
          "a",
          {
            href: "#",
            className: "flex items-center gap-2 px-3 py-2 text-sm text-foreground hover:bg-accent no-underline transition-colors",
            onClick: () => setOpen(false),
            children: [
              /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4", children: icon("user") }),
              "\u4E2A\u4EBA\u8D44\u6599"
            ]
          }
        ),
        /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
          "a",
          {
            href: "#",
            className: "flex items-center gap-2 px-3 py-2 text-sm text-foreground hover:bg-accent no-underline transition-colors",
            onClick: () => setOpen(false),
            children: [
              /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4", children: icon("settings") }),
              "\u8BBE\u7F6E"
            ]
          }
        ),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "border-t border-border mt-1 pt-1", children: /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
          "button",
          {
            type: "button",
            className: "w-full flex items-center gap-2 px-3 py-2 text-sm text-destructive hover:bg-destructive/10 transition-colors cursor-pointer border-none bg-transparent",
            onClick: () => {
              setOpen(false);
              onLogout?.();
            },
            children: [
              /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4", children: icon("logOut") }),
              "\u9000\u51FA\u767B\u5F55"
            ]
          }
        ) })
      ] })
    ] });
  }
  function TopBar({
    brand,
    brandIcon,
    moduleTabs,
    breadcrumbs,
    searchPlaceholder,
    triggers,
    user,
    onTrigger,
    onModuleTabChange,
    onMobileMenuToggle,
    navInline
  }) {
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("header", { className: "h-14 border-b flex items-center justify-between gap-2 px-4 md:px-6 bg-background shrink-0 overflow-hidden", children: [
      /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: cn("flex items-center gap-2 min-w-0 flex-1 h-full"), children: [
        onMobileMenuToggle && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
          "button",
          {
            type: "button",
            onClick: onMobileMenuToggle,
            className: "md:hidden p-2 rounded-lg hover:bg-accent transition-colors",
            "aria-label": "\u6253\u5F00\u83DC\u5355",
            children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-5 h-5", children: icon("menu", 20) })
          }
        ),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
          Logo,
          {
            icon: brandIcon,
            brand,
            showAppName: moduleTabs && moduleTabs.length > 0 ? brand : void 0
          }
        ),
        navInline ? (
          // 内联导航槽 MUST 只吃剩余空间（`flex-1` + `min-w-0`），溢出由导航自身承载
          // （`top` 走 Priority+「更多」菜单；MUST NOT 用横向滚动条承载内联溢出）
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
            "nav",
            {
              "aria-label": "\u4E3B\u5BFC\u822A",
              "data-nav-inline-slot": "",
              className: "flex items-center gap-0.5 min-w-0",
              children: navInline
            }
          )
        ) : null,
        moduleTabs && moduleTabs.length > 0 && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(ModuleTabs, { tabs: moduleTabs, onTabClick: onModuleTabChange }),
        breadcrumbs && breadcrumbs.length > 0 && // 面包屑 MUST 单行且可收缩省略（同生产 TopBar 约束；data-breadcrumbs = 驱动几何判据锚）
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "min-w-0", "data-breadcrumbs": "", children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)(Breadcrumbs, { crumbs: breadcrumbs }) })
      ] }),
      /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "flex items-center gap-3 shrink-0", children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)(SearchSlot, { placeholder: searchPlaceholder }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)(ActionGroup, { triggers: triggers || [], onTrigger }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)(UserMenu, { user })
      ] })
    ] });
  }
  function Footer({
    brand,
    version,
    links
  }) {
    const defaultLinks = links === void 0 ? [
      { label: "\u5E2E\u52A9", href: "#" },
      { label: "\u9690\u79C1", href: "#" }
    ] : links;
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("footer", { className: "hidden md:flex shrink-0 h-10 items-center justify-between border-t bg-card px-4 md:px-6 text-xs text-muted-foreground", children: [
      /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("span", { className: "truncate", children: [
        "\xA9 2026 ",
        brand
      ] }),
      /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "flex items-center gap-4", children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("nav", { className: "hidden md:flex items-center gap-4", children: defaultLinks.map((l) => /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
          "a",
          {
            href: l.href,
            className: "hover:text-foreground transition-colors no-underline",
            children: l.label
          },
          l.label
        )) }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "hidden sm:inline truncate", children: version })
      ] })
    ] });
  }
  function WorkspaceDock({
    active,
    title,
    onClose,
    children
  }) {
    return /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
      "div",
      {
        className: cn(
          "hidden md:flex shrink-0 overflow-hidden transition-all duration-300 ease-in-out",
          active ? "w-80 border-l" : "w-0 border-l-0"
        ),
        children: /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "w-80 h-full overflow-y-auto shrink-0 flex flex-col border-l border-border bg-card", children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "h-14 border-b border-border flex items-center justify-between px-4 shrink-0", children: [
            /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "text-sm font-semibold text-foreground", children: title }),
            /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
              "button",
              {
                type: "button",
                onClick: onClose,
                className: "w-7 h-7 rounded-md flex items-center justify-center text-muted-foreground hover:bg-accent hover:text-accent-foreground transition-colors cursor-pointer border-none bg-transparent",
                title: "\u5173\u95ED",
                children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-4 h-4", children: icon("panelRight", 16) })
              }
            )
          ] }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "flex-1 overflow-y-auto p-4", children: children || /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "text-sm text-muted-foreground p-4", children: [
            title,
            "\u5185\u5BB9\u533A"
          ] }) })
        ] })
      }
    );
  }
  function MobileSheet({
    open,
    onClose,
    brand,
    brandIcon,
    children
  }) {
    if (!open) return null;
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "fixed inset-0 z-50 md:hidden", children: [
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "absolute inset-0 bg-black/20", onClick: onClose }),
      /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "absolute top-0 left-0 h-full w-[85vw] bg-background flex flex-col shadow-xl", children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "h-14 flex items-center px-6 border-b border-border shrink-0", children: /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
          "a",
          {
            href: "#",
            className: "flex items-center gap-2.5 no-underline",
            onClick: onClose,
            children: [
              /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-6 h-6 text-primary", children: icon(brandIcon, 24) }),
              /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "text-lg font-bold", children: brand })
            ]
          }
        ) }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "flex-1 overflow-hidden", children })
      ] })
    ] });
  }
  function MainNav({
    groups,
    activeId,
    collapsed,
    onSelect,
    showGroupTitles = true
  }) {
    return /* @__PURE__ */ (0, import_jsx_runtime.jsx)("nav", { className: "flex h-full flex-col", children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "flex-1 overflow-y-auto hide-scrollbar px-0 py-2", children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "space-y-4", children: groups.map((g, gi) => /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "space-y-1", children: [
      !collapsed && showGroupTitles && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "px-4 py-3.5 pb-1", "data-nav-group-title": "", children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "text-[10px] font-bold uppercase tracking-[0.06em] text-muted-foreground/55", children: g.label }) }),
      g.items.map((it) => /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
        NavItem,
        {
          item: it,
          active: it.id === activeId,
          collapsed,
          onClick: onSelect
        },
        it.id
      ))
    ] }, g.label ?? `__group_${gi}`)) }) }) });
  }
  function NavItem({
    item,
    active,
    collapsed,
    onClick
  }) {
    const badge = item.badge;
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
      "button",
      {
        type: "button",
        "data-nav-item": item.id,
        onClick: () => onClick(item.id),
        className: cn(
          "flex items-center rounded-md text-sm font-medium transition-colors",
          collapsed ? "justify-center h-9 w-9 mx-auto my-0.5 px-2" : "w-[calc(100%-1rem)] mx-2 gap-2.5 py-2 px-4",
          active ? "bg-primary/10 text-primary font-semibold" : "text-muted-foreground hover:bg-accent hover:text-foreground"
        ),
        title: item.label,
        children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "h-4 w-4 shrink-0", children: icon(item.icon) }),
          !collapsed && /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(import_jsx_runtime.Fragment, { children: [
            /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "flex-1 truncate text-left", children: item.label }),
            badge !== void 0 && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
              "span",
              {
                className: cn(
                  "inline-flex items-center justify-center h-5 min-w-5 px-1 text-xs font-medium border-0 rounded-md shrink-0",
                  active ? "bg-primary/15 text-primary" : "bg-muted text-muted-foreground"
                ),
                children: badge
              }
            )
          ] })
        ]
      }
    );
  }
  function Navigation({
    groups,
    activeId,
    collapsed,
    onSelect,
    onToggle,
    mobileOpen,
    onMobileClose,
    brand,
    brandIcon,
    showGroupTitles = true
  }) {
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(import_jsx_runtime.Fragment, { children: [
      /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
        "aside",
        {
          "data-shell-sidebar": "",
          className: cn(
            "hidden md:flex flex-col h-full bg-secondary border-r border-border transition-all duration-300 ease-in-out shrink-0",
            collapsed ? "w-16" : "w-60"
          ),
          children: [
            /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
              MainNav,
              {
                groups,
                activeId,
                collapsed,
                onSelect,
                showGroupTitles
              }
            ),
            /* @__PURE__ */ (0, import_jsx_runtime.jsx)(SidebarFoot, { collapsed, onToggle })
          ]
        }
      ),
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
        NavDrawer,
        {
          open: !!mobileOpen,
          onClose: onMobileClose || (() => {
          }),
          groups,
          activeId,
          onSelect,
          brand: brand || "Alioth",
          brandIcon: brandIcon || "gatewayLogo",
          showGroupTitles
        }
      )
    ] });
  }
  function NavDrawer({
    open,
    onClose,
    groups,
    activeId,
    onSelect,
    brand,
    brandIcon,
    showGroupTitles = true
  }) {
    return /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
      MobileSheet,
      {
        open,
        onClose,
        brand,
        brandIcon,
        children: /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "flex flex-col h-full", children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
            MainNav,
            {
              groups,
              activeId,
              collapsed: false,
              onSelect,
              showGroupTitles
            }
          ),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)(SidebarFoot, { collapsed: false, onToggle: onClose })
        ] })
      }
    );
  }
  function SidebarFoot({
    collapsed,
    onToggle
  }) {
    return /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "shrink-0 flex items-center border-t border-border px-3 h-10 gap-2", children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
      "button",
      {
        type: "button",
        onClick: onToggle,
        className: "w-7 h-7 rounded-md flex items-center justify-center text-muted-foreground hover:bg-accent hover:text-foreground transition-colors cursor-pointer border-none bg-transparent",
        title: collapsed ? "\u5C55\u5F00\u4FA7\u680F" : "\u6298\u53E0\u4FA7\u680F",
        children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-3.5 h-3.5", children: icon(collapsed ? "panelRight" : "panelLeft", 14) })
      }
    ) });
  }
  function NavPills({
    items,
    activeId,
    onSelect,
    overflow = false
  }) {
    const GAP_PX = 2;
    const MORE_MIN_PX = 84;
    const [visibleCount, setVisibleCount] = React.useState(null);
    const [open, setOpen] = React.useState(false);
    const rootRef = React.useRef(null);
    const measureRef = React.useRef(null);
    const itemsKey = items.map((it) => it.id).join("|");
    const recompute = React.useCallback(() => {
      const host = rootRef.current;
      const meas = measureRef.current;
      if (!host || !meas) return;
      const avail = host.parentElement?.clientWidth || host.clientWidth;
      if (avail <= 0) return;
      const pills = Array.from(
        meas.querySelectorAll("[data-pill-measure]")
      );
      if (pills.length === 0) return;
      const moreW = meas.querySelector("[data-more-measure]")?.getBoundingClientRect().width ?? MORE_MIN_PX;
      let used = 0;
      let fit = 0;
      for (let i = 0; i < pills.length; i += 1) {
        const reserve = pills.length - i - 1 > 0 ? GAP_PX + moreW : 0;
        const w = pills[i].getBoundingClientRect().width;
        if (used + w + reserve <= avail) {
          used += w + GAP_PX;
          fit += 1;
        } else break;
      }
      setVisibleCount(Math.min(pills.length, Math.max(1, fit)));
    }, []);
    React.useEffect(() => {
      if (!overflow) {
        setVisibleCount(null);
        return void 0;
      }
      recompute();
      document.fonts?.ready?.then(() => recompute()).catch(() => void 0);
      const host = rootRef.current;
      let frames = 0;
      let raf = requestAnimationFrame(function verify() {
        const carrier = rootRef.current?.parentElement ?? rootRef.current;
        if (carrier && carrier.scrollWidth > carrier.clientWidth + 1 && frames < 6) {
          frames += 1;
          setVisibleCount((n) => n === null ? n : Math.max(1, n - 1));
        }
        if (frames < 6) raf = requestAnimationFrame(verify);
      });
      if (!host || typeof ResizeObserver === "undefined")
        return () => cancelAnimationFrame(raf);
      const ro = new ResizeObserver(() => recompute());
      ro.observe(host);
      if (host.parentElement) ro.observe(host.parentElement);
      return () => {
        cancelAnimationFrame(raf);
        ro.disconnect();
      };
    }, [overflow, recompute, itemsKey, activeId]);
    React.useEffect(() => {
      if (!open) return void 0;
      const onDoc = (e) => {
        if (!rootRef.current?.contains(e.target)) setOpen(false);
      };
      const onKey = (e) => {
        if (e.key === "Escape") setOpen(false);
      };
      document.addEventListener("mousedown", onDoc);
      document.addEventListener("keydown", onKey);
      return () => {
        document.removeEventListener("mousedown", onDoc);
        document.removeEventListener("keydown", onKey);
      };
    }, [open]);
    const pillClass = (isActive) => cn(
      "flex items-center gap-1.5 px-3 py-2 rounded-md text-sm whitespace-nowrap shrink-0 transition-colors cursor-pointer border-none bg-transparent",
      isActive ? "bg-primary/10 text-primary font-semibold" : "text-muted-foreground font-medium hover:bg-accent hover:text-foreground"
    );
    const collapsible = overflow && items.length > 1;
    const collapsed = collapsible && visibleCount !== null && visibleCount < items.length;
    const visible = collapsed ? items.slice(0, visibleCount) : items;
    const hidden = collapsed ? items.slice(visibleCount) : [];
    const hiddenActive = hidden.find((it) => it.id === activeId);
    const body = /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(import_jsx_runtime.Fragment, { children: [
      visible.map((it) => {
        const isActive = it.id === activeId;
        return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
          "button",
          {
            type: "button",
            onClick: () => onSelect(it.id),
            title: it.label,
            "aria-current": isActive ? "page" : void 0,
            className: pillClass(isActive),
            children: [
              /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "h-4 w-4 shrink-0", children: icon(it.icon) }),
              /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { children: it.label })
            ]
          },
          it.id
        );
      }),
      collapsed && /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "relative shrink-0", children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
          "button",
          {
            type: "button",
            onClick: () => setOpen((v) => !v),
            "aria-haspopup": "menu",
            "aria-expanded": open,
            "aria-current": hiddenActive ? "page" : void 0,
            "aria-label": hiddenActive ? `\u66F4\u591A \xB7 ${hiddenActive.label}` : "\u66F4\u591A",
            title: hiddenActive ? `\u66F4\u591A \xB7 ${hiddenActive.label}` : "\u66F4\u591A",
            className: pillClass(Boolean(hiddenActive)),
            children: [
              /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "h-4 w-4 shrink-0", children: icon("moreHorizontal") }),
              /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { children: "\u66F4\u591A" })
            ]
          }
        ),
        open && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
          "div",
          {
            role: "menu",
            style: { minWidth: 192 },
            className: "absolute right-0 top-full mt-1 z-30 rounded-md border border-border bg-popover py-1 shadow-md",
            children: hidden.map((it) => /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
              "button",
              {
                type: "button",
                role: "menuitem",
                onClick: () => {
                  onSelect(it.id);
                  setOpen(false);
                },
                "aria-current": it.id === activeId ? "page" : void 0,
                className: cn(
                  "w-full flex items-center gap-2 px-3 py-1.5 text-sm text-left cursor-pointer border-none bg-transparent",
                  it.id === activeId ? "bg-primary/10 text-primary font-semibold" : "text-muted-foreground hover:bg-accent hover:text-foreground"
                ),
                children: [
                  /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "h-4 w-4 shrink-0", children: icon(it.icon) }),
                  /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { children: it.label })
                ]
              },
              it.id
            ))
          }
        )
      ] })
    ] });
    if (!collapsible) return body;
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { ref: rootRef, className: "flex items-center gap-0.5 min-w-0", children: [
      body,
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
        PillsMeasureLayer,
        {
          measureRef,
          items,
          pillClass: pillClass(false),
          moreClass: pillClass(false)
        }
      )
    ] });
  }
  function PillsMeasureLayer({
    measureRef,
    items,
    pillClass,
    moreClass
  }) {
    const layer = /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
      "div",
      {
        ref: measureRef,
        "aria-hidden": "true",
        style: {
          position: "fixed",
          top: -9999,
          left: 0,
          visibility: "hidden",
          pointerEvents: "none"
        },
        className: "flex items-center gap-0.5 whitespace-nowrap",
        children: [
          items.map((it) => /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
            "button",
            {
              type: "button",
              tabIndex: -1,
              "data-pill-measure": "",
              className: pillClass,
              children: [
                /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "h-4 w-4 shrink-0", children: icon(it.icon) }),
                /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { children: it.label })
              ]
            },
            it.id
          )),
          /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
            "button",
            {
              type: "button",
              tabIndex: -1,
              "data-more-measure": "",
              className: moreClass,
              children: [
                /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "h-4 w-4 shrink-0", children: icon("moreHorizontal") }),
                /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { children: "\u66F4\u591A" })
              ]
            }
          )
        ]
      }
    );
    if (typeof document === "undefined") return null;
    return ReactDOM.createPortal(layer, document.body);
  }
  function IconRail({
    groups,
    activeIndex,
    onSelectGroup,
    collapsed,
    onToggle,
    expanded = false
  }) {
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
      "aside",
      {
        "data-shell-sidebar": "",
        "aria-label": "\u5BFC\u822A\u5206\u7C7B",
        "data-rail-expanded": expanded ? "true" : "false",
        className: cn(
          "hidden md:flex flex-col h-full bg-secondary border-r border-border shrink-0 transition-all duration-300 ease-in-out",
          expanded ? "w-56" : "w-16"
        ),
        children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
            "div",
            {
              className: cn(
                "flex-1 overflow-y-auto hide-scrollbar py-2 flex flex-col gap-1",
                expanded ? "px-2 items-stretch" : "items-center"
              ),
              children: groups.map((g, i) => /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
                "button",
                {
                  type: "button",
                  onClick: () => onSelectGroup(i),
                  title: g.label,
                  "aria-current": i === activeIndex ? "true" : void 0,
                  className: cn(
                    "rounded-md flex items-center transition-colors cursor-pointer border-none bg-transparent",
                    expanded ? "h-10 px-2.5 gap-2" : "h-10 w-10 justify-center",
                    i === activeIndex ? "bg-primary/10 text-primary" : "text-muted-foreground hover:bg-accent hover:text-foreground"
                  ),
                  children: [
                    /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "h-4 w-4 shrink-0", children: icon(g.icon || g.items[0]?.icon || "box") }),
                    expanded && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "text-sm font-medium whitespace-nowrap", children: g.label })
                  ]
                },
                g.label ?? `__rail_${i}`
              ))
            }
          ),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)(SidebarFoot, { collapsed, onToggle })
        ]
      }
    );
  }
  function SecondaryNavColumn({
    group,
    activeId,
    collapsed,
    collapsedShowText,
    onSelect,
    onToggle,
    showFoot,
    variant,
    groups,
    activeIndex = 0,
    onSelectGroup
  }) {
    const iconOnly = collapsed && !collapsedShowText;
    const accordion = variant === "nav" && groups && groups.length > 0 && onSelectGroup;
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
      "aside",
      {
        "data-shell-sidebar": "",
        "aria-label": variant === "nav" ? "\u5206\u7C7B\u5BFC\u822A" : "\u4E8C\u7EA7\u5BFC\u822A",
        "data-nav-secondary-column": "",
        className: cn(
          "hidden md:flex flex-col h-full border-r border-border shrink-0 transition-all duration-300 ease-in-out",
          collapsed ? collapsedShowText ? "w-56" : "w-16" : "w-60",
          variant === "nav" ? "bg-secondary" : "bg-card"
        ),
        children: [
          accordion ? /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "flex-1 overflow-y-auto py-1", children: groups.map((g, index) => {
            const open = index === activeIndex;
            return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { children: [
              /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
                "button",
                {
                  type: "button",
                  onClick: () => onSelectGroup(index),
                  "aria-expanded": open,
                  title: g.label,
                  "data-nav-group-toggle": "",
                  className: cn(
                    "w-full flex items-center gap-2 py-2 text-sm transition-colors cursor-pointer border-none bg-transparent",
                    iconOnly ? "justify-center px-0" : "px-3",
                    open ? "text-foreground font-semibold" : "text-muted-foreground hover:bg-accent hover:text-foreground"
                  ),
                  children: [
                    /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "h-4 w-4 shrink-0", children: icon(g.icon || g.items[0]?.icon || "box") }),
                    !iconOnly && /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(import_jsx_runtime.Fragment, { children: [
                      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "flex-1 text-left", children: g.label }),
                      /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
                        "span",
                        {
                          className: "h-3.5 w-3.5 shrink-0",
                          style: { transform: open ? "none" : "rotate(-90deg)" },
                          children: icon("chevronDown", 14)
                        }
                      )
                    ] })
                  ]
                }
              ),
              open && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
                MainNav,
                {
                  groups: [g],
                  activeId,
                  collapsed: iconOnly,
                  onSelect
                }
              )
            ] }, g.label ?? `__category_${index}`);
          }) }) : /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
            MainNav,
            {
              groups: [group],
              activeId,
              collapsed: collapsed && !collapsedShowText,
              onSelect
            }
          ),
          showFoot && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(SidebarFoot, { collapsed, onToggle })
        ]
      }
    );
  }
  function MenuModeSwatch({ mode }) {
    const mark = "h-[2px] rounded-full bg-background";
    const soft = "h-[2px] rounded-full bg-border";
    const frame = "h-10 w-full rounded border border-border bg-muted/30 overflow-hidden flex";
    const navCol = "w-7 p-1 bg-foreground shrink-0 flex flex-col justify-center gap-1";
    const topBar = /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "h-3 w-full bg-foreground flex items-center gap-1 px-1 shrink-0", children: [
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-5") }),
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-px") }),
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-px") }),
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-px") })
    ] });
    if (mode === "sidebar" || mode === "grouped") {
      return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: frame, children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: navCol, children: [
          mode === "grouped" && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-3") }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-4") }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-4") }),
          mode === "grouped" && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-3") }),
          mode === "sidebar" ? null : /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-4") })
        ] }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "flex-1" })
      ] });
    }
    if (mode === "category") {
      return /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: cn(frame, "flex-col"), children: /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "flex flex-1 min-h-0 w-full", children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: navCol, children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-4") }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-5") }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-2") }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-2") })
        ] }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "flex-1" })
      ] }) });
    }
    if (mode === "dual") {
      return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: frame, children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "w-5 p-1 bg-foreground shrink-0 flex flex-col items-center justify-center gap-1", children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-3 h-3 rounded bg-background shrink-0" }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-3") }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(mark, "w-3") })
        ] }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "w-7 p-1 bg-card border-r border-border shrink-0 flex flex-col justify-center gap-1", children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(soft, "w-full") }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(soft, "w-full") }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(soft, "w-full") }),
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(soft, "w-full") })
        ] }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "flex-1" })
      ] });
    }
    if (mode === "top") {
      return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: cn(frame, "flex-col"), children: [
        topBar,
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "flex-1" })
      ] });
    }
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: cn(frame, "flex-col"), children: [
      topBar,
      /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "h-3 w-full bg-muted/50 border-b border-border flex items-center gap-1 px-1 shrink-0", children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(soft, "w-4") }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(soft, "w-4") }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: cn(soft, "w-4") })
      ] }),
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "flex-1" })
    ] });
  }
  function MenuModePicker({
    value,
    onChange,
    collapsedShowText,
    onCollapsedShowTextChange,
    title = "\u83DC\u5355\u6A21\u5F0F",
    hint,
    modes = MENU_MODES
  }) {
    const COLS = 3;
    const rows = [];
    for (let i = 0; i < modes.length; i += COLS)
      rows.push(modes.slice(i, i + COLS));
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "rounded-lg border border-border bg-card p-3", children: [
      /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "mb-2", children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "text-sm font-semibold text-foreground", children: title }),
        hint && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "text-xs text-muted-foreground mt-1", children: hint })
      ] }),
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
        "div",
        {
          role: "radiogroup",
          "aria-label": title,
          "data-menu-mode-picker": "",
          className: "flex flex-col gap-2",
          children: rows.map((row, ri) => /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "flex gap-2", children: row.map((m) => {
            const selected = m.id === value;
            return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
              "button",
              {
                type: "button",
                role: "radio",
                "aria-checked": selected,
                "aria-label": m.label,
                title: m.hint,
                onClick: () => onChange(m.id),
                className: cn(
                  "flex-1 min-w-0 rounded-lg p-1 transition-colors cursor-pointer border-none text-left",
                  selected ? "bg-primary/15" : "bg-transparent hover:bg-accent"
                ),
                children: [
                  /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "rounded-md border border-border bg-card p-2", children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)(MenuModeSwatch, { mode: m.id }) }),
                  /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
                    "div",
                    {
                      className: cn(
                        "text-xs text-center mt-1 truncate",
                        selected ? "text-primary font-semibold" : "text-muted-foreground"
                      ),
                      children: m.label
                    }
                  )
                ]
              },
              m.id
            );
          }) }, ri))
        }
      ),
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "mt-2 border-t border-border", children: /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "flex items-center justify-between py-2", children: [
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "text-sm text-foreground", children: "\u6536\u8D77\u83DC\u5355\u65F6\u663E\u793A\u6587\u5B57" }),
        /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
          "button",
          {
            type: "button",
            role: "switch",
            "aria-checked": collapsedShowText,
            "aria-label": "\u6536\u8D77\u83DC\u5355\u65F6\u663E\u793A\u6587\u5B57",
            onClick: () => onCollapsedShowTextChange(!collapsedShowText),
            className: cn(
              "w-9 h-5 rounded-full flex items-center px-1 shrink-0 transition-colors cursor-pointer border-none",
              collapsedShowText ? "bg-primary justify-end" : "bg-border"
            ),
            children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)("span", { className: "w-3.5 h-3.5 rounded-full bg-background shrink-0" })
          }
        )
      ] }) })
    ] });
  }
  function GatewayShell(props) {
    const {
      brand,
      brandIcon,
      moduleTabs,
      breadcrumbs,
      searchPlaceholder,
      triggers = [],
      user,
      onTrigger,
      navGroups,
      activeId,
      collapsed = false,
      onSelect,
      onToggle,
      activeWorkspace,
      onModuleTabChange,
      onWorkspaceClose,
      workspaceTitle,
      workspaceChildren,
      rootClass,
      children,
      footerBrand,
      footerVersion,
      footerLinks,
      showAccent = false,
      hideNavigation = false,
      hideFooter = false,
      noContentScroll = false,
      hideWorkspaceDock = false,
      accentModuleId,
      menuMode = "grouped",
      collapsedShowText = false
    } = props;
    const [internalCollapsed, setInternalCollapsed] = (0, import_react.useState)(collapsed);
    const [mobileOpen, setMobileOpen] = (0, import_react.useState)(false);
    const [pickedGroup, setPickedGroup] = (0, import_react.useState)(null);
    const effectiveCollapsed = onToggle ? collapsed : internalCollapsed;
    const handleToggle = onToggle || (() => setInternalCollapsed((p) => !p));
    (0, import_react.useEffect)(() => {
      setPickedGroup(null);
    }, [activeId]);
    const derivedGroupIndex = (0, import_react.useMemo)(() => {
      if (!navGroups || navGroups.length === 0) return 0;
      const idx = navGroups.findIndex(
        (g) => g.items.some((it) => it.id === activeId)
      );
      return idx >= 0 ? idx : 0;
    }, [navGroups, activeId]);
    const activeGroupIndex = pickedGroup != null && navGroups && pickedGroup < navGroups.length ? pickedGroup : derivedGroupIndex;
    const handleSelect = (0, import_react.useCallback)(
      (id) => {
        onSelect?.(id);
        setMobileOpen(false);
      },
      [onSelect]
    );
    const closeMobile = (0, import_react.useCallback)(() => setMobileOpen(false), []);
    const hasNav = !!(!hideNavigation && navGroups && navGroups.length > 0 && activeId != null && onSelect);
    const activeGroup = navGroups ? navGroups[activeGroupIndex] : void 0;
    const selectGroup = (index) => {
      setPickedGroup(index);
      const first = navGroups?.[index]?.items?.[0];
      if (first) handleSelect(first.id);
    };
    const itemPills = hasNav && (menuMode === "top" || menuMode === "topDual") && navGroups ? navGroups.flatMap(
      (g) => g.items.map((it) => ({ id: it.id, label: it.label, icon: it.icon }))
    ) : void 0;
    const navInline = menuMode === "top" && itemPills ? (
      // top：Priority+ 溢出折叠（顶栏放不下的项进「更多」菜单）
      /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
        NavPills,
        {
          items: itemPills,
          activeId: activeId || "",
          overflow: true,
          onSelect: handleSelect
        }
      )
    ) : void 0;
    const isColumnNav = menuMode === "sidebar" || menuMode === "grouped";
    const isTopNav = menuMode === "top" || menuMode === "topDual";
    const isSecondaryNav = menuMode === "category" || menuMode === "dual";
    const activeTrigger = activeWorkspace ? triggers.find((t) => t.id === activeWorkspace) : void 0;
    const dockTitle = workspaceTitle || activeTrigger?.title || "\u5DE5\u4F5C\u533A";
    return /* @__PURE__ */ (0, import_jsx_runtime.jsxs)(
      "div",
      {
        className: cn(
          "flex h-screen flex-col overflow-hidden bg-background",
          rootClass
        ),
        style: moduleAccentStyleFor(accentModuleId),
        children: [
          /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
            TopBar,
            {
              brand,
              brandIcon,
              moduleTabs,
              breadcrumbs,
              searchPlaceholder,
              triggers,
              user,
              onTrigger,
              onMobileMenuToggle: !hideNavigation && navGroups && navGroups.length > 0 ? () => setMobileOpen(true) : void 0,
              onModuleTabChange,
              navInline
            }
          ),
          hasNav && menuMode === "topDual" && itemPills ? /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
            "nav",
            {
              "aria-label": "\u4E3B\u5BFC\u822A",
              className: "h-11 border-b bg-background shrink-0 flex items-center gap-0.5 px-4 md:px-6 overflow-x-auto",
              children: /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
                NavPills,
                {
                  items: itemPills,
                  activeId: activeId || "",
                  onSelect: handleSelect
                }
              )
            }
          ) : null,
          /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "flex flex-1 min-h-0 overflow-hidden", children: [
            hasNav && isColumnNav && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
              Navigation,
              {
                groups: navGroups,
                activeId: activeId || "",
                collapsed: effectiveCollapsed,
                showGroupTitles: menuMode === "grouped",
                onSelect: handleSelect,
                onToggle: handleToggle,
                mobileOpen,
                onMobileClose: closeMobile,
                brand,
                brandIcon
              }
            ),
            hasNav && menuMode === "dual" && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
              IconRail,
              {
                groups: navGroups,
                activeIndex: activeGroupIndex,
                onSelectGroup: selectGroup,
                collapsed: effectiveCollapsed,
                onToggle: handleToggle,
                expanded: collapsedShowText
              }
            ),
            hasNav && isSecondaryNav && activeGroup && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
              SecondaryNavColumn,
              {
                group: activeGroup,
                activeId: activeId || "",
                groups: menuMode === "category" ? navGroups ?? void 0 : void 0,
                activeIndex: activeGroupIndex,
                onSelectGroup: selectGroup,
                collapsed: effectiveCollapsed,
                collapsedShowText,
                onSelect: handleSelect,
                onToggle: handleToggle,
                showFoot: menuMode === "category",
                variant: menuMode === "category" ? "nav" : "panel"
              }
            ),
            hasNav && isTopNav && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
              NavDrawer,
              {
                open: mobileOpen,
                onClose: closeMobile,
                groups: navGroups,
                activeId: activeId || "",
                onSelect: handleSelect,
                brand,
                brandIcon
              }
            ),
            /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "flex flex-col min-w-0 overflow-hidden flex-1", children: [
              showAccent && /* @__PURE__ */ (0, import_jsx_runtime.jsx)("div", { className: "accent-bar h-[3px] w-full bg-primary/15 shrink-0" }),
              /* @__PURE__ */ (0, import_jsx_runtime.jsx)("main", { className: "flex-1 w-full h-full bg-muted/30 overflow-hidden", children: /* @__PURE__ */ (0, import_jsx_runtime.jsxs)("div", { className: "flex flex-col h-full", children: [
                /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
                  "div",
                  {
                    className: cn(
                      "flex-1 min-h-0",
                      !noContentScroll && "overflow-y-auto"
                    ),
                    children
                  }
                ),
                !hideFooter && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
                  Footer,
                  {
                    brand: footerBrand || brand,
                    version: footerVersion || "",
                    links: footerLinks
                  }
                )
              ] }) })
            ] }),
            !hideWorkspaceDock && /* @__PURE__ */ (0, import_jsx_runtime.jsx)(
              WorkspaceDock,
              {
                active: !!activeWorkspace,
                title: dockTitle,
                onClose: onWorkspaceClose || (() => {
                }),
                children: workspaceChildren
              }
            )
          ] })
        ]
      }
    );
  }
  var gateway_shell_default = GatewayShell;
  return __toCommonJS(gateway_shell_exports);
})();
