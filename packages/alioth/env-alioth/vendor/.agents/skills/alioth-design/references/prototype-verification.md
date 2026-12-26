# 原型验证门禁（参考）

> 适用：App / Module / Block 原型设计产物（`a-/m-/b-v{N}.html`）。技术栈/证据分层正本 =
> `docs/specs/DESIGN_CONTRACT_SPEC.md` DC-6 / DC-9、`docs/specs/HTML_DESIGN_SPEC.md` §1；
> 本文件只列原型创建/迭代后的可执行验证步骤。
> **重要**：`check-visual-verify.ts` 与 `visual-verify.ts verify` 只校验**原型设计报告**（`evidence_kind=design`），
> 不证明前端实现已存在/已对齐；前端实现证据在真实前端运行面取得（见 `.omp/rules/frontend-visual-verify.md`）。

## 原型验证门禁（MUST — 原型创建/迭代后立即执行）

每次创建或迭代原型后，**必须在 yield 前**通过对应检查（命令按当前构建链更新；旧内联 `<script>` 流程已不适用）。

### 1. CSS 框架选择

| 目标 | CSS 文件 | 布局类 | `<link>` 路径 |
| --- | --- | --- | --- |
| `Pre-Proc/{ns}/Prototypes/Modules/{name}/` | `prototype-base.css + 内联组件 CSS` | Tailwind 工具类 | `../../../../../.agents/skills/alioth-design/references/prototype-base.css`（由 `prototype-tool.js build` 自动注入，源不手写相对路径） |
| `Meta/` | `prototype-base.css + 内联组件 CSS` | Tailwind 工具类 | 3 级 `../../../` |
| `Gateway/` | `prototype-base.css + 内联组件 CSS` | Tailwind 工具类 | 生产用 Tailwind（不直接引用此文件）；原型统一走 references/（已弃用 `tailwind-utilities.css`） |

**路径验证**：产物路径由 `prototype-tool.js build` 用 `path.relative` 自动计算；**禁止手写 vendor 相对路径或手改产物 HTML**。

### 2. 主题选择

| 目标 | 主题策略 | HTML class | 暗色脚本 |
| --- | --- | --- | --- |
| `Pre-Proc/{ns}/Prototypes/Modules/{name}/` | 自动检测 | `<html lang="zh">` | ✅ 保留（`matchMedia("dark")` 自动切换） |
| `Meta/` | 暗色优先 | `<html class="dark">` | ❌ 不需要（Meta 是暗色强制） |
| `Gateway/` | 浅色锁定 | `<html lang="zh">` | ❌ 移除（Gateway 生产是浅色） |

### 3. CSS 变量完整性

原型主题作用域必须含 `:root`/模块 root class 变量定义（基础变量由 `prototype-base.css` 提供）：

```css
:root {
  --primary: {模块主色 HSL};
  --primary-foreground: 0 0% 100%;
  --primary-hover: {主色 浅 8%};
  /* --primary-bg 无需声明：prototype-base.css 的 --primary-bg 引用 --primary，换主色后浅底自动跟随。
     手写 hsl(var(--primary)/0.08) 会被消费式 hsl(var(--primary-bg)) 双重包装而失效。 */
}
```

### 4. 宿主感知的浏览器渲染验证（MUST — ego-browser 优先）

**禁止**在未打开浏览器实际查看的情况下声明原型"可用"。

> **Tab 生命周期**：每次验证操作必须先通过 `find_tab` 查找已有标签页，没有才新建；操作完成后新建的 tab **必须立即关闭**。
> 完整规则见 `visual-verification-protocol.md §8.4`。

**按 Host Profile 分宿主验收，不使用一刀切 Gateway 断言**（`executionProfile` 来自 `bun scripts/workflow-router.mjs detect-mode <path>` / Host Profile）：

| executionProfile | 必须可见的就绪锚点（示例） | 不得作为通过条件的断言 |
| --- | --- | --- |
| `gateway` | Gateway 壳（TopBar + 内容区；含导航列时 Sidebar 可见）+ `#root` 有子节点 + 可交互元素 | — |
| `openactivity` | OA 壳（`@alioth/activity-shell` / Scene 适配层）+ 场景内容区 + 可交互元素 | Gateway TopBar/Sidebar/ModuleTabs |
| `dubhe-agent`（standard） | 工作区侧栏 + 内容区 + 可交互元素 | Gateway 专属导航/微前端装载器 |
| `dubhe-command` | **无侧栏** + 常驻 AI 指挥 Dock + 内容区 + 可交互元素 | 不得断言存在 Sidebar/TopBar 导航 |
| `android` / `ios` | 设备框 `data-native-screen` 各屏可渲染 + 交互锚点 | 不得套 Web 壳/Web 导航断言 |

通用检查脚本（按 `executionProfile` 选择锚点，不做 Gateway 默认）：

```javascript
// 在 browser tab 中运行（示例；gateway 适配器可用 shell 选择器，其他宿主按 Profile 适配器锚点）
const checks = await page.evaluate(() => {
  const root = document.getElementById('root');
  const shell = document.querySelector('[data-shell], header, nav, main');
  return {
    rootMounted: !!root && root.children.length > 0,
    shellPresent: !!shell,
    interactive: root ? root.querySelectorAll('button, a, input, [role="button"]').length > 0 : false,
    bodyBgVarDefined: !!getComputedStyle(document.documentElement).getPropertyValue('--background').trim(),
    themeClass: document.documentElement.className,
  };
});
```

通过标准：

| 检查项 | 必须值 |
| --- | --- |
| `rootMounted` | `true`（#root 有子节点） |
| `shellPresent` | 按当前 Host Profile 适配器锚点存在（command 无侧栏）；不得用 Gateway 壳存在作为全宿主判据 |
| `interactive` | `≥ 1`（#root 内可交互元素） |
| `bodyBgVarDefined` | 主题 token 变量已定义（颜色取值按 token/主题核验；禁止硬编码 `rgb(255,255,255)` 当全宿主通用判据） |
| `themeClass` | 符合 §2 主题策略 |

**自动机械面优先**：
- `bun scripts/check/check-prototype-types.ts --fail`
- `bun scripts/check/check-prototype-bundle-symbols.ts --fail`
- `bun scripts/check/check-prototype-render.ts <a|m|b-v{N}.html>`（R1–R4 + 入口点击）
- `bun scripts/check/check-prototype-offline.ts --fail`（外链/CSS 外链/字体 CDN）
- `bun scripts/visual-verify.ts verify <proto>` + `bun scripts/check/check-visual-verify.ts <proto>`（三档采集/布局信号/评分；`evidence_kind=design` 仅证明原型本身）

### 5. 审计通过

```bash
bun .agents/skills/alioth-app/scripts/audit-html-spec.ts \
  Pre-Proc/{ns}/Prototypes/Modules/{name}/m-v{N}.html
# 结果: 0 错误
```

### 6. CSS 框架合规审计

```bash
bun scripts/check/audit-css-framework.mjs \
  Pre-Proc/{ns}/Prototypes/Modules/{name}/m-v{N}.html
# 结果: 0 错误
```

### 7. Gateway 布局对齐（仅 `executionProfile=gateway` 原型）

Gateway 原型必须精确复刻 Gateway 生产代码的 TopBar 和 WorkspaceDock 布局：

**TopBar 结构** (来自 `Gateway/frontend/src/components/layout/TopBar.tsx`):

```
header.h-14
  ├── 左侧: GatewayLogo + ModuleTabs(App 模式) + Breadcrumbs
  └── 右侧: SearchSlot + InboxTrigger + ScheduleTrigger + ApprovalTrigger + UserMenu
```

**WorkspaceDock** (来自 `Framework/frontend/components/src/components/workspace/WorkspaceDock.tsx`):

```jsx
<WorkspaceDock slots={[inbox, schedule, approval]} />
```

**验证**:

- [ ] TopBar 包含 6 个元素（Logo/Tabs/Search/Inbox/Schedule/Approval/UserMenu）——App 模式
- [ ] WorkspaceDock 存在且面板可独立打开/关闭
- [ ] ModuleTabs 可切换（App 模式）
- [ ] 搜索框可输入，值正确更新

### 8. 交互完整性验证（按宿主适配器）

| 交互 | 检查 | 预期 |
| --- | --- | --- |
| 导航切换 | 按宿主适配器点击导航按钮 | 内容区变化 |
| 侧边栏折叠（仅含侧栏宿主） | 点击折叠按钮 | 宽度/图标条切换 |
| 搜索输入 | 输入文字 | value 更新 |
| ModuleTab 切换（Gateway/Dubhe 支持的宿主） | 点击 Tab 按钮 | Tab 切换 |
| Workspace 面板（仅支持的宿主） | 点击 trigger 按钮 | 面板打开/关闭 |
| 契约级写操作状态链 | 触发写操作（裁定/批准/提交） | 展示 pending 禁用态 → 成功读回 / 失败回滚；审计与派生指标同步 |

**如果任何交互不工作** → 原型不能 claim done。

### 禁止声明完成的情形

| 如果你做了… | 但没有… | 则不能 claim done |
| --- | --- | --- |
| 创建了原型 HTML | 用 browser 打开并截图验证 | ❌ |
| 写了 `<link>` 引用 | 验证路径深度与实际目录匹配 / 由 build 生成 | ❌ |
| 设置了 `class="dark"` | 确认目标应用确实需要暗色 | ❌ |
| 让脚本自动添加了 `@layer` | 移除（原型直连不需要） | ❌ |
| 运行了 audit | 检查结果是否 0 errors | ❌ |
| 改完 `frontend/src` | 只在旧原型上重跑 `visual-verify` | ❌（需实现证据 + 反向同步/无呈现影响证明） |
| 原型写操作只改局部文案 | 实现契约状态链（pending/失败读回/持久化/审计派生） | ❌ |
