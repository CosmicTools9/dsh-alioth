# Global Overview 本体规约 — Gateway TopBar WorkspaceDock 全局概览

> **归属**: Gateway 基础设施（`Gateway/backend/src/api/global_overview.rs`）
> **路由前缀**: `/api/global`
> **DB Schema**: `isahl` + `isahl_auth`
> **Alioth 模型版本**: v10.0.0+

## 1. 领域概述

Gateway TopBar 的 badge 计数和 WorkspaceDock 面板数据源。聚合跨模块的审批待办和站内信，供右侧面板使用。

**核心能力**:

- 待审批项聚合（审批工作区 badge 计数 + 面板内容）
- 站内信聚合（消息工作区 badge 计数 + 面板内容）

**访问控制**: 需有效 JWT；经 NgacEnforcer PDP 决策（无 `with_public_paths` 豁免——该方法已不存在，仅 `with_public_noauth_paths` 用于 `/api/auth` 等无 JWT 路径）。

- `GET /api/global/overview` → resource registry 解析为 `global:0`（PEP 注入 `x-visible-ids` 做 RLS 过滤，见 `Framework/backend/ngac-contract/src/resource_registry.rs`）
- `GET/POST /api/approvals/{id}[/approve|/reject]` → map_resource 解析为 `approvals:{id}`（PDP 决策，fail-close）

## 2. 实体定义

### 2.1 zc_id_oper-approve — 审批操作行（本模块唯一审批实体）

> **查询面校正（2026-10-15）**：本模块只查 `zc_id_oper-approve`——`zc_id_operation` 族叶表，**无子表**。
> 原登记在此的 `zc_id_even-approve`（审批事件）及其 20 张 `zc_id_appr-*` 叶属**另一实体族**（叶族以
> `parent-of` 实测归 `zc_id_even-approve`），本模块不读；当时按 `tableoid LIKE '%zc_id_appr%'` 派生
> `dept` 在本表上恒不成立——该字段已随本次收敛删除。

祖先（`schema-info parents-of`）：`zc_ad_object` / `zc_ad_tensor` / `zc_ad_variable` / `zc_id_lifecycle` /
`zc_id_object` / `zc_id_operation` / `zc_id_version`

| 用法   | 列                                                                 | 说明                                                                       |
| ------ | ------------------------------------------------------------------ | -------------------------------------------------------------------------- |
| 投影   | `id` / `notice` / `code` / `created_at`                            | 主键 / 名称→`title` / 编号 / 时间（`TO_CHAR` 格式化）                       |
| 过滤   | `deleted_at` / `fk_operator` / `created_by_id`                     | 软删；`fk_operator = $1` 待我审批、`created_by_id = $1` 我发起的（`isahl_auth.is_admin($1)` 放开全量） |
| 显示解析 | `fk_subject` → `zc_id_subj-employee.notice`；`id` ← `zc_id_deta-opinion.fk_list` | 被审主体名→`applicant`；最新意见 `notice` → `status`（`审批通过`/`审批驳回`/其他） |

### 2.2 zc_id_message — 站内信（父表）

继承链：`zc_ad_tensor` ← `zc_ad_object` ← `zc_id_object` ← `zc_ad_variable` ← `zc_id_lifecycle` ← `zc_id_message`

叶表（9 张）：`zc_id_msgs-system`, `zc_id_msgs-im`, `zc_id_msgs-email`, `zc_id_msgs-review`, `zc_id_msgs-chat_ai`, `zc_id_msgs-comments`, `zc_id_msgs-feedback`, `zc_id_msgs-telephone`, `zc_id_msgs-zchat`

| DB 列             | 类型                             | 映射 DTO 字段                                 | 业务语义                     |
| ----------------- | -------------------------------- | --------------------------------------------- | ---------------------------- |
| `id`              | `bigint PK`                      | `MessageItem.id`                              | 消息 ID                      |
| `notice`          | `text`                           | `MessageItem.title`                           | 消息标题（名称域，单用）     |
| `content`         | `text`                           | `MessageItem.content`                         | 消息正文                     |
| `comments`        | `text`                           | —                                             | 消息备注                     |
| `code`            | `text`                           | —                                             | 消息类型代码                 |
| `created_by_id`   | `bigint`                         | —                                             | 发送人 ID                    |
| `created_at`      | `timestamptz`                    | `MessageItem.time`                            | 发送时间                     |
| `fk_sender-addr`  | `bigint FK → zc_id_contact_infos.id` | —                                             | 发送方联系方式（系统发送时为空） |
| `fk_thread`       | `bigint FK → zc_id_message.id`   | —                                             | 所属会话线程（自引用）       |
| `fk_previous`     | `bigint FK → zc_id_message.id`   | —                                             | 上一条消息（自引用）         |
| `qk_date`         | `bigint FK → zc_id_scal-date.id` | —                                             | 消息日期标量                 |
| `ak_benefit_user` | `bigint[]`                       | —                                             | 受益用户（收件人）           |
| `ak_permit_user`  | `bigint[]`                       | —                                             | 授权用户                     |
| `ak_access_user`  | `bigint[]`                       | —                                             | 可访问用户                   |
| `ak_source`       | `bigint[]`                       | —                                             | 来源实体                     |
| `_f_`             | `text` (auto)                    | —                                             | 六象限 _f_ 码                |
| `_t_`             | `text` (auto)                    | —                                             | 六象限 _t_ 码                |
| `tpl_id`          | `bigint`                         | —                                             | 模板溯源                     |

**消息阅读状态**：送达面 = `ak_benefit_user` 数组 + `created_by_id`；已读面 = 会话关系行
`zc_id_message_rr_contact-info`（`ref_left = 消息`、`ref_right = 用户`）的 `feedback`——`≠ 'read'` 视为未读，
**无会话行按未读**（`$1 IS NULL` 时同样按未读）。发件人取 `created_by_id` → `isahl_auth.auth_users`（回退 `系统`）。

### 2.3 auth_users — 用户（`isahl_auth` schema）

| DB 列          | 类型        | 映射 DTO 字段                              | 业务语义                       |
| -------------- | ----------- | ------------------------------------------ | ------------------------------ |
| `id`           | `bigint PK` | —（JOIN 键：`zc_id_message.created_by_id`） | 用户 ID                        |
| `display_name` | `text`      | `MessageItem.from_user`（首选项）           | 显示名称                       |
| `username`     | `text`      | fallback                                   | 用户名                         |

另：审批项的管理员放开判据 `isahl_auth.is_admin($1)` 亦在本 schema（函数）。

## 3. 关系图

```mermaid
erDiagram
    zc_id_oper-approve ||--o| zc_id_deta-opinion : "最新意见 → status"
    zc_id_oper-approve }o--|| zc_id_subj-employee : "fk_subject → applicant"

    zc_id_message ||--o| zc_id_message : "in thread (fk_thread)"
    zc_id_message ||--o| zc_id_message : "previous (fk_previous)"
    zc_id_message ||--o| auth_users : "created_by_id → from_user"
    zc_id_message ||--o{ zc_id_message_rr_contact-info : "会话行 → unread"
```

## 4. API DTO → DB 映射

### 4.1 GET /global/overview

```
GlobalOverviewResponse
├── success: bool
└── data: GlobalOverviewData
    ├── approvals: Vec<ApprovalItem>
    │   ├── id          ← zc_id_oper-approve.id
    │   ├── title       ← zc_id_oper-approve.notice
    │   ├── applicant   ← zc_id_subj-employee.notice（via fk_subject；缺失回退 notice / '未知用户'）
    │   ├── code        ← zc_id_oper-approve.code
    │   ├── status      ← 最新 zc_id_deta-opinion.notice 翻译（pending/approved/rejected/active）
    │   ├── time        ← TO_CHAR(created_at, 'MM-DD HH24:MI')
    │   ├── mine        ← created_by_id = 当前用户
    │   └── operator_id ← fk_operator（当前处理人）
    │
    ├── messages: Vec<MessageItem>
    │   ├── id         ← zc_id_message.id
    │   ├── from_user  ← auth_users.display_name｜name｜username（via created_by_id；回退 '系统'）
    │   ├── title      ← zc_id_message.notice
    │   ├── content    ← zc_id_message.comments
    │   ├── time       ← created_at::text
    │   ├── unread     ← zc_id_message_rr_contact-info.feedback ≠ 'read'（无会话行按未读）
    │   └── msg_type   ← 叶表名派生（'system'｜去除 `zc_id_msgs-` 前缀的叶名）
    │
    └── counts: { pending_total, unread_total }   ← 与列表同口径的精确 COUNT（不受 LIMIT 20 截断）
```

### 4.2 DTO 字段映射详情

| DTO 字段                 | 来源                                  | SQL 表达式                                                                     | 说明                                        |
| ------------------------ | ------------------------------------- | ------------------------------------------------------------------------------ | ------------------------------------------- |
| `ApprovalItem.id`        | `zc_id_oper-approve.id`               | `i.id`                                                                         | 审批实例主键                                |
| `ApprovalItem.title`     | `notice`                              | `COALESCE(i.notice, '未命名审批')`                                             | 审批名称                                    |
| `ApprovalItem.applicant` | `zc_id_subj-employee`（via `fk_subject`） | `COALESCE(e.notice, i.notice, '未知用户')`                                 | 被审主体名称（缺失回退审批自身 notice）     |
| `ApprovalItem.code`      | `code`                                | `COALESCE(i.code, '')`                                                         | 审批编号                                    |
| `ApprovalItem.status`    | `zc_id_deta-opinion`                  | `CASE act.notice WHEN '审批通过'→approved / '审批驳回'→rejected / NULL→pending ELSE 'active' END` | 取最新一条意见（`created_at DESC LIMIT 1`） |
| `ApprovalItem.time`      | `created_at`                          | `TO_CHAR(i.created_at, 'MM-DD HH24:MI')`                                       | 格式化时间                                  |
| `ApprovalItem.mine`      | `created_by_id`                       | `COALESCE(i.created_by_id = $1, false)`                                        | 「我发起的」标记                            |
| `ApprovalItem.operator_id` | `fk_operator`                       | `i.fk_operator`                                                                | 当前处理人                                  |
| `MessageItem.id`         | `zc_id_message.id`                    | `m.id`                                                                         | 消息主键                                    |
| `MessageItem.from_user`  | `auth_users`（via `created_by_id`）    | `COALESCE(s.display_name, s.username, '系统')`                                 | 发送方；`notice` 只归名称域，不再复用       |
| `MessageItem.title`      | `notice`                              | `COALESCE(m.notice, '无标题')`                                                 | 消息标题                                    |
| `MessageItem.content`    | `comments`                            | `COALESCE(m.comments, '')`                                                     | 正文内容                                    |
| `MessageItem.time`       | `created_at`                          | `m.created_at::text`                                                           | 发送时间                                    |
| `MessageItem.unread`     | `zc_id_message_rr_contact-info`       | `CASE WHEN $1 IS NULL THEN true ELSE COALESCE(ci.feedback::text <> 'read', true) END` | 无会话行按未读                         |
| `MessageItem.msg_type`   | 叶表名                                | `CASE WHEN tableoid = 'isahl.zc_id_message' THEN 'system' ELSE replace(relname, 'zc_id_msgs-', '') END` | 消息类型 token（前端映射到展示类型） |

## 6. 核心查询模式（实现态）

### 6.1 待审批项

过滤口径 = `deleted_at IS NULL AND (fk_operator = $1 OR created_by_id = $1 OR isahl_auth.is_admin($1))`；
RLS 档（PEP 注入可见 ID 集）另叠 `AND i.id = ANY($2)`。`counts.pending_total` 用同口径 `COUNT`，
并排除已落「审批通过 / 审批驳回」意见的行。

```sql
SELECT i.id,
       COALESCE(i.notice, '未命名审批') AS title,
       COALESCE(e.notice, i.notice, '未知用户') AS applicant,
       COALESCE(i.code, '') AS code,
       CASE
           WHEN act.notice IS NULL THEN 'pending'
           WHEN act.notice = '审批通过' THEN 'approved'
           WHEN act.notice = '审批驳回' THEN 'rejected'
           ELSE 'active'
       END AS status,
       TO_CHAR(i.created_at, 'MM-DD HH24:MI') AS time,
       COALESCE(i.created_by_id = $1, false) AS mine,
       i.fk_operator AS operator_id
FROM isahl."zc_id_oper-approve" i
LEFT JOIN LATERAL (
    SELECT o.notice FROM isahl."zc_id_deta-opinion" o
    WHERE o.fk_list = i.id AND o.deleted_at IS NULL
    ORDER BY o.created_at DESC LIMIT 1
) act ON true
LEFT JOIN isahl."zc_id_subj-employee" e ON e.id = i.fk_subject
WHERE i.deleted_at IS NULL
  AND (i.fk_operator = $1 OR i.created_by_id = $1 OR isahl_auth.is_admin($1))
ORDER BY time DESC
LIMIT 20
```

### 6.2 站内信

```sql
SELECT m.id,
       COALESCE(s.display_name, s.username, '系统') AS from_user,
       COALESCE(m.notice, '无标题') AS title,
       COALESCE(m.comments, '') AS content,
       COALESCE(m.created_at::text, '') AS time,
       CASE
           WHEN $1 IS NULL THEN true
           ELSE COALESCE(ci.feedback::text <> 'read', true)
       END AS unread,
       CASE
           WHEN m.tableoid = 'isahl.zc_id_message'::regclass THEN 'system'
           ELSE replace((SELECT relname FROM pg_class WHERE oid = m.tableoid), 'zc_id_msgs-', '')
       END AS msg_type
FROM isahl.zc_id_message m
LEFT JOIN isahl."zc_id_message_rr_contact-info" ci
    ON ci.ref_left = m.id AND ci.ref_right = $1 AND ci.deleted_at IS NULL
LEFT JOIN isahl_auth.auth_users s ON s.id = m.created_by_id
WHERE m.deleted_at IS NULL
  AND (m.created_by_id = $1 OR $1 = ANY(m.ak_benefit_user) OR $1 IS NULL)
ORDER BY m.created_at DESC
LIMIT 20
```

## 7. 与 TopBar Trigger 的映射关系

```
TopBar Trigger → 端点 → 实体 → DTO
─────────────────────────────────────
approval       → GET /global/overview → zc_id_oper-approve → ApprovalItem[]
inbox          → GET /global/overview → zc_id_message       → MessageItem[]
schedule       → GET /schedule/overview → zc_id_plan/zc_id_event → ScheduleOverviewResponse
```
