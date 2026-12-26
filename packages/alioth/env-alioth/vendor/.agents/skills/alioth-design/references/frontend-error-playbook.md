# 前端设计 / 实现错误医生（生成物）

> 生成：`bun scripts/frontend-doctor.ts docs`；校验：`bun scripts/frontend-doctor.ts docs --check`。
> **MUST NOT 手改本文件**——改判据/修复配方请改 `scripts/frontend-doctor.ts` 的 registry 后重生成。
> 判据权威仍是既有 check 脚本与门禁；本表只负责「怎么发现、修哪些、找谁裁决」。

## 何时跑

- 改完模块前端（`frontend/src/`）或原型源码后；
- 用户报告 UI bug / 「改了没变化」/ 布局错乱；
- 交付前（fast）；推送前（`--full`，含编译/浏览器/证据面）。

## 闭环

```bash
bun scripts/frontend-doctor.ts --scope changed          # 1. 发现（默认只跑 fast 静态面）
bun scripts/frontend-doctor.ts --scope changed --fix    # 2. 自动修复再生成型 → 复检
bun scripts/frontend-doctor.ts --scope changed --full   # 3. 交付前全量（含 ns 判据需 --ns）
```

- 退出码非零 = 仍有 fail/error；逐条按 `fix=` / `spec=` 修，再复跑，直到归零。
- `--fix` 只做**再生成**（母版 CSS / 内嵌 base CSS / i18n 键类型 / locale 展平 / design tokens 导出 /
  theme targets 清单）与**政策删除**（模块 theme.css 封闭轴声明，按 theme-targets-contract）。
  布局、间距、高度链、颜色/token 选择、`!important`、文案与键命名 **MUST** 人工修。
- 修复后仍红 = 真源问题，不重复跑同一条自动修复；按 spec 正本判断。

## 错误类（registry）

| id | 档 | 层 | 症状 | 自动修复 | 人工配方 | 权威 |
|---|---|---|---|---|---|---|
| `meta-design-tokens` | fast | design | Meta 主题 main.css 与 META_DESIGN_SPEC token 漂移（@theme 字面量 / light 三值） | — | 按 docs/specs/META_DESIGN_SPEC.md §2.1/§8.2 回改 main.css 值；@theme --color-* 必须 hsl(var(--*))，MUST NOT 字面量 | gate:meta-design-tokens |
| `design-token-parity` | fast | design | 原型共享 token（prototype-base.css）与 DESIGN_TOKENS 规约值不一致 | 重生成 prototype-base.css | — | 补充判据 |
| `design-tokens` | fast | design | design tokens 派生导出（tokens.json）落后于 theme-base.css，或动效/悬停/浅底派生钉定违规 | 重生成 design tokens 导出 | — | 补充判据 |
| `theme-targets` | fast | design | theme-targets.json 派生清单与 theme-base.css / AXIS_POLICY 漂移（手改或未再生成） | 重生成 theme targets 清单 | — | 补充判据 |
| `module-theme-content` | fast | design | 模块 theme.css 封闭轴越界（--color-*/radius/space/shadow/font/...）/ 坐垫复写 / 私有 token 族 / 全局泄漏 | 删除模块 theme.css 封闭轴声明 | — | 补充判据 |
| `theme-contrast` | fast | design | 主题色对文本对比度低于 WCAG AA 4.5（新增压线） | — | 按报告调整通道 L 档至对比度 ≥ 4.5（不得反向调低）；bun scripts/check/check-theme-contrast.ts --fail 复检 | gate:theme-contrast |
| `stale-embedded-css` | fast | design | 原型内嵌的 base CSS 快照落后于共享 prototype-base.css | 刷新原型内嵌 base CSS | — | gate:stale-embedded-css-ns |
| `design-host-surfaces` | fast | design | 设计产物宿主身份不符（非 Gateway 产物含 Gateway 壳 / 缺 design-target 元数据 / 报告身份缺失或错配） | — | 按报告重建产物：bun scripts/prototype-tool.js build <unit>/llm-tsx/<entry>.tsx；重采设计报告（evidence_kind=design，含 host/platform/profile/targetFingerprint）；实现证据路径含 implementation | gate:design-host-surfaces |
| `prototype-important` | fast | design | 原型自写 CSS 使用 !important（级联靠覆盖而非结构） | — | 定位自写 CSS 的 !important，改为结构选择器 / 工具类；禁把 bundle 内联 CSS 与 prefers-reduced-motion 复位行误判 | gate:prototype-important |
| `prototype-utility-coverage` | fast | design | 原型 tsx 使用的工具类在 prototype-base.css 中无规则（静默回落） | — | grep prototype-base.css 确认类名；不存在则改用已支持类或补进生成源；非等分份额用内联 flexGrow/flexBasis（grid-rows-[…]/basis-0 无规则） | gate:prototype-utility-coverage |
| `content-root-padding` | fast | design | 模块页面根未带统一内容根类，或叠加 padding / min-height:100vh / overflow | — | 页面根（所有返回分支）加契约 containerClass（.page）；删页面根多余 padding 工具类与 theme.css 的 padding/min-height:<vh>/overflow；原型内容视口改为契约声明的 padding | gate:content-root-padding |
| `one-screen-pages` | fast | design | 模块生产页违反 DATA_SURFACE_SPEC DS-1/DS-2/DS-3（页根高度链 / 滚动属主 / 一屏化） | — | bun scripts/check/check-one-screen-pages.ts --fail 取明细；页根补高度链与 .page；滚动属主显式声明 data-scroll-owner；删视口魔法数 | gate:one-screen-pages |
| `shell-scroll-ownership` | fast | design | 壳面页面自建垂直滚动区 / 视口魔法数，滚动所有权不在壳内容区 | — | 删页文件自建 overflow-y-auto / 100vh 魔法数；超长非数据面改 Tab/分步/SettingsSurface 视口列；存量面复核：bun scripts/check/check-shell-scroll-ownership.ts --no-baseline（只减不增） | gate:shell-scroll-ownership |
| `content-scroll` | full | design | 原型内容区整页纵向滚动（R-6/R-7：未按可视高布局 / 多数据面高度未锁） | — | bun scripts/check/check-content-scroll.ts --calibrate <proto.html> 取明细；按 skill://alioth-content-scroll-calibration 修高度链 / 份额 / 滚动盒 | gate:content-scroll |
| `adaptive-field-width` | fast | design | 字段宽度用固定 px 下界钉死（min-width ≥320px）或使用已退役字段类 | — | 删声明面 min-width: <N>px（N≥320）；把 search-input 等退役字段类迁到自适应字段类 | gate:adaptive-field-width |
| `prototype-types` | fast | design | 原型源 TS2304/TS2552 未定义标识符，或 mock 行键与列键不同构 | — | 补全 import / 修正绑定；mock 行键与列定义对齐；bun scripts/prototype-tool.js build <llm-tsx/entry> 重建 | gate:prototype-types |
| `prototype-bundle-symbols` | fast | design | 产物调用壳导出函数却无其定义（加载即 ReferenceError） | — | 补 import 或修绑定后重建该原型；被取代且不可修的旧版按 cleanup-prototype-artifacts.sh 清理 | gate:prototype-bundle-symbols |
| `prototype-offline` | fast | design | 原型引用境外 CDN / 外链资产（交付单文件不自持） | — | 把外链替换为 .agents/skills/alioth-design/references/ 本地资产 | gate:prototype-offline |
| `prototype-drift` | full | design | 原型字段/结构与生产 tsx 漂移（原型已迭代或代码未同步） | — | 修原型源或修生产 tsx（选一为真相）；bun scripts/prototype-tool.js build <llm-tsx/entry> 重建；bun scripts/check/check-prototype-drift.ts --batch --staged 复检 | gate:prototype-drift |
| `prototype-render` | full | design | 原型真实浏览器渲染失败（空树 / innerText 过短 / undefined/NaN / ReferenceError） | — | 先查 HTML 引用的 <name>.bundle.js 是否存在（构建产物不入库）；缺失 = 本检出未物化产物，不是设计缺陷；缺失 ⇒ 由源重建：bun scripts/prototype-tool.js build <unit>/llm-tsx/<entry>.tsx（产出下一版本并级联），再重跑；bundle 在位仍失败 ⇒ bun scripts/check/check-prototype-render.ts <proto.html> 取 R1–R4 失败项并按入口修源 | gate:prototype-render |
| `visual-verify-evidence` | full | design | 声明版本的原型缺少 PASS 视觉证据（报告缺失 / 降级 / probe_version 过期） | — | bun scripts/visual-verify.ts verify <proto.html>；bun scripts/check/check-visual-verify.ts <proto.html>（或 --ns <ns> --all） | gate:visual-verify-evidence |
| `prototype-hygiene` | full | design | 原型目录/产物卫生问题（失败中间版本、孤儿 bundle、命名不合规） | — | 按报告删除失败中间版本 / 孤儿 bundle；bun scripts/cleanup-prototype-artifacts.sh 收敛每个设计目录最近 3 版 | gate:prototype-hygiene |
| `app-shell-tabs` | full | design | App 壳 Tab 表未从 app.json 派生（TAB_IDS/MODULE_TABS/DEFAULT_TAB 漂移） | — | 重跑壳生成链（见 gate hint），确认 Tab 表派生自 app.json | gate:app-shell-tabs |
| `frontend-layer-rules` | fast | implementation | 模块前端目录越界（src/utils\|lib\|types\|hooks、atoms 与 stores 并存）或毛玻璃 | — | 把 utils/lib/types/hooks 能力上移到 @alioth 包；atoms 与 stores 只留一个（统一 stores/）；删 backdrop-blur | gate:frontend-layer-rules |
| `frontend-children-ids` | fast | implementation | 前端读取 children_ids（NGAC 层级语义在前端重算） | — | 删前端 children_ids 消费，改消费后端授权结果 | gate:frontend-children-ids |
| `frontend-security` | fast | implementation | 前端安全违规（dangerouslySetInnerHTML / 明文凭据 / 不安全存储等） | — | 按报告逐条处置：移除危险 sink 或改安全等价物 | gate:frontend-security |
| `frontend-resource-state` | fast | implementation | 页面手写服务端状态三态（busy setter + error setter 成对出现） | — | 将自持 loading/error 三态改为 @/hooks/useResource 或 useResourceAction | 补充判据 |
| `state-management-libs` | fast | implementation | 状态管理库越界（非 Jotai v2 + React Query） | — | 把越界库的用法迁到 Jotai atoms 或 React Query | gate:state-management-libs |
| `module-entry-router` | fast | implementation | 模块入口路由形态不合规（App.tsx 直跳 Dashboard / 入口四件套缺失） | — | 按报告改入口路由；删 Dashboard 兜底页 | gate:module-entry-router |
| `dashboard-page` | fast | design | 模块提供 DashboardPage 作为落地页（无业务信息的占位） | — | 删 DashboardPage，路由指向实体列表或首个场景 | gate:dashboard-page |
| `retired-layout-literals` | fast | design | 文档/技能里残留已退役布局字面量（旧壳类名/旧页面名） | — | 按报告把退役字面量改为当前布局术语 | gate:retired-layout-literals |
| `ns-page-literals` | fast | design | ns 页面新增 hex 色值或 className 固定 px 字面量（token 纪律） | — | bun scripts/codemod-style-tokens.ts --ns <NS> 收敛 hex→语义 token；bun scripts/codemod-px-scale-classes.ts --ns <NS> 收敛 className px→尺度类；语义不明确的颜色逐条人工裁决后复跑 check-ns-page-literals.ts --fail | gate:ns-page-literals |
| `ns-shared-prototype-single-source` | full | design | 跨 ns 共享 Block/kit 在 NS 侧保留实现副本（未单源到平台共享面） | — | 把共享实现上移平台 .agents/skills/alioth-design/references/blocks/<unit>/；NS 侧改为声明式入口 export { default } from '<平台共享面>/blocks/<unit>/block' | gate:ns-shared-prototype-single-source |
| `ns-brand-source` | fast | design | ns 品牌色/标志未取自 branding 唯一源（另造品牌色） | — | 删自造品牌色，改引 branding/brand.json#themeColor 与同目录资产 | gate:ns-brand-source |
| `module-accent-unique` | fast | design | 模块强调色重复/冲突（多模块同一 accent） | — | 按报告为冲突模块改独立 accent 并同步 module.json | gate:module-accent-unique |
| `sso-policy-ui` | fast | design | SSO 策略 UI 违规（策略面与后端策略源不一致 / 越权可编辑） | — | 按报告回改策略 UI 到后端策略源与权限判定 | gate:sso-policy-ui |
| `cross-app-http` | fast | implementation | Meta/Gateway/OpenActivity 之间 HTTP 互调（应用独立性被破坏） | — | 移除跨应用 HTTP 调用，改共享 crate / DB 读取面 | gate:cross-app-http |
| `i18n-coverage` | fast | implementation | 静态 UI 文案缺 i18n 键或键未在 locale 落档 | — | 补 zh-CN.json 与第二语言（缺省 en）键（对称）；调用面改 t('<module>.<section>.<key>') | gate:i18n-coverage |
| `i18n-key-type-integrity` | fast | implementation | i18n 键类型生成物落后于 locale 真源（缺键/多余键） | 重生成 i18n 键类型 | — | gate:i18n-key-type-integrity |
| `i18n-jsx-chinese` | fast | implementation | JSX 直写中文文案（绕过 i18n） | — | 抽键到 locale，JSX 改 t('<key>')；键命名遵循三层结构 | gate:i18n-jsx-chinese |
| `locale-flat-shape` | fast | implementation | locale JSON 嵌套对象（规约要求扁平点号键） | locale 扁平化 | — | gate:locale-flat-shape |
| `i18n-completeness-ns` | full | implementation | ns 原型/i18n 键不对称、嵌套形态或占位符不一致 | — | bun scripts/check/prototype-i18n-check.ts --ci-gate 取明细后补键 | gate:i18n-completeness-ns |
| `module-dist-freshness` | full | implementation | 模块 dist 落后于 src（独立部署产物陈旧） | 重建模块 dist | — | gate:module-dist-freshness |
| `module-frontend-types` | full | implementation | 模块/Block 前端 typecheck 失败（含 TS2882 找不到 './theme.css'） | — | bun scripts/check/check-module-frontend-types.ts --module <相对路径> 复现；按 managed skill alioth-ns-module-frontend-verify 物化依赖并修类型 | gate:module-frontend-types |
| `page-context-ns` | full | implementation | 页面未注册 page context（AI 对话上下文注入缺失） | — | 按报告为缺失页面补 pageContextModule.register（或用基线登记在途） | gate:page-context-ns |
| `drawer-container-ns` | full | design | 抽屉/弹层容器形态违规（自造 portal / 宽度不随视口） | — | 按报告改用共享 Drawer/Sheet 容器与宽度契约 | gate:drawer-container-ns |
| `module-frontend-unit-tests` | full | implementation | 模块/Block 前端单测失败或契约漂移 | — | cd <frontend> && bunx vitest run 取失败项后修实现或契约 | gate:module-frontend-unit-tests |

## 防复发

1. 同一失败模式第二次出现（跨会话/跨任务）⇒ 必须在本 registry 增加条目（判据 + 自动/人工修复 + 规约），
   或把判据机械化；禁止只写散文或口头提醒。
2. 条目只增不删；被合并/退役时在同一提交内删除，并重生成本文件。
3. 人工作面（审美、slop 扫描、对比度、概念评审）不在本表：见
   `skill://alioth-design/references/design-quality-gate.md` §6。
