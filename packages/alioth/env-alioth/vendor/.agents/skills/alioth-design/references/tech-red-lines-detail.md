# 技术红线详细说明（参考）

> 适用面：**新做或本轮迭代**的 Web 原型（`llm-tsx/*.tsx` + `prototype-tool.js build`）。完整契约正本 =
> `docs/specs/DESIGN_CONTRACT_SPEC.md` DC-9 与 `docs/specs/HTML_DESIGN_SPEC.md` §1。

## 1. 唯一手改面是 ESM TSX 源

原型源码 = `Pre-Proc/{ns}/Prototypes/{...}/llm-tsx/<entry>.tsx`，使用 **React 19 + TypeScript + ESM**：

- 直接 `import { useState, useEffect, ... } from 'react'`；JSX 由 esbuild `--jsx=automatic` 构建期编译。
- `bun scripts/prototype-tool.js build <llm-tsx entry>` 产出 `a-/m-/b-v{N}.html` + `.bundle.js`（esbuild IIFE bundle，`--external:react --external:react-dom`）。
- 生成 HTML 中的本地 React 19 UMD（`react.umd.js` / `react-dom.umd.js` / `react-dom-client.umd.js` / `react-bridge.js`）+ require shim
  只是**运行时宿主桥接**（承载 esbuild bundle 的 `__require('react')` / `react/jsx-runtime`），不是源技术栈。
- **禁止手改产物 HTML/bundle**；禁止新增 in-browser Babel、`<script type="text/babel">`、
  `const { createElement: h } = React` / `e()` 构造器、业务代码 `window` 全局注册或跨 `<script>` 全局共享、CDN 回退。
- 历史 Babel/内联 `<script>` 原型仅存量保留，不在本轮规则内“新增”；若本轮触及该原型，必须先迁到 ESM 源。

## 2. 样式与组件同源

- 使用 `theme-base.css` token / `prototype-base.css` 工具类 / Tailwind token；禁止为同一业务页面另起一套手写内联 HTML 仿制组件。
- 组件优先使用 `@alioth/components` / `@alioth/composables` / `lucide-react` 与 Host Profile 指定的生产同源适配器（`host-profiles.json`）。
- 业务展示组件与状态逻辑优先直接复用 `frontend/src` 可共享模块，或抽为两侧共同 import 的单一源模块/包；
  确因壳/数据边界无法直接 import 时必须走显式适配层（壳 props / transport 注入）并在交付报告列差异清单。
  平行维护整套业务 UI 副本（如 `_shared/<module>/<x>.tsx` 镜像 `frontend/src`）不得称为「共享单源」。

## 3. 共享命名与布局

- `const styles = {...}` / 样式对象在共享模块内保持唯一命名，避免多文件同名覆盖。
- 禁止 `scrollIntoView`：会破坏容器滚动。改用：
  ```tsx
  container.scrollTop = target.offsetTop;
  container.scrollTo({ top: target.offsetTop - 100, behavior: 'smooth' });
  ```
- 页面根容器占满宽度 / 防止 flex 项被压扁：页根 `width: 100%`；`.card-list`/`.card` `width: 100%` + `min-width: 0`；
  `.page-header` 左侧标题区 `min-width: 0`、右侧 actions `flex-shrink: 0`。
- Block/Module 内容根必须满足全宽与高度链（通常 `.page` 或等价 wrapper）。**不无条件禁止 `Fragment`**：
  只要布局/滚动契约（`DATA_SURFACE_SPEC` / `SHELL_LAYOUT_SPEC` R-6/R-7）成立，Fragment 与单根元素都可接受；
  需要使用 JSX，不再有 `e('div', ...)` 构造器规约。

## 4. JSX 与 React 规则（仍有效）

- 图标 + 文字组合不得在同一元素上同时使用 `dangerouslySetInnerHTML` 与 text children；图标放子 `<span>`。
- 渲染关联字段（belongsTo/hasMany）必须使用 `_refs` 解析后的值，禁止直接显示 raw ID。
- 组件挂载与错误捕获由共享壳模板 `shells/shell-shared.ts` 的 `mountScript()` / `bootSkeletonHTML()` 构建期注入；
  源码 MUST NOT 手写 `ReactDOM.createRoot` / `root.render` / boot-skeleton（`audit-block-integration.ts` check 4 约束）。
- `#boot-skeleton` 淡出与 `console` 错误捕获由壳模板负责；源码仅保证首帧可渲染。

## 5. 离线自持与数据边界

- 原型产物 MUST 自包含、`file://` 可独立打开；资源只能用本地 `references/` 共享资产 / inline；**禁止 CDN 回退**
  （jsDelivr / unpkg / Google Fonts / Typekit 等）。本地 vendor 缺失 = 构建环境故障，修复环境而不是引 CDN。
- 机械门禁：`scripts/check/check-prototype-offline.ts` 检查 `src`/`href` 外链、CSS `@import`/`url(http)`、境外字体 CDN；
  它**不判 `fetch`/`XMLHttpRequest` 字面量**（见脚本注释）。
- 过程约束（机器不可检）：原型源码不得发起真实外网或后端网络请求。数据面必须经**离线 transport/mock adapter**
  实现与实装同一 typed client / hooks 契约：异步 Promise、loading/empty/error/validation/pending-submit、写后读回、
  必要时 localStorage 持久化模拟服务端状态、失败不伪造成功、审计/派生指标同步。禁止纯本地 `useState` 假成功
  （点击批准只改局部文案、刷新即丢却显示已保存）。离线 mock 只证明前端交互与状态呈现链路，**不冒充真实后端/DB 证据**。
- `file://` 安全起源：避免 `iframe` / `fetch("file://...")` / `window.open("file://...")` / 运行时外链；需要 HTTP server
  才能渲染通常说明存在未拦截的外链/真实请求，退回修源。验证入口见 `HTML_DESIGN_SPEC.md` §1.3。

## 6. Console 消息分类

| 消息 | 判定 | 处理 |
| --- | --- | --- |
| `You are using the in-browser Babel transformer...` | 🔴 违规 | 新做/本轮迭代原型禁止 in-browser Babel；改 ESM TSX + esbuild build |
| `Failed to load resource: net::ERR_CONNECTION_TIMED_OUT`（fonts.googleapis/gstatic） | 🔴 违规 | 禁止境外字体 CDN；改用 `references/vendor/fonts/{inter,jetbrains-mono}.css` |
| `Failed to load resource: net::ERR_FAILED`（jsDelivr/unpkg） | 🔴 违规 | 禁止 CDN 回退；修复本地 vendor 环境 |
| `Uncaught SyntaxError: Unexpected token '<'` | 🔴 违规 | 通常是外链回退返回 HTML/代理页；改用本地 vendor 并重建 |
| `Unsafe attempt to load URL file://... from frame with URL file://...` | 🔴 违规（应消除） | 删除 `file://` iframe/window.open 等不安全起源用法；不得“忽略为已知限制” |

**预检**：本地 vendor 文件必须存在（`ls -l .agents/skills/alioth-design/references/vendor/{react.umd.js,react-dom.umd.js,react-dom-client.umd.js,react-bridge.js}`）；
缺失时修复构建环境或运行 `prototype-tool.js build`（共享壳 bundle 自动重出），**禁止切 CDN**。
