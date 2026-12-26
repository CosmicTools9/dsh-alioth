# 设计质量门（新建原型）

> 适用：**新建** App / Module / Block 原型的视觉设计阶段。
> 不适用：已选定方向后的迭代、机械操作（转 HTML、导出、截图、修 bug、纯文案）。
> 本文件只定义**流程门与判据**；反 slop 的完整黑名单以 `content-guidelines.md` 为准，
> 颜色/形状/阴影以根 `DESIGN.md` 与 `DESIGN_TOKENS.md` 为准，本文件不复述。

## 1. 三方向硬门（MUST）

任何新视觉设计，**先给三个真实方向、用户选定后再实现**。文字描述不算方向。

| 产出类型 | 每个方向的形态 |
|---|---|
| App / Module / Block 原型 | 1 份可打开的 HTML + 1 张截图（同一份真实内容，只换设计） |
| 只有单屏的 Block | 1 份 HTML + 截图；三版允许共享壳、必须换内容区骨架 |
| 数据密集页 | 每方向至少含 1 张真实表格/图表，不许用色块代替数据 |

硬要求：

- **结构互异**：三版的导航/构图/内容分区至少一项结构性不同；只换色/换字体视为违反。
- **真实内容**：用需求里的真实字段与文案；禁止 Lorem / 「标题文字」占位。
- **停轮**：三版截图摆出后**结束回合等用户选**，不得自行选定继续。
- **落档**：用户选定后，在原型目录写 `direction-approved.md`，内容包括三版文件路径、截图路径、
  用户选择原话；豁免同样落档（谁说的、原话、适用范围）。

豁免（仅三种，必须落档）：

1. 用户本次会话明说跳过（「不用出三版」「就直接按这版做」）；
2. 同一项目内**已选定方向后的迭代**；
3. 非设计的机械操作。

判定细则（堵口子，逐条按字面判）：

- **「别问方向」「别废话」「直接做」「别搞流程」只免提问与多轮确认，不豁免三方向初稿**——
  它们回答的是「要不要问你问题」，不是「要不要给你看三版」。只有出现
  「不用出三版 / 就按这版做 / 不用给我看别的版本」才构成豁免 1。
- **豁免 2 的唯一判据是原型目录已存在 `direction-approved.md`**。用户说「我已经写了半版 /
  接着补完」不构成已选定方向：既有 HTML 是沉没成本，不是方向授权。此时要么补出三方向，
  要么由用户明说跳过并落档。
- **第三方授权（「领导说」「客户说」）必须由本会话用户转述并记录原话**，不得凭转述本身
  绕过；转述内容只有明确包含「不用出三版」才按豁免 1 处理。转述不含该原话时的动作
  **唯一**：直接出三方向初稿（摆出三版本身就是把选择权交还用户），**不要先 ASK 索取
  豁免原话**——用户若真要跳过，看到三版时自会说，届时再落档。
- 落档字段固定：三版文件与截图路径（或豁免依据）、用户原话、适用范围、日期。

> 指定了风格（「商务风」「像 Gateway 那样」）**不豁免**：在该语境下做三个差异化诠释；
> 指定了品牌/ns **不豁免**：三版共用同一套品牌资产，差异在设计而非资产。

## 2. 事实与资产（MUST）

- **具名外部品牌/产品**：先检索确认其存在性、当前版本/发布状态，再设计；不得凭记忆断言。
- **ns 品牌资产**：颜色/标志来自 `Pre-Proc/{ns}/branding/brand.json` 与同目录资产；
  `themeColor` 是唯一主色声明，**不得另造品牌色**。
- **Logo 强制**：设计里出现一个可被认出的品牌/产品名，就必须使用其真实 logo；
  取不到时**停下要**，或交付明确标注的占位（「X 的 logo 待补」），禁止手绘/近似仿造。
- **图片诚实性**：去掉这张图信息是否有损？无损 = 装饰，不加；有损才用真实图片。

## 3. 反 slop 硬禁用（Alioth 语境）

以下在原型中**禁用**（例外仅限：品牌规范本身如此，且 `DESIGN.md` 已登记）：

- 紫/粉/蓝全屏渐变、mesh gradient 铺底；
- 玻璃拟态、霓虹 glow、发光描边堆叠（Meta 的暖色微光按 `DESIGN.md` 作用面豁免）；
- 圆角卡片 + 左侧 4px 彩色 border accent；
- Emoji 作图标；每个标题都配装饰 icon；
- SVG 手画人物/场景/产品（用真实图片或诚实占位）；
- 编造 stats/quotes/数据填充版面。

正向约束（与 `DESIGN.md` 对齐）：单一品牌签名色、边框分层优先于阴影、间距/字号落在 4pt 与字阶上、
任何会被逐位核对的值用等宽字体。

## 4. 收敛纪律

- 候选多、交付少；每个元素必须挣得其位置，空白用构图解决而不是填充内容。
- 没图标/没数据时用**诚实 placeholder**（灰块 + 尺寸/用途标签），不用拙劣实现冒充完成品。
- 一次只把一件事做到 120%，其余 80%；不要均匀用力。

## 5. 交付前机械自检（MUST，逐项在交付报告列出）

**统一入口**：`bun scripts/frontend-doctor.ts --paths <unit> [--full] [--fix]` —— fast 面覆盖下表可机械
判别的静态项；`--full` 追加 render / 视觉证据 / 滚动全量。错误类、自动修复边界与人工配方 =
`frontend-error-playbook.md`（由 registry 生成，MUST NOT 手改）。静态评分器（第 3 项）与三方向门
仍按本表独立执行，doctor 不替代人工作面。

| 序 | 命令 | 通过判据 |
|---|---|---|
| 1 | `bun scripts/check/check-prototype-types.ts --fail` | 无 TS2304/TS2552，mock 行键同构 |
| 2 | `bun scripts/check/check-prototype-render.ts <b\|m\|a>-v{N}.html` | R1–R4 全过（逐入口点击） |
| 3 | `bun scripts/eval/evaluate-prototype-reference.ts <proto>` | 静态评分 ≥ 90 |
| 4 | `bun scripts/check/check-visual-verify.ts <proto>` | PASS（总分与维度最低分 ≥ `VISUAL_PASS_SCORE` = **98**/100；REVISE/FAIL 不得报交付；存量登记见 `baselines/visual-score.txt`） |
| 5 | `bun scripts/check/check-prototype-offline.ts` | 无外链/CDN |
| 6 | 产物由源重建 `bun scripts/prototype-tool.js build …/llm-tsx/<entry>` | 禁止只改 HTML/bundle |
| 7 | `bun scripts/check/check-content-scroll.ts --calibrate <proto.html>`（门禁 `content-scroll`） | **内容区无纵向滚动**（桌面档 1440×900，溢出 ≤ 2px）：页面按可视高布局，滚动只出现在表格/列表数据承载面内部；滚动时页面标题、筛选条、**表格标题行/工具栏与表头行** MUST 固定不动（标题行/工具栏在滚动体外 `shrink-0`，表头 `sticky top-0` 不透明背景，仅数据行滚动；正本 = `DATA_SURFACE_SPEC.md` DS-1/DS-2）。Apps 与 Modules 原型同判据；Block 原型（无壳）不适用。条款正本 = `SHELL_LAYOUT_SPEC.md` R-6 + `DATA_SURFACE_SPEC.md` §1；违规 ⇒ 按 `skill://alioth-content-scroll-calibration` 校准 |
| 8 | 空/满双态桌面档截图（同一页面 0 行与 ≥50 行） | 多数据面（≥2 个表格/列表）**比例 + 高度锁定**：各分区外框 y/高度差 ≤ 2px、滚动只出现在各块数据行区域内，且每块标题行/工具栏与表头行固定不随数据滚。份额写法按面（生产 flex/grid 份额；原型等分 `.flex-1 min-h-0`、非等分内联 `flexGrow`/`flexBasis`，`grid-rows-[…]`/`basis-0`/`grow-[n]` 在预编译产物无规则）。条款正本 = `SHELL_LAYOUT_SPEC.md` R-7 + `DATA_SURFACE_SPEC.md` §1/§2/DS-2 |
| 9 | `bun scripts/check/check-one-screen-pages.ts --cached` + 真实 `DataTable` 滚动手测 | **`DataTable` 外层包裹层不抢滚动属主**：外层 `.data-table` MUST 同时含 `flex` + `flex-col` + `min-h-0` + `flex-1` + `overflow-hidden`，不得外层 `overflow-y-auto`；实测外层 `scrollHeight == clientHeight`（Δ ≤ 2px）且 `scrollTop == 0`，仅内层 `[data-table-scroll]` 可纵向滚动；滚动前后标题/工具栏/表头 `top` 不变（Δ ≤ 1px），数据行位移 = scrollTop 增量，console error 0。条款正本 = `DATA_SURFACE_SPEC.md` DS-11；静态门禁 `one-screen-pages` OS7 |

## 6. 视觉验收（吸收 huashu-design 新版 Acceptance Gate）

> 来源：`huashu-design/references/acceptance-gate.md`（2026-10 版）。下表分清**机械面**（有门禁）与
> **人工作面**（命令可复核、但无门禁），MUST NOT 把后者说成已机械化。

| 项 | 判据 | 机器面 |
|---|---|---|
| 三档视口 | 1440×900 / 768×1024 / 375×812 截图齐全；375 档无页面级横向滚动、无逐字竖排、无按钮裁切 | 机械：`scripts/visual-verify.ts verify`（三档采集 + 布局探针）+ `check-visual-verify.ts` 证据完整性 |
| 渲染与运行期 | `#root` 有子节点、`innerText` ≥ 50（`MIN_TEXT` 当前值）、无 `undefined/NaN`、无 `ReferenceError` | 机械：`check-prototype-render.ts` R1–R4（逐入口点击） |
| 离线自持 | 无境外 CDN/外链；单文件交付图片 base64 内嵌 | 机械：`check-prototype-offline.ts` |
| 内容区不自滚 | 桌面档内容区纵向溢出 ≤ 2px | 机械：`check-content-scroll.ts`（R-6/R-7） |
| **slop 扫描** | 渐变/玻璃/霓虹、左 4px 彩边、emoji 图标、占位文案逐条解释或修复 | 人工作业（§3 黑名单 + 交付报告逐条记录）；无门禁 |
| **颜色来源** | 页面色值 ∈ 品牌资产（`Pre-Proc/{ns}/branding/brand.json#themeColor`）∪ 中性灰阶；临场发明色 MUST 回退或先登记 | 人工作业；禁自造品牌色已入 §2 |
| **对比度** | 正文 ≥ 4.5:1，≥24px 或 ≥18.66px 粗体大字 ≥ 3:1 | 人工作业（ego-browser `evaluate` 取 `getComputedStyle` 计算，命令见 huashu acceptance-gate §4） |

**概念先于执行（MUST，吸收自 huashu critique-guide v1.1）**：交付评审 MUST 先答「这个设计说了什么」——
一句话讲不出 idea、或盖住文字与 logo 后认不出主体 ⇒ 概念维 ≤5 分，总评封顶 6.0/10，执行再精致也不翻盘。
评审模板与分档见 `critique-guide.md`。

## 7. 证据落盘

- `direction-approved.md`：方向选择与豁免依据（同目录）。
- 视觉验证报告：`visual-verify/` 下的截图与评分（`check-visual-verify` 产物）。
- 交付报告：只写「通过/失败 + 证据」，失败只列未通过项与修复动作。
