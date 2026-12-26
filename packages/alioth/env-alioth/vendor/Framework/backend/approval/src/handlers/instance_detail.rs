//! 审批实例详情上下文 — `GET /approval-instances/{id}/detail`
//!
//! 「先看清、再动作」：一次读取返回四段上下文，供审批详情弹窗渲染：
//! 1. `instance` — 当前节点实例概要（节点名/状态/处理人/申请人/到达时间/发起摘要）；
//! 2. `object`   — 审批业务对象（实例→实体桥解析表名 + 行 id + 关键字段，值统一字符串化）；
//! 3. `flow`     — 流程图（发布快照优先，回退 `process.meta`）与节点状态（done/current/rejected/pending）；
//! 4. `history`  — `fk_previous` 链（根→当前）逐节点状态 + 各节点意见行。
//!
//! 只读端点；权限复用 `approval_instances` 行级/集合级 `read`（与 timeline 同源）。
//! 无 DDL：全部读既有表/桥（`zc_id_oper-approve`、`zc_id_operation_rr_event|task`、
//! `zc_id_lifecycle`（tableoid 解析）、`zc_id_process_rr_operation`、`zc_id_deta-opinion`）。

use actix_web::{web, HttpRequest, HttpResponse};
use chrono::{DateTime, Utc};
use common::error::AliothError as ApiError;
use common::permissions::require_row_or_collection_access;
use common::sql_dispatch::{DynamicSql, Ident, SqlPart};
use common::ApiResponse;
use serde::Serialize;
use sqlx::PgPool;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceInfo {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub node_name: String,
    pub code: Option<String>,
    pub status: Option<String>,
    pub operator: Option<String>,
    pub applicant: Option<String>,
    pub arrived_at: DateTime<Utc>,
    pub comments: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FieldInfo {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Serialize)]
pub struct ObjectInfo {
    pub table: String,
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub fields: Vec<FieldInfo>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowNodeInfo {
    pub id: String,
    pub label: String,
    #[serde(rename = "type")]
    pub node_type: Option<String>,
    /// done | current | rejected | pending
    pub status: String,
}

#[derive(Debug, Serialize)]
pub struct FlowInfo {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: String,
    pub nodes: Vec<FlowNodeInfo>,
    #[serde(rename = "currentNodeId")]
    pub current_node_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpinionInfo {
    pub biller: Option<String>,
    pub notice: Option<String>,
    pub opinion: Option<String>,
    pub time: Option<String>,
    /// 意见附件（opinion-attachments；join zc_id_file-document 投影；空数组=无附件）
    #[serde(default)]
    pub attachments: Vec<AttachmentInfo>,
}

/// 附件元数据（文件体经 Gateway 既有 `GET /api/files/{id}` 下载——本面只投影元数据）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentInfo {
    #[serde(with = "common::serde_zuid")]
    pub file_id: i64,
    pub name: Option<String>,
    pub size: Option<i64>,
    pub created_at: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryNodeInfo {
    #[serde(with = "common::serde_zuid")]
    pub instance_id: i64,
    pub node_id: Option<String>,
    pub node_label: String,
    pub operator: Option<String>,
    pub status: Option<String>,
    pub time: Option<String>,
    pub opinions: Vec<OpinionInfo>,
}

#[derive(Debug, Serialize)]
pub struct InstanceDetailResponse {
    pub instance: InstanceInfo,
    pub object: Option<ObjectInfo>,
    pub flow: Option<FlowInfo>,
    pub history: Vec<HistoryNodeInfo>,
    /// 当前节点视图配置投影（发布快照解析）；无视图引用时不出现（前端保持既有字段平表）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub render: Option<serde_json::Value>,
}

#[derive(sqlx::FromRow)]
struct InstanceRow {
    id: i64,
    notice: String,
    code: Option<String>,
    comments: Option<String>,
    created_at: DateTime<Utc>,
    status: Option<String>,
    operator_name: Option<String>,
    applicant_name: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ChainRow {
    id: i64,
    notice: String,
    created_at: DateTime<Utc>,
    status: Option<String>,
    operator_name: Option<String>,
    node_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct OpinionRow {
    notice: Option<String>,
    opinion: Option<String>,
    created_at: DateTime<Utc>,
    biller: Option<String>,
    ak_attachment: Option<Vec<i64>>,
}

const MAX_FIELDS: usize = 16;
const MAX_VALUE_CHARS: usize = 300;

/// 动态表名白名单（表名来自 `pg_class.relname`，仍做防御性校验后再插入 SQL）。
fn table_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn value_to_string(v: &serde_json::Value) -> Option<String> {
    let s = match v {
        serde_json::Value::Null => return None,
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        other => other.to_string(),
    };
    let trimmed: String = s.chars().take(MAX_VALUE_CHARS).collect();
    Some(trimmed)
}

/// 关键字段筛选：丢弃内部审计/权限/投影列，名称优先、其余按字典序，截断到 `MAX_FIELDS`。
fn pick_fields(obj: &serde_json::Map<String, serde_json::Value>) -> Vec<FieldInfo> {
    const PRIORITY: &[&str] = &[
        "notice",
        "name",
        "title",
        "code",
        "status",
        "comments",
        "description",
        "created_at",
        "updated_at",
    ];
    let mut picked: Vec<(usize, String, String)> = Vec::new();
    for (k, v) in obj {
        if k.starts_with("ak_")
            || k.starts_with("dk_")
            || k == "projection"
            || k == "meta"
            || k == "timeline"
            || k == "o_number"
            || k == "paths"
        {
            continue;
        }
        if let Some(val) = value_to_string(v) {
            let rank = PRIORITY
                .iter()
                .position(|p| *p == k.as_str())
                .unwrap_or(PRIORITY.len() + 1);
            picked.push((rank, k.clone(), val));
        }
    }
    picked.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    picked
        .into_iter()
        .take(MAX_FIELDS)
        .map(|(_, key, value)| FieldInfo { key, value })
        .collect()
}

/// 节点状态派生：历史终态 → done/rejected；当前节点（非终态）→ current；其余 pending。
fn derive_node_status(
    node_id: &str,
    current_node: Option<&str>,
    current_status: Option<&str>,
    history_status: Option<&str>,
) -> String {
    if let Some(s) = history_status {
        match s {
            "approved" | "completed" => return "done".into(),
            "rejected" | "cancelled" | "withdrawn" => return "rejected".into(),
            _ => {}
        }
    }
    if Some(node_id) == current_node {
        return match current_status {
            Some("approved") | Some("completed") => "done".into(),
            Some("rejected") | Some("cancelled") | Some("withdrawn") => "rejected".into(),
            _ => "current".into(),
        };
    }
    "pending".into()
}

/// 实例所属流程 id：节点载体事件 → 操作 → 归属桥流程。
async fn resolve_flow_id(pool: &PgPool, instance_id: i64) -> Option<i64> {
    // 0) 节点模板直连：实例行 `tpl_id` 即流程节点操作行（`process_rr_operation.ref_right`）
    let via_tpl = sqlx::query_scalar::<_, i64>(
        "SELECT rro.ref_left FROM isahl.zc_id_process_rr_operation rro JOIN isahl.\"zc_id_oper-approve\" o ON o.tpl_id = rro.ref_right WHERE o.id = $1 AND rro.deleted_at IS NULL ORDER BY rro.id LIMIT 1",
    )
    .bind(instance_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if via_tpl.is_some() {
        return via_tpl;
    }
    // 1) 载体桥路径：实例 → 载体事件 → (操作↔载体桥) 操作模板 → 流程
    let via_carrier = sqlx::query_scalar::<_, i64>(
        r#"SELECT rro.ref_left
           FROM isahl.zc_id_operation_rr_event oe
           JOIN isahl.zc_id_process_rr_operation rro
             ON rro.ref_right = oe.ref_left AND rro.deleted_at IS NULL
           WHERE oe.deleted_at IS NULL
             AND oe.ref_right = (SELECT oe2.ref_right
                                 FROM isahl.zc_id_operation_rr_event oe2
                                 WHERE oe2.ref_left = $1 AND oe2.deleted_at IS NULL
                                 ORDER BY oe2.created_at LIMIT 1)
           LIMIT 1"#,
    )
    .bind(instance_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if via_carrier.is_some() {
        return via_carrier;
    }
    // 2) 直连路径：CM 等设计态流程把实例行直接挂到 `process_rr_operation`（ref_right=实例 id）
    let chain_ids: Vec<i64> = sqlx::query_scalar(
        r#"WITH RECURSIVE chain AS (
               SELECT i.id, i.fk_previous FROM isahl."zc_id_oper-approve" i
               WHERE i.id = $1 AND i.deleted_at IS NULL
               UNION ALL
               SELECT i.id, i.fk_previous FROM isahl."zc_id_oper-approve" i
               JOIN chain c ON i.id = c.fk_previous
               WHERE i.deleted_at IS NULL
           )
           SELECT id FROM chain"#,
    )
    .bind(instance_id)
    .fetch_all(pool)
    .await
    .ok()?;
    if chain_ids.is_empty() {
        return None;
    }
    sqlx::query_scalar::<_, i64>(
        "SELECT ref_left FROM isahl.zc_id_process_rr_operation WHERE ref_right = ANY($1) AND deleted_at IS NULL ORDER BY id LIMIT 1",
    )
    .bind(&chain_ids)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// 图文档：发布快照优先（与 `advance::flow_graph` 同源两级读取），回退 `process.meta`。
async fn resolve_graph(pool: &PgPool, flow_id: i64) -> Option<serde_json::Value> {
    let published: Option<serde_json::Value> = sqlx::query_scalar(
        r#"SELECT ea.timeline->'graph' FROM isahl."zc_id_even-approve" ea
           JOIN isahl.zc_id_process_rr_operation rro
             ON rro.ref_left = $1 AND rro.code = ea.code AND rro.deleted_at IS NULL
            AND rro.created_at = ea.created_at
          WHERE ea.deleted_at IS NULL AND ea.timeline ? 'graph'
          ORDER BY ea.id LIMIT 1"#,
    )
    .bind(flow_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if published.is_some() {
        return published;
    }
    sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT meta FROM isahl.zc_id_process WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(flow_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten()
}

/// 实体解析：实例 `rr_task`（task 域）/`rr_event`（event/approve 域）桥 → `zc_id_lifecycle`
/// 的实际叶表（tableoid）+ 业务实例行（`_t_='实例'`）。
async fn resolve_object(pool: &PgPool, instance_id: i64) -> Option<ObjectInfo> {
    // 实例链（当前 → 根）：业务实体桥通常挂在链根首实例上；叶子节点只桥到节点载体模板。
    let chain_ids: Vec<i64> = sqlx::query_scalar(
        r#"WITH RECURSIVE chain AS (
               SELECT i.id, i.fk_previous FROM isahl."zc_id_oper-approve" i
               WHERE i.id = $1 AND i.deleted_at IS NULL
               UNION ALL
               SELECT i.id, i.fk_previous FROM isahl."zc_id_oper-approve" i
               JOIN chain c ON i.id = c.fk_previous
               WHERE i.deleted_at IS NULL
           )
           SELECT id FROM chain"#,
    )
    .bind(instance_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let mut candidates: Vec<i64> = Vec::new();
    if !chain_ids.is_empty() {
        if let Ok(rows) = sqlx::query_scalar::<_, i64>(
            "SELECT ref_right FROM isahl.zc_id_operation_rr_task WHERE ref_left = ANY($1) AND deleted_at IS NULL ORDER BY id",
        )
        .bind(&chain_ids)
        .fetch_all(pool)
        .await
        {
            candidates.extend(rows);
        }
        if let Ok(rows) = sqlx::query_scalar::<_, i64>(
            "SELECT ref_right FROM isahl.zc_id_operation_rr_event WHERE ref_left = ANY($1) AND deleted_at IS NULL ORDER BY created_at",
        )
        .bind(&chain_ids)
        .fetch_all(pool)
        .await
        {
            candidates.extend(rows);
        }
    }

    for id in candidates {
        let resolved: Option<(String, Option<String>)> = sqlx::query_as(
            r#"SELECT c.relname, e._t_
               FROM isahl.zc_id_lifecycle e
               JOIN pg_class c ON c.oid = e.tableoid
               WHERE e.id = $1"#,
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        let Some((table, class)) = resolved else {
            continue;
        };
        if class.as_deref() != Some("实例") || !table_name_ok(&table) {
            continue;
        }
        // 排除审批自身行与节点载体/模板族（实例桥同时挂着载体桥与业务实体桥）
        if table.starts_with("zc_id_oper-")
            || table == "zc_id_process"
            || table == "zc_id_appr-process"
            || table == "zc_id_even-approve"
        {
            continue;
        }
        // 运行期表名经受控动态通道（Ident 校验 + 设施统一引号/逃逸）
        let sql = DynamicSql::build(
            "SELECT to_jsonb(t) FROM isahl.{} t WHERE t.id = $1",
            &[SqlPart::Ident(Ident::parse(&table).ok()?)],
        )
        .ok()?;
        let row: Option<serde_json::Value> = sqlx::query_scalar(sql.sql_safe())
            .bind(id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
        if let Some(serde_json::Value::Object(obj)) = row {
            let fields = pick_fields(&obj);
            if !fields.is_empty() {
                return Some(ObjectInfo { table, id, fields });
            }
        }
    }
    None
}

async fn load_instance(pool: &PgPool, id: i64) -> Result<Option<InstanceRow>, ApiError> {
    sqlx::query_as::<_, InstanceRow>(
        r#"SELECT i.id, i.notice, i.code, i.comments, i.created_at,
                  (SELECT s.code FROM isahl."zc_id_lifecycle_r_primary-status" ls
                    JOIN isahl."zc_id_stus-approve" s ON s.id = ls.ref_right
                   WHERE ls.ref_left = i.id AND ls.deleted_at IS NULL
                   ORDER BY ls.id DESC LIMIT 1) AS status,
                  COALESCE(emp.notice, ou.username) AS operator_name,
                  COALESCE(aemp.notice, au.username) AS applicant_name
           FROM isahl."zc_id_oper-approve" i
           LEFT JOIN isahl_auth.auth_users ou ON ou.id = i.fk_operator
           LEFT JOIN isahl."zc_id_subj-employee" emp
             ON emp.fk_user = i.fk_operator AND emp.deleted_at IS NULL
           LEFT JOIN isahl_auth.auth_users au ON au.id = i.fk_subject
           LEFT JOIN isahl."zc_id_subj-employee" aemp
             ON aemp.fk_user = i.fk_subject AND aemp.deleted_at IS NULL
           WHERE i.id = $1 AND i.deleted_at IS NULL"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Internal(format!("load instance failed: {e}")))
}

/// 附件元数据投影（opinion-attachments）：file id 数组 → join `zc_id_file-document`
/// 取 name/size/createdAt（同 driver_directory 投影形态；soft-delete 过滤）。
/// 空数组直接短路（避免逐意见行多余查询）。
pub(crate) async fn load_attachments(pool: &PgPool, file_ids: &[i64]) -> Vec<AttachmentInfo> {
    if file_ids.is_empty() {
        return Vec::new();
    }
    // 同步内小查询（每意见行一次，数组非空才发）；失败降级空列表（投影面非契约面）
    sqlx::query_as::<_, (i64, Option<String>, Option<i64>, Option<DateTime<Utc>>)>(
        r#"SELECT f.id, f.notice, f.qk_size, f.created_at
           FROM isahl."zc_id_file-document" f
           WHERE f.id = ANY($1) AND f.deleted_at IS NULL"#,
    )
    .bind(file_ids)
    .fetch_all(pool)
    .await
    .map(|rows| {
        rows.into_iter()
            .map(|(id, name, size, created_at)| AttachmentInfo {
                file_id: id,
                name,
                size,
                created_at: created_at.map(|c| c.to_rfc3339()),
            })
            .collect()
    })
    .unwrap_or_default()
}

/// 节点意见行查询（编译期字面量——raw-sql-escape 判据：无运行期拼装）
const NODE_OPINIONS_SQL: &str = r#"SELECT d.notice, d.opinion, d.created_at,
          COALESCE(emp.notice, u.username) AS biller,
          d.ak_attachment
   FROM isahl."zc_id_deta-opinion" d
   LEFT JOIN isahl_auth.auth_users u ON u.id = d.fk_biller
   LEFT JOIN isahl."zc_id_subj-employee" emp
     ON emp.fk_user = d.fk_biller AND emp.deleted_at IS NULL
   WHERE d.fk_list = $1 AND d.deleted_at IS NULL
   ORDER BY d.created_at ASC, d.id ASC"#;

async fn load_history(
    pool: &PgPool,
    instance_id: i64,
    flow_id: Option<i64>,
) -> Result<Vec<HistoryNodeInfo>, ApiError> {
    let rows = sqlx::query_as::<_, ChainRow>(
        r#"WITH RECURSIVE chain AS (
               SELECT i.id, i.fk_previous, i.notice, i.tpl_id, i.created_at, 0 AS depth
               FROM isahl."zc_id_oper-approve" i
               WHERE i.id = $1 AND i.deleted_at IS NULL
               UNION ALL
               SELECT i.id, i.fk_previous, i.notice, i.tpl_id, i.created_at, c.depth + 1
               FROM isahl."zc_id_oper-approve" i
               JOIN chain c ON i.id = c.fk_previous
               WHERE i.deleted_at IS NULL AND c.depth < 50
           )
           SELECT c.id, c.notice, c.created_at,
                  (SELECT s.code FROM isahl."zc_id_lifecycle_r_primary-status" ls
                    JOIN isahl."zc_id_stus-approve" s ON s.id = ls.ref_right
                   WHERE ls.ref_left = c.id AND ls.deleted_at IS NULL
                   ORDER BY ls.id DESC LIMIT 1) AS status,
                  COALESCE(emp.notice, u.username) AS operator_name,
                  (SELECT rro.code FROM isahl."zc_id_process_rr_operation" rro
                    WHERE rro.ref_right = c.tpl_id AND rro.deleted_at IS NULL
                      AND ($2::bigint IS NULL OR rro.ref_left = $2)
                    ORDER BY rro.id LIMIT 1) AS node_id
           FROM chain c
           LEFT JOIN isahl."zc_id_oper-approve" i ON i.id = c.id
           LEFT JOIN isahl_auth.auth_users u ON u.id = i.fk_operator
           LEFT JOIN isahl."zc_id_subj-employee" emp
             ON emp.fk_user = i.fk_operator AND emp.deleted_at IS NULL
           ORDER BY c.created_at ASC, c.id ASC"#,
    )
    .bind(instance_id)
    .bind(flow_id)
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::Internal(format!("load history failed: {e}")))?;

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let opinion_rows = sqlx::query_as::<_, OpinionRow>(NODE_OPINIONS_SQL)
            .bind(r.id)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::Internal(format!("load opinions failed: {e}")))?;
        let mut mapped = Vec::with_capacity(opinion_rows.len());
        for o in opinion_rows {
            let attachments =
                load_attachments(pool, o.ak_attachment.as_deref().unwrap_or(&[])).await;
            mapped.push(OpinionInfo {
                biller: o.biller,
                notice: o.notice,
                opinion: o.opinion,
                time: Some(o.created_at.to_rfc3339()),
                attachments,
            });
        }
        let opinions = mapped;
        out.push(HistoryNodeInfo {
            instance_id: r.id,
            node_id: r.node_id,
            node_label: r.notice,
            operator: r.operator_name,
            status: r.status,
            time: Some(r.created_at.to_rfc3339()),
            opinions,
        });
    }
    Ok(out)
}

fn build_flow(
    flow_id: i64,
    flow_row: Option<(Option<String>, String)>,
    graph: Option<serde_json::Value>,
    history: &[HistoryNodeInfo],
    current_node: Option<&str>,
    current_status: Option<&str>,
) -> FlowInfo {
    let history_status: std::collections::HashMap<&str, &str> = history
        .iter()
        .filter_map(|h| {
            h.node_id
                .as_deref()
                .map(|id| (id, h.status.as_deref().unwrap_or("")))
        })
        .collect();
    let nodes_json = graph
        .as_ref()
        .and_then(|g| g.get("nodes"))
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default();
    let mut nodes = Vec::new();
    for n in nodes_json {
        let id = n
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let label = n
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or(&id)
            .to_string();
        let node_type = n.get("type").and_then(|v| v.as_str()).map(str::to_string);
        let status = derive_node_status(
            &id,
            current_node,
            current_status,
            history_status.get(id.as_str()).copied(),
        );
        nodes.push(FlowNodeInfo {
            id,
            label,
            node_type,
            status,
        });
    }
    let (code, name) = flow_row.unwrap_or((None, String::from("流程")));
    FlowInfo {
        id: flow_id,
        code,
        name,
        nodes,
        current_node_id: current_node.map(str::to_string),
    }
}

/// 当前节点的视图配置投影：图快照优先（与 `resolve_graph` 同源两级读取）。
///
/// 节点定位顺序 = 字面 `id` 命中 → 下标（发布时无 `id` 节点以 index 作键）。
fn resolve_render(
    graph: &Option<serde_json::Value>,
    current_node: Option<&str>,
) -> Option<serde_json::Value> {
    let graph = graph.as_ref()?;
    let node_id = current_node?;
    let nodes = graph.get("nodes")?.as_array()?;
    let node = nodes
        .iter()
        .find(|node| node.get("id").and_then(|value| value.as_str()) == Some(node_id))
        .or_else(|| {
            node_id
                .parse::<usize>()
                .ok()
                .and_then(|index| nodes.get(index))
        })?;
    crate::view_config::render_for_node(graph, node)
}

/// GET /api/service/commitment/approval-instances/{id}/detail
pub async fn get_instance_detail(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<HttpResponse, ApiError> {
    let user_id = common::context::require_auth(&req)?;
    let id = path.into_inner();
    require_row_or_collection_access(pool.get_ref(), user_id, "approval_instances", id, "read")
        .await?;

    let row = load_instance(pool.get_ref(), id)
        .await?
        .ok_or_else(|| ApiError::NotFound("ApprovalInstance".into()))?;

    let flow_id = resolve_flow_id(pool.get_ref(), id).await;
    let flow_row: Option<(Option<String>, String)> = match flow_id {
        Some(fid) => sqlx::query_as(
            "SELECT code, notice FROM isahl.zc_id_process WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(fid)
        .fetch_optional(pool.get_ref())
        .await
        .ok()
        .flatten(),
        None => None,
    };
    let graph = match flow_id {
        Some(fid) => resolve_graph(pool.get_ref(), fid).await,
        None => None,
    };
    let history = load_history(pool.get_ref(), id, flow_id).await?;
    let current_node = history
        .iter()
        .find(|h| h.instance_id == id)
        .and_then(|h| h.node_id.clone());
    let current_status = row.status.clone();
    let render = resolve_render(&graph, current_node.as_deref());
    let flow = flow_id.map(|fid| {
        build_flow(
            fid,
            flow_row,
            graph,
            &history,
            current_node.as_deref(),
            current_status.as_deref(),
        )
    });

    let object = resolve_object(pool.get_ref(), id).await;

    Ok(
        HttpResponse::Ok().json(ApiResponse::success(InstanceDetailResponse {
            instance: InstanceInfo {
                id: row.id,
                node_name: row.notice,
                code: row.code,
                status: row.status,
                operator: row.operator_name,
                applicant: row.applicant_name,
                arrived_at: row.created_at,
                comments: row.comments,
            },
            object,
            flow,
            history,
            render,
        })),
    )
}

pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.route(
        "/approval-instances/{id}/detail",
        web::get().to(get_instance_detail),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_name_whitelist() {
        assert!(table_name_ok("zc_id_project"));
        assert!(table_name_ok("zc_id_even-issue"));
        assert!(!table_name_ok("zc_id_project; DROP TABLE x"));
        assert!(!table_name_ok(""));
    }

    #[test]
    fn fields_filter_and_order() {
        let obj = serde_json::json!({
            "id": 123,
            "notice": "立项",
            "code": "E2E-1",
            "ak_permit_user": [1,2],
            "dk_scene": 9,
            "meta": {"x": 1},
            "comments": "摘要",
            "created_at": "2026-10-29T00:00:00Z",
            "zzz": true
        });
        let map = obj.as_object().unwrap();
        let fields = pick_fields(map);
        let keys: Vec<&str> = fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(&keys[..4], &["notice", "code", "comments", "created_at"]);
        assert!(!keys.contains(&"ak_permit_user"));
        assert!(!keys.contains(&"dk_scene"));
        assert!(!keys.contains(&"meta"));
    }

    #[test]
    fn node_status_derivation() {
        assert_eq!(
            derive_node_status("n1", Some("n2"), Some("pending"), Some("approved")),
            "done"
        );
        assert_eq!(
            derive_node_status("n2", Some("n2"), Some("pending"), None),
            "current"
        );
        assert_eq!(
            derive_node_status("n2", Some("n2"), Some("approved"), None),
            "done"
        );
        assert_eq!(
            derive_node_status("n3", Some("n2"), Some("pending"), None),
            "pending"
        );
        assert_eq!(
            derive_node_status("n1", Some("n2"), Some("pending"), Some("rejected")),
            "rejected"
        );
    }
}
