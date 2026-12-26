# 原型性能、稳定性与工具链（参考）

## 原型性能与稳定性硬规约

> 技术栈与离线契约正本 = `docs/specs/DESIGN_CONTRACT_SPEC.md` DC-9、`docs/specs/HTML_DESIGN_SPEC.md` §1；
> 本文件只列原型构建/运行期的可操作检查项。

### Always（必做）

1. 原型必须含静态 HTML 加载骨架（`#boot-skeleton`），由共享壳模板 `shells/shell-shared.ts` 的 `bootSkeletonHTML()` + `BOOT_FADE_CSS` 构建期注入，React mount 后由 `mountScript()` 淡出移除。
2. 原型源（`llm-tsx/*.tsx`）使用 React 19 + TS + ESM：`import { useState, useEffect, ... } from 'react'`，JSX 由 esbuild `--jsx=automatic` 编译；**禁止** `const { createElement: h } = React`、`e()` 构造器、`<script type="text/babel">`、`window` 全局组件注册。
3. 挂载与错误捕获由 `mountScript()`（`shells/shell-shared.ts`，产物脚本带 `data-auto-mount`）负责；源码 MUST NOT 手写 `ReactDOM.createRoot` / `root.render`。
4. **CSS `:root` 选择器禁止转义**：`<style>` 块内必须使用 `:root { ... }`，禁止 `\:root`。
5. **CSS 变量定义完整性**：`:root` 块必须定义所有 `var(--X)` 引用的变量；模块主题化用 `MODULE_ROOT_CLASS` 作用域限定。
6. **JSX 安全规则**：图标 + 标签组合把图标放子 `<span>`，不在同一元素同时用 `dangerouslySetInnerHTML` 与 text children；关联字段显示 `_refs` 解析值。
7. **布局使用共享 CSS**：新建模块原型使用 `prototype-base.css`（已弃用 `tailwind-utilities.css`），组件样式使用 Tailwind 工具类，与生产代码共用 className。
8. **构建重建**：产物只能由 `bun scripts/prototype-tool.js build <llm-tsx entry>` 生成；禁止手改 `a-/m-/b-v{N}.html` 或 bundle。
9. **数据面契约**：原型数据经离线 transport/mock adapter 实现与实装同一 typed client/hooks 契约（异步 Promise、loading/empty/error/validation/pending-submit、写后读回、必要时 localStorage 持久化、失败不伪造成功、审计/指标派生同步）；禁止真实外网/后端 `fetch` 与纯本地假成功。

### Ask（先问）

1. 新增外部字体/库 CDN 引用（默认禁止，需另立架构决策）。
2. 将原型运行时改为与当前 esbuild + 本地 UMD 宿主桥接不同的打包管线（属跨规约演进，不得私自改产线）。

### Never（禁止）

1. 任何境外 CDN 依赖（Google Fonts / fonts.googleapis / fonts.gstatic / Typekit / jsDelivr / unpkg 等），详见 `HTML_DESIGN_SPEC §1.2`。
2. 原型源出现 in-browser Babel、全局 `h`/`e` 构造器、业务 `window` 全局注册或跨 `<script>` 共享。
3. 手改产物 HTML / bundle，或改动 `frontend/src` 后仅重跑旧原型报告刷 mtime（DC-9.3/DC-9.4）。
4. 丢失或绕过本地 vendor 直接引 CDN；本地 vendor 缺失按构建环境故障修复。
5. CSS 中使用 `\:root`（反斜杠转义冒号），导致全部 CSS 变量不生效。
6. 同一元素同时使用 `dangerouslySetInnerHTML` 和 text children。
7. 让原型依赖 HTTP server / 外网 / 后端才能通过 `file://` 渲染（离线自含必须通过 `check-prototype-offline.ts`）。
8. LLM eval 中 **Python f-string/`+` 拼接构造 HTML/JS/CSS 片段**。必须用 JS eval (`language: 'js'`) 的 template literal。项目工具禁用 Python（`NO_PYTHON_FOR_PROJECT_TOOLS`），数据处理/验证一律用 Bun + 标准解析器。

### Audit（验证）

1. 类型与标识符：`bun scripts/check/check-prototype-types.ts --fail`（TS2304/TS2552 + mock 行键同构）。
2. 构建产物符号：`bun scripts/check/check-prototype-bundle-symbols.ts --fail`（bundle 符号完整性/断链）。
3. 真实浏览器渲染：`bun scripts/check/check-prototype-render.ts <a|m|b>-v{N}.html`（R1–R4、入口点击）。
4. 离线自持：`bun scripts/check/check-prototype-offline.ts --fail`（外链资源/CSS 外链/字体 CDN）。
5. 设计报告（原型侧）：`bun scripts/visual-verify.ts verify <proto>` → `bun scripts/check/check-visual-verify.ts <proto>`（只证明原型渲染与原型内交互；smoke-test 100 ≠ 功能已实现/已对齐）。
6. `target/debug/ontology-mapping prototype-check <html>`（若二进制可用，按既有要求 0 错误 0 警告）。

## 原型迭代工具链

### 校验+同步

- `bun scripts/prototype-tool.js build <unit>/llm-tsx/<entry>.tsx`：唯一构建入口（自动升版 + 级联 Module/App + 共享壳 bundle 重出 + 同步元数据）。
- `bash scripts/sync-prototype.sh <proto>`：原型验证后同步到 `prototype.html` + 清理临时文件（按既有仓内约定）。

### 视觉对比与结构化 diff

- `bun .agents/skills/alioth-design/scripts/design-compare-server.ts`：双 iframe 同模块左右版本对比。
- `bun .agents/skills/alioth-design/scripts/design-diff.ts <module> v<N-1> v<N>`：输出 JSX 体积、page 函数、路由表、CSS 变量等维度增量。

## 核心提醒

- **Track 1 vs Track 2**：Track 1 创建/迭代原型设计；Track 2 以原型为设计参考产出前端代码，并在实现驱动变更时反向同步原型源（DC-9.3）。
- **证据分层**：设计报告（`evidence_kind=design`）与实现证据（`evidence_kind=implementation`，真实前端运行面）分开命名/存放；`check-visual-verify.ts` 只校验原型设计报告。
- **技术红线先读**：进入原型构建前过一遍 `tech-red-lines-detail.md` 与 `DESIGN_CONTRACT_SPEC` DC-9。
- **业务语义第一（Track 1）**：字段名用业务概念（`customerName`），数据从 UI 表达需求出发；mock 初始值归 `llm-tsx/mock.json`，写后派生状态经离线 transport 维护。
- **尽早 show**：方向错了晚改比早改贵 100 倍。仅新建原型时执行。
- **诚实 placeholder > 烂实现**：没图不画 SVG，没数据不编造。
- **不读实现代码（Track 1）**：新建原型阶段禁止加载 `frontend/src/` 和 `backend/`；但业务组件共享单源/实现驱动回流场景按 DC-9 允许显式引用共享模块。
- **原子写入 version**：用 tempfile + rename 写 `module.json`，严禁直接写。
