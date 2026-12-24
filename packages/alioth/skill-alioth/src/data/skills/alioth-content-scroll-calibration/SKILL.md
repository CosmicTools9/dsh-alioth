---
name: alioth-content-scroll-calibration
description: 内容区整页滚动/多面板高度失控校准 SOP——Gateway/OpenActivity 壳内容区不支持整页滚动，出现页面被撑高、Tab 外内容截断或 content-scroll 违规时的定位与修法
---

# 内容区滚动校准 SOP

## 现象与根因

宿主 Gateway / OpenActivity 的 App 壳内容区高度固定且 `overflow` 受限：**不支持浏览器整页纵向滚动**。当页面内容（多 Tab、多表、筛选栏 + 表格 + 分页）总高度超过内容区时，常见三种坏表现：底部按钮/分页被裁掉点不到、嵌套出现双滚动条、壳导航被顶走。

根因几乎都出在 CSS 高度链断裂：
1. flex 子容器默认 `min-height: auto` 被内容撑高（子元素再设 `height: 100%` 也失效）；
2. 各层只写了 `max-height` 或根本未写高度约束，数据一多就把外层撑开；
3. 用视口 `100vh` 叠加在已有顶栏/页签高度上，导致总高度超出可用内容区。

## 定位方法（先量后改）

在浏览器里检查内容区根节点到表格包装层的每一层 DOM，记录：`clientHeight`、`scrollHeight`、computed `display`、`height`、`min-height`、`overflow-y`。判定标准：**内容区外层容器自身 `scrollHeight` 不应明显大于 `clientHeight`**（滚动只发生在指定的表格 body 内部容器上）。测量前先临时注入样式关掉过渡（给 `*` 加 `transition: none !important`），避免读到动画中途尺寸造成误判。

## 修复模式（按层逐层对齐）

- **内容区最外层容器**：设置固定高度（`height: 100%` 或明确可用像素，**不要写 `100vh`**），并加 `overflow: hidden` 锁住外框；内部改成纵向 flex 列布局（`display: flex; flex-direction: column; height: 100%`）。
- **中间 flex 包裹层**：给会包裹表格的那一层加 `min-height: 0` 和 `flex: 1`（必要时 `overflow: hidden`），破除 flex 子项默认 `min-height: auto` 撑高。
- **筛选栏 / 工具栏 / 分页栏**：设 `flex-shrink: 0` 固定占位，不参与伸缩。
- **多 Tab 面板**：隐藏态的非激活 Tab 内容必须真正卸载或用 `display: none` 隐藏，防止非激活面板内容仍然把父容器高度顶大。
- **表格数据体**：让表格 body 所在的内部滚动容器 `flex: 1; min-height: 0; overflow-y: auto`，表头与分页固定在外。多个并列数据面板各自在自己的卡片内滚动，而不是撑开整页。

## 复验

修好后在真实浏览器恢复数据量较大的场景复测三层尺寸：`document.documentElement.scrollHeight <= window.innerHeight + 1`、内容区外层 `scrollHeight <= clientHeight + 1`、内部表格滚动区能正常滚动到底看到最后一条与分页。禁止用全局 `body { overflow: hidden }` 一刀切掩盖问题（会把弹窗和抽屉也锁死）。
