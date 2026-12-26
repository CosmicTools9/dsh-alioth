---
title: 前端开发规约
alias: MODULE_SPEC
status: implemented
layer: executable
last_verified: 2026-06-12
depends:
  - DTO_DESIGN_SPEC.md (前端字段对齐 DTO)
  - MODULE_FRONTEND_SPEC.md (前端组件规范)
---

# 前端开发规约

> **版本**: v1.6.0 | **最后更新**: 2026-06-12
>
> **适用范围**: AliothStudio 所有前端应用（Meta / Gateway / SSO / Modules）
> **技术栈**: TypeScript / React / React Router / Jotai v2

---

## 1. 认证与路由守卫

所有涉及认证判断的路由守卫、登录页、iframe 预览入口，**必须等待认证状态加载完成（`isLoading === false`）后再执行跳转或重定向**。

### 正确模式

```tsx
// 路由守卫 — 先等 isLoading，再判断 isAuthenticated
function AuthGuard(): React.ReactElement | null {
  const { isAuthenticated, isLoading } = useAuth();
  const location = useLocation();

  if (isLoading) {
    return <LoadingSpinner />;
  }

  if (!isAuthenticated) {
    return <Navigate to="/login" state={{ from: location }} replace />;
  }

  return <Outlet />;
}

// 登录页 — 等加载完成后再判断是否需要重定向
useEffect(() => {
  if (!isLoading && isAuthenticated) {
    navigate(from || '/', { replace: true });
  }
}, [isLoading, isAuthenticated, navigate, from]);

// iframe 预览入口 — 同样等待 isLoading
function PreviewApp(): React.ReactElement | null {
  const { isAuthenticated, isLoading } = useAuth();
  if (isLoading) {
    return <LoadingSpinner />;
  }
  if (!isAuthenticated) {
    window.location.replace('/login');
    return <div>未登录，正在跳转...</div>;
  }
}
```

### 规范

- 路由守卫必须先检查 `isLoading`，再判断 `isAuthenticated`，避免初始 `false` 导致误跳转
- 登录页 `useEffect` 必须包含 `isLoading` 依赖，不得在认证状态加载前执行 `navigate('/')`
- iframe 预览入口必须在认证状态恢复完成后才执行跳转，不得在恢复前 `replace('/login')`

---

## 2. 大整数处理

AliothStudio 使用 `zuid`（`BIGINT`）作为主键，典型值远超 JavaScript `Number` 安全整数上限（`2^53 - 1 ≈ 9e15`）。**前端 JS `Number` 无法精确表示 `zuid`，会导致行标记错乱、更新请求命中错误记录等隐蔽 bug。**

### 防御体系（三层）

#### 1. 后端义务（首选）

通用表数据 API 已通过 `row_to_json` 将 `id`、`zuid` 列序列化为 JSON String。其他接口若返回大整数主键同样应使用字符串。

#### 2. 框架级兜底（API Client）

`@alioth/api` 的 `ApiClient` 已配置 **BigInt-safe JSON 解析**：当后端返回的 JSON 数值超过 `Number.MAX_SAFE_INTEGER` 时，自动转为字符串。此机制作为后端未完全覆盖时的兜底防线。

```ts
// Framework/frontend/api/src/client.ts
JSON.parse(responseText, (_key, value) => {
  if (typeof value === 'number' && !Number.isSafeInteger(value)) {
    return String(value); // 1134907106097374215 -> "1134907106097374215"
  }
  return value;
});
```

> **注意**：此兜底仅覆盖数值类型。若后端已将字段序列化为字符串，则保持字符串不变。

#### 3. 前端义务（必须遵守）

- **所有涉及 `id`、`zuid`、主键、外键的变量/属性，类型声明必须为 `string`**（门禁：`scripts/check/check-id-json-precision.ts`）
- 行内编辑的 `editingRowId`、选中项 `selectedId`、路由参数中的 ID，全部按字符串处理
- 比较 ID 相等时，统一使用 `String(a) === String(b)`（门禁：`scripts/check/check-id-json-precision.ts`）
- API 请求中的路径参数直接传入字符串，禁止先转 `Number` 再传

### 正确模式

```tsx
// 类型声明只接受字符串
const [editingRowId, setEditingRowId] = React.useState<string | null>(null);

// ID 比较时统一转字符串
const isSameRow = String(row.id) === String(editingRowId);

// API 请求直接传字符串 id
await tableDataApi.updateRecord(tableName, String(id), payload);
```

### 规范

- ID 必须保持字符串类型，不得使用 `Number(id)` 转换
- ID 比较必须使用 `String(a) === String(b)`
- URL 拼接中 ID 必须保持字符串，不得 `Number` 转换后拼接
- 所有大整数 ID 使用框架 `ApiClient` 处理，不得依赖 `response.json()` 默认行为（未使用 `ApiClient` 的自定义模块除外）

---

## 3. 前端 `_refs` 字段与关联显示

### 数据来源

后端 `list_refs` / `get_refs` 返回的记录中嵌入 `_refs` JSONB 字段。

### 前端取值规则

```tsx
// 从 _refs 取显示值
const displayValue = record._refs?.currency?.notice ?? '-';

// 遍历 _refs 渲染关联数据
{
  Object.entries(record._refs ?? {}).map(([key, ref]) => <td key={key}>{ref.notice}</td>);
}
```

**所有涉及 FK 关联的显示值必须从 `_refs.*.notice` 取用，禁止前端硬编码映射表。**

> _\*qk_* 与 FK 关联的 \_refs 显示路径区别_*：
>
> - **FK 关联**（如 `fk_currency`）：显示值统一从 `_refs.{field}.notice` 取用
> - **刻度字段 qk_***（如 `qk_price`、`qk_date`）：显示值从 `_refs.{field}.{sub_field}` 取用（如 `_refs.qk_price.mark`、`_refs.qk_date.date`），详见 `DTO_DESIGN_SPEC.md` §三.1

---

## 4. 前端数据建模与字段约束

### 4.0 三层命名空间（术语统一）

> **来源**：本节由 `spec-audit` 报告冲突 1.1 引入（2026-06-10）。术语统一，**禁止混用**。

前端 ↔ 后端 ↔ 数据库存在三层独立的命名空间，**每层有自己的命名规则和职责**：

| 层级   | 命名空间                 | 形态               | 维护方                                  | 例子                                             |
| ------ | ------------------------ | ------------------ | --------------------------------------- | ------------------------------------------------ |
| **L1** | 物理列 (Physical Column) | snake_case + 前缀  | DDL（不可变）                           | `notice`、`fk_country`、`qk_price`、`s_notice`   |
| **L2** | DTO 字段 (DTO Field)     | camelCase 业务语义 | 后端 `dto.rs` (Create*/Update* Request) | `name`、`country`、`price`（= ScalarPriceValue） |
| **L3** | 业务模型 (Domain Model)  | camelCase 业务概念 | 前端 `types/*.ts`                       | `name`、`category`、`country`                    |

**映射规则**（单向、不重不漏）：

| L1 物理列     | L2 DTO 字段 | 类型                       | 说明                                             |
| ------------- | ----------- | -------------------------- | ------------------------------------------------ |
| `notice`      | `name`      | `String`                   | 主体名称                                         |
| `code`        | `code`      | `String`                   | 内部编码（同名）                                 |
| `comments`    | `comments`  | `Option<String>`           | 备注                                             |
| `fk_country`  | `country`   | `Option<i64>`              | 去掉 `fk_` 前缀                                  |
| `ck_category` | `category`  | `Option<i64>`              | 去掉 `ck_` 前缀                                  |
| `sk_unit`     | `unit`      | `Option<i64>`              | 去掉 `sk_` 前缀                                  |
| `qk_price`    | `price`     | `Option<ScalarPriceValue>` | **结构化值对象**（详见 `DTO_DESIGN_SPEC §2.1`） |
| `qk_date`     | `date`      | `Option<ScalarDateValue>`  | 结构化值对象                                     |
| `s_notice`    | —           | —                          | **禁止**进入 DTO（标量子表内部字段）             |

**L2 → L3**：1:1 透传，API 层不转换。

**术语禁用清单**（避免与本节冲突）：

- 描述 L1 时使用"物理列"（而非"前端字段名"）
- 描述 L3 时使用"业务模型 / types"（而非"DTO 字段"）
- 描述 L2 时统一为"DTO 字段"——由后端定义、前端提交

### 4.1 建模原则

前端 `types/*.ts`（L3 业务模型）**基于一般性的业务语义**进行本体的 JSON 模型设计，DB 模型字段和关系作为**参考而非强制约束**。

- 大部分时候 L3 业务模型与 L1 物理表模型在宏观本体上一致
- 但由于关系存储时数据结构设计的巨大差异，**不可直接进行逐列绑定**
- 原因：文档对象模型（JSON）和关系对象模型（Table）的存储结构本质不同
- L3 业务模型字段名 **=** L2 DTO 字段名（API 层 1:1 透传），**≠** L1 物理列名

```typescript
// ✅ 正确：L3 业务模型（types/*.ts）= L2 DTO 字段名
interface OrganizationFormData {
  name: string; // L2: name  ←  L1: notice
  code: string; // L2: code  ←  L1: code (同名)
  category: string; // L2: category  ←  L1: ck_category
  country: string; // L2: country  ←  L1: fk_country
}

interface OrganizationFormData {
  notice: string; // L1 物理列，前端业务模型不应使用
  ck_category: string; // L1 物理列名
  fk_country: number; // L1 物理列名（且 number 类型违反 §2 大整数处理）
}
```

### 4.2 可编辑字段约束

Alioht 的 lifecycle 子表（继承自 `zc_id_lifecycle` 的表）中，**本体数据有且仅有以下三个 text 字段允许输入和编辑**：

> **术语修正**（2026-06-10）：表格第二列"前端字段名"实指 **L2 DTO 字段名**（即后端 Create*/Update* Request 字段名 = 前端 zod schema 字段名）。前端 `types/*.ts`（L3 业务模型）直接复用 L2 字段名，**不另起名**。详见 §4.0 三层命名空间。

| L1 物理列  | L2 DTO 字段名 | 含义 | 说明                                                                     |
| ---------- | ------------- | ---- | ------------------------------------------------------------------------ |
| `notice`   | `name`        | 名称 | 主体名称，自由文本                                                       |
| `code`     | `code` | 编码 | 内部编码，自由文本（**是否填入决策见 `DTO_DESIGN_SPEC.md` §6**） |
| `comments` | `comments`    | 备注 | 补充说明，自由文本                                                       |

**所有其他 text 字段**（含 `o_number`、`domain_`、`x_code`、`x_prefix` 等）**均不接受外部输入数据**。

这些字段属于 Alioth 维度派生体系，由关系建模的维度实体（Dimension Entity）通过关联派生：

```text
┌─────────────────────┐
│    组织 (SubjOrg)    │ ← lifecycle 子表
│                     │
│  notice  ← 用户输入  │
│  code    ← 用户输入  │
│  comments ← 用户输入  │
│                     │
│  domain_ ← 维度派生  │ ← 不可直接输入
│  x_code  ← 维度派生  │ ← 不可直接输入
│  ...      ← 维度派生  │ ← 不可直接输入
└─────────────────────┘
```

### 4.3 关联字段输入规约

> 字段前缀语义、DDL 类型与请求格式（结构化值对象 / ID）的**唯一正本见 `DTO_DESIGN_SPEC.md` §1.1 / §2.8 / §3**；本节只定义前端交互方式，不复制类型与格式细节。

| 字段前缀 | 交互方式                     | 说明                                                       |
| -------- | ---------------------------- | ---------------------------------------------------------- |
| `ck_*`   | 下拉单选（SearchableSelect） | 维度分类选择器                                             |
| `sk_*`   | 下拉单选（SearchableSelect） | 单位选择器（zc_id_unit）                                   |
| `tk_*`   | 下拉单选 + 支持快速新增      | 类型键选择器（可一键创建新类型）                           |
| `fk_*`   | 业务搜索选择器               | 外键引用，通过关联实体列表 API 搜索                        |
| `qk_*`   | 拆为 2 字段编辑              | `mark` 数值输入 + `sk_unit` 下拉单选（默认继承主对象单位） |

> _\*qk_* 前后端交互格式__：前端将 qk__ 拆为 `mark` 数值输入 + `sk_unit` 下拉单选提交。后端 DTO 通过结构化值对象 `{ value: ... }` 接收，映射层由 `REFERENCE_RESOLVER` 自动处理。详见 `DTO_DESIGN_SPEC.md` §二.1。

### 4.4 新建/编辑交互分级

根据实体可编辑字段总数（不含系统写入/应用层绑定字段），选择交互方式：

| 字段数量 | 交互方式          | 说明                   |
| -------- | ----------------- | ---------------------- |
| < 8      | 表格空白行内编辑 / `FormDialog` | 直接在表格行中编辑新增；或列表页对话框快捷录入 |
| 8-20     | 抽屉（`StandardDrawer`/Sheet）或 Page | 详情页内辅助录入走抽屉；需深度链接/独立入口走 Page |
| > 20     | 单页表单（Page）  | 独立路由完整表单页     |

> 字段数量只是启发式；容器选择判据正本 = §9.5 三形态语义（Dialog ≤8 轻量 / Drawer 详情页内辅助 / Page 深度链接与完整录入），两节冲突时以 §9.5 为准。 |

表单字段必须遵循**数据内在关系和必要性排序**，而非物理列顺序。

## 5. 状态管理

| 状态类型   | 技术                    | 用途                                 |
| ---------- | ----------------------- | ------------------------------------ |
| 服务端状态 | `@tanstack/react-query` | API 数据缓存、后台同步               |
| 客户端状态 | Jotai v2                | 全局 UI 状态、用户偏好、表单本地状态 |

状态管理唯一选型 = 上表两项（Zustand/Redux/Recoil 等由门禁拦截；门禁：`scripts/check/check-state-management-libs.ts`）。

---

## 6. Gateway 布局架构

Gateway 采用 **双重视角** 的布局系统，详见 [`GATEWAY_DESIGN_SPEC.md`](GATEWAY_DESIGN_SPEC.md) §3。

> **宿主范围**：本节及 §6.1-§6.4 的 TopBar/Navigation/ModuleTabs 与品牌分工只属 Gateway Profile。OpenActivity 使用 ActivityShell + Scene Registry，DubheAgent 使用 DubheShell/工作区注册表，Android/iOS 使用原生实现；MUST NOT 把 Gateway 布局与导航强加给其他宿主。§6.5 的 `blockRedirects` 是客户端改址契约，不在 Gateway 限定范围内。跨宿主指针见 `DESIGN_HOST_SURFACES_SPEC.md` §6。

执行面: scripts/check/check-design-host-surfaces.ts

### 6.1 核心布局组件

| 组件                | 文件                                                             | 职责                                                                                        |
| ------------------- | ---------------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| `TopBar`（Gateway） | `Gateway/frontend/src/components/layout/TopBar.tsx`                     | 组合 FrameworkTopBar，按视角切换内容                                                        |
| `FrameworkTopBar`   | `Framework/frontend/components/src/components/layout/TopBar.tsx` | 顶栏外壳，提供 `logo` / `tabs` / `breadcrumbs` / `searchSlot` / `actions` / `userMenu` 插槽 |
| `Navigation`        | `Gateway/frontend/src/components/layout/Navigation.tsx`                 | Gateway 视角左侧模块导航栏                                                                  |
| `ModuleTabs`        | `Gateway/frontend/src/components/layout/ModuleTabs.tsx`                 | 应用视角下顶栏左侧模块标签页                                                                |
| `MainLayout`        | `Gateway/frontend/src/layouts/MainLayout.tsx`                    | 主布局，组合 TopBar + Navigation + Content + WorkspaceDock                                  |

### 6.2 视角检测

`useAppContext` hook（`Gateway/frontend/src/hooks/useAppContext.ts`）负责：

- 从 URL `pathname` 匹配 `/api/apps` 返回的应用 `config.modules` 列表
- 返回 `{ currentApp, appModules, isAppPerspective, isLoading }`
- 最长前缀优先匹配：`/employee` 匹配模块 `employee` → 所属应用成为 `currentApp`
- 首页 `/` 或不匹配任何应用模块时，`isAppPerspective === false`
- `appModules[].name` = 模块显示名，来自 `/api/apps/routes` 的 `module.json` 投影（`name` 正典 + `names` locale 映射），按当前 `useI18n().locale` 走回落链 `names[locale]` → `names[语言主段]` → `name` → id 首字母大写（唯一实现 = `Gateway/frontend/src/lib/module-display-name.ts`）；locale 切换后 ModuleTabs 与全局搜索标签 MUST 响应式更新。发布包无 Pre-Proc 树时由随包 `module-names.json` 投影提供显示名

### 6.3 AI Workspace 上下文传递

EmpAgent 面板（`AIWorkspace` / `AIChatPanel`）通过 `PageContextModule` 自动获取当前页面上下文：

```tsx
// 页面组件注册上下文
function ProductListPage() {
  useProvideAIContext({
    module: "inventory",
    page: "产品列表",
    currentData: { filter: "品类=电子", resultCount: 156 },
    availableOperations: ["新建产品", "批量导入", "导出报表"],
  });
  return <DataTable ... />;
}
```

**约束**：

- `PageContextModule` 是模块级单例，所有模块共享同一实例
- 路由切换时自动清除旧上下文（`useProvideAIContext` 的 cleanup）
- 字段自动裁剪：`extraContext` 预算 1000 字符（`currentData` 预算 500——两字段口径见 `FRONTEND_PAGE_CONTEXT_SPEC.md`；实现 = `Framework/frontend/components/src/components/ai/page-context.ts::MAX_EXTRA_CONTEXT_LENGTH`）
- 支持 Agent 特定模板渲染（`general` / `form_filling` / `data_analysis`）

### 6.4 关键规则

判据：gate `module-manifest-consistency` + `app-shell-tabs`（`scripts/pre/gates.ts` 登记）；覆盖：门禁 `scripts/check/check-visual-verify.ts`（仅校验原型设计报告；实现证据见 `DESIGN_CONTRACT_SPEC` DC-9.4）。

- **应用视角下 Navigation 侧栏只显示当前 App 的模块导航（不显示应用列表）**：模块导航通过 TopBar 左侧 `ModuleTabs` 呈现；Navigation 侧栏默认只保留当前 App 的 `useModuleSidebar()` 推送的 navItems，MUST NOT 渲染其他模块的导航项或以其为分组标题。**多槽注册表**（`openspec/specs/gateway-navigation-modes` 的 `module-sidebar-slot-registry`）：`setModuleSidebarEntry(moduleId, …)` / `clearModuleSidebarEntry(moduleId)` 按 moduleId 维护模块导航槽（`ModuleLayout` embedded 态自动按 `workspaceConfig.moduleId` 写槽/清槽，卸载时精确清理该槽）；`useModuleSidebar()` 读端 = URL 激活模块槽 → 最近写入槽 → 首个槽 → 旧单槽键回退。
- **应用视角下品牌标识只出现一次**：TopBar 已在 `logo` 槽展示应用名（`currentApp.name`），模块 Sidebar 品牌 block 已整体移除（详见 §11.11.6），禁止在两个位置同时出现品牌元素。
- **Logo 始终可点击返回 Gateway 视角**：`href="/"`
- **FrameworkTopBar 的 `tabs` 插槽仅在应用视角下传入**，Gateway 视角下为 `undefined`

> **ESM 集成契约参考**: Block → Module → App 三层的 ESM 职责边界（各层渲染什么、滚动容器归属、CSS 变量级联）定义在 `specs/block-module-app-integration/spec.md`（`openspec/specs/block-module-app-integration/spec.md`）。原型的 Module embedded 模式与生产应用视角是两条独立渲染路径，详见该 spec 的 `prototype-embedded-vs-production` 小节。

### 6.5 退役块路径（`module.json#blockRedirects`）

Block 改归属模块后，旧深链 MUST 经声明式重定向收敛——**MUST NOT** 在源模块留跳板页面/死代码。

- **声明面**：`module.json#blockRedirects: [{ "from": "/<模块>/<块>…", "to": "/<模块>/<块>…" }]`，
  两端均为**绝对**应用路径（kebab、≥2 段、无尾斜杠/查询/锚点）。归属 = **继承者模块**（承接该块新址的一方），
  故源模块/源块退役后重定向仍成立。
- **单一读取点**：`scripts/lib/ns-frontend-intake.ts::readBlockRedirects`（经 `intake().blockRedirects` 消费）；
  路由生成与门禁 MUST NOT 各自解析 `module.json`。
- **运行时**：`autoRoutesPlugin` 把条目生成为**独立数组** `autoModuleRedirects`（不并入 `autoModuleRoutes`——
  空闲预取按 `moduleId` 取 `loader()`，混入无 `loader` 的条目会取错对象），并在 `getAutoRouteElements()`
  里以静态路径路由 + `<Navigate replace>` 先于模块 splat 注入；跳转保留 `?search` 与 `#hash`。
  条目 `moduleId` = **目标模块**，沿用 `useActiveRoutes` 的活跃模块过滤（目标不可见 ⇒ 不注入，不泄漏其存在性）。
- **语义边界**：这是客户端永久改址（`replace`、无历史条），**不产生 HTTP 301/308 响应头**；
  MUST NOT 为它新增服务端路由表（第二真源）。同模块**不改址**的兼容渲染仍走 `createModuleLayout#blockAliases`，两者互不替代。
- **不变量（门禁 `module-manifest-consistency`）**：`redirect-shape`（形态）/ `redirect-self`（自指）/
  `redirect-shadows-live`（`from` 撞活块或模块根——静态段压过 splat，真页面即不可达）/
  `redirect-target-missing`（`to` 首段须为有前端的模块、第二段须为其活块）/ `redirect-chain`（`to` 不得是另一条的 `from`）/
  `redirect-duplicate`（同 ns `from` 唯一）/ `redirect-live-path-unverifiable`（`from` 首段模块有前端但未声明 `blockAssembly`
  ⇒ 活路径由 `useNavItems`/`blockAliases` 派生、门禁不可枚举 ⇒ fail-closed 拒绝）/ `redirect-declaration-typo`
  与 `redirect-declaration-shape`（键名笔误 / 非数组 / 条目非对象——解析层会静默丢弃，故门禁 MUST 显式报）/
  `redirect-shape-single-source`（形态正则 MUST 与 `scripts/schema/module.schema.json` 的 pattern **语义等值**——按探针集比对判定，字符串比较不算判据）。
  自证：`bun scripts/check/check-module-manifest-consistency.ts --self-test`（含四探针负例：笔误 / 非数组 /
  活路径不可枚举 / schema 漂移）。
- **已知边界（人工承担，非可自动检出项）**：① 块改名 / 模块整体退役后**无人补声明**时门禁看不见（只能校验已声明条目）；
  ② `blockAliases` 属模块前端 TS 源码，不在 manifest 声明面 ⇒ 别名与 `from` 重合须人工核对；
  ③ `from`/`to` 第 3 段起按块内子路由放行、不判存在性；单段（模块根级）`from` 被 R7 拒绝——模块级退役改址不属本能力。

## 7. 前端 API Hooks 规范

### 7.1 工厂模式

所有模块统一使用 `createPaginatedCrudHooks` 工厂生成 CRUD hooks：

```typescript
// Pre-Proc/{ns}/Sources/Apps/Modules/{name}/frontend/src/api/entity.ts
import { createPaginatedCrudHooks } from '@alioth/api';
import type { Entity, CreateEntityDTO, UpdateEntityDTO } from './types';

export const entityHooks = createPaginatedCrudHooks<Entity, CreateEntityDTO, UpdateEntityDTO>({
  basePath: '/api/module/entities',
  resourceName: 'entities',
  queryKey: ['module', 'entities'],
});
```

### 7.2 文件命名

| 规则   | 说明                                                                                    |
| ------ | --------------------------------------------------------------------------------------- |
| 文件名 | `api/{entity_name}.ts`（snake_case）                                                    |
| 导出   | 默认导出 hooks 对象：`export const { entityName }Hooks = createPaginatedCrudHooks(...)` |
| 类型   | DTO 类型定义在 `api/types.ts` 或同文件内联                                              |

### 7.3 hooks 对象结构

`createPaginatedCrudHooks` 返回：

```typescript
{
  useList: (query: ListQuery) => UseQueryResult<PaginatedResponse<Entity>>;
  useGet: (id: string) => UseQueryResult<Entity>;
  useCreate: () => UseMutationResult<Entity, Error, CreateEntityDTO>;
  useUpdate: (id: string) => UseMutationResult<Entity, Error, UpdateEntityDTO>;
  useDelete: () => UseMutationResult<void, Error, string>;
}
```

### 7.4 Mutation 约定

```typescript
// 统一 onSuccess 模式
const createMutation = entityHooks.useCreate();
const handleSubmit = (data: CreateEntityDTO) => {
  createMutation.mutate(data, {
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['module', 'entities'] });
      notify.success('创建成功');
      navigate('/module/entities');
    },
    onError: (error) => {
      notify.apiError(error);
    },
  });
};
```

**强制规则**：
+- mutation `onSuccess` 中**必须**调用 `queryClient.invalidateQueries` 刷新列表缓存
+- mutation `onError` 中**必须**使用 `notify.apiError(error)` 展示错误
+- 创建/更新成功后**必须**导航回列表页

### 7.5 queryKey 命名空间

| 层级   | 格式                           | 示例                               |
| ------ | ------------------------------ | ---------------------------------- |
| 模块级 | `["{module}"]`                 | `["inventory"]`                    |
| 实体级 | `["{module}", "{entity}"]`     | `["inventory", "products"]`        |
| 详情级 | `["{module}", "{entity}", id]` | `["inventory", "products", "123"]` |

**禁止**：
+- queryKey 中使用裸字符串数组（如 `["products"]`），必须带模块前缀以避免跨模块缓存碰撞
+- 手动拼接 queryKey 字符串（如 `` `${module}-${entity}` ``），必须使用分层数组

### 7.6 聚合映射层

当实体需要 JOIN 多个表时，API 层负责聚合，返回前端语义类型：

```typescript
async function fetchAggregatedEntities(): Promise<PaginatedData<Entity>> {
  const rawList = await fetchRawEntities();
  const entities = await Promise.all(
    rawList.map(async (raw) => {
      const items = await fetchRelatedItems(raw.id);
      return mapRawEntity(raw, items); // 映射为前端语义类型
    }),
  );
  return { list: entities, count: entities.length };
}
```

- 映射函数职责：后端物理列 → 前端语义字段（`notice` → `name`、`created_at` → `createdAt`）。
- 禁止在前端组件中直接拼接 SQL 或执行数据库查询；禁止硬编码 API URL（使用 `apiClient` 或环境变量）；禁止在 API hook 中操作 DOM 或路由。

---

## 8. 国际化（i18n）规范

### 8.1 文件结构

```
Pre-Proc/{ns}/Sources/Apps/Modules/{name}/frontend/src/locales/
├── zh-CN.json    # 简体中文
└── en.json       # 英文
```

所有模块均包含此双语结构。

### 8.2 键命名空间

```
{module}.{section}.{key}
```

| 段          | 含义             | 示例                                       |
| ----------- | ---------------- | ------------------------------------------ |
| `{module}`  | 模块名（目录名） | `inventory`、`contacts`、`orders`          |
| `{section}` | 页面/功能区      | `nav`、`form`、`list`、`action`、`common`  |
| `{key}`     | 具体文本键       | `title`、`save`、`delete`、`confirmDelete` |

> 禁止使用物理表名前缀（如 `zc_id_*`），统一使用模块目录名确保简洁可读。

### 8.3 键值约束

| 规则                  | 说明                                     | 违规示例                                                         |
| --------------------- | ---------------------------------------- | ---------------------------------------------------------------- |
| **段名必须为英文**    | key 路径中所有段名使用英文               | `access.dashboard.权限总览`                                      |
| **值使用当前语言**    | value 保留对应语言的自然语言文本         | `"access.dashboard.permissionOverview": "权限总览"`              |
| **硬编码字符串**  | JSX/TSX 中所有用户可见文本必须通过 `t()`（门禁：`scripts/check/check-i18n-coverage.ts`、`scripts/check/check-i18n-jsx-chinese.ts`） | `<span>返回列表</span>` → `<span>{t("xxx.backToList")}</span>`   |
| **禁止硬编码 locale** | 日期/数字格式化从 i18n 配置读取 locale   | `.toLocaleDateString('zh-CN')`                                   |
| **禁止嵌套 JSON**     | locales 文件使用 flat dot-separated 结构 | `{ "nav": { "title": "..." } }` → `"inventory.nav.title": "..."` |

### 8.4 标准 section 清单

| section        | 用途          | 必须包含                                      |
| -------------- | ------------- | --------------------------------------------- |
| `nav`          | 导航标题      | `title`（模块名）、每个实体的 `list`/`create` |
| `list`         | 列表页        | 列标题、搜索占位符、空状态文本                |
| `form`         | 表单页        | 字段标签、验证消息、提交按钮文本              |
| `crud.actions` | CRUD 操作按钮 | `create`、`edit`、`delete`、`save`、`cancel`  |
| `common`       | 通用文本      | `loading`、`error`、`noData`、`confirmDelete` |

> `crud.actions` 使用裸 `{section}.{key}` 形式（如 `crud.actions.create`），由 Framework `@alioth/components` 提供默认值，模块可覆盖。

### 8.5 示例

```json
{
  "inventory.nav.title": "仓库管理",
  "inventory.nav.products": "产品库存",
  "inventory.list.searchPlaceholder": "搜索仓库...",
  "inventory.list.emptyState": "暂无仓库记录",
  "inventory.form.warehouseName": "仓库名称",
  "inventory.form.capacity": "容量",
  "inventory.form.save": "保存",
  "inventory.crud.actions.create": "新增仓库",
  "inventory.crud.actions.delete": "删除",
  "inventory.crud.actions.confirmDelete": "确认删除该仓库？",
  "common.loading": "加载中...",
  "common.noData": "暂无数据"
}
```

### 8.6 组件字典合并

所有模块**必须**合并 `@alioth/components` 的共享字典：

````typescript
// App.tsx —— 入口唯一形态（createModuleApp；MUST NOT 手写 ModuleI18nShell 合并）
import { createModuleApp } from "@alioth/composables";
import zhCN from "./locales/zh-CN.json";
import en from "./locales/en.json";

const App = createModuleApp({
  dictionaries: { "zh-CN": zhCN, en },
  layout: { moduleName: "{module}", /* … §11.11 的 layout 选项 … */ },
});

export default App;
````

基础词典（`@alioth/components` 的 `componentsZhCN` / `componentsEn`）由基座合并，模块**只传自有词典**；
模块自身的键优先级高于组件字典（后展开覆盖先展开）。原 `ModuleI18nShell config` 的等价位置是
`i18nConfig`（`storageKey` / `defaultLocale` / `supportedLocales`，逐字迁移）。

执行面: `module-entry-single-source`

### 8.7 跨包组件库的 locale 暴露

面向其他应用/模块**导出可复用组件**的共享包（典型：`@alioth/sso-frontend`，未来可能扩展的认证/审计前端包）必须暴露自有 locales，便于宿主 app 显式合并。

#### 8.7.1 `package.json` `exports` 声明

```json
{
  "name": "@alioth/<name>-frontend",
  "exports": {
    ".": "./src/pages/index.ts",
    "./components": "./src/components/index.ts",
    "./hooks": "./src/hooks/index.ts",
    "./locales/zh-CN": "./src/locales/zh-CN.json",
    "./locales/en": "./src/locales/en.json"
  }
}
#### 8.7.2 键命名空间

共享包使用包名作为 key 第一段（**非**模块名）：

| 包 | 命名空间 | 示例 |
|----|---------|------|
| `@alioth/sso-frontend` | `sso.*` | `sso.login.divider`、`sso.error.loginFailed` |
| `@alioth/<pkg>-frontend` | `<pkg>.*` | `<pkg>.<section>.<key>` |

避免与宿主 app（`login.*`、`nav.*`）的键名冲突。

#### 8.7.3 文件结构与 §8.1-8.4 一致

````

SSO/frontend/src/locales/
├── zh-CN.json # 简体中文
└── en.json # 英文

````

flat dot-separated 结构，禁止嵌套。

### 8.8 宿主 app 加载共享包 locale

宿主 app（`Gateway`、`Meta`，或业务模块的 `App.tsx`）使用其他包的可复用组件时，**必须**显式 import 该包的 locales 并合并进 `I18nProvider.initialDictionaries`。**禁止**假设共享包会自动注入（`I18nCore` 的字典是宿主级单例，跨包无法感知）。

```typescript
// Gateway/frontend/src/main.tsx
import { I18nProvider } from "@alioth/i18n";
import { componentsZhCN, componentsEn } from "@alioth/components";
import gatewayZhCN from "./locales/zh-CN.json";
import gatewayEn from "./locales/en.json";
import ssoZhCN from "@alioth/sso-frontend/locales/zh-CN";
import ssoEn from "@alioth/sso-frontend/locales/en";

<I18nProvider
  initialDictionaries={{
    "zh-CN": { ...componentsZhCN, ...gatewayZhCN, ...ssoZhCN },
    en: { ...componentsEn, ...gatewayEn, ...ssoEn },
  }}
>
````

**合并顺序**：宿主自身的键 > 共享包键（后展开覆盖先展开）。如 `login.divider` 在 Gateway 与 SSO 都存在时，以 Gateway 的为准。

#### 8.8.1 审计盲区提示

`scripts/i18n/audit-i18n-completeness.ts` 按项目目录独立扫描，**不**追踪跨包 key 引用：

- 宿主 app 引用 `@alioth/sso-frontend/components` 中的 `t("sso.login.divider")` 不被宿主审计器报为「缺失」——因为 SSO 项目的 `i18n-keys.ts` 已记录该键
- 但宿主 app 实际未加载 SSO locales 时，运行时仍会回退为原始 key
- 因此新增跨包消费关系时，必须同时更新宿主的 `main.tsx` / `App.tsx` 来 import 依赖包 locales

#### 8.8.2 检查清单

- [ ] 新增跨包组件库时，`package.json` 的 `exports` 包含 `./locales/{zh-CN,en}`
- [ ] 共享包 locales 键的第一段 = 包名（`sso.*`），不与宿主键冲突
- [ ] 宿主 app 的 `main.tsx` / `App.tsx` 显式 import 并 merge 该包 locales
- [ ] CI 中至少有一个端到端冒烟：宿主 app 加载被消费页面，文本应被翻译（不是原始 key）

### 8.9 注册表级模块显示名（`module.json#names`）

模块在 Gateway 壳层的显示名（顶栏模块 tab / 全局搜索）属于**注册表级显示名**，数据面在模块声明文件而非模块内 locale 词典：

- `module.json#name`：正典缺省显示名；`module.json#names`：开放集合 locale → 显示名映射（`hasFrontend: true` 模块 SHOULD 覆盖 shell 支持的三语 `zh-CN` / `en` / `fr-FR`）。
- 单源约束：`names["zh-CN"]` MUST 与顶层 `name` 逐字节同值（门禁 `check-module-manifest-consistency` + `check-config-json.mjs`）。
- 消费回落链（唯一实现 = `Gateway/frontend/src/lib/module-display-name.ts`）：`names[locale]` → `names[语言主段]`（`en-US` → `en`）→ `name` → `moduleId` 首字母大写；MUST NOT 回退成裸 `id` 造成 `Git-repo` 这类英文 id 泄露。
- 传递面：`/api/apps/routes` 每条模块条目下发 `name` 与 `names`（dev 读 `Pre-Proc/{ns}/Sources/Apps/Modules/<id>/module.json`；发布包读 `{DEPLOY_PATH}/module-names.json` 投影，由 `scripts/gen-module-names-json.ts` 生成）。

执行面: scripts/check/check-module-manifest-consistency.ts scripts/check/check-config-json.mjs

---

## 9. 表单验证规范

### 9.1 统一技术栈

| 层          | 技术                                                        |
| ----------- | ----------------------------------------------------------- |
| Schema 定义 | `zod`（`z.object()`）                                       |
| 表单状态    | `react-hook-form` + `@hookform/resolvers/zod`               |
| 表单渲染    | `AutoForm` + `EntityFormPage`（来自 `@alioth/composables`） |

### 9.2 标准骨架

```typescript
import { z } from "zod";
import { EntityFormPage } from "@alioth/composables";
import { useNotification } from "@alioth/components";

const schema = z.object({
  notice: z.string().min(1, "名称不能为空"),
  code: z.string().optional(),
  fk_category: z.coerce.number().optional().nullable(),
  comments: z.string().optional(),
});

type FormValues = z.infer<typeof schema>;

export function EntityFormPage(): React.ReactElement {
  const notify = useNotification();
  const createMutation = entityHooks.useCreate();

  const handleSubmit = (data: FormValues) => {
    createMutation.mutate(data, {
      onSuccess: () => { /* invalidate + navigate */ },
      onError: (err) => notify.apiError(err),
    });
  };

  return (
    <EntityFormPage
      schema={schema}
      onSubmit={handleSubmit}
      fieldConfig={{ /* ... */ }}
    />
  );
}
```

### 9.3 FK 字段类型约定

外键字段统一使用 `z.string()`（ID 在 JSON wire 与前端模型均为 string；`ReferenceSelect` 提交字符串 ID）：

```typescript
fk_organization: z.string().optional().nullable(),
sk_currency: z.string().optional().nullable(),
```

### 9.4 关联选择器

FK/sk/tk 字段使用 `SearchableSelect` 或 `createAssociationSelect`：

```typescript
import { createAssociationSelect } from '@alioth/components';

const categorySelect = createAssociationSelect({
  hooks: categoryHooks,
  labelField: 'notice',
  valueField: 'id',
});
```

禁止手工拼接 dropdown options、硬编码选项列表。

### 9.5 表单承载容器（三形态）

数据表单 MUST 通过三种规范容器之一承载，禁止手写 fixed-position modal/overlay 实现表单容器：

| 形态                 | 组件                                                       | 适用场景                                                       |
| -------------------- | ---------------------------------------------------------- | -------------------------------------------------------------- |
| **Page（页面）**     | `EntityFormPage`（`@alioth/composables`）                  | 独立业务入口、深度链接（`/new`、`/:id/edit`）、>8 字段完整录入 |
| **Drawer（抽屉）**   | `FormBody`/`AutoForm` + 抽屉容器（`StandardDrawer` 等）    | 详情页内编辑、辅助录入、需保留引用上下文或移动端友好           |
| **Dialog（对话框）** | `FormDialog`（`@alioth/composables`）/ `FormBody` + Dialog | 列表页快捷录入、≤8 字段轻量表单、单实体快速创建                |

- 三形态统一经由 `FormBody`（AutoForm 统一入口）渲染字段，分组/行绑定/`layout`/i18n 规则一致。
- **数据表单禁止使用裸 Modal 承载**——确认/选择等无输入表单的操作仍保留轻量 Modal。
- **右侧抽屉停靠规则**：抽屉 MUST 使用 `StandardDrawer` 族（非模态）并停靠在右侧工作区（`WorkspaceDock`）左侧——偏移量 `right: var(--standard-drawer-right)` 由 `WorkspaceDock` 自量自发布（卸载/无活动槽位归零）；抽屉与遮罩 MUST NOT 覆盖工作区、MUST NOT 因点击工作区而关闭（规约正本：openspec `form-drawer` §drawer-docks-left-of-right-sidebar；门禁 `bun scripts/check/check-drawer-container.ts --fail`，存量归线 `scripts/check/baselines/drawer-container.baseline.txt`）。

---

## 10. 设计模式与业务语义（前端 v10 新增）

### 10.0 设计 Tokens 体系（唯一来源）

AliothStudio 前端设计 Tokens 的**唯一来源**是 `Framework/frontend/components/src/theme-base.css`（Tailwind v4 CSS-first：`@theme` + `:root` + `.dark`）；`Framework/frontend/components/tokens.json` 是它的机器可读导出（派生物，MUST NOT 手改，见 `DESIGN_TOKENS.md` §8.6）。
下游应用（Gateway / Meta / 各 Module）通过 CSS 变量继承或覆盖。`scripts/check/check-design-token-parity.ts` 当前只比对 `DESIGN_TOKENS.md` 与原型 `prototype-base.css` 的共享档；应用级覆写由各自专项门禁（如 `meta-design-tokens`）与源码/渲染评审承担，不得把该 parity 脚本说成覆盖全部下游。

执行面: scripts/check/check-design-tokens.ts

| Token 类别                                        | 来源文件                                                         | 覆盖方式                                                                         |
| ------------------------------------------------- | ---------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| 色彩（primary / accent / muted 等）               | `theme-base.css` `:root` 默认值                                  | 模块通过 `.mod-{name}` 作用域覆盖 `--primary` 等变量                             |
| 暗黑模式中性色（background/foreground/border 等） | `theme-base.css` `.dark` 块                                      | 应用通过 `ThemeProvider` 给 `html` 添加/移除 `.dark`；模块**不**单独覆盖中性变量 |
| 状态悬停档（primary / destructive / success / warning / info 的 `-hover`） | `theme-base.css` `:root` / `.dark`（`@theme` 另映射为 `bg-*-hover` 等工具类） | 随对应状态色；悬停档是同色相更深一档的裸分量                                     |
| 圆角（radius-sm/md/lg/xl）                        | `theme-base.css` `@theme`                                        | 不推荐覆盖；如需覆盖在应用 `:root` 中修改 `--radius`                             |
| 间距（space-1~24）                                | `theme-base.css` `@theme`                                        | 不可覆盖，强制 4pt 网格                                                          |
| 阴影（shadow-sm~2xl）                             | `theme-base.css` `@theme`                                        | 不可覆盖                                                                         |
| 字体族（sans/Display/Body）                       | `theme-base.css` `@layer base` `@font-face` + body `font-family` | 不可覆盖；模块字体全部走本地自托管（见 §10.0.1）                                 |
| 等宽字体（mono / `font-mono`）                    | `theme-base.css` `@theme` `--font-mono` + `@layer base` `@font-face` | 不可覆盖；统一使用 JetBrains Mono（见 §10.0.1）                           |
| 动效（缓动 ease-* / 时长 duration-*）             | `theme-base.css` `@theme` `--ease-*` / `:root` `--duration-*`    | 不可覆盖（取值正本 `DESIGN_MOTION_SPEC.md` §2.2 / §3.3）                         |
| 布局尺寸（topbar/sidebar/branding 高度宽度）      | `theme-base.css` `@theme`                                        | 不可覆盖                                                                         |

**明暗模式原则**：

- Gateway 与所有 Module 必须支持 **light / dark / system** 三种模式，通过 `@alioth/components` 的 `ThemeProvider` + `ThemeToggle` 实现。
- Meta 为深色优先应用，默认保持暗黑主题；其 `:root` 与 `.dark` 变量保持一致，允许未来扩展浅色主题。**Meta 必须使用 `html:root` / `html.dark` 定义 Bee Theme，避免被后加载的 Framework `theme-base.css` fallback 覆盖。**
- 模块只需在 `.mod-{name}` 中定义 `--primary` 系列变量；深色模式下的背景、文字、边框由 `theme-base.css` `.dark` 统一提供。其中浅底档 `--primary-bg` / `--primary-bg-hover` 可省略——亮色下由 `:where([class^="mod-"])` 按模块的 `--primary` 自动派生（0.08 / 0.12），模块的显式声明恒优先且与样式表加载顺序无关。命中条件是 `mod-` 为该元素的**首个**类名；`mod-` 类不在首位的元素（如抽屉 / 弹层正文上的作用域类）不命中派生规则，仍须显式声明浅底档。
- `theme-base.css` 在 `.dark [class^="mod-"]` 中统一提高 `--primary-bg` / `--primary-bg-hover` 的透明度（0.15 / 0.22），保证模块主色在深色背景上可见。
- **Cascade 优先级规则**：当应用需要覆盖 `theme-base.css` 的品牌色时，应选择器 specificity 必须高于 `:root` / `.dark`（如 `html:root` / `html.dark`），因为 `@alioth/components` 会在组件导入时自动注入 `theme-base.css`，其同权选择器后加载会覆盖应用级 `:root`/`.dark`。

### 10.0.1 国内访问性与字体本地化

**问题背景**：Google Fonts（`fonts.googleapis.com` / `fonts.gstatic.com`）在**中国大陆地区不可达**（GFW 屏蔽、DNS 污染、连接超时）。任何前端页面若通过 `<link>` 或 `@import` 引用 Google Fonts 资源，在大陆用户访问时将出现 5s+ 的白屏或 FOIT（Flash of Invisible Text），严重劣化首屏体验。

**硬性约束（MUST）**：

1. **生产代码字体一律本地自持**（不引用境外字体 CDN），已知大陆不可达的字体服务包括但不限于：
   - `fonts.googleapis.com` / `fonts.gstatic.com`（Google Fonts）
   - `use.typekit.net`（Adobe Fonts）
   - `fast.fonts.net`（Fonts.com）
   - 任何在大陆可达性不达标的字体服务
2. **所有字体必须从同源（same-origin）加载**，即从当前应用自己的静态资源服务器提供，路径前缀 `/fonts/...`。
3. **HTML 原型与生产代码统一**：HTML 原型（`Pre-Proc/*/Prototypes/*/v*.html`）使用本地 `Framework/frontend/public/fonts/` 下的 woff2 文件（详见 `HTML_DESIGN_SPEC.md §1.2`）；原型产物引用 Google Fonts 等外链由门禁拒绝（门禁：`scripts/check/check-prototype-offline.ts`）。
4. **Vendor 文件策略外推**：`HTML_DESIGN_SPEC.md §1.1` 已规定 React 19 UMD（仅构建产物运行时宿主桥接）走本地 vendor；本条将同一原则外推至字体资源。

**字体规范（2026-06-14 升级）**：

| 用途                        | 字体               | 字重                  | 加载方式                                                                       |
| --------------------------- | ------------------ | --------------------- | ------------------------------------------------------------------------------ |
| Display / Body（Latin）     | **Inter**          | 400 / 500 / 600 / 700 | 本地 woff2（`/fonts/inter-{weight}.woff2`）                                    |
| Mono（Code/IDs/Timestamps） | **JetBrains Mono** | 400 / 500 / 600 / 700 | 本地 woff2（`/fonts/jetbrains-mono-{weight}.woff2`）                           |
| CJK（中文）                 | 系统回退           | —                     | 由 `system-ui` 及操作系统字体回退处理，不另立 `--font-display` 栈 |

**Display / Body 字体投影**：

```css
body { font-family: var(--font-display); }
```

**Mono 字体投影**：

```css
code, pre { font-family: var(--font-mono); }
```

**部署要求**：

- `Framework/frontend/public/fonts/` 目录存放全部 woff2 文件（共 8 个，Inter 4 档 + JetBrains Mono 4 档），总计 ~192KB。
- 主题更新或新增字重时，**必须**改 `Framework/frontend/components/src/theme-base.css` 并再生成导出 `tokens.json`（`bun scripts/check/check-design-tokens.ts --write`；`tokens.json` 是派生物，MUST NOT 手改），同批更新手工维护的 `src/tokens/typography.ts`，保持 Token 与代码一致。
- 新增模块若需引入新字体（极少场景），须先在 PR 中同步更新上述两处并附 `docs/specs/MODULE_SPEC.md` ADR。

执行面: scripts/check/check-design-tokens.ts

**违规检测**：

- `alioth-app` 技能的 `audit-html-spec.ts`（`.agents/skills/alioth-app/scripts/audit-html-spec.ts`）会在原型审计中检测 `fonts.googleapis.com` 引用并报错（severity: warning → error）。
- 原型产物遗留旧版 Google Fonts `<link>` 属规约违规，由仓库级门禁检出（门禁：`scripts/check/check-prototype-offline.ts`；与 `HTML_DESIGN_SPEC.md §1.1` 一致）。

### 10.1 模块主题色 `moduleAccent`

> **⚠️ 历史参考**: 以下颜色表按旧版的 L0-L5 分层分配色相。模块当前定位为 Scene/Factor 组合容器，不再代表业务域边界。颜色仅作为视觉区分标志，新场景可自定义色值而不必遵循此表。

模块主题色不再通过 `moduleAccent` prop 传入（已废弃），改为** CSS 变量注入**：

1. `createModuleLayout` 在渲染根元素上自动添加 `mod-{moduleName}` 类名；
2. 模块 `theme.css` 在该类名作用域下定义 `--primary`、`--primary-foreground` 等变量（浅底档 `--primary-bg` 族自动派生，可省略）；
3. `ModuleLayout` 内部所有 `bg-primary`、`text-primary`、`bg-primary/10` 等 Tailwind 类自动解析为模块主题色。
   ——**例外（3.3）**：主色作**文字**用在浅底上 MUST 用 `text-primary-text`（`--primary-text` 档）；裸 `text-primary` 是主色本色作文字，浅主色对比度不足。

在 Gateway 应用视角下，Gateway 的 `MainLayout` 会读取 `useModuleSidebar()` 中的 `accentBarColor`，以内联 `style` 将 `--primary` 注入到模块与外壳的公共祖先上。此时模块 `theme.css` 中的 `.mod-{name} --primary` 被覆盖，**Gateway 外壳与模块内部使用同一主色**，实现 tab 切换时整站同步换色。

> **`accentBarColor` 必须是硬性要求（MUST）**：每个使用 `createModuleLayout` 的模块**必须**在 `getModuleConfig` 中提供 `accentBarColor`（hex 色值）和 `accentBarStyle: "solid"`。若模块未提供 `accentBarColor`，Gateway 外壳无法感知模块主题色，导致 tab 切换时不换色或使用 `:root` fallback，用户无法区分当前所在模块。新增模块的 PR 中缺少 `accentBarColor` 应被拒绝。

**`accentBarStyle` 说明**：

- `"solid"`（推荐）：3px 实色条，使用 `accentBarColor` 的纯色。Gateway 侧边栏 accent bar 始终为 solid 风格。
- `"subtle"`：15% 透明度的 `--primary` 色条，仅用于独立模式（非 Gateway 集成）。

> **历史参考**: 旧架构 24-module 分层色表与按 ns 的 `accentBarColor` 小表均已移除；色板唯一真相源 = §10.1.1「色板登记」。
>
> **直挂外壳例外（已退役）**：Alioth ns 的 `demand` / `inbound-order` 曾采用「页面直挂 Gateway 外壳」形态（不用 `createModuleLayout`、单页无导航、accent 以 `moduleAccent` 导出）；两模块已下线，新增模块 MUST 走 `createModuleLayout`。

#### 10.1.1 模块辨识色约定（平台级，2026-09-28 推广）

**约定**：颜色是**模块身份的载体**——用户进入不同模块时，侧栏 accent bar 与模块内 `--primary` 同步切换，
以颜色即可辨识「当前在哪个模块」。因此：

1. **每个模块 MUST 有唯一辨识色**（`accentBarColor` hex + `accentBarStyle: "solid"`）；同一 ns 内两模块 MUST NOT 取同色。
2. **两层分工（MUST 区分）**：
   - **品牌面** = namespace 品牌（ns 声明面 `Pre-Proc/{ns}/branding/brand.json`：名称/标志/favicon/`themeColor`）
     —— 承载于 shell 外壳与登录页，**MUST NOT** 被模块辨识色覆盖；
   - **模块辨识面** = 每模块一色（`accentBarColor` + `theme.css` 的 `.mod-{name} { --primary/--ring }`）
     —— 承载于侧栏 accent bar 与模块内主色。
   - 品牌 `themeColor` 只作**无模块上下文时的兜底**（壳层 chrome / 落地页），不参与模块辨识。
3. **色板组织**：按**业务族**分配色相（同族相邻、异族间隔 ≥ 20°），饱和/亮度控制在**主色面文字可达 WCAG AA** 的区间——
   即 `--primary` 与 `--primary-foreground` 的对比度 MUST ≥ **4.5:1**（见 3.2；实测可用区：S 55–100% / L 36–52%，配下列两档前景）。
   新增模块按其业务族取色并**在此表登记**。
3.1 **可辨性（MUST，唯一 ≠ 可辨）**：同 ns 内任两模块的辨识色 MUST 满足 CIELAB **ΔE*ab ≥ 10**（门禁下限；
   设计目标 ≥ 11，对齐 NS:WZ 基准）——相邻数度色相 / 数个百分点明度的两色人眼视作同色，等同「同色」。
   拉开方式任选：ΔH ≥ 12° 或 ΔL ≥ 10% 或 ΔS ≥ 25；同族密集时建议「色相阶 + 明度阶交替」。
3.2 **前景档（MUST）**：`--primary-foreground` MUST 与 `--primary` 满足 WCAG 2.1 对比度 ≥ **4.5:1**（正文 AA）。两档取值：
   - **深主色**（白字对比 ≥ 4.5:1）→ `0 0% 100%`；
   - **浅主色**（白字不足）→ **同色相深档** `<hue> <sat>% 25–30%`（保色相 ⇒ 保留兄弟模块的明度差与 ΔE 可辨性）。
   **MUST NOT** 用「同色相亮色」（如主色明度 +8%）当前景：那是本规约 2026-09-29 前的历史缺陷（43 处跨 ns），
   主色底 + 同色相亮字 = 对比度 ≈1.1:1，肉眼几乎不可读（门禁 `module-accent-unique` R6 已拦）。
   浅主色**不得**靠压暗主色到白字达标来满足本条：实测该路径会让 14 对模块 ΔE<10（含 4 对 ΔE=0），违反 3.1。
3.3 **文字档（MUST）**：主色作**文字**用在浅底上 MUST 用 `text-primary-text`（Tailwind `--color-primary-text` ⇒ `hsl(var(--primary-text))`），
   MUST NOT 用裸 `text-primary`——后者是主色**本色**作文字，浅主色在白底仅 **1.55–4.41:1**（实测 44/71 模块）。
   `--primary-text` 声明值 MUST 与白底对比度 ≥ **4.5:1**（浅主色取同色相深档，L 取满足 ≥ 5.0:1 的最大值）；
   深主色（白字对比已达标）MAY 不声明（回落平台 `--primary-text: var(--primary)`）。
   原型侧同名工具类 `.text-primary-text` 由 `prototype-base.css` 提供，壳按运行时 accent 注入同规则档位。
3.4 **声明位置**：模块 `frontend/src` **顶层 tsx**（`App.tsx`，或 `App.tsx` 为转出口时其指向的 `ModuleLayout.tsx` 等）。
3.5 **覆盖与门禁**：`scripts/check/check-module-accent.ts`（commit 触发式 + push 全量 + `run-gates t1`）判：
   R1 字面 `#rrggbb` 声明 / R2 同 ns 唯一 / R3 与本节色板表一致 / R4 色板表无死条目 / R5 ΔE*ab ≥ 10 /
   R6 `--primary` × `--primary-foreground` 逐作用域对比度 ≥ 4.5:1（见 3.2）/ R7 模块作用域 `--primary` 与登记一致 /
   R8 `--primary-text` 对比度 ≥ 4.5:1 且模块前端无裸 `text-primary`（见 3.3）。
   当前覆盖：`Alioth` 8 · `AVIC-CAASEC` 9 · `SE` 7 · `Cosmic-Tools` 62 · `WZ` 18 个模块（2026-09-29 全平台落地；2026-10-20 AVIC-CAASEC 追加 2 个；2026-10-27 Alioth 8 / AVIC-CAASEC 9 与目录重新对齐）。
4. 深色模式同值（如需降低对比可在 `.mod-{name} .dark` 局部覆盖），**MUST NOT** 仅改深色而漏改浅色（曾出现同一模块两模式色不一致）。

3.4 **原型面重建（2026-09-29）**：本批 **56/59** 份模块原型按模块色重建（Alioth 11 · AVIC 5 · SE 6 · Cosmic-Tools 34 ·
   WZ `contract-wz`），ΔE 修正对（Cosmic git 组等 9 份）另做二次重建。未重建/无原型者：`Alioth/inventory-record`、
   `Alioth/shell-menu-modes`（无 `module.json`，非可构建模块原型）；`Alioth/demand`（`module.json` 无 block 声明与导航分组
   ⇒ 无原型可组装；**用户裁决 2026-09-29：不建该模块原型**，原单行占位桩已移除 ⇒ 本表保留其模块身份色但无原型接线）。**`Alioth/todo` 已于 2026-09-29 补齐**（按 `blockAssembly` 组装 4 个既有 Block，
   未新增业务内容；交付门禁：真实浏览器 mount R1–R4 ✓ / 类型 0 命中 ✓ / 参考对齐 weightedScore 100 ✓ / 视觉 PASS 90 ✓；
   并级联 App `alioth-biz` a-v10 PASS 90 ✓）。入口写法：`;(window as Window & { __MODULE_ACCENT__?: string }).__MODULE_ACCENT__ = '<H S% L%>'`
   单条、置于 import 之后（禁重复赋值与 `as any`）。
   视觉证据（样本 `visual-verify verify`，非全量）：`warehouse`/`rd-milestone`/`git-commit`/`git-repo` 报告自记 **PASS 90（非降级）**、
   按评分模型 v2 由报告内测量重算 = **100**（`git-commit` m-v40 / `git-repo` m-v56 / `rd-milestone` m-v27 / `knowledge` m-v29）；
   `knowledge` 自记 REVISE 80（`hard_errors 0`，窄屏布局信号 2 项；色板改动仅注入 CSS 变量，与该判定无关）——
   该段为**另一检出**的历史证据，本检出可复算的最新 `knowledge` 报告（AVIC-CAASEC m-v29）自记 90 ⇒ v2 重算 100。
   注：本段早期样本数字出自**旧评分模型**（基数 90、只扣项，恒 90 天花板）；门禁线现为 `VISUAL_PASS_SCORE` = 98/100
   （change `raise-visual-pass-line-to-98`），旧数字 MUST 读作「旧口径自记值」而非与新线可比。
   **版本保留策略（正本）**：设计目录与 `Sources/` 开发期镜像按**产物对**共用同一策略——窗口 = 对的版本空间并集最近 3 版；
   保护集 = 窗口 ∪ 声明指针（`Sources/Apps/{Modules,Blocks}/<unit>/{module,block}.json#prototypeVersion`，绝对路径键）
   ∪ 镜像 `prototype.html` 引用的 `*.bundle.js`；窗口外且不在保护集的版本化产物（`.html` / `.bundle.js` / `.bundle.css` / `-report.json`）从两侧同时删除。
   唯一执行入口：`bash scripts/cleanup-prototype-artifacts.sh --keep 3 [--ns <ns>]`（`--dry-run` 先列出逐文件删除清单与释放字节；幂等）。
   **2026-10-03 已在 5 个 ns 执行**（463 个窗口外产物 / ≈98 MB；保护集 0 命中删除集）。

#### 色板登记（唯一真相源；门禁 `scripts/check/check-module-accent.ts` 与代码双向比对）

新增/调整模块颜色 MUST 同时改代码（`accentBarColor`）与本表——任一漂移即被门禁拒绝。表头 `NS:<ns>` 为门禁解析锚点。

#### NS:WZ

（2026-09-28 落地；`income-wz`/`outgo-wz` 保留既有资金域色）

| 模块 | 辨识色 | HSL | 族 |
|---|---|---|---|
| `transport-wz` | `#00a0e9` | 199 100% 46% | 物流运营（品牌族蓝，主业务） |
| `fleet-wz` | `#1166d4` | 214 85% 45% | 运力（蓝） |
| `contract-wz` | `#223ad3` | 232 72% 48% | 合同（蓝） |
| `comprehensive-wz` | `#4b2fda` | 250 70% 52% | 运营管理（靛） |
| `title-exchange` | `#8f30cf` | 276 62% 50% | 权属流转（紫） |
| `title-ledger` | `#b22fbc` | 296 60% 46% | 物权台账（紫） |
| `inventory-wz` | `#1da578` | 160 70% 38% | 仓储（绿） |
| `bin-title` | `#259d4d` | 140 62% 38% | 物权地图（绿） |
| `trustee-account` | `#298e29` | 120 55% 36% | 受托账户（绿） |
| `trade-desk` | `#f0690f` | 24 88% 50% | 交易作业台（橙） |
| `income-wz` | `#f59f0a` | 38 92% 50% | 应收（资金域，既有保留） |
| `outgo-wz` | `#0e9caf` | 187 85% 37% | 应付（资金域，既有保留） |
| `delivery` | `#d3225d` | 340 72% 48% | 交割（玫红） |
| `trade-order` | `#d1321a` | 8 78% 46% | 订单（红） |
| `fund-management` | `#178274` | 172 70% 30% | 财务（资金域，青绿深档） |
| `biz-analysis` | `#6f34d5` | 262 66% 52% | 经营分析（靛） |

#### NS:Alioth

（无独立前端的模块不登记；2026-10-24 清 11 条已下线模块，2026-10-27 按现行 `Pre-Proc/Alioth/Sources/Apps/Modules/*` 重建 8 条——上一版 11 条与目录漂移；2026-11-01 补登记 `field-command` / `env-config`；2026-11-12 补登记 `exchange-loop`（`exchange-ledger` 块提升为模块）与 `command-control`（`mission-planning` 块提升为模块）；2026-11-12 再补 `situation-awareness` / `intel-ops`——`field-command` 两个导航组提升为模块，后者随之下线；2026-11-16 补登记 `evidence-review`；2026-12-13 补登记 `rchess-ops` / `terminal-registry` / `v-command`）

| 模块 | 辨识色 | HSL | 族 |
|---|---|---|---|
| `causal-analysis` | `#5e06db` | 265 95% 44% | 靛紫（归因分析） |
| `command-control` | `#151584` | 240 73% 30% | 靛蓝（指挥控制） |
| `env-config-e2e` | `#38bdf8` | 198 93% 60% | 天蓝（隔离环境配置） |
| `evidence-review` | `#5b2a86` | 272 52% 35% | 紫（证据复核） |
| `exchange-archive` | `#036340` | 158 94% 20% | 深绿（交换归档） |
| `exchange-loop` | `#107561` | 168 76% 26% | 深青绿（交换闭环 / 闭合） |
| `exchange-ingest` | `#0576c7` | 205 95% 40% | 蓝（交换接入） |
| `exchange-source` | `#0f698a` | 196 80% 30% | 青（交换源） |
| `exchange-spacetime` | `#0d2459` | 222 75% 20% | 深蓝（时空底座） |
| `future-forecast` | `#802d80` | 300 48% 34% | 紫（预测） |
| `investigation-case` | `#8f1212` | 0 78% 32% | 深红（调查案件） |
| `investigation-search` | `#8a1c4b` | 334 66% 33% | 玫红（调查检索） |
| `ontology-view` | `#B45309` | 26 90% 37% | 橙棕（本体视图） |
| `rchess-ops` | `#275268` | 200 45% 28% | 深蓝绿（R-Chess 运维） |
| `risk-management` | `#8A2A0F` | 13 80% 30% | 深赭（风险管理） |
| `situation-awareness` | `#0f3f7a` | 213 78% 27% | 深海军蓝（态势感知） |
| `intel-ops` | `#7a5c0f` | 43 78% 27% | 赭金（情报作业） |
| `terminal-registry` | `#1f5c4a` | 162 50% 24% | 深青绿（终端台账） |
| `v-command` | `#2f6f1f` | 108 56% 28% | 橄榄绿（作战驾驶） |

#### NS:AVIC-CAASEC

（9 模块；2026-09-29 落地，2026-10-20 追加 `manufacturing` / `quality`，2026-10-27 追加 `configuration-management` / `material-quality`）

| 模块 | 辨识色 | HSL | 族 |
|---|---|---|---|
| `airworthiness` | `#078cc5` | 198 93% 40% | 青（适航） |
| `knowledge` | `#7a29d6` | 268 68% 50% | 紫（知识） |
| `org-management` | `#29a352` | 140 60% 40% | 青绿（组织） |
| `system-approve` | `#d34f0d` | 20 88% 44% | 橙（系统） |
| `system-dev` | `#c47f08` | 38 92% 40% | 橙（系统开发） |
| `manufacturing` | `#1f4fa8` | 219 69% 39% | 蓝（制造） |
| `quality` | `#b3223e` | 348 68% 42% | 红（质量） |
| `configuration-management` | `#0d9488` | 175 84% 32% | 青绿（配置管理） |
| `material-quality` | `#be185d` | 335 78% 42% | 玫红（物料质量） |

#### NS:SE

（7 模块；2026-09-29 落地，既有色保留；`rd-milestone` 为保可辨性微调；2026-11-02 新增 `milestone-stats`；
2026-12-13 补登记 `biz-overview` / `data-governance` / `data-ingest` / `ext-adapter` / `metric-center` / `ops-monitor`）

| 模块 | 辨识色 | HSL | 族 |
|---|---|---|---|
| `budget-analysis` | `#773cdd` | 262 70% 55% | 靛蓝（预算） |
| `rd-milestone` | `#6417ca` | 266 80% 44% | 紫（研发） |
| `rd-project` | `#156bc1` | 210 80% 42% | 蓝（研发） |
| `sap-execution` | `#1d4ed8` | 224 76% 48% | 蓝（SAP 数据） |
| `milestone-stats` | `#18788b` | 190 71% 32% | 青（节点统计） |
| `system-approve` | `#23957e` | 168 62% 36% | 青绿（系统） |
| `manage` | `#b45309` | 26 90% 37% | 橙棕（管理） |
| `biz-overview` | `#4d7c0f` | 86 78% 27% | 黄绿（经营总览） |
| `data-governance` | `#a16207` | 35 92% 33% | 琥珀（数据治理） |
| `data-ingest` | `#1089c6` | 200 85% 42% | 青蓝（数据接入） |
| `ext-adapter` | `#7c2d12` | 15 75% 28% | 深赭（扩展适配器） |
| `metric-center` | `#0f766e` | 175 77% 26% | 青绿（指标中心） |
| `ops-monitor` | `#be123c` | 345 83% 41% | 玫红（运行监控） |

#### NS:Cosmic-Tools

（17 模块；2026-11-11 随 change `merge-app-modules-nav-groups` 合并收敛——17 色释放、4 色新登记，
ΔE76 对全存活色 ≥14 实测通过；2026-09-29 首批落地；2026-12-13 补登记 `express-transport` / `finance-tax` / `hr-admin` / `ip-asset`；2026-12-17 补登记 `atwk-cluster` / `code-agent`）

| 模块 | 辨识色 | HSL | 族 |
|---|---|---|---|
| `express-transport` | `#106bc6` | 210 85% 42% | 蓝（快递运输） |
| `finance-tax` | `#43b620` | 106 70% 42% | 黄绿（财税管理） |
| `git-collab` | `#d322bb` | 308 72% 48% | 品红（协作与质量） |
| `git-repo` | `#7122e7` | 264 80% 52% | 靛蓝（git） |
| `hr-admin` | `#a12bd3` | 282 66% 50% | 紫（人事行政） |
| `inventory` | `#09c0ce` | 184 92% 42% | 青（库存） |
| `ip-asset` | `#a55b27` | 25 62% 40% | 棕橙（资产与知识产权） |
| `material-ops` | `#0b9fd5` | 196 90% 44% | 青蓝（物料执行） |
| `order-flow` | `#d3140d` | 2 88% 44% | 红（订单与履约） |
| `planning` | `#b5ce12` | 68 84% 44% | 黄绿（计划） |
| `product` | `#24bc73` | 151 68% 44% | 青绿（产品） |
| `service-ops` | `#15ac9d` | 174 78% 38% | 青绿（服务运营） |
| `settlement` | `#d18a10` | 38 86% 44% | 橙（结算） |
| `system-approve` | `#32d75d` | 136 67% 52% | 绿（系统） |
| `trade-order` | `#e44911` | 16 86% 48% | 橙（贸易订单） |
| `atwk-cluster` | `#283593` | 233 57% 37% | 靛蓝（集群管理） |
| `code-agent` | `#9c1d5c` | 330 69% 36% | 玫红（CodeAgent 任务） |

```css
/* Pre-Proc/{ns}/Sources/Apps/Modules/{name}/frontend/src/theme.css */
.mod-orders {
  --primary: 355 68% 48%; /* Crimson Red 绯红 */
  --primary-foreground: 0 0% 100%; /* 深主色取白字；浅主色改同色相深档，如 355 68% 27%（对比度 MUST ≥ 4.5:1） */
  --primary-hover: 355 68% 40%;
  /* --primary-bg / --primary-bg-hover 无需声明：theme-base.css 的
     :where([class^="mod-"]) 按本作用域的 --primary 自动派生浅底档。
     仅当需要不同的透明度或色相时才显式声明——亮色下显式声明优先于派生。 */
}

/* 暗黑模式下主色背景透明度由 theme-base.css 统一提升（同样按 --primary 派生）；
   若模块主色在深色背景上对比不足，可用 .dark .mod-{name} 覆盖。 */
```

`theme-base.css` 在 `:root` 提供默认 fallback 主色（Gateway 品牌蓝），在 `.dark` 提供深色中性色，确保模块独立运行或主题 CSS 未加载时仍有可用颜色。

| 变量名                 | 用途                                   | 必须           |
| ---------------------- | -------------------------------------- | -------------- |
| `--primary`            | 主按钮、活跃状态、品牌图标、强调装饰条 | ✅             |
| `--primary-foreground` | 主色上的文字（与 `--primary` 对比度 MUST ≥ 4.5:1；深主色取 `0 0% 100%`、浅主色取同色相深档） | ✅             |
| `--primary-text`       | 主色**作文字**用的档位（与白底对比度 MUST ≥ 4.5:1；浅主色取同色相深档，深主色可省 ⇒ 回落 `var(--primary)`）——用法 `text-primary-text` | 浅主色必填     |
| `--primary-hover`      | 主按钮悬停                             | 推荐           |
| `--primary-bg`         | 低透明度背景（选中行、图标容器）       | 可省略（自动派生） |
| `--primary-bg-hover`   | 低透明度背景悬停                       | 可省略（自动派生） |
| `--accent-foreground`  | accent 上的文字                        | ✅（继承默认） |

#### NS:IPSA

（2026-11-15 登记：ns 已挂载（`Pre-Proc/IPSA`）但 `Sources/Apps/Modules` 尚无模块——首个模块落地时按其
`accentBarColor` 与本表同批登记。门禁 `module-accent-unique` 对「已挂载 ns 缺表」判红，故先立空表。
2026-12-13 按各模块现行 `accentBarColor` 首批登记 12 个模块。）

| 模块 | 辨识色 | HSL | 族 |
|---|---|---|---|
| `document-reporting` | `#5e06db` | 265 95% 44% | 靛紫（单据与报表） |
| `freight-management` | `#123f9a` | 220 79% 34% | 深蓝（运费与对账） |
| `inbound-operations` | `#0576c7` | 205 95% 40% | 蓝（入库作业） |
| `inventory-operations` | `#6b6b0e` | 60 77% 24% | 橄榄（库存与效期） |
| `knowledge-access` | `#b91c1c` | 0 74% 42% | 红（权限） |
| `knowledge-corpus` | `#a16207` | 35 92% 33% | 琥珀（数据源） |
| `knowledge-qa` | `#f6e500` | 56 100% 48% | 亮黄（问答） |
| `master-data` | `#571290` | 273 78% 32% | 紫（主数据与授权） |
| `outbound-fulfillment` | `#9a3f12` | 20 79% 34% | 赭（出库履约） |
| `preset-evaluation` | `#0f766e` | 175 77% 26% | 青绿（评测） |
| `terminology` | `#4d7c0f` | 86 78% 27% | 黄绿（术语） |
| `todo-terminal` | `#8c1d40` | 341 66% 33% | 酒红（待办与终端） |

#### NS:MAT

（2026-10-13 登记；2026-10-23 按 `accentBarColor` 回填 6 个模块——此前表为空、门禁 R3 报「缺登记」。
`product` 与 `finance` 原为同色相 210°/ΔL 5（ΔE 7.1 < 10），按 §3.1 把 `product` 提到 L 62%（ΔE 19.7 vs finance、10.5 vs reports），
`module.json#brand.primary` / `accentBarColor` / `theme.css` 三处同批更新。门禁 `module-accent-unique` R3/R4 双向比对。
2026-11-14：`escandelle` 模块拆为 6 个独立模块（change `refactor-escandelle-module-split`），其绿 `#259353`
由 `esc-pilotage` 承继；`esc-catalogue` 承继已退役 `labeling` 琥珀；其余四模块取新色位（异族间隔 ≥ 20°）；
已退役 `sizing`/`labeling`/`traceability` 行移除（模块已于 2026-11-13 拆除）。）

| 模块 | 辨识色 | HSL | 族 |
|---|---|---|---|
| `customer-ops` | `#7C3AED` | 262 83% 58% | 紫（客户运营） |
| `esc-catalogue` | `#F59E0B` | 38 92% 50% | 琥珀（商品目录） |
| `esc-commercial` | `#AC2B80` | 320 60% 42% | 品红（商业） |
| `esc-finance` | `#6B962B` | 84 55% 38% | 橄榄绿（财务） |
| `esc-partenaires` | `#C12532` | 355 68% 45% | 红（合作伙伴） |
| `esc-pilotage` | `#259353` | 145 60% 36% | 绿（驾驶舱） |
| `esc-systeme` | `#952EB8` | 285 60% 45% | 紫（系统） |
| `finance` | `#2F7FD1` | 210 64% 50% | 蓝（财务） |
| `product` | `#519EEC` | 210 80% 62% | 蓝（商品） |
| `purchase` | `#D97A1F` | 29 75% 49% | 橙（采购） |
| `reports` | `#0ea5e9` | 199 89% 48% | 青（报表） |
| `sales` | `#1A9483` | 172 70% 34% | 青绿（销售） |
| `daily-ops` | `#dc5318` | 18 80% 48% | 橙（工作台执行） |

#### NS:BIX

（2026-12-21 补登记 6 个 AppAgent 生成模块——原「空壳新 ns，尚无模块落地」注记已陈旧，模块均已落地。辨识色取自各模块 `App.tsx` `accentBarColor`，HSL = hex→hsl 就近取整，与门禁 R10 自洽；两两 ΔE76 最小 42.7 ≥ 10。）

| 模块 | 辨识色 | HSL | 族 |
|---|---|---|---|
| `dashboard-drilldown-binding` | `#7c3aed` | 262 83% 58% | 紫（看板下钻绑定） |
| `dashboard-measure-snapshot` | `#0891b2` | 192 91% 36% | 青（度量快照） |
| `plan-dashboard` | `#2563eb` | 221 83% 53% | 蓝（产线计划看板） |
| `role-dashboard-view` | `#059669` | 161 94% 30% | 绿（角色看板视图） |
| `role-shift-report-schedule` | `#d97706` | 32 95% 44% | 橙（班次报表推送） |
| `static-view-artifact` | `#dc2626` | 0 72% 51% | 红（静态视图交付） |

### 10.2 统计卡片 `renderStats`

列表页可通过 `renderStats` 在标题与表格之间插入 `StatCard`/`StatGrid` 统计区：

```typescript
renderStats: (
  <StatGrid columns={4}>
    <StatCard label="订单总数" value="356" icon={<FileText className="w-5 h-5" />} />
    <StatCard label="本月新增" value="47" trend={12} icon={<TrendingUp className="w-5 h-5" />} />
    <StatCard label="待处理" value="8" icon={<AlertCircle className="w-5 h-5" />} />
    <StatCard label="总金额" value="¥128.6万" icon={<DollarSign className="w-5 h-5" />} />
  </StatGrid>
),
```

- `value`: 当前静态占位符（后续接入 API 真实数据）
- `trend`: 可选涨跌趋势百分比，自动显示向上/向下箭头
- `icon`: lucide-react 图标组件

### 10.3 详情字段优先级 `detailFields.priority`

详情面板字段按业务重要性分三级，系统字段默认折叠：

| priority    | 含义          | 示例字段                           | 显示策略                           |
| ----------- | ------------- | ---------------------------------- | ---------------------------------- |
| `primary`   | 核心业务标识  | `name`、`code`、`notice`、`number` | 始终显示，排最前                   |
| `secondary` | 辅助/参考信息 | FK 字段、维度字段、金额            | 分组显示在第二区                   |
| `system`    | 系统元数据    | `id`、`created_at`、`updated_at`   | 默认折叠，点击「显示系统字段」展开 |

```typescript
detailFields: [
  { key: "name",  labelKey: "common.name", type: "text", priority: "primary" },
  { key: "code",  labelKey: "common.code", type: "mono", priority: "primary" },
  { key: "fk_subject", labelKey: "common.subject", type: "mono", priority: "secondary" },
  { key: "id",    labelKey: "common.id",    type: "mono", priority: "system" },
  { key: "created_at", labelKey: "common.createdAt", type: "date", priority: "system" },
],
```

### 10.5 状态语义色 `STATUS_COLOR_TOKENS`

`tokens.STATUS_COLOR_TOKENS` 提供 12 种语义状态的 Tailwind class（`Framework/frontend/components/src/tokens/colors.ts`）：

```typescript
import { tokens } from "@alioth/components";

// 直接使用 className:
<span className={tokens.STATUS_COLOR_TOKENS.success.badge}>Active</span>

// badge: 用于 Pill 徽章（bg + text + border）
// dot:   用于状态圆点（bg only）
```

| token                 | 色值       | 语义        |
| --------------------- | ---------- | ----------- |
| `success`             | green      | 成功/已完成 |
| `warning`             | amber      | 警告/待处理 |
| `danger`              | red        | 危险/异常   |
| `info`                | blue       | 信息/进行中 |
| `neutral`             | slate      | 中性/草稿   |
| `active`              | green-800  | 活跃状态    |
| `draft`               | blue-800   | 草稿状态    |
| `locked` / `archived` | slate-500  | 已锁定/归档 |
| `exception`           | red-800    | 异常状态    |
| `occupied` / `free`   | blue/green | 占用/空闲   |

### 10.6 FK 字段选择器 `ReferenceSelect`

表单中的外键字段 MUST 使用 `type: "reference"` 配合已知 endpoint，MUST NOT 使用 `type: "number"`。该字段语义由 `ReferenceSelect` 组件契约、表单测试与源码评审承担；`scripts/check/check-block-json.ts` 只校验 Block 引用结构，不判定此字段类型。

执行面: 机器不可检 — FK 字段类型语义由 ReferenceSelect 组件契约、表单测试与源码评审承担

```typescript
fk_country: {
  label: t("common.country"),
  type: "reference",
  endpoint: "/structure/countries",    // API 路径
  labelField: "name",                  // 显示字段
},
```

可用 endpoint 清单（由 `structure` 模块提供）：

| endpoint                 | 返回字段           | 用途         |
| ------------------------ | ------------------ | ------------ |
| `/structure/countries`   | `{id, name}`       | 国家选择     |
| `/structure/currencies`  | `{id, name, code}` | 币种选择     |
| `/structure/units`       | `{id, name, code}` | 单位选择     |
| `/structure/categories`  | `{id, name}`       | 类目选择     |
| `/structure/subjects`    | `{id, name}`       | 主体选择     |
| `/structure/orgs/levels` | `{id, name}`       | 组织层级选择 |
| `/members/users`         | `{id, name}`       | 用户选择     |

`ReferenceSelect` 已实现 30s 缓存，避免重复请求。

**已使用表单**（8 个，16 FK 字段）：SubjectFormPage、VendorFormPage、AddressFormPage、ShippingOrderFormPage、AirliftOrderFormPage、LandOrderFormPage、RailwayOrderFormPage、AssignmentFormPage

### 10.7 表单分组 `groups` + `layout="horizontal"`

字段超过 5 个的表单**必须**分组，启用 horizontal 布局：

```typescript
<EntityFormPage
  groups={[
    { title: t("module.form.basicInfo", {}, { fallback: "基本信息" }), fields: ["name", "code", "public"] },
    { title: t("module.form.relations", {}, { fallback: "关联信息" }), fields: ["fk_subject", "fk_object"] },
  ]}
  layout="horizontal"
/>
```

- `groups` 分割 15+ 字段的长表单为 2-3 个语义区域
- `layout="horizontal"` 使标签和输入在同一行，减少垂直滚动
- i18n key + fallback 确保空数据时仍可读
- 所有 30+ EntityFormPage 表单已应用此模式

### 10.8 行双击导航 `onRowDoubleClick`

所有 `createEntityListPage` 工厂页面自动支持行双击导航到编辑页。实现路径：

1. `InlineEditTable` 的行 `onRowDoubleClick`（工厂 `createEntityListPage` 内建；editable 单元格双击不触发，编辑语义优先）
2. 双击时调用 `handleDetailEdit`（优先级：`renderEditSheet` > `onDetailEditSheet` > `onDetailEdit` > `basePath/{id}`）
3. 不干扰单元格级别的双击编辑

### 10.9 空状态 `EmptyState`

所有实体列表工厂页数据为空时自动显示 `EmptyState` 组件，而非纯文字 `"暂无数据"`：

```
┌──────────────────────────────┐
│         📋 暂无数据           │
│   点击右上角新建按钮创建第一条  │
│      [新建客户]               │
└──────────────────────────────┘
```

- `createEntityListPage` 自动从 `createLabelKey` + `createRoute` 生成空操作按钮
- 可通过 `renderEmpty` 或 `emptyMessage` 覆盖默认行为

### 10.10 数据展示最佳实践

#### 表格列

- ✅ 表格标题行/工具栏固定：标题 + 工具栏 MUST 位于数据滚动体之外（`shrink-0`），不随数据行滚动
- ✅ 表头行固定：`thead th` MUST 在数据滚动体内 `sticky top-0` + 不透明背景；数据行滚动时表头行不动（正本 = `DATA_SURFACE_SPEC.md` DS-2）
- ✅ FK 字段必须通过 `_refs` 解析显示名称（`_refs?.subject?.notice`）
- ✅ 刻度字段显示解析值（`_refs?.qk_amount?.mark`）
- ✅ `order_cate` 使用 OrderCateBadge 组件
- ✅ 金额/数值使用 `tabular-nums` 等宽数字

- ✅ 使用 `detailFields` 声明式配置，而非手写 `detailChildren`
- ✅ 系统字段标记 `priority: "system"` 允许默认折叠
- ✅ 时间戳使用 `type: "date"` 自动格式化

#### 表单

- ✅ FK 字段使用 `type: "reference"` + `endpoint`
- ✅ 5+ 字段必须分组 + horizontal
- ✅ 使用 `z.coerce.number()` 处理数字字符串转换
- FK 字段必须使用选择器而非直接输入 ID（`type: "number"` 的 FK 字段禁止）

### 10.11 列表布局选择

| 场景                    | 布局                                                      | 示例         |
| ----------------------- | --------------------------------------------------------- | ------------ |
| 以头像/名称为核心的实体 | 卡片网格 `grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3` | 人员、组织   |
| 需要对比多列的实体      | 表格 `table`                                              | 订单、任务   |
| 状态驱动的看板          | 看板列                                                    | 审批、任务流 |

> **一屏化与数据承载面契约**：表格/列表的有界高度链、页面标题/筛选条、表格标题行（工具栏）与表头行不随滚（标题行在滚动体外 `shrink-0`，表头 `sticky top-0` 不透明背景）、滚动属主声明、多数据面份额与空/满双态、下拉受限面板尺寸与设计预算，正本 = `DATA_SURFACE_SPEC.md` DS-1/DS-2（组件接口 = `DataSurface` / `ListSurface` / `PageSurface`）；本节只保留布局选型。

### 10.12 行内编辑（Inline Editing）

表格行内快速改值的交互，避免每次修改都打开抽屉表单。接入路径（二选一）：

1. **整表方案**：`InlineEditTable`（`@alioth/components`，基于 `@tanstack/react-table`）——适合新表格。列定义 `editable: true` 声明可编辑列；受控编辑态通过 `editingRowId` / `editingColumnId` / `editValues` + `onCellClick` / `onCellChange` / `onCellCommit` / `onCellCancel` 回调驱动。键盘语义：Enter 提交、Esc 取消、失焦提交。
   > **现状（2026-08）**：已从 barrel 导出，但无业务消费方、无单元测试。整表迁移注意：其 `ui/table` 渲染无 colgroup 透传、边框模型与模块自绘 `.data-table` 不同，**既有手写表格勿直接迁移**（会回归列宽/边框样式）。
2. **手写表格内嵌**（既有 `.data-table` 表格的渐进路径，WZ `TasksPage` 现行范式）：行解锁 → 可编辑列**用 `InlineEditCell` 组件按类型渲染**（select/date/text/number/multi-select 五种类型，键盘语义 Enter 提交 / Esc 取消统一封装）→ 保存/取消。**失焦不提交、不重置编辑态**（防点「保存」时 input 失焦导致保存点击丢失）。
   > **`InlineEditCell` 现状（2026-08）**：`@alioth/components` 通用 cell 编辑原语，WZ 已消费（8 列类型化行编辑），配 7 个单元测试（交互契约 + 类型渲染）。新模块手写表格行编辑**优先复用**，勿重复实现输入类型分发。

**可编辑字段约束（实测）**：业务字段（cargo/origin/dest/mode/pickupTime/eta/carrier/cost 等）经 `comments` JSON 通道提交与读回（`updateMutation` 序列化），**后端无需 DTO 扩展**。

**提交语义**：无变更保存不发请求（直接退出编辑态）；提交失败保持编辑态 + 错误提示，保留用户输入。

### 10.13 详情页 vs 抽屉

| 场景                                 | 推荐方案                  |
| ------------------------------------ | ------------------------- |
| 详情内容少（< 5 字段），快速查看     | 抽屉（Drawer，view 模式） |
| 详情内容多（关联数据/子列表/时间线） | 独立页面（DetailPage）    |
| 需要深度链接到该详情的场景           | 独立页面（DetailPage）    |

### 10.14 颜色字段色表复用

**禁止自建色表。** 对于 `t_color_` 等颜色字段，使用统一的颜色选项列表：

```typescript
const COLORS = [
  { value: 'blue', label: '蓝色', color: '#3B82F6' },
  { value: 'green', label: '绿色', color: '#10B981' },
  { value: 'purple', label: '紫色', color: '#8B5CF6' },
  { value: 'orange', label: '橙色', color: '#F59E0B' },
  { value: 'red', label: '红色', color: '#EF4444' },
  { value: 'cyan', label: '青色', color: '#06B6D4' },
  { value: 'pink', label: '粉色', color: '#EC4899' },
];
```

> ⚠️ **LEGACY NOTICE — MODULE Backend Mapping Obsolete**
> §11 describes the Module frontend directory structure and architecture, which applies while Modules remain as deployment units. However, **the backend counterpart (Modules/{name}/backend/) has been fully migrated to Service/Scene architecture** (`Pre-Proc/{namespace}/Sources/Apps/Services/{name}/backend/`).
>
> - **What still applies**: `ModuleLayout` 工厂和 accent color 机制（§10.1 的 3-module 色表）适用于现有模块前端。模块前端（`Pre-Proc/{ns}/Sources/Apps/Modules/*/frontend/`）仍作为部署产物存在。
> - **What is obsolete**: Any reference to module backends as the backend implementation strategy. Section 11's architecture assumes modules provide both frontend and backend — this backend side is no longer the current standard.
> - **Current architecture**: Services (`Pre-Proc/{namespace}/Sources/Apps/Services/{name}/service.json`) are the atomic backend units, Scenes compose them into flows, and Modules persist as frontend deployment coordinates.

## 11. 模块前端目录结构与架构规范

所有 Module 前端统一遵循以下约定。

### 11.1 最小目录结构

```
Pre-Proc/{ns}/Sources/Apps/Modules/{name}/frontend/
├── package.json              # 包名 @alioth/{name}-frontend
├── vite.config.ts
├── vitest.config.ts
├── tsconfig.json
├── postcss.config.js
├── index.html
└── src/
    ├── main.tsx              # Vite 入口（dev 模式使用）
    ├── single-spa.tsx        # single-spa 微前端生命周期（生产模式使用）
    ├── App.tsx               # 入口：createModuleApp（词典/布局/逃生口）
    ├── theme.css             # 模块主题色 CSS 变量
    ├── index.css             # Tailwind 指令入口
    │
    ├── api/                  # API 客户端 + hooks
    │   └── {entity}.ts       # 每实体一个文件
    │
    ├── pages/                # 页面级组件（按实体命名，扁平结构）
    │   ├── {Entity}ListPage.tsx
    │   └── {Entity}FormPage.tsx
    │
    ├── components/           # 模块私有 UI 组件
    │   ├── {Module}Layout.tsx    # 路由布局容器
    │   └── forms/                # 复杂表单子组件
    │
    ├── stores/               # Jotai v2 atom 定义
    │   └── {entity}_store.ts     # 每实体一个文件
    │
    ├── exports/              # 跨模块共享出口
    │   └── index.ts
    │
    └── locales/              # 国际化字典（双语）
        ├── zh-CN.json
        └── en.json
```

#### 强制项

- `api/` 目录必须有对应实体的 hooks 文件，禁止在 `pages/` 组件内联定义查询逻辑
- `pages/` 目录必须有至少一个入口页面
- `components/` 目录必须存在（可仅包含 Layout 组件）
- `exports/` 目录必须存在（可仅导出空对象 `{}`）
- `locales/` 必须提供中英双语字典

#### 规范

- 目录结构统一使用 `stores/` 管理状态，不同时存在 `stores/` 和 `atoms/`（`atoms/` 与 `src/utils/`、`src/lib/`、`src/types/`、`src/hooks/` 目录由门禁拒绝：`scripts/check/check-frontend-layer-rules.ts`）
- `src/` 根目录下只保留 §11.1 最小目录集（`types/`、`hooks/` 不在最小目录集内，见 §11.4 组件分层）
- `@alioth/*` 的引用必须从顶层导出导入，不得使用深路径 import

### 11.2 必选框架依赖

每个模块前端 `package.json` 的 `dependencies` 必须包含以下 workspace 包：

```json
{
  "dependencies": {
    "@alioth/api": "workspace:*",
    "@alioth/components": "workspace:*",
    "@alioth/hooks": "workspace:*",
    "@alioth/i18n": "workspace:*",
    "@alioth/utils": "workspace:*",
    "@alioth/types": "workspace:*"
  },
  "devDependencies": {
    "@alioth/config": "workspace:*"
  }
}
```

#### 安装原则

- 全部通过 `workspace:*` 引用（门禁：`scripts/check/check-workspace-pin-consistency.ts`）
- 框架已封装的底层依赖（`@radix-ui/*`、`@hookform/resolvers`、`recharts`、`sonner`、`vaul` 等）由 `@alioth/components` 统一管理并提供（门禁：`scripts/check/check-pnpm-circular-deps.ts`）
- 第三方运行时依赖（`react-router`、`zod`、`lucide-react` 等）必须与 Framework peerDependencies 版本对齐

#### 框架内部包分层约束（2026-06-13）

`Framework/frontend/` 下 `@alioth/{api,hooks,components}` 三包的 workspace 依赖**必须保持单向分层**（门禁：`scripts/check/check-workspace-deps.sh`）。

**当前依赖结构**（源码已验证）：

| 包           | workspace 依赖                                                  | 关键 npm 依赖                            |
| ------------ | --------------------------------------------------------------- | ---------------------------------------- |
| `api`        | `@alioth/i18n`、`@alioth/types`                                 | `next-themes`、`@tanstack/react-query`   |
| `hooks`      | `@alioth/api`、`@alioth/types`                                  | `jotai`、`react-hook-form`、`rxjs`       |
| `components` | `@alioth/api`、`@alioth/hooks`、`@alioth/i18n`、`@alioth/utils` | `@radix-ui/*` × 24、`next-themes`、`zod` |

**规则**：

| 方向                        | 允许？   | 原因                                                                                                          |
| --------------------------- | -------- | ------------------------------------------------------------------------------------------------------------- |
| `api → {components, hooks}` | **禁止** | API 层不应引用 UI 或 hooks 层状态逻辑。需 `ThemeProvider` 等运行时组件时，由 `api` 层**自持实现**（单源 `Framework/frontend/api/src/theme.tsx`，`components` 经 barrel 反向再导出），MUST NOT 反引 `components`；MUST NOT 在 React 树内渲染主题初始化 `<script>`（React 19 硬 console 错误 + `visual-verify capture` 判据失败）。 |
| `hooks → components`        | **禁止** | hooks 层是纯状态/atom 逻辑，不涉及 UI。                                                                       |
| `components → {api, hooks}` | 允许     | UI 层可引用 HTTP 客户端和状态 hooks。                                                                         |

**防线**：新增 `workspace:*` 依赖后必须执行 `pnpm install`，确认无 `[WARN] There are cyclic workspace dependencies` 输出。

> **2026-06-13 复盘**：`api` 通过 `bootstrap.tsx` 引入 `components` 的 `ThemeProvider` → `api → components → {hooks, api}` 形成三点循环。修复：`api/package.json` 移除 `@alioth/components` 依赖，改用 `next-themes` 直接导入。`pnpm install` 从 WARN 变为 0 警告。教训：任一方向新增 `workspace:*` 依赖前，先检查是否会在图中引入反向边。

### 11.3 模块入口约定

#### App.tsx — 根组件模板

```tsx
import { createModuleApp } from '@alioth/composables';
import zhCNDict from './locales/zh-CN.json';
import enDict from './locales/en.json';
import { moduleLayoutOptions } from './components/{Module}Layout';
import './theme.css';
import './index.css';

// 布局产物由 createModuleLayout 声明（§11.11，含 moduleName/getModuleConfig/useNavItems/blockAssembly…）
const App = createModuleApp({
  dictionaries: { 'zh-CN': zhCNDict, en: enDict },
  layout: moduleLayoutOptions,
});

export default App;
```

**结构差异用逃生口表达（不改语义）**：自持 `<Routes>`（深链 / 自定义 404）⇒ `content: (<Routes>…</Routes>)`，
此时 `layout` 不传 `blockComponents`；provider 包裹 ⇒ `wrap: (node) => <JotaiProvider>…</JotaiProvider>`；
宿主语言配置 ⇒ `i18nConfig: { storageKey, defaultLocale, supportedLocales }`。

**关键规则**：

- 入口 MUST 是 `createModuleApp`（MUST NOT 手写 `ModuleI18nShell` + 词典合并 + `createModuleLayout`；门禁 `check-module-entry-single-source`）
- 字典合并：基础词典（`@alioth/components`）由基座展开在前，模块字典在其后，模块键有更高优先级（§8.5）
- 根路径跳转到首个实体列表页，不设 Dashboard 总览页面
- 禁止在 App.tsx 中定义超过 20 行的辅助函数或内联组件——应抽取到 `components/` 或 `api/`

执行面: `module-entry-single-source`

#### single-spa.tsx — 微前端生命周期

```tsx
import { createMicroAppLifecycle } from '@alioth/api';
import App from './App';
import { BrowserRouter } from 'react-router';

export const { bootstrap, mount, unmount } = createMicroAppLifecycle({
  moduleName: '{module_name}',
  App,
  renderApp: (app, props) => (
    <BrowserRouter basename={props.baseUrl as string}>{app}</BrowserRouter>
  ),
});
```

**关键规则**：

- `moduleName` 必须与 pnpm workspace 包名后缀一致（如 `orders` → `@alioth/orders-frontend`）
- `BrowserRouter` 的 `basename` 必须从 `props.baseUrl` 取用，禁止硬编码
- **App 使用 `<Routes>`/`useRoutes` ⇒ 模块 MUST 提供 Router**（入口 `renderApp` 或 App 自身）；缺失时挂载即抛 `useRoutes` invariant、页面只剩应用壳（dev 实测 `rd-milestone` / `sap-execution`）。机器判据 = gate `module-entry-router`（`scripts/check/check-module-entry-router.ts`）

### 11.4 组件分层规则

| 层级            | 目录                                | 职责                                             | 使用方式                                                    |
| --------------- | ----------------------------------- | ------------------------------------------------ | ----------------------------------------------------------- |
| **L0 框架组件** | `@alioth/components`                | 通用 UI 原子、CRUD 工厂、布局外壳                | 所有模块直接引用，禁止覆写                                  |
| **L1 模块布局** | `src/components/{Module}Layout.tsx` | 路由容器、模块侧栏 Tabs、Suspense 边界           | App.tsx 中挂载一次                                          |
| **L2 页面组件** | `src/pages/`                        | 完整页面（工厂列表页/表单页）                    | 一个页面一个文件，禁止页面文件内定义超过 100 行的内联子组件 |
| **L3 私有组件** | `src/components/`                   | 模块特有的子组件（复杂选择器、自定义可视化块等） | 优先用框架组件组合实现；确需自定义才新增                    |
| **L4 共享组件** | `src/exports/`                      | 跨模块可复用的组件/类型                          | 显式 export，在 package.json `exports` 字段注册             |

#### 组件下沉原则

- 无业务逻辑的纯展示组件，优先用框架 `@alioth/components` 的现有组件组合
- 在其他 2 个以上模块中重复出现的组件，应提升到 `Framework/frontend/components/src/` 作为共享组件
- 禁止在 `src/pages/` 目录下创建子目录组织代码

组件分层与跨模块引用面由门禁 `archunit` 机器判定（`scripts/check/check-archunit.ts`）：
`src/components/` 反向依赖 `src/pages/`、`src/pages/` 子目录、跨模块相对路径穿越、
未走 `exports` 的深度导入、未在 `package.json` 声明的跨模块依赖，均在 commit/push 两档拦截
（**零容忍**，无存量基线——2026-11-09 起 `archunit.baseline.txt` 缺席 = 零豁免）。

### 11.5 模块间组件引用

跨模块前端引用通过 pnpm workspace 显式声明依赖实现：

```json
// 引用方 Pre-Proc/{ns}/Sources/Apps/Modules/{other}/frontend/package.json
{
  "dependencies": {
    "@alioth/orders-frontend": "workspace:*"
  }
}
```

**约束**：

- 只能引用被引用模块 `exports/` 目录中显式导出的内容
- 禁止引用被引用模块内部 `pages/`、`stores/`、`components/`（非 `exports/`）的组件
- 跨模块前端依赖关系必须与后端模块依赖关系一致，遵守 Alioth 交换本体分层模型（低层不可依赖高层）

### 11.6 测试约定

每个模块前端必须包含基础测试：

```
src/pages/
├── {Entity}ListPage.tsx
├── {Entity}ListPage.test.tsx     # 页面级渲染测试
├── {Entity}FormPage.tsx
└── {Entity}FormPage.test.tsx     # 表单级渲染测试
```

- 纯函数（schema 定义、工具函数）使用 `vitest` 直接测试
- UI 组件使用 `@testing-library/react` 渲染测试
- 共享测试配置由 `@alioth/config` 提供
- 测试文件命名 `{被测文件}.test.tsx`，与源文件同目录

### 11.7 禁用项汇总

| 类别     | 禁用                                                                | 原因                                                                |
| -------- | ------------------------------------------------------------------- | ------------------------------------------------------------------- |
| 包管理   | 自装 `@radix-ui/*`、`react-hook-form`、`recharts`、`sonner`、`vaul`（门禁：`scripts/check/check-pnpm-circular-deps.ts`） | 框架已封装，应通过 `@alioth/components` 使用                        |
| 状态管理 | Zustand、Redux、Recoil（门禁：`scripts/check/check-state-management-libs.ts`） | 已强制 Jotai v2 + React Query                                       |
| 目录结构 | 在 `src/` 下创建 `hooks/`、`utils/`、`lib/`、`types/`、`atoms/`（由门禁拒绝：`scripts/check/check-frontend-layer-rules.ts`） | 统一 `api/`（hooks）+ `components/`（私有组件）+ `stores/`（atoms） |
| 入口     | App.tsx 之外再创建第二份路由定义；手写 `createModuleLayout` 入口（门禁：`scripts/check/check-module-entry-single-source.ts`） | 单一入口 `createModuleApp`，路由经 `content` 逃生口统一注入           |
| 传输     | 模块内直接 `fetch(` / 自写 401 刷新（门禁：`scripts/check/check-module-transport-single-source.ts`） | 经 `@alioth/api#createApiFetch` 注入策略                             |
| 字典     | 裸 `import 'react-i18next'` 或自定义 i18n 实例                      | 必须使用 `@alioth/i18n`（入口经 `createModuleApp` 的 `dictionaries`/`i18nConfig`） |
| 组件命名 | 文件名与框架组件同名（如自建 `Button.tsx`）                         | 冲突风险，应基于框架组件封装并改名                                  |

### 11.8 模块清单与 createModuleLayout 采用状态

全量对照表已退役（旧 23 模块名与 ns 模块体系脱节）。现行判据：

- 模块清单唯一真相源 = `Pre-Proc/{ns}/Sources/Apps/Modules/*` 目录 + §10.1.1 各 ns 色板登记（含提升/下线留痕）；
- `createModuleLayout` 工厂 = 模块布局唯一入口（§11.11），现行模块一律经工厂装配——不再维护逐模块「对齐模板」快照表。

### 11.9 页面宽度约束

所有列表/详情页面必须充分利用窗口宽度：

```css
/* 页面容器 */
width: 100%;
max-width: none; /* 禁止固定宽度限制 */
```

- 禁止使用 `max-width: 960px`、`max-width: 1200px` 或类似数值限制
- 内容区宽度由 ModuleLayout 侧边栏自然约束
- 表格列宽使用 `min-width` + `max-width` 灵活控制，禁止固定像素宽度

### 11.11 ModuleLayout 统一布局

所有模块必须使用 `@alioth/components` 的 **`ModuleLayout`** 组件作为路由布局容器，由 **`createModuleLayout`** 工厂生成。

**入口与布局两层（MUST）**：模块入口装配 MUST 经 **`createModuleApp`**，`createModuleLayout` 仅作为
`layout` 选项的值（或其工厂产物）出现——手写 `ModuleI18nShell` + 词典合并 + `createModuleLayout` 三件套即违规
（门禁 `check-module-entry-single-source` 判模块 `frontend/src` **全树**、非测试文件：`App.tsx` 转出口到
`ModuleLayout.tsx` 的**双入口形态**同样在判定面内；实测 68 个模块曾各自手写）。三个逃生口用于表达**结构差异**，MUST NOT 改写语义：

| 选项 | 用途 |
|---|---|
| `i18nConfig` | 原 `ModuleI18nShell config`（`storageKey` / `defaultLocale` / `supportedLocales`），逐字迁移 |
| `content` | 模块在布局外自持 `<Routes>`（深链、非 nav 路由、自定义 404）⇒ 注入布局 children 槽（替代 `<Outlet/>`） |
| `wrap` | provider 类（`JotaiProvider` / `QueryClientProvider`）包裹在布局外，层级与顺序保持不变 |
| `createModuleBoundary({ dictionaries, i18nConfig })` | **布局外片段**（打印页等不带模块 chrome 又需 `useT` 的路由）的独立外壳工厂；MUST NOT 手写 `ModuleI18nShell`（门禁同下条） |

模块 `src` 内的 HTTP 调用 MUST 经 `@alioth/api#createApiFetch`（`TransportPolicy` 注入默认头 / `Accept-Language` /
`credentials` / 会话头注入开关 `injectSessionHeaders` / 401 续期单飞 / 重放一次）——MUST NOT 直接调用浏览器 `fetch(`（门禁 `check-module-transport-single-source`）。
访问**外部服务**（请求目标非平台会话面，如对端 CORS 预检不放行自定义头）MUST 用外部服务专用实例
`createApiFetch({ credentials: 'omit', injectSessionHeaders: false })`（不设 `refresh`），而非裸 `fetch(`——该实例
不发 `x-auth-cookie-scope` 与 `X-CSRF-Token`；MUST NOT 用于平台会话面请求。契约正本 =
`openspec/specs/api-resource-transport` :: `fetch-transport-session-header-injection` / `external-service-transport-instance-constraints`。

执行面: `module-entry-single-source`
执行面: `module-transport-single-source`
执行面: Framework/frontend/api/src/transport.test.ts

> 详细实现参考：`Framework/frontend/examples/module-template/LAYOUT_REFERENCE.md`

#### 11.11.1 工厂模式

```tsx
// components/{Module}Layout.tsx
import { createModuleLayout } from "@alioth/composables";
import { useT } from "@alioth/i18n";
import type { MainNavItem } from "@alioth/components";

function useNavItems(t: ReturnType<typeof useT>): MainNavItem[] {
  return [
    { id: "entity1", label: t("module.entity1"), icon: "FileText", href: "/entity1" },
    { id: "entity2", label: t("module.entity2"), icon: "List", href: "/entity2" },
  ];
}

export const {Module}Layout = createModuleLayout({
  moduleName: "{module}",                            // 模块标识，用于 i18n key 前缀和 theme accent
  getModuleConfig: (t) => ({
    title: "{Module}",
    subtitle: t("{module}.module.title"),
    icon: "{IconName}",                              // lucide-react icon 名
  }),
  useNavItems,
});
```

#### 11.11.2 布局架构

`ModuleLayout` 封装完整的布局外壳：

```
ModuleLayout (flex h-screen)
├── Sidebar (w-60, 可折叠 → w-16)
│   ├── MainNav (导航项, 由 useNavItems 提供)
│   │   └── 当前激活项高亮（自动匹配 location.pathname）
│   └── SideFoot (折叠/展开按钮)
├── ContentArea (flex-1)
│   └── <Outlet />  ← 子路由页面在此渲染
└── WorkspaceDock (右侧面板，按需出现)
```

- Sidebar 可折叠：展开 240px，折叠 64px（仅显示 icon）
- 导航激活项通过 `useLocation().pathname` 自动推断（`id` 前缀匹配 `href`）
- 支持通过 `aiContext` 配置注入 EmpAgent 上下文
- **宿主集成模式（Gateway 应用视角，`embedded: true`）**：模块由 Gateway `MicroFrontendLoader` 以 single-spa 挂载，`props.embedded = true` 经 `createMicroAppLifecycle` 写入 `window.__ALIOTH_APP_PROPS__`；模块侧 `ModuleLayout` 据此**仅渲染内容区**（`ContentArea padding="none"` + accent bar），Sidebar / TopBar / Footer 由 Gateway 绘制，模块经 `setModuleSidebar()` 把导航项与主色（`accentBarColor`）推给 Gateway。非集成模式（`embedded` 未设置，如模块独立运行）才渲染完整 `ModuleLayout`（Sidebar + TopBar + 内容区）。
- **宿主边界（2026-12-07）**：上述 embedded 契约只描述 Gateway 应用视角。DubheAgent 复用同一 Web Module 微前端产物与 customProps，但由 Dubhe registry/壳承载；OpenActivity 经 Scene Registry 消费声明、不装载微前端；native 屏幕不嵌入 Web Block。MUST NOT 把 Gateway `setModuleSidebar`/ModuleTabs 行为描述为所有宿主的通用契约。

执行面: scripts/check/check-module-contract.mjs
- Sidebar 顶部不渲染品牌 block。Gateway Profile 下品牌由 Gateway TopBar 统一管理（详见 §11.11.6）；Dubhe/OpenActivity/native 按各自宿主壳归属品牌，不套用本句。
- SideFoot 仅有折叠/展开切换功能，不含用户档案、退出登录等其他操作入口

##### 11.11.2.1 内容根（内容区边距与滚动唯一源）

`ContentArea` 由 `ModuleLayout` 以 `padding="none"` 挂载（`paddingClasses.none = ''`）⇒ **宿主贡献 0 边距**。内容区边距的唯一来源 = 页面根节点携带的平台语义类 `.page`：

| 项 | 规约值 | 出处 |
| --- | --- | --- |
| 内容根类 | `.page` | `Framework/frontend/components/src/theme-components.css`（生产 dist 生效的 shipped 语义：`padding:20px 24px; width:100%; height:100%; overflow-y:auto`） |
| 边距值 | `20px 24px` | 同上 + `HTML_DESIGN_SPEC.md` §3.5 页面容器 |
| 滚动视口 | `.page` 自身（`height:100%` + `overflow-y:auto`）——**防裁切兜底，不是设计授权** | 同上；`ContentArea` 的 `<main>` 在页面填满视口时不再滚动 |
| **设计判据（一屏装下）** | 页面 MUST 按可视高布局：页根 `.page` + `flex flex-col` 高度链、页面 chrome（标题/筛选条/Tabs）`shrink-0` 在数据滚动体外、数据分区 `min-h-0` 有界；纵向滚动只允许在表格/列表组件内部；超可视高的非数据面改 Tab/分步/`SettingsSurface` 视口列 | 条款正本 = `SHELL_LAYOUT_SPEC.md` §1 R-6/R-7 + `DATA_SURFACE_SPEC.md` §1（表格/列表数据承载面契约）；运行期判据 = `scripts/check/check-content-scroll.ts`（改到的页面须通过；`.page` 兜底保证未收紧存量不裁内容） |

- 页面根（`App.tsx` 的 `blockComponents` / `pageRoutes` 引用的页面组件，**含早返回分支**）MUST 携带 `.page`；
- 页面根 MUST NOT 自持 `padding*`、`min-height:<vh>`、`overflow*`（后者会叠出第二个滚动容器）；模块自有 class（`.ct-app` 等）只承载模块色与后代规则；
- 原型侧：模块原型（`Prototypes/Modules/{name}/llm-tsx/module.tsx`）的**内容视口** MUST 用 `py-5 px-6` + `overflow-y-auto`（与 `.page` 同值）——该 `overflow-y-auto` 是**防裁切兜底，不是设计授权**：块内一屏几何 MUST 按 `DATA_SURFACE_SPEC.md` §1/§5 实现（滚动落在表格/列表数据承载面内部，页面 chrome 与块头 `shrink-0` 不随滚），内容视口不得成为整页滚动手段。`module.tsx` 内带 `overflow-y-auto` 的元素即内容视口（embedded / standalone 两分支各一个时**两个都要**合规）；块内的嵌套滚动区属 Block 文件，不在本判据面。原型侧写工具类而非 `.page` 类名（工具类语义自含，与平台 `.page` 的唯一定义——`theme-components.css`——解耦）；
- 门禁：`bun scripts/check/check-content-root-padding.ts --fail`（判据 R1 页根缺 `.page` / R2 页根叠加 padding 工具类 / R3 模块 `theme.css` 在页面根选择器上声明 padding·`min-height:<vh>`·overflow / R4 原型视口非 `py-5 px-6`；解析走 `scripts/parser-utils.mjs`）。
- **宿主壳侧滚动所有权**（唯一滚动属主 / 页根零 `overflow-*` / chrome 不随内容滚；Gateway 与 OpenActivity 生产壳）条款正本 = `SHELL_LAYOUT_SPEC.md` §1。本节 `.page` 是**模块面**滚动视口契约；Gateway admin 面 `.page` 退役中（同规约 §6 迁移台账，台账清零后判据面不含 Gateway）。表格/列表数据承载面的组件接口、页面 chrome 分槽、滚动属主声明与设计预算正本 = `DATA_SURFACE_SPEC.md`（一屏化细则不在本节复述）。
- **加入方式**：ns 目录放 `Pre-Proc/{ns}/content-root-contract.json`（声明 `containerClass` 与原型视口期望 token）；**未声明的 ns 一律跳过**，即本条款按 ns 迁移，MUST NOT 视为跨 ns 一次性切换。

#### 11.11.3 Sidebar 尺寸与折叠按钮 Token

`ModuleLayout` 的 Sidebar 是跨模块视觉一致性的核心区域。以下 Token 同时约束 React 组件实现与 HTML 原型设计，所有模块必须遵守。

| 组件                                 | 尺寸 / 样式                                                                                                                                | Tailwind 等价                                                                             | 说明                                   |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------- | -------------------------------------- |
| `.gl-sidebar` 展开宽度               | 240px                                                                                                                                      | `w-60`                                                                                    | Sidebar 展开态固定宽度                 |
| `.gl-sidebar.collapsed` 折叠宽度     | 64px                                                                                                                                       | `w-16`                                                                                    | 仅显示 icon 的紧凑态                   |
| `.gl-branding` 高度                  | 56px                                                                                                                                       | `h-14`                                                                                    | 模块品牌标识区高度，与 TopBar 高度一致 |
| `.gl-branding` 内间距                | `gap: 10px; padding: 0 16px`                                                                                                               | `gap-2.5 px-4`                                                                            | icon 与标题间距                        |
| `.gl-branding .icon`                 | 40×40px，圆角 12px                                                                                                                         | `h-10 w-10 rounded-xl`                                                                    | 模块品牌 icon 容器                     |
| `.gl-branding .icon svg`             | 22×22px                                                                                                                                    | `w-[22px] h-[22px]`（arbitrary）                                                          | 模块品牌 icon                          |
| `.gl-nav-group-title`                | `font-size: 10px; font-weight: 700; uppercase; letter-spacing: 0.06em; color: hsl(var(--muted-foreground) / 0.55); padding: 14px 16px 4px` | `text-[10px] font-bold uppercase tracking-wide text-muted-foreground/55 py-3.5 px-4 pb-1` | 导航分组标题                           |
| `.gl-nav-item`                       | `font-size: 14px; font-weight: 500; padding: 8px 16px; margin: 0 8px; border-radius: 6px`                                                  | `text-sm font-medium py-2 px-4 mx-2 rounded-md`                                           | 导航项                                 |
| `.gl-sidebar.collapsed .gl-nav-item` | 36×36px，居中，margin 2px auto                                                                                                             | `h-9 w-9 mx-auto my-0.5`                                                                  | 折叠态导航项，仅显示 icon              |
| `.gl-collapse-btn`                   | 28×28px，圆角 6px                                                                                                                          | `h-7 w-7 rounded-md`                                                                      | Sidebar 折叠/展开按钮                  |
| `.gl-collapse-btn svg`               | 14×14px，`stroke-width: 2`                                                                                                                 | `w-3.5 h-3.5`（arbitrary）                                                                | 折叠按钮图标                           |

**折叠按钮图标语义（必须遵守）**：

- Sidebar **展开**状态显示 `PanelLeft`（表示左侧面板正在展示，点击收起）
- Sidebar **折叠**状态显示 `PanelRight`（表示面板已收起在左侧，点击展开）
- **禁止**使用 hamburger 图标、`ChevronLeft/ChevronRight`、双向箭头替代
- Gateway 视角的 Navigation 侧栏折叠按钮必须保持同一套 `PanelLeft` / `PanelRight` 方向语义

> **HTML 原型对齐**：HTML 原型阶段的具体 CSS 书写规范见 `docs/specs/HTML_DESIGN_SPEC.md` §3.1 / §3.2；生产 React 实现以本节 Token 为准。

> **与导航菜单模式的关系（六模式，2026-09-29 收口）**：Gateway **App 视角**的导航呈现有六种模式
> （`sidebar` / `category` / `dual` / `top` / `grouped` / `topDual`），由用户偏好驱动（per-browser `localStorage`，
> 不写 `app.json` / DB）。实现 = `Gateway/frontend/src/atoms/navigation-mode-atoms.ts` +
> `Gateway/frontend/src/components/layout/{Navigation,NavBars}.tsx`，入口 = 个人中心「导航」tab（`?tab=navigation`）；
> 规约正本 = `openspec/specs/gateway-navigation-modes`（原型侧 = `openspec/specs/shell-navigation-modes`）。
> **本节 Token 对主侧栏恒成立**：`sidebar` / `grouped` 折叠宽度 **MUST 恒为 `w-16` 仅图标**，不受
> `collapsedShowText` 影响（该开关只作用于**二级导航列**——`category` 分类列 / `dual` 二级列，折叠 `w-16` 或 `w-56`）；
> `top` / `topDual` 不渲染侧栏，故本节 Token 不适用。跨仓一致性由
> `scripts/check/check-nav-menu-mode-parity.ts` 守护（原型壳 / 生产 atoms / 契约文档三源）。

#### 11.11.4 导航项规范

| 属性       | 类型                        | 说明                                                          |
| ---------- | --------------------------- | ------------------------------------------------------------- |
| `id`       | `string`                    | 导航项标识，用于 active 匹配                                  |
| `label`    | `string`                    | 显示文本，已通过 `t()` 翻译                                   |
| `icon`     | `string`                    | lucide-react icon 名                                          |
| `href`     | `string`                    | 路由路径，相对于模块基准路径                                  |
| `badge`    | `string \| undefined`       | 徽标数字或文本                                                |
| `children` | `SubNavItem[] \| undefined` | 子导航（二级导航）                                            |
| `section`  | `string`                    | 分组标题（blockAssembly 模式下由 `blockNavKeys.groups` 派生） |

##### 11.11.4.1 blockAssembly 导航分组规则（`deriveNavItems`）

当使用 `createModuleLayout` + `blockAssembly` 模式时，导航项由 `deriveNavItems` 从 `module.json` 自动派生。
分组聚合由 `MainNav.groupNavItems` 完成，按 `section` 字符串相等性合并**连续**项。

```typescript
// createBlockRoutes.tsx — deriveNavItems 核心逻辑
blocks
  .slice()
  .sort((a, b) => {
    // 先按 group 在 navigation.groups 数组中的索引排序
    const groupIdxA = navigation.groups.findIndex((g) => g.id === a.group);
    const groupIdxB = navigation.groups.findIndex((g) => g.id === b.group);
    if (groupIdxA !== groupIdxB) return groupIdxA - groupIdxB;
    // 同一 group 内按 order 排序
    return a.order - b.order;
  })
  .map((s) => ({
    id: s.id,
    label: t(keyMap.labels[s.id] || s.id),
    section: t(keyMap.groups[s.group] || s.group),
    href: `/${s.id}`,
    icon: s.icon || navigation.groups.find((g) => g.id === s.group)?.icon || 'FileText',
  }));
```

**关键约束：**

1. **导航组顺序由 `navigation.groups[]` 数组决定** — 第一个 group 的 blocks 出现在导航最上方。
2. **每个 block 的 `group` 值必须存在于 `navigation.groups[].id` 中** — 否则 `deriveNavItems` 丢失 group icon fallback。
3. **`blockNavKeys.groups` 必须为每个 group id 提供 i18n 映射** — 缺失时 `t()` 返回 raw group id 字符串，不拆散分组结构但文案不可读（参见 2026-07-24 system-dev 修复）。
4. **排序必须先按 group 在 `navigation.groups` 数组中的位置，再按组内 `order`** — `MainNav.groupNavItems` 只合并连续相同 section 的项。仅按 `order` 排序会导致交叉排列、分组失效。
5. **`blockNavKeys.labels` 必须覆盖所有 block id** — 否则 `t()` 返回 raw block id。

关联实现：`Framework/frontend/composables/src/block/createBlockRoutes.tsx` `deriveNavItems`；
`MainNav.groupNavItems`：`Framework/frontend/components/src/components/layout/MainNav.tsx`。

##### 11.11.4.2 blockNavKeys 接口契约

当 `createModuleLayout` 收到 `blockAssembly` 配置时，必须同时提供 `blockNavKeys`：

```typescript
interface BlockNavKeyMap {
  labels: Record<string, string>; // block id → i18n key
  groups: Record<string, string>; // navigation.groups[].id → i18n key
}
```

**必填约束：**

| 约束                                           | 说明                                              | 缺失后果                    |
| ---------------------------------------------- | ------------------------------------------------- | --------------------------- |
| `labels` 覆盖所有 block id                     | 每个 `blockAssembly.blocks[].id` 必须对应一个 key | block label 显示为 raw id   |
| `groups` 覆盖所有 group id                     | 每个 `navigation.groups[].id` 必须对应一个 key    | group section 显示为 raw id |
| 每个 i18n key 必须存在于 zh-CN.json 和 en.json |                                                   | 翻译 fallback 后显示 key 名 |
| 删除 group id 时同步删除对应的 i18n key        |                                                   | 留下死键                    |

##### 11.11.4.3 serviceBindings 契约

`blockAssembly.serviceBindings` 声明每个 block 依赖的 service collection。binding 标识符的解析方式取决于 namespace 约定：

```json
{
  "serviceBindings": {
    "{block-id}": { "services": ["{binding-id-1}", "{binding-id-2}"] }
  }
}
```

| Namespace   | binding-id 解析方式                                                       | 示例                           |
| ----------- | ------------------------------------------------------------------------- | ------------------------------ |
| AVIC-CAASEC | 直接对应 `Sources/Apps/Services/{id}/service.json` 的 service id          | `"orchestration"`、`"monitor"` |
| WZ          | 使用 factor code（如 `FJA`），由 namespace ontology/service metadata 解析 | `"FJA"`                        |
| Alioth      | 同 AVIC-CAASEC，直接对应 service id                                       | `"commitment"`、`"identity"`   |

**约束：**

1. 每个 `blockAssembly.blocks[].id` 应有对应 binding 条目（缺失不报错但运行时缺少 service 引用）
2. binding-id 在同一 namespace 内解析方式一致（不混合 service id 与 factor code；门禁：`scripts/check/check-ontology-coords.ts`）
3. 跨 NS 不互通

##### 11.11.4.3.1 blocks[] 条目可选字段：preset 与 blockVersion

| 字段 | 类型 | 语义 | 判据 |
| --- | --- | --- | --- |
| `preset` | `string`（kebab-case） | 选用的块预设变体 id——MUST 引用该块 `block.json#presets[].id`（定义归块、选择归组装，与 R1 组合键哲学一致；悬空引用被拒） | `scripts/check/check-block-json.ts` R14 |
| `blockVersion` | `string`（semver） | 本模块已对齐的 `block.json#version` 依赖钉：缺省 = `unpinned`，与当前块版本不等 = `pending`（爆炸半径可见） | Meta `GET /blocks` 的 `sharing.consumerStatus` 派生；`?updates=pending` 过滤 |

**前端消费边界**：`blocks[].label` 等字段的「与前端 App.tsx 的 blockAssembly 运行时副本逐字段一致」
约束限于**前端已消费的字段集**；`preset`/`blockVersion` 为组装元数据（当前由设计/组装链消费），
可选存在不触发前端副本同步义务。模块前端按 preset 变体渲染属 ns 采纳期工作。

##### 11.11.4.4 layer 语义

`module.json` 的 `layer` 字段标识模块在依赖拓扑中的层级（Rust 类型 `i32`，项目 UI 展示 L0–L5 范围）：

| 值   | 含义                               | 示例                            |
| ---- | ---------------------------------- | ------------------------------- |
| `0`  | 默认值。无特殊依赖约束的底层模块。 | system-settings, org-management |
| `1`  | 依赖 layer 0 模块的业务模块        | system-dev, transport-wz        |
| `2+` | 更高层级（按业务复杂度递增）       | 目前无实例                      |
| 缺失 | 默认为 0                           | 兼容旧模块                      |

**约束**：依赖目标模块的 `layer` 值 MUST 不高于调用方（`Meta/backend/src/module_topology.rs` 拒绝；门禁：`scripts/check/check-module-contract.mjs`）。同层依赖 SHOULD NOT，建议通过事件解耦（`module_validator.rs` 返回 Warning，不阻断）。

##### 11.11.4.5 块内子路由（splat 契约）

`createBlockRoutes` 为每个块生成的路由 path MUST 带 splat（`{blockId}/*`）：

| 项         | 规约                                                                              |
| ---------- | --------------------------------------------------------------------------------- |
| 生成形态   | 块路由 path 末尾恒追加 splat：`{href 去前导斜杠}/*`（落地路径空 splat 与深层路径同表） |
| 原因       | 块入口组件常以内嵌 `<Routes>` 承载**块内子路由**（列表 → 详情/表单，如 `/pipeline-list/:id`）；父路由无 splat 时 React Router 不匹配深层路径，请求落到 `path="*"` 兜底并**静默退回块落地页**，子路由永不可达 |
| 落地页     | `index` 仍由块入口的内嵌 `<Routes index>` 承载；`/{blockId}` 与 `/{blockId}/…` 均落在同一块条目下 |
| 未知子路径 | 由块入口内嵌 `<Routes path="*">` 退回块落地页（不是外层兜底跳首块）              |

实测判据（父 `path="x"`）：`/x/42` → 外层兜底；父 `path="x/*"`：`/x/42` → 子路由、`/x` → 落地 index。回归测试见 `Framework/frontend/composables/src/block/createBlockRoutes.test.ts`（`describe('createBlockRoutes 匹配语义')`）。

#### 11.11.5 主题色（moduleAccent）

`createModuleLayout` 在渲染根元素上自动添加 `mod-{moduleName}` 类名，模块主题色通过该类名下的 CSS 变量注入 `ModuleLayout` 作用域。

**`accentBarColor` 必须配置（MUST）**：每个 `createModuleLayout` 调用的 `getModuleConfig` **必须**包含 `accentBarColor`（hex 色值）和 `accentBarStyle: "solid"`，详见 §10.1 色表。这是 Gateway 应用视角下模块切换时整站同步换色的必要条件。`scripts/check/check-module-accent.sh` 在 CI 中会自动验证。

**变量来源链（按优先级从高到低）**：

1. Gateway 应用视角注入：Gateway `MainLayout` 读取 `useModuleSidebar().branding.accentBarColor`，以内联 `style` 注入 `--primary`，使外壳与模块同色。
2. 模块覆盖：`Pre-Proc/{ns}/Sources/Apps/Modules/{name}/frontend/src/theme.css` 的 `.mod-{name}` 作用域。
3. 应用全局覆盖：Gateway / Meta 在自身 `:root` 中定义全局主色（仅影响应用级 UI 和非应用视角页面）。
4. 默认 fallback：`Framework/frontend/components/src/theme-base.css` 的 `:root`（Gateway 品牌蓝）。

**必须定义的模块变量**：

| 变量                   | 示例值                        | 说明                            |
| ---------------------- | ----------------------------- | ------------------------------- |
| `--primary`            | `355 68% 48%`                 | HSL 主色                        |
| `--primary-foreground` | `0 0% 100%` / `355 68% 27%`   | 主色上文字（对比度 MUST ≥ 4.5:1） |
| `--primary-text`       | `355 68% 30%`（浅主色）        | 主色作文字用（与白底 ≥ 4.5:1；用法 `text-primary-text`） |

**自动派生、无需定义的模块变量**：`--primary-bg` / `--primary-bg-hover`（低透明背景，用于选中行 / 图标容器）由 `theme-base.css` 按模块的 `--primary` 派生——亮色 `:where([class^="mod-"])` 取 0.08 / 0.12，暗色 `.dark [class^="mod-"]` 取 0.15 / 0.22；仅当需要不同取值时才显式声明（亮色下显式声明恒优先，暗色下经 `.dark .mod-{name}` 覆盖）。两条派生规则都只在 `mod-` 为元素**首个**类名时命中；`mod-` 类不在首位的元素（如抽屉 / 弹层正文上的作用域类）须显式声明浅底档。

**推荐定义的模块变量**：

| 变量                 | 说明           |
| -------------------- | -------------- |
| `--primary-hover`    | 主按钮悬停     |

模块 `theme.css` 必须 `@import "@alioth/components/theme-base.css";` 并添加 `@source "../../../../Framework/frontend/components/src";`，确保 Tailwind v4 能扫描到组件类名。

#### 11.11.6 品牌标识唯一性（应用视角下 Sidebar 禁显模块品牌）

Gateway 在 **App 视角**（`useAppContext().isAppPerspective === true`）下，顶部 `TopBar` 已在 `logo` 槽展示 **应用名**（`currentApp.name`，如「运输管理系统」）作为品牌标识。模块 Sidebar 顶部品牌 block **已整体移除**（`AppBrandHeader`/`GatewayBrandHeader` 组件已删除），避免「TopBar 品牌 + Sidebar 模块品牌」双重出现。

**实现状态**：`ModuleLayout` 仍通过 `setModuleSidebar()` 将 `title`/`subtitle`/`icon`/`accentBarColor` 推送给 Gateway。`accentBarColor` 由 Gateway `AppContentArea` 用于同步 `--primary` CSS 变量实现整站换色。品牌 block 的视觉元素（icon + title + subtitle + 3px accent bar）不再在 Sidebar 中渲染。

**模块规约（MUST）**：每个使用 `createModuleLayout` 的模块在 `getModuleConfig` 中**建议**设置 `hideBrand: true`（字段保留作为约定声明，但不影响视觉渲染）。`title` / `subtitle` / `icon` 必须保留（用于 setModuleSidebar 推送 → TopBar 同步 + SEO + 模块元数据）。

```ts
// Pre-Proc/{ns}/Sources/Apps/Modules/{name}/frontend/src/components/{Name}Layout.tsx
export const {Name}Layout = createModuleLayout({
  moduleName: "{name}",
  getModuleConfig: (t) => ({
    title: t("{name}.module.title"),
    subtitle: t("{name}.module.subtitle"),
    icon: "Truck",
    hideBrand: true,  // ← 建议：Gateway App 视角下 Sidebar 不渲染品牌 block
    accentBarStyle: "solid",
    accentBarColor: "#1a6e97",
    // ...
  }),
  useNavItems,
});
```

**作用域说明**：

- Gateway 视角（`isAppPerspective === false`，如 `/` 首页）：模块 Layout 不参与渲染，Gateway TopBar 展示平台品牌名。
- 宿主集成模式（`embedded: true`）：模块 `ModuleLayout` **仅渲染内容区**（`ContentArea padding="none"` + accent bar），
  不渲染 Sidebar / TopBar / Footer；外壳（含模块导航列与品牌）由宿主绘制——Gateway 端由
  `MicroFrontendLoader` 传 `embedded: true`（经 `createMicroAppLifecycle` 写入 `window.__ALIOTH_APP_PROPS__`），
  模块在 `embedded` 时经 `setModuleSidebar(navItems, { title, subtitle, icon, accentBarColor })` 把导航与主色推给 Gateway。
  非集成模式（`embedded` 未设置/false，如模块独立运行）才渲染完整 `ModuleLayout`（Sidebar + TopBar + 内容区）。

#### 11.11.7 已使用 ModuleLayout 的模块

§11.8 全量模块对照表中标记为 "对齐模板" = ✅ 的模块均已使用 `createModuleLayout` 工厂。

#### 11.11.8 规范

- 模块布局必须使用 `createModuleLayout` 工厂（门禁：`scripts/check/check-module-auth-middleware.ts`）
- 认证由 Gateway 统一处理，模块 Layout 不定义 auth 中间件（门禁：`scripts/check/check-module-auth-middleware.ts`）
- 模块导航使用 Sidebar，不得在 Layout 中使用 `react-router` 导航守卫
- Gateway App 视角下 Sidebar 顶部品牌 block 已整体移除，不得渲染独立品牌 block
  模块级 `TopBar` 由 `ModuleLayout` 内置渲染，是 Sidebar 与 ContentArea 之间的水平顶栏。本节定义其视觉样式、区域划分和交互行为，所有模块应在此规约约束下保持一致性。

##### 11.11.9.1 布局与尺寸

| 属性       | 规约值                            | 说明                                                                         |
| ---------- | --------------------------------- | ---------------------------------------------------------------------------- |
| 容器       | `<header>` flex 行布局            | 第一个子元素为 ContentArea                                                   |
| 高度       | **56px**                          | `h-14`，非 `h-16`（64px）                                                    |
| 水平内边距 | **24px** 或 `px-6`                |                                                                              |
| 子项间距   | **12px**                          | `gap-3`                                                                      |
| 定位       | 普通文档流                        | 非 sticky/fixed，flex 约束                                                   |
| 背景       | **纯色** `hsl(var(--background))` | 毛玻璃（`backdrop-blur-*`）由门禁拒绝（门禁：`scripts/check/check-frontend-layer-rules.ts`）；低透明度背景在模块内容区会导致层次混乱 |
| 底部边框   | `border-b`                        | 1px solid border                                                             |

##### 11.11.9.2 区域划分

```
┌──────────────────────────────────────────────────────────────┐
│ [tabs]              [searchSlot]              [actions]      │
└──────────────────────────────────────────────────────────────┘
```

- `tabs`（左侧）：面包屑或模块级 Tab
- `searchSlot`（中部）：模块级搜索
- `actions`（右侧）：Workspace 触发器（EmpAgent / 审批 / 收件箱 / 日程）
- 三段使用 `flex-1` / `flex-shrink-0` 约束，搜索区弹性扩展

##### 11.11.9.3 搜索框（searchSlot）

`searchSlot` 默认实现 `DefaultSearchSlot`（`ModuleLayout` 内置），规格：

- 宽度 288px（`w-72`），居中布局
- 左侧 `Search` 图标（lucide-react）
- placeholder 由 `moduleName.topBarSearchPlaceholderKey` 控制（i18n）

##### 11.11.9.4 Workspace Triggers（actions 插槽）

`actions` 插槽由 `useWorkspaceSlots({ ai, approval, schedule, inbox, profile })` 统一构建：

```ts
// Framework/frontend/composables/src/layout/ModuleLayout.tsx
const { slots, pendingCount, unreadCount } = useWorkspaceSlots({
  ai: workspaceConfig?.ai,
  approval: workspaceConfig?.approval,
  schedule: workspaceConfig?.schedule,
  inbox: workspaceConfig?.inbox,
});
```

- 每个 trigger 是一个 `WorkspaceTrigger` 按钮（含 `Bell` / `Bot` / `ClipboardCheck` / `Calendar` 图标）
- Badge 角标自动从 `unreadCount` / `pendingCount` 读取
- 触发后打开对应 WorkspaceDock 面板（与 Sidebar 并列右侧）

##### 11.11.9.5 Accent Bar

模块内容区顶部 3px 强调色条，由 `moduleName.accentBarColor` + `moduleName.accentBarStyle` 控制：

```tsx
<div
  className={cn(
    'h-[3px] w-full',
    moduleName.accentBarStyle === 'solid' && !moduleName.accentBarColor && 'bg-primary',
    moduleName.accentBarStyle !== 'solid' && !moduleName.accentBarColor && 'bg-primary/15',
  )}
  style={moduleName.accentBarColor ? { backgroundColor: moduleName.accentBarColor } : undefined}
/>
```

**实现位置（唯一）**：`ModuleLayout` 的两条分支（embedded / standalone）均把它作为 `ContentArea` 的 `accentBar` 传入 ⇒ 渲染为内容区**首子元素、位于滚动体之外**，紧贴壳顶栏下沿（实测 `y == 顶栏高 56px`）。**外壳 MUST NOT 再叠加纵向内距**：App 视角外壳（`Gateway/frontend/src/perspective/ContentArea.tsx`）承载内嵌模块时须 `padding="none"`，否则模块整块（含本条）被下推 24px（实测 y 56 → 80，2026-10-09 修复 `3808d736a2`）。

约束：

- ✅ 仅 `accentBarColor` 控制颜色：尺寸由实现固定 `h-[3px] w-full shrink-0`
- 颜色取 `accentBarColor`（hex 字面值）；未声明时按 `accentBarStyle` 回退：`'solid'` → `bg-primary`，否则 `bg-primary/15`
- **原型面**：模块原型 MUST 含**恰一个** `.accent-bar` 元素，且位于滚动体（`overflow-y-auto`）**之前** —— 由 `check-module-accent.ts` **R9** 判红（fail 级；本仓 `Pre-Proc/` 仅含该 ns，跨 ns 面由各 ns 仓自身跑同一 gate）

##### 11.11.9.6 与 Gateway TopBar 的关系

| 组件     | `ModuleLayout` 内置 `TopBar`       | `GatewayTopBar`（`FrameworkTopBar` 的组合）    |
| -------- | ---------------------------------- | ---------------------------------------------- |
| 渲染时机 | 模块独立运行时 / `embedded: false` | Gateway 视角 + App 视角                        |
| 高度     | 56px (`h-14`)                      | 56px (`h-14`)                                  |
| Logo     | 模块 icon + 名称                   | Gateway 品牌 logo + 应用名（App 视角下）       |
| Tabs     | 面包屑                             | 面包屑（Gateway 视角）/ ModuleTabs（App 视角） |
| Search   | 模块搜索                           | 跨模块全局搜索                                 |
| User     | 无（由 Gateway 接管）              | 头像 + 通知 + 设置 + 退出                      |

##### 11.11.9.7 规范

- 不得在模块页面内自定义 TopBar 替换 `ModuleLayout` 内置 TopBar
- TopBar 高度统一为 56px（`h-14`），不得使用 64px（`h-16`）
- TopBar 使用纯色背景，毛玻璃效果（`backdrop-blur-*`）由门禁拒绝（门禁：`scripts/check/check-frontend-layer-rules.ts`）
- embedded（Gateway 集成）模式下不得渲染模块级 TopBar

### 12.1 概述

树形表是展示层级数据的通用 UI 组件，适用于产品 BOM 展开、组织架构树、分类层级浏览、目录树等场景。
本规约定义树形表的布局、缩进、展开/折叠、数据汇总等共性技术模式，**不绑定具体业务语义**。

### 12.2 布局：CSS Grid

树形表**必须使用 CSS Grid 布局**，禁止使用 `<table>` 或 flexbox 模拟表格，以确保列宽与表头严格对齐：

```css
.tree-table-header,
.tree-table-row {
  display: grid;
  grid-template-columns: <业务定义各列宽度>;
  gap: 8px;
  padding: 7px 16px;
  align-items: center;
  white-space: nowrap;
}
```

表头和数据行的 `grid-template-columns` **必须保持一致**。列宽在定义时确定，数据行不使用 `flex-shrink` 或 `paddingLeft` 动态伸缩。

### 12.3 缩进实现

**禁止**使用行级 `paddingLeft` 做层级缩进（会导致整行列错位）。

正确做法：将缩进指示器（展开按钮 ▶/▾ + 层级连接线）与编码/名称文字**共同包裹在一个 flex 容器**内，作为 Grid 第一个单元格的内容：

```jsx
<div className="tree-table-row">
  <div style={{ display: 'flex', alignItems: 'center', gap: 2, overflow: 'hidden' }}>
    <span className="tree-table-toggle">{hasChildren ? (expanded ? '▾' : '▸') : ''}</span>
    {Array.from({ length: depth }).map((_, i) => (
      <span key={i} className="tree-table-level" />
    ))}
    <span className="tree-table-label">{node.label}</span>
  </div>
  {/* ... 其余 grid 子项按业务列顺序 */}
</div>
```

关键约束：

- 缩进指示器 + 层级线 + 标签文字**三者始终在同一行**（`white-space: nowrap`）
- 展开按钮（`▶`/`▾`）只有有子节点的行才显示，叶子节点保持占位（`visibility: hidden`）
- 层级连接线宽度固定（每级 `14px`），不影响后续列的位置

### 12.4 数据模型

树形表的节点数据模型应满足递归结构：

```typescript
interface TreeNode {
  id: string;
  label: string; // 首列显示文本
  children?: TreeNode[]; // 子节点，缺失或空数组视为叶子
  // ... 业务列字段（按需扩展）
}
```

### 12.5 展开/折叠

- 树形表初始化时**默认全部展开**（便于用户看到完整结构）
- 提供「全部展开/全部折叠」一键切换按钮
- 展开/折叠仅切换指定节点，不级联到子节点
- 展开状态使用 `useState<Record<string, boolean>>` 管理，key 为节点 `id`

```typescript
const [expanded, setExpanded] = useState<Record<string, boolean>>(() => {
  const all: Record<string, boolean> = {};
  function walk(nodes: TreeNode[]) {
    for (const n of nodes) {
      if (n.children && n.children.length > 0) {
        all[n.id] = true;
        walk(n.children);
      }
    }
  }
  walk(data);
  return all;
});
```

### 12.6 汇总栏（可选）

树形表顶部可显示统计栏，汇总当前展开范围的数据。指标由业务方定义，常见维度：

| 指标         | 计算方式                   |
| ------------ | -------------------------- |
| 节点总数     | 递归统计全部节点           |
| 唯一节点数   | Set 去重（按 id）          |
| 叶子节点数   | 无子节点的节点数           |
| 直接子节点数 | 根节点的 `children.length` |

### 12.7 节点交互（可选）

- **行点击**：选中/反选，联动详情面板或高亮
- **标签点击**：弹出详情模态/抽屉/跳转子页面
- **行悬停**：仅可操作元素（展开按钮、标签文字）呼应，纯展示元素不 hover

### 12.8 列头对齐

表头列若对应数据行带 padding 的组件（如状态 badge 有 `padding: 2px 8px`，类型 badge 有 `padding: 1px 6px`），表头对应列**必须使用相同的 padding**，避免视觉错位：

```jsx
<span style={{ padding:'1px 6px' }}>类型</span>
<span style={{ padding:'2px 8px' }}>状态</span>
```

### 12.9 树形表构建规范

- 树形表必须使用 CSS Grid，不得使用 `<table>` 或 flexbox
- 层级缩进使用 CSS padding/margin，不得使用动态 `paddingLeft` inline style
- 表头列 padding 必须与数据行组件 padding 一致
- 树形表行必须 `white-space: nowrap`，禁止行内换行
- 树形表表头行 MUST 在数据滚动体内 `sticky top-0` + 不透明背景固定；表格标题行/工具栏 MUST 在滚动体外 `shrink-0`，数据行滚动时标题行与表头行都不动（正本 = `DATA_SURFACE_SPEC.md` DS-2）
- 树形表不得使用入场动画或行过渡动画
- 展开按钮占位必须使用 `visibility: hidden`，不得使用 `display: none`

### 13.1 弹窗组件规范

前端代码 MUST 使用项目内置的 `AlertDialog` / `Dialog` 组件（原生浏览器弹窗 API 由门禁拦截；门禁：`scripts/check/check-no-native-dialog.ts`）：

| 原生 API           | 替代组件           | 来自                 |
| ------------------ | ------------------ | -------------------- |
| `window.alert()`   | `AlertDialog`      | `@alioth/components` |
| `window.confirm()` | `AlertDialog`      | `@alioth/components` |
| `window.prompt()`  | `Dialog` + `Input` | `@alioth/components` |

**原因**：

- 原生对话框样式与项目设计系统不一致（白底/蓝边/i18n 不可定制）
- 阻塞 JS 事件循环，影响 React 状态管理与 SSE 流式任务
- 不可定制位置、大小、动画，违反 `HTML_DESIGN_SPEC §12` 模态框规约
- 浏览器差异巨大，无法支持项目多主题切换

### 13.2 危险操作必须用 `destructive` 变体

删除、清除、强制重置、终止任务等**不可撤销**操作，确认按钮**必须**使用 shadcn `destructive` 变体：

```tsx
// ✅ 正确 — 用 destructive 设计 token，自动跟随主题
<AlertDialogAction
  onClick={handleClear}
  className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
>
  确定清除
</AlertDialogAction>
```

`destructive` 变体已集成在 `Framework/frontend/components/src/components/ui/button.tsx` 的 `buttonVariants`，无需自定义：

```typescript
const buttonVariants = cva(..., {
  variants: {
    variant: {
      default: "bg-primary text-primary-foreground hover:bg-primary/90",
      destructive: "bg-destructive text-destructive-foreground hover:bg-destructive/90",
      // ...
    }
  }
});
```

### 13.3 文本颜色必须用设计 tokens

弹窗标题、描述文本颜色**必须**使用 Tailwind 主题色 token（raw 颜色由门禁拦截；门禁：`scripts/check/audit-css-framework.mjs`）：

| 元素                          | 推荐 token              | 用途                   |
| ----------------------------- | ----------------------- | ---------------------- |
| 标题 `AlertDialogTitle`       | `text-foreground`       | 标题正文（默认已继承） |
| 描述 `AlertDialogDescription` | `text-muted-foreground` | 描述/说明（已内置）    |
| 错误提示                      | `text-destructive`      | 错误/失败状态          |
| 成功提示                      | `text-success`          | 成功状态               |

```tsx
// ✅ 正确
<AlertDialogTitle className="text-foreground">操作确认</AlertDialogTitle>
<AlertDialogDescription>此操作不可撤销</AlertDialogDescription>

```

### 13.4 弹窗结构标准骨架

确认对话框**必须**遵循以下结构，引用项目规约 `HTML_DESIGN_SPEC §12`：

```tsx
<AlertDialog open={open} onOpenChange={setOpen}>
  <AlertDialogContent>
    <AlertDialogHeader>
      <AlertDialogTitle className="text-foreground">操作标题</AlertDialogTitle>
      <AlertDialogDescription>操作说明，含影响范围与是否可撤销</AlertDialogDescription>
    </AlertDialogHeader>
    <AlertDialogFooter>
      <AlertDialogCancel>取消</AlertDialogCancel>
      <AlertDialogAction
        onClick={handleConfirm}
        className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
      >
        确定操作
      </AlertDialogAction>
    </AlertDialogFooter>
  </AlertDialogContent>
</AlertDialog>
```

| 元素     | 要求                                                         |
| -------- | ------------------------------------------------------------ |
| 标题     | 必须 `text-foreground`，不得裸色                             |
| 描述     | 必须含「不可撤销」/「影响范围」等风险提示                    |
| 取消按钮 | `AlertDialogCancel`（自动 `outline` 变体）                   |
| 确认按钮 | 危险操作必须 `destructive` 变体；普通操作默认 `default` 变体 |

### 13.5 错误提示弹窗

后端 API 调用失败、用户输入校验失败等场景，使用专用错误弹窗（`alert()` 由门禁拦截；门禁：`scripts/check/check-no-native-dialog.ts`）：

```tsx
function SomeAction() {
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  const handleAction = async () => {
    try {
      await api.doSomething();
    } catch (err) {
      setErrorMessage(err instanceof Error ? err.message : '操作失败');
    }
  };

  return (
    <>
      <button onClick={handleAction}>执行</button>
      <AlertDialog open={!!errorMessage} onOpenChange={(o) => !o && setErrorMessage(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle className="text-foreground">操作失败</AlertDialogTitle>
            <AlertDialogDescription>{errorMessage ?? ''}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogAction onClick={() => setErrorMessage(null)}>确定</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  );
}
```

---

## 14. Tailwind v4 与 CSS 源扫描规约

### 14.1 `@source` 路径必须指向 monorepo 根

> **2026-06-12 修复**：项目从 Tailwind v3 迁移到 v4 后，`@source` 路径配置错误的 CSS 类未生成，曾导致所有 `AlertDialog` / `Dialog` / `Sheet` 的响应式类（`sm:flex-row`、`sm:justify-end`、`sm:space-x-2`）缺失，UI 严重错位。

`Framework/frontend/components/src/**` 中的组件使用的 Tailwind 类**不会**被 Vite 默认源扫描到（不在应用入口的依赖图上），必须通过 `@source` 显式声明。

**正确配置**（以 `Meta/frontend/src/styles/main.css` 为例）：

```css
@import 'tailwindcss';

/* ⚠️ 路径必须从 main.css 到 monorepo 根的 ../../../../  */
@source "../../../../Framework/frontend/components/src";
```

**路径深度计算**：`Meta/frontend/src/styles/main.css` → `../`(src/) → `../../`(frontend/) → `../../../`(Meta/) → `../../../../`(monorepo 根) → `../../../../Framework/frontend/components/src`。

| 应用      | main.css 位置                                 | 正确 `@source` 路径                                  |
| --------- | --------------------------------------------- | ---------------------------------------------------- |
| `Meta`    | `Meta/frontend/src/styles/main.css`           | `"../../../../Framework/frontend/components/src"`    |
| `Gateway` | `Gateway/frontend/src/index.css`              | `"../../../Framework/frontend/components/src"`       |
| 各 Module | `Pre-Proc/{ns}/Sources/{Apps｜Open｜Services｜changes}/Modules/<name>/frontend/src/theme.css`（或 `index.css` / `dev-styles.css`） | 声明 `@source` 时从该 CSS 文件到根为 7 层：`"../../../../../../../Framework/frontend/components/src"` |

**模块源码必须由宿主应用声明**（2026-09-14 修复）：模块页面的 Tailwind 工具类由 Gateway 的
`index.css` 统一生成，因此 Gateway MUST 声明模块源码 glob，且 glob 中的 `Sources` 与
`Modules` 之间有一层容器目录（`Apps` / `Open` / `Services` / `changes`）：

```css
/* 模块源码（Sources 下一层容器）——漏写该层会零命中，模块工具类静默不生成 */
@source "../../../Pre-Proc/*/Sources/*/Modules/*/frontend/src/**/*.ts";
@source "../../../Pre-Proc/*/Sources/*/Modules/*/frontend/src/**/*.tsx";
```

> 实证：写成 `Pre-Proc/**/Sources/Apps/Modules/**` 时 `@tailwindcss/oxide` Scanner 命中 **0 文件**
> （修后 609 文件 / 12690 候选类），模块独有的 `w-3/5` / `w-2/5` / `md:grid-cols-5` 等类
> 全部未生成，页面退回内容宽度（合同详情页右列仅 370px，行尾留 355px 空白）。

**判据要求**：

- 路径深度必须正确（如 Meta 的 `"../../Framework/frontend/components/src"` 需校对）
- 路径必须指向存在的目录（不指向已删除或重命名的目录；门禁：`scripts/check/check-tailwind-source.sh`）
- 引用共享组件时必须使用 `@source` 指令（依赖 Vite 自动扫描 → 共享组件的 Tailwind 类丢失）

### 14.2 全量审计（CI 强制检查）

> **2026-06-12 升级**：从抽检 `sm:flex-row` 三个类升级为**全量**检查所有带响应式/状态前缀的 Tailwind 类（184+ 个），覆盖 `Framework/frontend/components/src/**` 中每个使用的 `sm:` / `md:` / `dark:` / `hover:` / `data-[]` 等前缀类。

项目提供专用审计脚本 **`scripts/check/check-tailwind-source.sh`**，集成到 `bash scripts/test-all.sh --check`：

```bash
# 完整检查（构建所有 app + 验证 @source 路径 + 验证所有前缀类覆盖度）
bash scripts/check/check-tailwind-source.sh

# 仅检查（要求 dist 已存在）
bash scripts/check/check-tailwind-source.sh --no-build

# 仅检查单个 app
bash scripts/check/check-tailwind-source.sh Meta

# 严格模式（任何 warning 也算失败）
bash scripts/check/check-tailwind-source.sh --strict
```

审计脚本三层验证：

1. **路径深度**：应用/模块 `@source` 相对路径深度（Meta=4, Gateway=3, SSO=4；模块 CSS 入口=7）
2. **路径可解析**：`@source` 指向的目录必须在磁盘上存在
3. **CSS 覆盖度**：扫描 `@source` 目录下所有 `.tsx`/`.ts`/`.jsx`/`.js` 文件，提取每个带前缀的 Tailwind 类，逐类验证 dist CSS 中是否生成了对应规则（类名中非 `[A-Za-z0-9_-]` 的字符按 Tailwind 转义为 `\<char>` 形式匹配，如 `w-3/5` → `.w-3\/5`、`md:grid-cols-5` → `.md\:grid-cols-5`）
   - Gateway 的覆盖范围 MUST 与其 `index.css` 的 `@source` 声明对齐：`Framework/frontend/components/src`、`Framework/frontend/composables/src`、`Pre-Proc/*/Sources/*/Modules/*/frontend/src`、`Gateway/frontend/src`
   - 模块源码目录发现数为 0 时脚本 MUST 失败（glob 漂移哨兵），不得静默跳过
   - ⚠️ 2026-09-14 修复前该层判定恒真（`missing` 数组从未填充、`css_concat` 计算后未使用），无论缺多少类都输出 PASS——修复后必须实测「缺失类导致退出码 1」才能确认门禁生效

脚本退出码：

- `0`：全部通过
- `1`：存在 @source 路径错误或前缀类缺失

**预期输出示例**：

```
▶ 0. 验证各应用 main.css @source 路径
  [PASS] Meta: @source 路径正确 → ../../../../Framework/frontend/components/src
▶ 3. 验证 dist CSS 中所有前缀类
  [PASS] Meta: 全部 184 个前缀类已生成到 dist CSS
✅ 全部 @source 路径正确,无前缀类缺失
```

### 14.3 共享组件颜色 tokens 优先级

Framework 共享组件（`AlertDialog` / `Dialog` / `Sheet` / `Popover` 等）**必须**使用以下 Tailwind 主题色 token，**禁止** raw 颜色：

| Token                                            | 含义     | 替代 raw color                       |
| ------------------------------------------------ | -------- | ------------------------------------ |
| `bg-background`                                  | 背景     | `#fff`、`white`                      |
| `text-foreground`                                | 前景文字 | `#000`、`black`、`#1a1a1a`           |
| `text-muted-foreground`                          | 弱化文字 | `text-gray-400`、`text-gray-500`     |
| `bg-primary` / `text-primary-foreground`         | 主色     | 项目主色 raw 值                      |
| `bg-destructive` / `text-destructive-foreground` | 危险     | `bg-red-500`、`text-red-400`         |
| `bg-accent` / `text-accent-foreground`           | 强调     | hover/active 状态                    |
| `border-border` / `border-input`                 | 边框     | `border-gray-200`、`border-gray-300` |

这些 token 在 `Framework/frontend/components/src/theme-base.css` 与各应用 `main.css` 的 `@theme` 块中定义，遵循 shadcn/ui 主题系统。

### 14.4 避免 `mt-N sm:mt-0` 组合（2026-06-12 教训）

> **2026-06-12 案例**：`AlertDialogCancel` 默认带 `mt-2 sm:mt-0`，但因 Tailwind v4 CSS 源顺序中 `.mt-2` (位置 1537) 在 `.sm:mt-0` (位置 1285) **之后**，同特异性下 `mt-2` 覆盖 `sm:mt-0`，导致取消按钮永远下移 8px，与确认按钮错位。

**禁止**在共享组件中使用 `mt-N sm:mt-0` 之类的「响应式重置 margin」组合：

- 避免 `mt-2 sm:mt-0` — 源顺序下永远 8px top margin
- 避免 `mr-2 sm:mr-0`
- 避免任何 `margin-{side}-N sm:margin-{side}-0` 组合

**正确做法**：间距由 flex 容器统一管理（`gap-2` / `gap-4`），不依赖子元素 margin 重置。

```tsx
// ✅ 正确：AlertDialogFooter 用 gap-2 控制子项间距
<div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end sm:space-x-2">
  <AlertDialogCancel>取消</AlertDialogCancel>   {/* 不需要 mt-2 */}
  <AlertDialogAction>确定</AlertDialogAction>
</div>

<div className="flex flex-col-reverse sm:flex-row sm:justify-end sm:space-x-2">
  <AlertDialogCancel className="mt-2 sm:mt-0">取消</AlertDialogCancel>   {/* 源顺序下不生效 */}
  <AlertDialogAction>确定</AlertDialogAction>
</div>
```

**规约**：Framework 共享组件中**禁止**出现 `mt-N sm:mt-0` / `mr-N sm:mr-0` / `mb-N sm:mb-0` / `gl-N sm:gl-0` 组合，必须用 `gap` 由父容器控制间距。

## 15. SSE 事件与前端步骤对齐规约

### 15.1 前端预定义步骤必须与后端 ProgressEvent 严格对齐（2026-06-12 教训）

> **2026-06-12 案例**：`ModelPublishPage.tsx` 的 `PUBLISH_STEPS` 包含 8 个步骤（`prepare`, `schema`, `enums`, `isahl_dump`, `meta_dump`, `meta_data`, `readme`, `done`），但后端 `Meta/backend/src/model_publish/` 的 `publish_model_to_dir` 只发送 5 个 ProgressEvent（`prepare`, `schema`, `isahl_dump`, `readme`, `done`）。前端 3 个步骤永远停在"等待中..."，即使发布已成功完成。

**核心规约**：使用 SSE 流式进度的前端，**预定义的步骤列表必须 1:1 对应后端会发送的 ProgressEvent 名称**。禁止列出后端不发事件的步骤，也禁止等待后端不发的事件。

**对齐清单**（必须保持一致）：

| 步骤 ID（step） | 显示标签          | 后端发送者                               |
| --------------- | ----------------- | ---------------------------------------- |
| `prepare`       | 准备输出目录      | `model_publish/pipeline.rs::publish_model_to_dir` |
| `schema`        | 创建设置 SQL      | 同上                                     |
| `isahl_dump`    | 导出 isahl 表结构 | 同上                                     |
| `readme`        | 写入模型文件      | 同上                                     |
| `done`          | 发布完成          | 同上                                     |

**禁止**：

- 步骤定义必须前后端对齐：前端不得定义后端不发的步骤（如 `enums`/`meta_dump`/`meta_data`）
- 后端事件名变更时必须同步更新前端（后端改名 `isahl_dump` → `dump_isahl` 后必须同步修改）

**修改流程**：后端新增/删除 ProgressEvent 时，**必须同时修改**：

1. 后端 `*_model_publish.rs`（或对应后端文件）
2. 前端 `PUBLISH_STEPS` 常量
3. 文档 `docs/specs/MODULE_SPEC.md §15.1` 对齐清单

### 15.2 时间线卡片必须可截断（overflow 防护）

> **2026-06-12 案例**：`VersionTimeline` 在 `lg:grid-cols-[2fr_1fr]` 布局下，1fr 栏（时间线栏）实际可用宽度仅 ~250px，但卡片内 inline-flex 元素（版本号 70px + 状态徽章 60px + "验证"按钮 40px + padding 24px + gap 16px = 210px+）在 `failed` 状态下"验证失败"（4 字符）比 `verified` "已验证"（3 字符）宽 10-15px，触发**整体超出卡片背景**。用户报告"验证"按钮悬空在卡片外。

> **修复**：
>
> 1. 父容器加 `flex-1 min-w-0` 让 inline-flex 受约束
> 2. inline-flex 加 `max-w-full overflow-hidden`
> 3. 文本节点加 `truncate min-w-0`，让长内容截断而非溢出
> 4. 按钮 padding `px-1.5 py-0.5` → `px-1 py-0.5`
> 5. 状态徽章 `px-1.5 py-0.5 gap-1` → `px-1 py-0.5 gap-0.5`

**所有时间线/列表/侧栏卡片内嵌横向元素时，必须遵循以下规则**：

| 规则                         | 实现                                                             |
| ---------------------------- | ---------------------------------------------------------------- |
| 父容器必须可收缩             | `flex-1 min-w-0`                                                 |
| 容器不允许溢出               | `max-w-full overflow-hidden`                                     |
| 文本元素必须可截断           | `truncate min-w-0`                                               |
| 关键操作（按钮）必须不被截断 | `shrink-0`                                                       |
| Padding/Gap 必须紧凑         | 侧栏内嵌元素用 `gap-1.5` `px-2 py-1.5`，不用 `gap-2` `px-3 py-2` |

### 15.3 历史失败状态自动重试

> **2026-06-12 案例**：数据库中存在 `v10.0.100` 等 `status = failed` 的历史失败记录。在发布流程修复后，这些记录**已经可以重试通过**，但停留在 `failed` 状态，前端需要用户逐个点击"验证"按钮才能清理。8 秒自动重置只在用户主动点击时触发。

> **修复**：在 `VersionTimeline` 挂载时，对所有 `status === "failed"` 的记录**自动调用 `handleVerify` 重试一次**。失败仍然按原逻辑处理（8 秒后自动重置回 `published`）。

```tsx
React.useEffect(() => {
  if (!versions) return;
  const failedVersions = versions.filter((v) => v.status === 'failed');
  if (failedVersions.length === 0) return;
  failedVersions.forEach((v) => handleVerify(v.version));
}, [versions?.length]);
```

**禁止**：

- 历史 `failed` 状态不得永久残留时间线
- 不得强迫用户手动点击每个失败记录的"验证"按钮清理

## 16. 临时状态与错误提示规约

> **核心问题（2026-06-12 案例）**：`useState<Record<Id, T>>` 是"持续累积无清理"的反模式，根源是它没有与"数据源生命周期"绑定。常见问题：
>
> 1. 数据源已删除 item, ephemeral 状态残留在 Map 中
> 2. 异步操作完成后, 客户端状态与 query 数据时序错位
> 3. 错误对话框 `setErrorMessage + AlertDialog` 永远不会被关闭, 错误消息永久占用 UI
> 4. 多个 setTimeout / dismissTimers ref 散落, 难以追踪, 容易泄漏

### 16.1 ephemeral 状态必须绑定到数据源生命周期

**核心原则**：所有「与某条数据项关联的临时状态」（如"已验证"、"失败"、临时编辑值、临时选中状态），**必须**使用 `useEphemeralState` Hook，并显式声明与数据源的生命周期同步。

**禁止**：

- `const [verifyResults, setVerifyResults] = useState<Record<Id, T>>({})` — 必须设置自动清理
- 多个项的状态必须使用统一的 dismiss 管理，不得用散落的 `setTimeout` / `dismissTimers` ref
- 派生 UI 状态（"已验证"徽章）不得与 query 数据中已有的状态字段重复

**正确做法**：

```tsx
import { useEphemeralState, useEphemeralStateSync } from '@alioth/components';

// 1. 声明 ephemeral state 容器（按 key 索引, 类似 Map）
const verifyResults = useEphemeralState<{ status: string; output: string | null }>();

// 2. 显式声明绑定到数据源生命周期
useEphemeralStateSync(
  verifyResults,
  versions?.map((v) => v.version) ?? [], // 数据源当前所有 key
  {
    strategy: 'remove-mismatched', // 策略: 清理不存在 OR 状态已同步的 entry
    getStatus: (key) => versions?.find((v) => v.version === key)?.status,
  },
);

// 3. 设置/读取/清除 API
verifyResults.setState('v10.0.100', { status: 'failed', output: '...' });
const r = verifyResults.getState('v10.0.100'); // EphemeralValue<T> | undefined
verifyResults.clearState('v10.0.100');
verifyResults.clearAll();

// 4. 渲染时判断 stale
const r = verifyResults.getState(v.version);
if (r && r.data.status !== v.status) {
  // 渲染"验证中..."徽章
}
// 当 DB 状态同步为 verified 后, useEphemeralStateSync 自动清理该 entry
```

**API 参考**：

| 方法                          | 说明                                                        |
| ----------------------------- | ----------------------------------------------------------- |
| `getState(key)`               | 获取 ephemeral value, 含 `data` + `createdAt` + `expiresAt` |
| `setState(key, data, ttlMs?)` | 设置, 可选 TTL 过期（暂未自动化过期, 留作未来扩展）         |
| `clearState(key)`             | 清除单个                                                    |
| `clearAll()`                  | 清除所有                                                    |

**同步策略**：

- `remove-stale`: 仅清理 data source 中已不存在的 key
- `remove-mismatched`: 清理不存在 **OR** ephemeral 状态已与 data source 一致

### 16.2 短暂错误用 Toast, 不用 setErrorMessage + AlertDialog

> **2026-06-12 案例**：`setErrorMessage + AlertDialog open={!!errorMessage}` 模式, 错误消息依赖用户主动点击"确定"关闭, 但若用户刷新页面或导航走, errorMessage 仍可能在某次 re-render 时被错误地保留, 弹出"幽灵对话框"。同时, 网络错误/服务端错误在用户没点击的情况下永久占用 UI。

**核心规约**：所有 **短暂**错误和成功反馈, **必须**使用 `useNotification` (sonner toast)：

- ✅ `notify.error("操作失败", { action: retryFn, actionLabel: "重试" })`
- ✅ `notify.success("已保存")`
- ✅ `notify.apiError(err)` — 自动从 Error 中提取友好消息
- ✅ `notify.promise(fetchData(), { loading, success, error })` — 自动三态切换

**门禁判定**（门禁：`scripts/check/check-no-native-dialog.ts`）：

- 错误反馈使用统一的 Toast/通知系统（`setErrorMessage` + `<AlertDialog open={!!errorMessage}>` 模式由门禁拦截）
- 多个 `AlertDialog` 堆叠由门禁拦截

**例外**（仍可使用 AlertDialog）：

- ✅ **不可逆的破坏性操作确认**（如"清除所有发布历史"、"删除组织"）
- ✅ **需要用户做选择的场景**（如"替换现有文件？"）

**判断标准**：如果操作是「已发生错误的反馈」或「已完成的成功提示」，**用 Toast**；如果是「即将发生危险操作的确认」或「需要决策」，**用 AlertDialog**。

### 16.3 多个 AlertDialog 不应同时存在

在同一组件树中, **禁止**同时挂载多个 AlertDialog（确认 + 错误 + 警告）。原因：

1. z-index 堆叠混乱
2. ESC 键只能关闭最上层
3. dialog 状态机难以追踪

**反模式**：

```tsx
<AlertDialog open={confirmClearOpen}>...</AlertDialog>  // 确认清除
<AlertDialog open={!!errorMessage}>...</AlertDialog>     // 错误提示
```

> **正确做法**：

```tsx
<AlertDialog open={confirmClearOpen}>...</AlertDialog> // 仅保留确认 dialog
// 错误用 useNotification().notify.apiError(err), 不用 AlertDialog
```

### 16.4 setTimeout 必须有 cleanup 路径

> - **2026-06-12 案例**：`handleVerify` 中有 `dismissTimers.current[version] = setTimeout(...)`, 定时器在组件 unmount 时**不会自动清理**, 8 秒后仍会执行 `setQueryData`, 在 Strict Mode 双调用 / 组件树切换时可能 throw。

**规则**：

1. 如果用 `setTimeout` 修改 React state, 必须在 `useEffect` 的 cleanup 中 `clearTimeout`
2. 或者用 `useEphemeralState` 让状态自动随数据源 prune, 就不需要 `setTimeout` cleanup
3. 永远不要在事件 handler 中创建 setTimeout 引用 ref 然后不清理

**反模式**：

```tsx
const dismissTimers = useRef<Record<string, TimeoutHandle>>({});
const handleClick = () => {
  dismissTimers.current[key] = setTimeout(() => { ... }, 8000);
  // 组件 unmount 时, dismissTimers.current[key] 不会被清理
};
```

**正确做法**（重构成 ephemeral state, 不需要 setTimeout）：

```tsx
// 用 useEphemeralStateSync 自动清理, handleVerify 只需要:
// 1. setQueryData (DB 状态)
// 2. notify 用户结果
// setTimeout 由 useEphemeralStateSync 的 stale 检测代替
```

### 16.5 不可逆操作必须有显式确认（强约束）

> **反向规约**：上述 16.2 说"成功/错误用 Toast", 但**不可逆的破坏性操作**（删除、清空、覆盖、强制重置）**必须**用 `<AlertDialog>` 让用户显式点击"确定"。原因：toast 自动消失, 用户无足够时间思考后果。

```tsx
// ✅ 正确: 不可逆操作用 AlertDialog
<AlertDialog open={confirmClearOpen} onOpenChange={setConfirmClearOpen}>
  <AlertDialogContent>
    <AlertDialogTitle>确认清除所有发布历史？</AlertDialogTitle>
    <AlertDialogDescription>此操作不可撤销...</AlertDialogDescription>
    <AlertDialogFooter>
      <AlertDialogCancel>取消</AlertDialogCancel>
      <AlertDialogAction
        onClick={handleClearHistory}
        className="bg-destructive text-destructive-foreground"
      >
        确定清除
      </AlertDialogAction>
    </AlertDialogFooter>
  </AlertDialogContent>
</AlertDialog>
```

### 16.6 Rules of Hooks 严格检查

> **2026-06-12 案例**：`VersionTimeline` 组件的 `useState` 声明曾被错误地分散在 async function 之后, 重复声明导致 React 报"Rendered more hooks than during the previous render"错误, 整个组件 state 损坏, "清除操作失败"。

**规则**：

1. **所有 hooks 必须在组件顶部一次性按顺序声明**, 不要在 function、early return 之后声明
2. 同一 hook 类型在组件内**只能声明一次**（`useState(false)` 不能出现 2 次）
3. 重复的 `const [x, setX] = useState(false);` 即使在不同行, 也是 bug
4. 在 `tsconfig.json` 启用 `react-hooks/exhaustive-deps` lint 规则

**Lint 检查**（项目 linter = oxlint，配置见 `Gateway/frontend/oxlintrc.json`；下列 react-hooks 规则为本节要求项）：

```json
{
  "rules": {
    "react-hooks/rules-of-hooks": "error",
    "react-hooks/exhaustive-deps": "warn"
  }
}
```
