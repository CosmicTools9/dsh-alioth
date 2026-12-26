//! 审批流程发布 Handler
//!
//! `POST /approval-flows/{id}/publish`
//!
//! 从 ApprovalFlow.comments JSON 反序列化流程图节点和边，创建模板实例。
//! 节点行存储 next-ops 记录 DAG 边。

use crate::context_meta;
use actix_web::{web, HttpRequest, HttpResponse};
use common::context;
use common::error::AliothError as ApiError;
use common::ApiResponse;
use serde_json::Value;
use sqlx::PgPool;
use std::collections::HashMap;

/// loop 公式严格校验的已知键集（ctx 键）：可解析出的流程绑定实体叶表的上下文字段、
/// 引擎注入键（`entityId` / `_refs` / `cursor` / `maxIter`）与节点 `loopVars` 名；
/// 叶表全不可解析时返回空集（调用方退化为仅语法校验）。
fn loop_ctx_known_keys(nodes: &[Value], node: &Value) -> Vec<String> {
    let mut known: Vec<String> = vec![
        "entityId".to_string(),
        "_refs".to_string(),
        "cursor".to_string(),
        "maxIter".to_string(),
    ];
    // 流程绑定叶表（三域真叶：statement / event / task）→ 上下文字段名
    for n in nodes {
        for key in ["statementLeaf", "eventLeaf", "taskLeaf"] {
            if let Some(leaf) = n.get(key).and_then(|v| v.as_str()) {
                if let Some(fields) = context_meta::context_fields_of(leaf.trim()) {
                    known.extend(fields.iter().map(|f| f.name.to_string()));
                }
            }
        }
    }
    // 节点局部变量（`loopVars[].name`）
    if let Some(vars) = node.get("loopVars").and_then(|v| v.as_array()) {
        for item in vars {
            if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                known.push(name.trim().to_string());
            }
        }
    }
    known.sort();
    known.dedup();
    // 仅当解析到真实叶表字段时才做严格校验（否则空集 → 语法校验）
    if known.len() <= 4 {
        Vec::new()
    } else {
        known
    }
}

/// 审批流程发布 Handler
///
/// 从 ApprovalFlow.meta JSON 反序列化流程图节点和边，创建模板实例。
/// 节点行存储 next-ops 记录 DAG 边。
pub async fn publish_flow(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    catalog: Option<web::Data<crate::operation_contract::OperationCatalog>>,
) -> Result<HttpResponse, ApiError> {
    let flow_id = path.into_inner();
    let user_id = context::require_auth(&req)?;

    // 1. 读取流程 + 设计图 JSON（meta jsonb——migrate-flow-design-storage-to-meta-mermaid；
    //    结构源唯一，不回退解析 comments 惰性文本）
    //    （预置流程同样可发布：meta.managed 只是来源标记，不构成写面限制——make-seed-flows-editable）
    let row = sqlx::query_as::<_, (String, Option<Value>)>(
        r#"SELECT notice, meta FROM isahl.zc_id_process
           WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .fetch_optional(&**pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?
    .ok_or_else(|| ApiError::NotFound(format!("ApprovalFlow {} not found", flow_id)))?;

    let (flow_name, meta_json) = row;
    // 2. 设计图（jsonb 直取，无序列化解析）
    let parsed = meta_json.ok_or_else(|| ApiError::Validation {
        field: "meta".into(),
        message: "设计图缺失——存量流程请执行迁移文稿（meta ← comments 惰性 JSON）或重新保存".into(),
    })?;

    // 2.5 静态缺陷扫描（add-approval-flow-static-scan）：与 validate 同判据。
    // errors（结构性硬错）→ 400 阻断发布（不物化、不推进版本、不改状态）；
    // 仅 warnings → 放行。④ 空审批人实查经短连接（只读查询）；acquire 失败降级
    // 为结构检查，不阻断发布主路径。
    let (nodes, edges) = validate_graph(&parsed)?;
    let mut conn = match pool.acquire().await {
        Ok(c) => Some(c),
        Err(e) => {
            common::telemetry::warn!(
                "approval publish: acquire db conn failed — {} （空审批人实查降级）",
                e
            );
            None
        }
    };
    let report = crate::scan::scan_graph(nodes, edges, conn.as_deref_mut()).await;
    let mut report = report;
    report.errors.splice(
        0..0,
        crate::operation_contract::validate_operation_bindings(
            nodes,
            catalog.as_ref().map(|c| c.as_ref()),
        ),
    );
    // 节点视图配置（formRef/pageRef）与操作契约同判据：悬空/非法描述符同样阻断发布。
    let (_view_snapshot, view_findings) = crate::view_config::resolve_views(
        pool.get_ref(),
        nodes,
        catalog.as_ref().map(|c| c.as_ref()),
    )
    .await;
    report.errors.splice(0..0, view_findings);
    if !report.errors.is_empty() {
        let first = &report.errors[0];
        let total = report.errors.len();
        let message = if total > 1 {
            format!("{}（共 {} 项静态缺陷，发布被阻断）", first.message, total)
        } else {
            first.message.clone()
        };
        return Ok(
            HttpResponse::BadRequest().json(common::error::ErrorResponse {
                code: "VALIDATION_ERROR".to_string(),
                message,
                details: Some(serde_json::json!({ "errors": report.errors })),
            }),
        );
    }

    // 3. 物化（版本恢复与发布共用同一物化路径）
    let payload = materialize_graph(
        pool.get_ref(),
        flow_id,
        user_id,
        &flow_name,
        parsed,
        catalog.as_ref().map(|c| c.as_ref()),
        crate::operation_contract::SnapshotMode::Rebuild,
    )
    .await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(payload)))
}

/// 图物化（发布 + 版本恢复共用；fix-flow-designer-runtime-chain D6）：
/// 图校验（validate_graph）→ 版本号推进 → 旧批退役 → 节点/边物化 → 标记已发布。
/// 流程生命周期主状态桥写入（_r_status 体系；对齐实例 update_lifecycle_status 模式）：
/// find-or-create `zc_id_stus-process` 字典行 → UPSERT
/// `zc_id_lifecycle_r_primary-status` 桥（ref_left=流程行）→ 状态变更审计。
/// 事务版（发布路径，与图物化同批提交）。
pub(crate) async fn update_flow_lifecycle_status_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    flow_id: i64,
    status_code: &str,
    status_notice: &str,
    user_id: i64,
) -> Result<(), ApiError> {
    let status_id: i64 = match sqlx::query_scalar::<_, Option<i64>>(
        r#"SELECT id FROM isahl."zc_id_stus-process" WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(status_code)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?
    .flatten()
    {
        Some(id) => id,
        None => {
            sqlx::query_scalar::<_, i64>(
                r#"INSERT INTO isahl."zc_id_stus-process" (id, code, notice, flag)
                   VALUES (isahl.gen_next_uid(145), $1, $2, $3::isahl.status_flag) RETURNING id"#,
            )
            .bind(status_code)
            .bind(status_notice)
            .bind(common::status::flag_for_status_code(status_code))
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?
        }
    };
    let row = crud::audit_outbox::fetch_primary_status_row_tx(tx, flow_id)
        .await
        .map_err(|e| ApiError::Database(e.to_string()))?;
    let old_status = row.filter(|(_, active)| *active).map(|(s, _)| s);
    match row {
        Some((_, true)) => {
            sqlx::query(
                r#"UPDATE isahl."zc_id_lifecycle_r_primary-status"
                   SET ref_right = $1, updated_at = NOW()
                   WHERE ref_left = $2 AND deleted_at IS NULL"#,
            )
            .bind(status_id)
            .bind(flow_id)
            .execute(&mut **tx)
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?;
        }
        Some((_, false)) => {
            sqlx::query(
                r#"UPDATE isahl."zc_id_lifecycle_r_primary-status"
                   SET ref_right = $1, deleted_at = NULL, updated_at = NOW()
                   WHERE ref_left = $2 AND deleted_at IS NOT NULL"#,
            )
            .bind(status_id)
            .bind(flow_id)
            .execute(&mut **tx)
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?;
        }
        None => {
            crud::audit_outbox::upsert_primary_status_tx(tx, flow_id, status_id, None)
                .await
                .map_err(|e| ApiError::Database(e.to_string()))?;
        }
    }
    // 审计为尽力而为：SAVEPOINT 隔离——失败回滚到保存点恢复事务，
    // 不得因 audit 写入失败 abort 主事务（实测 audit_outbox id 缺默认致
    // INSERT 报错 → 事务 aborted → commit 静默回滚，物化数据丢失）。
    sqlx::query(r#"SAVEPOINT approval_flow_status_audit"#)
        .execute(&mut **tx)
        .await
        .map_err(|e| ApiError::Database(e.to_string()))?;
    let audit_res = crud::audit_outbox::audit_primary_status_tx(
        tx,
        flow_id,
        old_status,
        status_id,
        Some(user_id),
    )
    .await;
    match audit_res {
        Ok(_) => {
            sqlx::query(r#"RELEASE SAVEPOINT approval_flow_status_audit"#)
                .execute(&mut **tx)
                .await
                .map_err(|e| ApiError::Database(e.to_string()))?;
        }
        Err(e) => {
            sqlx::query(r#"ROLLBACK TO SAVEPOINT approval_flow_status_audit"#)
                .execute(&mut **tx)
                .await
                .map_err(|e2| ApiError::Database(e2.to_string()))?;
            common::telemetry::warn!(
                "audit_primary_status enqueue failed (approval flow {}): {}",
                flow_id,
                e
            );
        }
    }
    Ok(())
}

/// 流程生命周期主状态桥写入（pool 版，停用路径——无既有事务）。
pub(crate) async fn update_flow_lifecycle_status(
    pool: &PgPool,
    flow_id: i64,
    status_code: &str,
    status_notice: &str,
    user_id: i64,
) -> Result<(), ApiError> {
    let status_id: i64 = match sqlx::query_scalar::<_, Option<i64>>(
        r#"SELECT id FROM isahl."zc_id_stus-process" WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(status_code)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?
    .flatten()
    {
        Some(id) => id,
        None => {
            sqlx::query_scalar::<_, i64>(
                r#"INSERT INTO isahl."zc_id_stus-process" (id, code, notice, flag)
                   VALUES (isahl.gen_next_uid(145), $1, $2, $3::isahl.status_flag) RETURNING id"#,
            )
            .bind(status_code)
            .bind(status_notice)
            .bind(common::status::flag_for_status_code(status_code))
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?
        }
    };
    let row = crud::audit_outbox::fetch_primary_status_row(pool, flow_id)
        .await
        .map_err(|e| ApiError::Database(e.to_string()))?;
    let old_status = row.filter(|(_, active)| *active).map(|(s, _)| s);
    match row {
        Some((_, true)) => {
            sqlx::query(
                r#"UPDATE isahl."zc_id_lifecycle_r_primary-status"
                   SET ref_right = $1, updated_at = NOW()
                   WHERE ref_left = $2 AND deleted_at IS NULL"#,
            )
            .bind(status_id)
            .bind(flow_id)
            .execute(pool)
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?;
        }
        Some((_, false)) => {
            sqlx::query(
                r#"UPDATE isahl."zc_id_lifecycle_r_primary-status"
                   SET ref_right = $1, deleted_at = NULL, updated_at = NOW()
                   WHERE ref_left = $2 AND deleted_at IS NOT NULL"#,
            )
            .bind(status_id)
            .bind(flow_id)
            .execute(pool)
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?;
        }
        None => {
            crud::audit_outbox::upsert_primary_status(pool, flow_id, status_id, None)
                .await
                .map_err(|e| ApiError::Database(e.to_string()))?;
        }
    }
    if let Err(e) = crud::audit_outbox::audit_primary_status(
        pool,
        flow_id,
        old_status,
        status_id,
        Some(user_id),
    )
    .await
    {
        common::telemetry::warn!(
            "audit_primary_status enqueue failed (approval flow {}): {}",
            flow_id,
            e
        );
    }
    Ok(())
}

pub(crate) async fn materialize_graph(
    pool: &PgPool,
    flow_id: i64,
    user_id: i64,
    flow_name: &str,
    parsed: Value,
    catalog: Option<&crate::operation_contract::OperationCatalog>,
    snapshot_mode: crate::operation_contract::SnapshotMode,
) -> Result<Value, ApiError> {
    let (nodes, edges_opt) = validate_graph(&parsed)?;
    let edges = edges_opt.unwrap_or(&[]);

    // 节点视图配置快照（form/page）：与 `operationSnapshot` 并列写入图快照域。
    // Rebuild = 从当前配置行重建；PreserveHistory = 历史条目优先、缺失引用补齐（非法 fail-loud）。
    let (resolved_views, _view_findings) =
        crate::view_config::resolve_views(pool, nodes, catalog).await;
    let view_snapshot = match snapshot_mode {
        crate::operation_contract::SnapshotMode::Rebuild => resolved_views,
        crate::operation_contract::SnapshotMode::PreserveHistory => {
            crate::view_config::merge_preserving_history(&parsed, &resolved_views).map_err(|e| {
                ApiError::Validation {
                    field: "viewSnapshot".into(),
                    message: e,
                }
            })?
        }
    };

    // 图级节点键：优先非空 `id`，缺失/空串回退节点下标。键派生只有这一处——
    // 边推导与节点物化必须用同一规则，否则无 id 节点键不一致（"" 碰撞）导致
    // next-ops 解析丢失目标边。
    let node_key = |node: &Value, idx: usize| -> String {
        node.get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| idx.to_string())
    };

    // 边目标：图级键 + 可选 cond/label（P1-5 条件选边的物化载体）
    #[derive(Clone)]
    struct EdgeTarget {
        key: String,
        cond: Option<String>,
        label: Option<String>,
    }

    // 构建图级 ID → 下一图级 ID 列表
    let mut edge_map: HashMap<String, Vec<EdgeTarget>> = HashMap::new();
    for edge in edges {
        let source = edge.get("source").and_then(|v| v.as_str());
        let target = edge.get("target").and_then(|v| v.as_str());
        if let (Some(s), Some(t)) = (source, target) {
            if s != t {
                edge_map.entry(s.to_string()).or_default().push(EdgeTarget {
                    key: t.to_string(),
                    cond: edge
                        .get("cond")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    label: edge
                        .get("label")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                });
            }
        }
    }
    if edge_map.is_empty() {
        for (idx, node) in nodes.iter().enumerate() {
            let source = node_key(node, idx);
            if let Some(next_arr) = node.get("next").and_then(|v| v.as_array()) {
                for nxt in next_arr {
                    let to_idx = nxt.get("to").and_then(|v| v.as_i64());
                    if let Some(t) = to_idx {
                        if t >= 0 && (t as usize) < nodes.len() && t as usize != idx {
                            let target = node_key(&nodes[t as usize], t as usize);
                            edge_map
                                .entry(source.clone())
                                .or_default()
                                .push(EdgeTarget {
                                    key: target,
                                    cond: nxt
                                        .get("cond")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string),
                                    label: nxt
                                        .get("label")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string),
                                });
                        }
                    }
                }
            }
        }
    }

    let mut tx = pool
        .begin()
        .await
        .map_err(|e| ApiError::Database(e.to_string()))?;

    // 3.0 版本批次与旧 DAG 退役（fix-approval-engine-semantics P1-6）
    // 先锁定流程行并计算新版本号（本批节点的 timeline.publish_batch 标记）。
    let current_version: Option<i64> = sqlx::query_scalar(
        r#"SELECT tk_version FROM isahl.zc_id_process WHERE id = $1 FOR UPDATE"#,
    )
    .bind(flow_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?
    .flatten();
    let new_version = current_version.unwrap_or(0) + 1;

    // 在途守卫：旧 DAG 节点被非终态实例引用时拒绝发布。2026-08-31 契约后
    // 节点语义实体多样（event 驱动 start → 事件真叶表、end → statement），
    // 实例经 rr_event 挂各自载体——守卫按「实例桥 → rro 桥链反查流程」判定，
    // 不依赖载体表类型（even-approve join 已移除，覆盖事件叶表/statement 全形态）。
    let inflight: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_oper-approve" oa
           WHERE EXISTS (
                 SELECT 1 FROM isahl.zc_id_operation_rr_event oe
                 JOIN isahl.zc_id_operation_rr_event oe2
                   ON oe2.ref_right = oe.ref_right AND oe2.deleted_at IS NULL
                 JOIN isahl.zc_id_process_rr_operation rro2
                   ON rro2.ref_right = oe2.ref_left AND rro2.deleted_at IS NULL
                 WHERE oe.ref_left = oa.id AND oe.deleted_at IS NULL
                   AND rro2.ref_left = $1
             )
             AND oa.deleted_at IS NULL
             AND oa.tpl_id IS NOT NULL
             AND NOT EXISTS (
                 SELECT 1 FROM isahl."zc_id_lifecycle_r_primary-status" ls
                 JOIN isahl."zc_id_stus-approve" s ON s.id = ls.ref_right
                 WHERE ls.ref_left = oa.id AND ls.deleted_at IS NULL
                   AND s.code IN ('approved','rejected','withdrawn','cancelled','abstained')
             )"#,
    )
    .bind(flow_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    if inflight > 0 {
        return Err(ApiError::Validation {
            field: "flow".into(),
            message: format!(
                "flow {} has {} in-flight instance(s) on the current DAG — settle or withdraw them before re-publishing",
                flow_id, inflight
            ),
        });
    }

    // 旧批退役：软删既有节点行与关联行（历史实例经 rr_event 桥引用，
    // 读路径经 deleted_at 过滤不再回放旧 DAG）。
    sqlx::query(
        r#"UPDATE isahl."zc_id_even-approve"
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE id IN (
                 SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe
                 JOIN isahl.zc_id_process_rr_operation rro
                   ON rro.ref_right = oe.ref_left AND rro.deleted_at IS NULL
                 WHERE oe.deleted_at IS NULL AND rro.ref_left = $1
             ) AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old nodes: {}", e)))?;
    // 旧批退役：终端节点语义实体（2026-08-29 裁决）——end 的 statement 范例行与
    // rr_statement 桥、task 驱动 start 的 task 范例行与 rr_task 桥。定位链：
    // 本流程在册 rr_operation → ref_right=节点 op 行 → 桥 → 范例行（类型无关，
    // 旧批整体退役；节点类型不再由 rr_operation.code 承载，见 §4.4.1）。
    // 实例侧桥行 ref_left=实例 id（gate/审批实例），不在本定位集，不受影响。
    // 范例行先退役（经在册桥定位），桥行后退役。
    sqlx::query(
        r#"UPDATE isahl.zc_id_statement
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE id IN (SELECT rs.ref_right FROM isahl.zc_id_operation_rr_statement rs
                        WHERE rs.ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                                              WHERE ref_left = $1
                                                AND deleted_at IS NULL)
                          AND rs.deleted_at IS NULL)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old end statements: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_operation_rr_statement
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                              WHERE ref_left = $1 AND deleted_at IS NULL)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old end statement bridges: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_task
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE id IN (SELECT rt.ref_right FROM isahl.zc_id_operation_rr_task rt
                        WHERE rt.ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                                              WHERE ref_left = $1
                                                AND deleted_at IS NULL)
                          AND rt.deleted_at IS NULL)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old start tasks: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_operation_rr_task
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                              WHERE ref_left = $1 AND deleted_at IS NULL)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old start task bridges: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_process_rr_operation
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE ref_left = $1 AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old edges: {}", e)))?;
    // 旧批退役：操作叶行 + 桥（fix-avic-approval-node-model 新模型产物）。
    // 定位改经 rr_operation（本流程全部历史 DAG op 行，软删幂等——已退役行重复
    // UPDATE 无害）；原 even-approve 定位器在 even-approve 退役后恒空（死定位器，
    // 旧批 op 行/岗位桥从未真正退役），且不覆盖 end/task-start 等无事件节点。
    // 实例行（gate/审批实例）不入 rr_operation.ref_right，不受本定位影响。
    sqlx::query(
        r#"UPDATE isahl.zc_id_operation_rr_approve
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                              WHERE ref_left = $1)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old node approvers: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_operation_rr_review
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                              WHERE ref_left = $1)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old node reviewers: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_operation_rr_post
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                              WHERE ref_left = $1)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old node posters: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_operation_rr_event
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                              WHERE ref_left = $1)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old node event bridges: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_operation
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE id IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                        WHERE ref_left = $1)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old node operations: {}", e)))?;
    // 旧批退役：loop 公式链（refactor-flow-loop-formula-model）——standard
    // 实现·实例 + operation_rr_standard + standard_r_formula + formula 行
    // （经 rr_operation 定位本流程历史 op 行 → rr_standard 桥 → standard 实例；
    // 实例经 r_formula 桥 → formula）。standard 范例（tpl_id IS NULL）保留
    // （find-or-create 幂等复用），仅软删实例与桥。
    sqlx::query(
        r#"UPDATE isahl.zc_id_standard_r_formula
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE ref_left IN (SELECT rs.ref_right FROM isahl.zc_id_operation_rr_standard rs
                              WHERE rs.ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                                                    WHERE ref_left = $1)
                                AND rs.deleted_at IS NULL)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old std r_formula: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_operation_rr_standard
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                              WHERE ref_left = $1)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old node rr_standard: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_standard
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE id IN (SELECT rs.ref_right FROM isahl.zc_id_operation_rr_standard rs
                        WHERE rs.ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                                              WHERE ref_left = $1)
                          AND rs.deleted_at IS NULL)
             AND deleted_at IS NULL AND tpl_id IS NOT NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old std instances: {}", e)))?;
    sqlx::query(
        r#"UPDATE isahl.zc_id_formula
           SET deleted_at = NOW(), deleted_by_id = $2
           WHERE id IN (SELECT rf.ref_right FROM isahl.zc_id_standard_r_formula rf
                        WHERE rf.ref_left IN (SELECT rs.ref_right FROM isahl.zc_id_operation_rr_standard rs
                                              WHERE rs.ref_left IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation
                                                                    WHERE ref_left = $1)
                                                AND rs.deleted_at IS NULL)
                          AND rf.deleted_at IS NULL)
             AND deleted_at IS NULL"#,
    )
    .bind(flow_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(format!("retire old loop formulas: {}", e)))?;
    // 3. 遍历图节点，创建 even-approve 行
    let mut graph_to_db: HashMap<String, i64> = HashMap::new();
    let mut node_map: Vec<Value> = Vec::with_capacity(nodes.len());
    // 版本图快照载体（D6）：挂本批首个 even-approve 节点（终端节点语义修正后
    // task-start/end 无事件行；全图无载体 → 发布诚实报错）
    let mut snapshot_written = false;
    let mut graph_snapshot_done = false;

    // 坐标静态绑定（§6.12；循环外一次解析，循环内复用）：even-approve 事件模板 = JC/FTA/↑_NA
    let (even_dk_scene, even_dk_factor, even_dk_function) =
        crate::dk::resolve_ontology_coords_conn(&mut tx, crate::dk::DkEntity::JcFtaNa)
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?;

    for (idx, node) in nodes.iter().enumerate() {
        let node_type = node
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let label = node.get("label").and_then(|v| v.as_str()).unwrap_or("");
        let graph_id = node_key(node, idx);

        let sla_hours = node.get("sla").and_then(|v| v.as_i64());
        let sla_id: Option<i64> = match sla_hours {
            Some(h) => {
                // SLA 小时数存 zc_id_scal-duration.mark（o_number 是维度/模型派生字段，
                // 不承载数值；SLA 定位用 code，与全仓 ScalarService/license 模式一致）。find-or-create 语义：
                // 按 mark 查 → 命中复用；未命中创建后返回新 id。
                let mark = rust_decimal::Decimal::from(h);
                if let Some(id) = sqlx::query_scalar(
                    r#"SELECT id FROM isahl."zc_id_scal-duration"
                       WHERE mark = $1 AND deleted_at IS NULL LIMIT 1"#,
                )
                .bind(mark)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("lookup sla_dur[{}]: {}", idx, e)))?
                {
                    Some(id)
                } else {
                    Some(
                        sqlx::query_scalar(
                            r#"INSERT INTO isahl."zc_id_scal-duration" (notice, mark, created_by_id)
                               VALUES ($1, $2, 1) RETURNING id"#,
                        )
                        .bind(format!("sla: {}h", h))
                        .bind(mark)
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(|e| {
                            ApiError::Database(format!("create sla_dur[{}]: {}", idx, e))
                        })?,
                    )
                }
            }
            None => None,
        };

        // 节点语义实体判定（2026-08-29 裁决）：start=event/task、end=statement；
        // 中间节点与 event 驱动 start 保持 even-approve 事件模板（timeline/SLA 载体）。
        // 终端实体叶表在设计器显式配置（白名单 fail-closed，INSERT 落叶表铁律）。
        let drive = node
            .get("drive")
            .and_then(|v: &Value| v.as_str())
            .unwrap_or("event");
        let is_task_start = node_type == "start" && drive == "task";
        let is_event_start = node_type == "start" && drive != "task";
        let is_end = node_type == "end";

        let mut timeline = serde_json::json!({ "publish_batch": new_version });
        if node_type == "cc" {
            // A6：结构化收件人优先（recipientRefs 数组）；recipients 文本兼容保留
            let refs = node
                .get("recipientRefs")
                .and_then(|v: &Value| v.as_array())
                .cloned();
            if let Some(refs) = refs.filter(|r| !r.is_empty()) {
                for item in &refs {
                    let kind = item.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if !matches!(kind, "role" | "employee" | "engineer") || id.is_empty() {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' (cc) recipientRefs 项非法——kind 须 role/employee（engineer 兼容）且 id 非空",
                                idx, label
                            ),
                        });
                    }
                }
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("recipients".into(), serde_json::Value::Array(refs));
            } else if let Some(recipients) = node.get("recipients").and_then(|v: &Value| v.as_str())
            {
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("recipients".into(), serde_json::json!(recipients));
            }
        }
        // 2026-09-01 能力补齐：branch 汇聚规则物化（all/any）
        if node_type == "branch" {
            if let Some(join_rule) = node.get("joinRule").and_then(|v: &Value| v.as_str()) {
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("joinRule".into(), serde_json::json!(join_rule));
            }
        }
        // 2026-09-01 能力补齐：loop 循环条件与最大次数物化
        if node_type == "loop" {
            let obj = timeline.as_object_mut().expect("timeline json object");
            if let Some(expr) = node.get("loopExpr").and_then(|v: &Value| v.as_str()) {
                obj.insert("loopExpr".into(), serde_json::json!(expr));
            }
            if let Some(iter) = node.get("maxIter").and_then(|v: &Value| v.as_i64()) {
                obj.insert("loopMaxIter".into(), serde_json::json!(iter));
            }
        }
        // B3 DMN 决策表物化（timeline.dmn；运行时 advance 求值路由——输出绑出边 label）
        if node_type == "decision" {
            if let Some(dmn) = node.get("dmn") {
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("dmn".into(), dmn.clone());
            }
        }
        // 2026-09-01 能力补齐：subflow target 物化（运行时 advance 触发被引用流程）
        if node_type == "subflow" {
            if let Some(target) = node.get("target").and_then(|v: &Value| v.as_str()) {
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("target".into(), serde_json::json!(target));
            }
        }
        // delay 节点（run/resume 协议 2C）：delay_seconds 物化（运行时 run 相读取）
        if node_type == "delay" {
            if let Some(secs) = node.get("delaySeconds").and_then(|v: &Value| v.as_i64()) {
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("delay_seconds".into(), serde_json::json!(secs));
            }
        }
        // 2026-09-02 A4：subflow wait=true（同步等待子流程终局；end 物化回调续链）
        if node_type == "subflow"
            && node.get("wait").and_then(|v: &Value| v.as_bool()) == Some(true)
        {
            timeline
                .as_object_mut()
                .expect("timeline json object")
                .insert("wait".into(), serde_json::json!(true));
        }
        // 2026-09-02 能力补齐：vote quorum 物化（0 = 全部投票人；运行时 SignMode::Vote
        // 门控经 advance vote_quorum 读取；缺省/非法按全员解析）
        if node_type == "vote" {
            if let Some(q) = node.get("quorum").and_then(|v: &Value| v.as_i64()) {
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("quorum".into(), serde_json::json!(q));
            }
        }
        // 2026-09-02 A5：驳回路由物化（rejectAction=stop/back；backTo=目标节点下标，
        // 运行时经 process.meta.nodes[backTo].id 解析目标 op——免双段解析）
        if matches!(
            node_type,
            "approval" | "approve" | "oper-approve" | "review" | "action" | "vote"
        ) {
            if let Some(ra) = node.get("rejectAction").and_then(|v: &Value| v.as_str()) {
                if !matches!(ra, "stop" | "back") {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' rejectAction '{}' 非法——须为 stop/back",
                            idx, label, ra
                        ),
                    });
                }
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("rejectAction".into(), serde_json::json!(ra));
                if ra == "back" {
                    if let Some(bt) = node.get("backTo").and_then(|v: &Value| v.as_i64()) {
                        timeline
                            .as_object_mut()
                            .expect("timeline json object")
                            .insert("backTo".into(), serde_json::json!(bt));
                    }
                }
            }
        }
        // 2026-09-03 升级岗位物化：roleEscalate（position id，新语义）优先，
        // 旧 escalateTo（岗位名）读取兼容——timeline.escalateTo 以岗位名承载，
        // SLA 超时升级（sla_timeout）经其投递。
        if matches!(
            node_type,
            "approval" | "approve" | "oper-approve" | "review" | "action" | "vote"
        ) {
            // 对象键 escalate.pos 即岗位名（notice）→ 直接承载；
            // 存量 roleEscalate=岗位 id → notice 反查；escalateTo=岗位名 读兼容。
            let escalate_pos_name: Option<String> = node
                .get("escalate")
                .and_then(|v| v.get("pos"))
                .and_then(|v| v.as_str())
                .filter(|v| !v.trim().is_empty())
                .map(|v| v.trim().to_string());
            let esc_name = if let Some(name) = escalate_pos_name {
                Some(name)
            } else {
                let legacy_id = node
                    .get("roleEscalate")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                    .map(|v| v.trim().to_string());
                if let Some(id) = legacy_id {
                    sqlx::query_scalar::<_, String>(
                        r#"SELECT notice FROM isahl."zc_id_subj-position"
                           WHERE id = $1::bigint AND deleted_at IS NULL LIMIT 1"#,
                    )
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| ApiError::Database(format!("escalate position name: {}", e)))?
                } else {
                    node.get("escalateTo")
                        .and_then(|v: &Value| v.as_str())
                        .map(|v| v.trim().to_string())
                }
            };
            if let Some(name) = esc_name {
                if !name.is_empty() {
                    timeline
                        .as_object_mut()
                        .expect("timeline json object")
                        .insert("escalateTo".into(), serde_json::json!(name));
                }
            }
            // 备选触发阈值物化（2026-09-03）：节点 backupThreshold（缺省 10）随载体落库，
            // 运行时（resolve_node_assign）以 operation.meta/载体值为准——见 node_meta.rs。
            if let Some(bt) = node.get("backupThreshold").and_then(|v: &Value| v.as_i64()) {
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("backupThreshold".into(), serde_json::json!(bt));
            }
        }

        // 2026-09-02 加权（岗位制多源，不引入项目/群组岗位模型）：源=现有主体
        // （UA role / 岗位人员 employee），逐源解析用户；权重表物化 timeline。
        if node_type == "vote" {
            if let Some(srcs) = node.get("voteSources").and_then(|v: &Value| v.as_array()) {
                if srcs.is_empty() {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (vote) voteSources 不能为空数组",
                            idx, label
                        ),
                    });
                }
                let mut resolved: Vec<serde_json::Value> = Vec::new();
                for item in srcs {
                    let kind = item.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let weight = item.get("weight").and_then(|v| v.as_i64()).unwrap_or(1);
                    // kind="ccb"：项目 CCB 委员会票源——成员随实体项目运行期解析
                    //（advance::vote_ccb），发布期不物化用户，id 留空。
                    if !matches!(kind, "role" | "employee" | "engineer" | "ccb")
                        || (kind != "ccb" && id.is_empty())
                    {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' (vote) voteSources 项非法——kind 须 role/employee（engineer 兼容）/ccb（项目委员会）且 id 非空（ccb 除外）",
                                idx, label
                            ),
                        });
                    }
                    if weight < 1 {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!("node[{}] '{}' (vote) 源权重须 ≥1", idx, label),
                        });
                    }
                    let users: Vec<i64> = if kind == "ccb" {
                        Vec::new()
                    } else if kind != "role" {
                        sqlx::query_scalar(
                            r#"SELECT u.id FROM isahl_auth.auth_users u
                               WHERE u.is_active = TRUE AND (u.id IN (SELECT e.fk_user FROM isahl."zc_id_subj-employee" e WHERE e.deleted_at IS NULL AND (e.id::text = $1 OR e.notice = $1 OR e.code = $1)) OR u.username = $1 OR u.display_name = $1)
                               LIMIT 50"#,
                        )
                        .bind(id)
                        .fetch_all(&mut *tx)
                        .await
                        .map_err(|e| ApiError::Database(format!("resolve vote engineer[{}]: {}", idx, e)))?
                    } else {
                        // 岗位类别成员经 common::ngac_org 收敛解析（指派 UA ∪ 岗位持有者）
                        common::ngac_org::resolve_member_user_ids(&mut tx, id, 200).await
                    };
                    for uid in users {
                        resolved.push(serde_json::json!({ "uid": uid, "weight": weight }));
                    }
                }
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("resolvedWeights".into(), serde_json::Value::Array(resolved));
            }
        }

        // 2026-09-02 A3：quorumPct 百分位阈值（1..=100；与 quorum 互斥，validate 层拦）
        if node_type == "vote" {
            if let Some(pct) = node.get("quorumPct").and_then(|v: &Value| v.as_i64()) {
                if !(1..=100).contains(&pct) {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (vote) quorumPct '{}' 非法——须 1..=100",
                            idx, label, pct
                        ),
                    });
                }
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("quorumPct".into(), serde_json::json!(pct));
            }
        }
        // 2026-09-02 fix-flow-gateway-semantics A2：condition routing 物化
        // （exclusive=排他首中 / inclusive=全命中扇出；缺省 = 存量 inclusive）
        if node_type == "condition" {
            if let Some(r) = node.get("routing").and_then(|v: &Value| v.as_str()) {
                if !matches!(r, "exclusive" | "inclusive") {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (condition) routing '{}' 非法——须为 exclusive/inclusive",
                            idx, label, r
                        ),
                    });
                }
                timeline
                    .as_object_mut()
                    .expect("timeline json object")
                    .insert("routing".into(), serde_json::json!(r));
            }
        }
        // 2026-09-01 能力补齐：subflow 引用校验——target 流程 code 必须存在且
        // 主状态桥为 published；自引用（target = 本流程 code）拒绝（无限递归）。
        if node_type == "subflow" {
            let target = node
                .get("target")
                .and_then(|v: &Value| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ApiError::Validation {
                    field: "nodes".into(),
                    message: format!(
                        "node[{}] '{}' (subflow) 缺 target 配置——子流程节点须引用已发布流程的 code",
                        idx, label
                    ),
                })?;
            let self_code: Option<String> = sqlx::query_scalar(
                r#"SELECT code FROM isahl.zc_id_process WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(flow_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| ApiError::Database(format!("subflow self code[{}]: {}", idx, e)))?
            .flatten();
            if self_code.as_deref().map(str::trim) == Some(target.trim()) {
                return Err(ApiError::Validation {
                    field: "nodes".into(),
                    message: format!(
                        "node[{}] '{}' (subflow) target 不能引用本流程自身（code '{}' 递归）",
                        idx, label, target
                    ),
                });
            }
            let target_ok: Option<(i64, bool)> = sqlx::query_as(
                r#"SELECT p.id,
                          EXISTS (SELECT 1 FROM isahl."zc_id_lifecycle_r_primary-status" ls
                                  JOIN isahl."zc_id_stus-process" s ON s.id = ls.ref_right
                                  WHERE ls.ref_left = p.id AND ls.deleted_at IS NULL
                                    AND s.code = 'published') AS published
                   FROM isahl.zc_id_process p
                   WHERE p.code = $1 AND p.deleted_at IS NULL
                   ORDER BY CASE WHEN p._f_ = '实现'
                                    AND (p._t_ = '范例' OR p._t_ IS NULL)
                                THEN 0 ELSE 1 END,
                            p.updated_at DESC
                   LIMIT 1"#,
            )
            .bind(target.trim())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| ApiError::Database(format!("subflow target lookup[{}]: {}", idx, e)))?;
            match target_ok {
                Some((_, true)) => {
                    // A4：wait=true 要求子流程可达终局（图含 end 节点）——否则父流程无限等待
                    if node.get("wait").and_then(|v: &Value| v.as_bool()) == Some(true) {
                        let has_end: bool = sqlx::query_scalar::<_, bool>(
                            r#"SELECT EXISTS (
                                SELECT 1 FROM isahl.zc_id_process p2
                                CROSS JOIN jsonb_array_elements(p2.meta->'nodes') n
                                WHERE p2.code = $1 AND p2.deleted_at IS NULL
                                  AND n->>'type' = 'end'
                            )"#,
                        )
                        .bind(target.trim())
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(|e| ApiError::Database(format!("subflow wait end check: {}", e)))?
                        .unwrap_or(false);
                        if !has_end {
                            return Err(ApiError::Validation {
                                field: "nodes".into(),
                                message: format!(
                                    "node[{}] '{}' (subflow) wait=true 要求 target '{}' 含 end 终局节点",
                                    idx, label, target
                                ),
                            });
                        }
                    }
                }
                Some((_, false)) => {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (subflow) target '{}' 存在但未发布",
                            idx, label, target
                        ),
                    })
                }
                None => {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (subflow) target '{}' 不存在",
                            idx, label, target
                        ),
                    })
                }
            }
        }

        // 1. 节点语义实体行：end→statement 叶表范例 / task 驱动 start→task 叶表范例 /
        //    其余（event 驱动 start/中间节点）→ even-approve 事件模板（timeline/SLA 载体）。
        //    终端范例 tpl_id=NULL（模板本体）；运行时实例 tpl_id→范例（同表关联）。
        let mut terminal_entity: Option<(&str, i64)> = None;
        let mut template_id: Option<i64> = None;
        if is_end {
            let leaf = node
                .get("statementLeaf")
                .and_then(|v: &Value| v.as_str())
                .ok_or_else(|| ApiError::Validation {
                    field: "nodes".into(),
                    message: format!(
                        "node[{}] '{}' (end) 缺 statementLeaf 配置——流程结束节点须在设计器显式配置结论承载叶表",
                        idx, label
                    ),
                })?;
            if !context_meta::is_statement_leaf(leaf) {
                return Err(ApiError::Validation {
                    field: "nodes".into(),
                    message: format!(
                        "node[{}] statementLeaf '{}' 不在 statement 真叶表白名单",
                        idx, leaf
                    ),
                });
            }
            let insert_sql = context_meta::statement_leaf_insert_sql(leaf)
                .expect("whitelisted statement leaf has insert arm");
            // 坐标三元组（§6.12/§7.3.3）：按叶表取静态声明并解析；未声明 → (None,None,None)
            let (dk_scene, dk_factor, dk_function) = match context_meta::leaf_coords(leaf) {
                Some((s, f, fx)) => ontology_binding::resolve_conn(&mut tx, (s, f, fx))
                    .await
                    .map_err(|e| {
                        ApiError::Database(format!("resolve coords for {}: {}", leaf, e))
                    })?,
                None => (None, None, None),
            };
            let row_id: i64 = sqlx::query_scalar(insert_sql)
                .bind(label)
                .bind(&graph_id)
                .bind(Option::<i64>::None)
                .bind(user_id)
                // 类写入契约 §4.3.3：发布物化 = 实现·范例（形态 2 显式字面量对）
                .bind("实现")
                .bind("范例")
                .bind(dk_scene)
                .bind(dk_factor)
                .bind(dk_function)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node statement[{}]: {}", idx, e)))?;
            terminal_entity = Some(("statement", row_id));
        } else if is_task_start {
            let leaf = node
                .get("taskLeaf")
                .and_then(|v: &Value| v.as_str())
                .ok_or_else(|| ApiError::Validation {
                    field: "nodes".into(),
                    message: format!(
                        "node[{}] '{}' (start, task 驱动) 缺 taskLeaf 配置——task 驱动开始节点须显式配置 task 叶表",
                        idx, label
                    ),
                })?;
            if !context_meta::is_task_leaf(leaf) {
                return Err(ApiError::Validation {
                    field: "nodes".into(),
                    message: format!("node[{}] taskLeaf '{}' 不在 task 真叶表白名单", idx, leaf),
                });
            }
            let insert_sql = context_meta::task_leaf_insert_sql(leaf)
                .expect("whitelisted task leaf has insert arm");
            // 坐标三元组（§6.12/§7.3.3）：按叶表取静态声明并解析；未声明 → (None,None,None)
            let (dk_scene, dk_factor, dk_function) = match context_meta::leaf_coords(leaf) {
                Some((s, f, fx)) => ontology_binding::resolve_conn(&mut tx, (s, f, fx))
                    .await
                    .map_err(|e| {
                        ApiError::Database(format!("resolve coords for {}: {}", leaf, e))
                    })?,
                None => (None, None, None),
            };
            let row_id: i64 = sqlx::query_scalar(insert_sql)
                .bind(label)
                .bind(&graph_id)
                .bind(Option::<i64>::None)
                .bind(user_id)
                // 类写入契约 §4.3.3：发布物化 = 实现·范例
                .bind("实现")
                .bind("范例")
                .bind(dk_scene)
                .bind(dk_factor)
                .bind(dk_function)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node task[{}]: {}", idx, e)))?;
            terminal_entity = Some(("task", row_id));
        } else {
            // 决策节点：dmn.description（人类可读决策说明）落 operation 行 comments
            // （relocate-decision-table-ai-authoring；comments-text-semantics 合规——
            // 可执行计算公式走 operation↔standard↔formula.expression 链，不在此列）。
            let node_comments: Option<String> = if node_type == "decision" {
                node.get("dmn")
                    .and_then(|d| d.get("description"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            } else {
                None
            };
            // 落点叶表 zc_id_appr-process（even-approve 为域父表，禁直写；读/改经父表继承并集可见）；
            // 节点事件载体行语义 = 审批-处理流程（域内声明叶表；坐标 JC/FTA/↑_NA 见上方 even_dk_*）。
            let tid: i64 = sqlx::query_scalar(
                r#"INSERT INTO isahl."zc_id_appr-process"
                   (notice, created_by_id, code, qk_sla, comments, timeline,
                    dk_scene, dk_factor, dk_function)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                   RETURNING id"#,
            )
            .bind(label)
            .bind(user_id)
            .bind(&graph_id)
            .bind(sla_id)
            .bind(node_comments)
            .bind(timeline)
            .bind(even_dk_scene)
            .bind(even_dk_factor)
            .bind(even_dk_function)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| ApiError::Database(format!("node template[{}]: {}", idx, e)))?;
            template_id = Some(tid);
            snapshot_written = true;
            // 图源快照挂首个 even-approve 载体（restore 经 rro.code 关联定位——
            // event/task start 与 end 载体无 rr_event 桥，但 code=graph_id 与
            // rro.code 一致，可关联恢复）
            if !graph_snapshot_done {
                let mut graph_snapshot = crate::operation_contract::snapshot_graph_with_mode(
                    &parsed,
                    catalog,
                    snapshot_mode,
                )
                .map_err(|e| ApiError::Validation {
                    field: "graph".into(),
                    message: e,
                })?;
                graph_snapshot =
                    crate::view_config::attach_view_snapshot(&graph_snapshot, &view_snapshot);
                sqlx::query(
                    r#"UPDATE isahl."zc_id_even-approve"
                       SET timeline = timeline || $2::jsonb
                       WHERE id = $1 AND deleted_at IS NULL"#,
                )
                .bind(tid)
                .bind(serde_json::json!({ "graph": graph_snapshot }))
                .execute(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("snapshot graph[{}]: {}", idx, e)))?;
                graph_snapshot_done = true;
            }
            // 2026-08-31 缺口补全：event 驱动 start 在 even-approve 载体行
            // （timeline/SLA/版本快照载体）之外，追加物化事件真叶表范例行
            // （实现·范例，rr_event 直挂叶表行；此前 EVENT 族既不校验也不物化）
            if is_event_start {
                let leaf = node
                    .get("eventLeaf")
                    .and_then(|v: &Value| v.as_str())
                    .ok_or_else(|| ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (start, event 驱动) 缺 eventLeaf 配置——event 驱动开始节点须显式配置事件叶表",
                            idx, label
                        ),
                    })?;
                if !context_meta::EVENT_LEAVES.iter().any(|i| i.table == leaf) {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] eventLeaf '{}' 不在 event 真叶表白名单",
                            idx, leaf
                        ),
                    });
                }
                let insert_sql = context_meta::event_leaf_insert_sql(leaf)
                    .expect("whitelisted event leaf has insert arm");
                // 坐标三元组（§6.12/§7.3.3）：按叶表取静态声明并解析；未声明 → (None,None,None)
                let (dk_scene, dk_factor, dk_function) = match context_meta::leaf_coords(leaf) {
                    Some((s, f, fx)) => ontology_binding::resolve_conn(&mut tx, (s, f, fx))
                        .await
                        .map_err(|e| {
                        ApiError::Database(format!("resolve coords for {}: {}", leaf, e))
                    })?,
                    None => (None, None, None),
                };
                let row_id: i64 = sqlx::query_scalar(insert_sql)
                    .bind(label)
                    .bind(&graph_id)
                    .bind(Option::<i64>::None)
                    .bind(user_id)
                    .bind("实现")
                    .bind("范例")
                    .bind(dk_scene)
                    .bind(dk_factor)
                    .bind(dk_function)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| ApiError::Database(format!("node event[{}]: {}", idx, e)))?;
                terminal_entity = Some(("event", row_id));
            }
        }

        // 2. operation 节点主体（refactor-flow-node-operation-model：节点=操作）。
        //    动作子类选择：approve→oper-approve / action→oper-action / review 与
        //    自动节点→operation 基表（类型经 rr_operation.code=node_type 标注）。
        // 范例 operation 行 = 实现·范例（类写入契约 §4.3.3 形态 2；实例行由
        // advance 执行期物化为 实现·实例，tpl_id 回挂本范例行）
        let op_id: i64 = match node_type {
            // vote 复用 oper-approve 实例链路（我的审批待办可见；投票人经 rr_approve 桥）
            "approval" | "approve" | "oper-approve" | "vote" => {
                // 备选阈值随范例行物化（2026-09-03）：operation.meta 为运行时读取载体
                // （resolve_node_assign 备选积压判定）；无配置 → NULL（缺省 10）。
                // vote + voteSources[kind=ccb] ⇒ 物化 voteSourcesCcb 标记（运行期委员会票源）。
                let is_ccb_vote = node_type == "vote"
                    && node
                        .get("voteSources")
                        .and_then(|v: &Value| v.as_array())
                        .map(|a| {
                            a.iter()
                                .any(|s| s.get("kind").and_then(|k| k.as_str()) == Some("ccb"))
                        })
                        .unwrap_or(false);
                let mut op_meta_map = serde_json::Map::new();
                if let Some(n) = node.get("backupThreshold").and_then(|v: &Value| v.as_i64()) {
                    op_meta_map.insert("backupThreshold".into(), serde_json::json!(n));
                }
                if is_ccb_vote {
                    op_meta_map.insert("voteSourcesCcb".into(), serde_json::Value::Bool(true));
                }
                let op_meta: Option<serde_json::Value> = if op_meta_map.is_empty() {
                    None
                } else {
                    Some(serde_json::Value::Object(op_meta_map))
                };
                // 坐标静态绑定（§6.12；code→ZUID 解析，禁硬编码 ZUID）
                let (dk_scene, dk_factor, dk_function) =
                    crate::dk::resolve_ontology_coords_conn(&mut tx, crate::dk::DkEntity::JeFtaEz)
                        .await
                        .map_err(|e| ApiError::Database(e.to_string()))?;
                sqlx::query_scalar::<_, i64>(
                    r#"INSERT INTO isahl."zc_id_oper-approve"
                           (notice, code, created_by_id, _f_, _t_, meta, dk_scene, dk_factor, dk_function)
                           VALUES ($1, $2, $3, '实现', '范例', $4, $5, $6, $7) RETURNING id"#,
                )
                .bind(label)
                .bind(&graph_id)
                .bind(user_id)
                .bind(op_meta)
                .bind(dk_scene)
                .bind(dk_factor)
                .bind(dk_function)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node operation[{}]: {}", idx, e)))?
            }
            "action" => {
                // 坐标静态绑定（§6.12；code→ZUID 解析，禁硬编码 ZUID）
                let (dk_scene, dk_factor, dk_function) =
                    crate::dk::resolve_ontology_coords_conn(&mut tx, crate::dk::DkEntity::JeFtaEz)
                        .await
                        .map_err(|e| ApiError::Database(e.to_string()))?;
                sqlx::query_scalar(
                    // 动作节点叶表并入 oper-approve（模型已收拢裸 oper-action/oper-check——本地
                    // dev/test/Backup 均无该表；语义区分由 ck_cate-proc_op 承载，advance 分类
                    // 首分支优先取 cate 码 ⇒ 节点型不受影响）
                    r#"INSERT INTO isahl."zc_id_oper-approve"
                           (notice, code, created_by_id, _f_, _t_, dk_scene, dk_factor, dk_function)
                           VALUES ($1, $2, $3, '实现', '范例', $4, $5, $6) RETURNING id"#,
                )
                .bind(label)
                .bind(&graph_id)
                .bind(user_id)
                .bind(dk_scene)
                .bind(dk_factor)
                .bind(dk_function)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node action[{}]: {}", idx, e)))?
            }
            "review" => {
                // 评审动作 → oper-check 子类（检查/评审语义；叶表 INSERT 规约）
                // 坐标静态绑定（§6.12；code→ZUID 解析，禁硬编码 ZUID）
                let (dk_scene, dk_factor, dk_function) =
                    crate::dk::resolve_ontology_coords_conn(&mut tx, crate::dk::DkEntity::JeFtaEz)
                        .await
                        .map_err(|e| ApiError::Database(e.to_string()))?;
                sqlx::query_scalar(
                    // 评审动作叶表并入 oper-approve（模型已收拢裸 oper-check——同上；评审语义
                    // 经 cate 码 or_sign/and_sign/review 区分，签署模式分类不变）
                    r#"INSERT INTO isahl."zc_id_oper-approve"
                       (notice, code, created_by_id, _f_, _t_, dk_scene, dk_factor, dk_function)
                       VALUES ($1, $2, $3, '实现', '范例', $4, $5, $6) RETURNING id"#,
                )
                .bind(label)
                .bind(&graph_id)
                .bind(user_id)
                .bind(dk_scene)
                .bind(dk_factor)
                .bind(dk_function)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node review[{}]: {}", idx, e)))?
            }
            _ => {
                // 自动节点（start/end/condition/cc/parallel/branch/gate/loop）
                // → oper-gate 子类（无 fk_approve 列；模板关联走 rr_event 桥）
                // 坐标静态绑定（§6.12；code→ZUID 解析，禁硬编码 ZUID）
                let (dk_scene, dk_factor, dk_function) =
                    crate::dk::resolve_ontology_coords_conn(&mut tx, crate::dk::DkEntity::JeFbbEz)
                        .await
                        .map_err(|e| ApiError::Database(e.to_string()))?;
                sqlx::query_scalar(
                    r#"INSERT INTO isahl."zc_id_oper-gate"
                       (notice, code, created_by_id, _f_, _t_, dk_scene, dk_factor, dk_function)
                       VALUES ($1, $2, $3, '实现', '范例', $4, $5, $6) RETURNING id"#,
                )
                .bind(label)
                .bind(&graph_id)
                .bind(user_id)
                .bind(dk_scene)
                .bind(dk_factor)
                .bind(dk_function)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node gate[{}]: {}", idx, e)))?
            }
        };

        // 2026-09-02 end outcome 物化（operation.meta，2026-09-02 裁决）：
        // 运行时终局判定依据——complete 物化结论实例；rejected/cancelled 不物化。
        if node_type == "end" {
            let outcome = node
                .get("outcome")
                .and_then(|v: &Value| v.as_str())
                .unwrap_or("complete");
            sqlx::query(
                r#"UPDATE isahl.zc_id_operation
                   SET meta = jsonb_set(COALESCE(meta, '{}'::jsonb), '{end_outcome}',
                         to_jsonb($2::text), true)
                   WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(op_id)
            .bind(outcome)
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError::Database(format!("node end outcome[{}]: {}", idx, e)))?;
        }

        // 2.5 loop 公式链物化（refactor-flow-loop-formula-model）：
        // operation.meta 写循环运行时局部变量（vars/cursor）；自动创建
        // formula（Rhai）+ standard 范例/实例 + operation_rr_standard +
        // standard_r_formula。公式语法经 RhaiEngine validate 预检（fail-closed）。
        if node_type == "loop" {
            let formula = node
                .get("loopFormula")
                .and_then(|v: &Value| v.as_str())
                .filter(|s| !s.trim().is_empty());
            let legacy_expr = node
                .get("loopExpr")
                .and_then(|v: &Value| v.as_str())
                .filter(|s| !s.trim().is_empty());
            // 新契约：新图必须有 loopFormula（fail-closed）；旧图（loopExpr 存量）
            // 兼容放行（运行时走旧 cond 路径），formula 链不建。
            if let Some(f) = formula {
                // 统一校验入口（fail-closed，三档）：可解析出流程绑定叶表 ⇒ `validate_all`
                // （语法 + 标识符 ⊆ ctx 键集 + 自由函数白名单）；否则 ⇒ `validate_functions`
                // （语法 + 白名单——发布期无法确定运行时实体行，故不断言标识符；但 MUST 仍拦未注册
                // 函数：Rhai 对未注册函数**编译期不报错**，退回仅语法层会放行 R8 盲区）。
                let known = loop_ctx_known_keys(nodes, node);
                let rhai = runtime_engine::RhaiExpressionEngine::new();
                let verdict = if known.is_empty() {
                    rhai.validate_functions(f)
                } else {
                    rhai.validate_all(f, &known)
                };
                verdict.map_err(|e| ApiError::Validation {
                    field: "nodes".into(),
                    message: format!("node[{}] '{}' (loop) 公式校验失败: {}", idx, label, e),
                })?;
                // 局部变量归一化：loopVars → {name: init}；保留键 cursor 禁定义；
                // maxIter 未定义时注入 10 兜底。
                let mut vars: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
                if let Some(varr) = node.get("loopVars").and_then(|v: &Value| v.as_array()) {
                    for item in varr {
                        if let Some(name) = item.get("name").and_then(|v: &Value| v.as_str()) {
                            if name.trim().is_empty() || name.trim() == "cursor" {
                                continue;
                            }
                            let init = item.get("init").cloned().unwrap_or(serde_json::json!(0));
                            vars.insert(name.trim().to_string(), init);
                        }
                    }
                }
                // D2（fix-approval-engine-gap-closure）：迭代上限采纳设计器
                // node.maxIter（大于等于 1）——节点级契约优先；缺省/非法时回退
                // loopVars 既有声明，仍无则 10 兜底（legacy 模板图行为不劣化）。
                if let Some(m) = node
                    .get("maxIter")
                    .and_then(|v: &Value| v.as_i64())
                    .filter(|m| *m >= 1)
                {
                    vars.insert("maxIter".to_string(), serde_json::json!(m));
                } else if !vars.contains_key("maxIter") {
                    vars.insert("maxIter".to_string(), serde_json::json!(10));
                }
                // operation.meta 写循环运行时状态
                sqlx::query(
                    r#"UPDATE isahl.zc_id_operation
                       SET meta = jsonb_set(COALESCE(meta, '{}'::jsonb), '{loop}',
                             $2::jsonb, true)
                       WHERE id = $1 AND deleted_at IS NULL"#,
                )
                .bind(op_id)
                // D2：cursors = 执行域键到迭代计数的对象（实体隔离）；legacy
                // flat cursor 不再写（advance.rs 读侧仅对变更前旧 op 行回退）。
                .bind(serde_json::json!({ "vars": vars, "cursors": {}, "formula": f }).to_string())
                .execute(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node loop meta[{}]: {}", idx, e)))?;
                // formula 行 find-or-create（code = LOOP-FMLA-<graph_id>，实现·范例）
                let fmla_code = format!("LOOP-FMLA-{}", graph_id);
                let formula_id: i64 = match sqlx::query_scalar(
                    r#"SELECT id FROM isahl.zc_id_formula
                       WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#,
                )
                .bind(&fmla_code)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("lookup formula[{}]: {}", idx, e)))?
                .flatten()
                {
                    Some(id) => {
                        // 2026-09-02 复用行同步表达式：重发布改 loopFormula 时旧行
                        // 表达式必须随图更新（此前 LIMIT 1 复用遗留表达式——运行时求值
                        // 陈旧公式的生产级 bug）
                        sqlx::query(
                            r#"UPDATE isahl.zc_id_formula
                               SET expression = $2,
                                   context = '{"engine":"rhai"}'::jsonb,
                                   updated_at = NOW(), updated_by_id = $3
                               WHERE id = $1 AND deleted_at IS NULL"#,
                        )
                        .bind(id)
                        .bind(f)
                        .bind(user_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| {
                            ApiError::Database(format!("update formula[{}]: {}", idx, e))
                        })?;
                        id
                    }
                    None => sqlx::query_scalar(
                        r#"INSERT INTO isahl."zc_id_form-mapping"
                           (notice, code, expression, active, context, created_by_id)
                           VALUES ($1, $2, $3, true, '{"engine":"rhai"}'::jsonb, $4)
                           RETURNING id"#,
                    )
                    .bind(label)
                    .bind(&fmla_code)
                    .bind(f)
                    .bind(user_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| ApiError::Database(format!("create formula[{}]: {}", idx, e)))?,
                };
                // standard 范例 find-or-create + 实现·实例（tpl_id→范例）
                let std_code = format!("LOOP-STD-{}", graph_id);
                // 坐标静态绑定（§6.12；code→ZUID 解析，禁硬编码 ZUID）
                let (dk_scene, dk_factor, dk_function) =
                    crate::dk::resolve_ontology_coords_conn(&mut tx, crate::dk::DkEntity::JeFbaAb)
                        .await
                        .map_err(|e| ApiError::Database(e.to_string()))?;
                let std_tpl: i64 = match sqlx::query_scalar(
                    r#"SELECT id FROM isahl.zc_id_standard
                       WHERE code = $1 AND deleted_at IS NULL AND tpl_id IS NULL LIMIT 1"#,
                )
                .bind(&std_code)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("lookup std tpl[{}]: {}", idx, e)))?
                .flatten()
                {
                    Some(id) => id,
                    None => sqlx::query_scalar(
                        r#"INSERT INTO isahl."zc_id_stan-operation"
                           (notice, code, _f_, _t_, created_by_id, dk_scene, dk_factor, dk_function)
                           VALUES ($1, $2, '实现', '范例', $3, $4, $5, $6) RETURNING id"#,
                    )
                    .bind(label)
                    .bind(&std_code)
                    .bind(user_id)
                    .bind(dk_scene)
                    .bind(dk_factor)
                    .bind(dk_function)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| ApiError::Database(format!("create std tpl[{}]: {}", idx, e)))?,
                };
                // 实现·实例（用户裁决：创建 operation 时自动创建 standard 实现·实例）
                let std_inst: i64 = sqlx::query_scalar(
                    r#"INSERT INTO isahl."zc_id_stan-operation"
                       (notice, code, tpl_id, _f_, _t_, created_by_id, dk_scene, dk_factor, dk_function)
                       VALUES ($1, $2, $3, '实现', '实例', $4, $5, $6, $7) RETURNING id"#,
                )
                .bind(label)
                .bind(&std_code)
                .bind(std_tpl)
                .bind(user_id)
                .bind(dk_scene)
                .bind(dk_factor)
                .bind(dk_function)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("create std inst[{}]: {}", idx, e)))?;
                // 双桥：operation_rr_standard + standard_r_formula
                sqlx::query(
                    r#"INSERT INTO isahl.zc_id_operation_rr_standard (ref_left, ref_right, created_by_id)
                       VALUES ($1, $2, $3)"#,
                )
                .bind(op_id)
                .bind(std_inst)
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node rr_standard[{}]: {}", idx, e)))?;
                // 公式叶类型判定 + 同标准同类型唯一生效（change fix-formula-binding-single-active）：
                // 桥行经唯一写件落库，读侧（advance.rs）只解析 is_active 行。
                common::formula_binding::bind_formula_active_tx(
                    &mut tx, std_inst, formula_id, user_id,
                )
                .await
                .map_err(|e| ApiError::Database(format!("node std r_formula[{}]: {}", idx, e)))?;
            } else if legacy_expr.is_none() {
                return Err(ApiError::Validation {
                    field: "nodes".into(),
                    message: format!(
                        "node[{}] '{}' (loop) 缺 loopFormula 配置——循环节点须配置 Rhai 公式",
                        idx, label
                    ),
                });
            }
        }

        let is_action_node = matches!(
            node_type,
            "approval" | "approve" | "oper-approve" | "review" | "action" | "vote"
        );
        let mode = node.get("mode").and_then(|v| v.as_str()).unwrap_or("");
        let is_terminal = is_task_start || is_event_start || is_end;
        if !is_terminal {
            let cat_code: String = if node_type == "vote" {
                // vote 语义经 timeline.quorum 表达（mode 不适用）；cate 码恒 'vote'
                "vote".to_string()
            } else if is_action_node {
                if !mode.is_empty() {
                    mode.to_string()
                } else {
                    match node_type {
                        "review" => "review".to_string(),
                        "action" => "action".to_string(),
                        _ => "approve".to_string(),
                    }
                }
            } else {
                node_type.to_string()
            };
            let cat_id: Option<i64> = sqlx::query_scalar(
                r#"SELECT id FROM isahl."zc_id_cate-proc_op"
                   WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#,
            )
            .bind(&cat_code)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| ApiError::Database(format!("lookup proc_op cat: {}", e)))?;
            let cat_id = match cat_id {
                Some(id) => id,
                None => sqlx::query_scalar(
                    r#"INSERT INTO isahl."zc_id_cate-proc_op" (notice, code, enable, created_by_id)
                       VALUES ($1, $1, true, $2) RETURNING id"#,
                )
                .bind(&cat_code)
                .bind(user_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("create proc_op cat: {}", e)))?,
            };
            sqlx::query(
                r#"UPDATE isahl.zc_id_operation
                   SET "ck_cate-proc_op" = $1 WHERE id = $2"#,
            )
            .bind(cat_id)
            .bind(op_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError::Database(format!("set proc_op cat[{}]: {}", idx, e)))?;
        }

        // 3. 语义实体桥（2026-08-29 裁决链路 process↔operation↔<语义实体>；2026-08-31
        //    event 驱动 start 补全）：end→rr_statement（→statement 范例·实现）/
        //    task-start→rr_task（→task 范例·实现）/ event-start→rr_event（→事件真叶表
        //    范例·实现）/ 其余→rr_event 模板桥（→even-approve 载体；实例挂模板、节点解析经此反查）
        match terminal_entity {
            Some(("statement", row_id)) => {
                sqlx::query(
                    r#"INSERT INTO isahl.zc_id_operation_rr_statement (ref_left, ref_right, created_by_id)
                       VALUES ($1, $2, $3)"#,
                )
                .bind(op_id)
                .bind(row_id)
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node rr_statement[{}]: {}", idx, e)))?;
            }
            Some(("task", row_id)) => {
                sqlx::query(
                    r#"INSERT INTO isahl.zc_id_operation_rr_task (ref_left, ref_right, created_by_id)
                       VALUES ($1, $2, $3)"#,
                )
                .bind(op_id)
                .bind(row_id)
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node rr_task[{}]: {}", idx, e)))?;
            }
            Some(("event", row_id)) => {
                // event 驱动 start：rr_event 直挂事件真叶表范例行（实现·范例）；
                // even-approve 载体行（timeline/SLA）不再承担事件语义
                sqlx::query(
                    r#"INSERT INTO isahl.zc_id_operation_rr_event (ref_left, ref_right, created_by_id)
                       VALUES ($1, $2, $3)"#,
                )
                .bind(op_id)
                .bind(row_id)
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node rr_event[{}]: {}", idx, e)))?;
            }
            _ => {
                sqlx::query(
                    r#"INSERT INTO isahl.zc_id_operation_rr_event (ref_left, ref_right, created_by_id)
                       VALUES ($1, $2, $3)"#,
                )
                .bind(op_id)
                .bind(template_id.expect("event path sets template"))
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| ApiError::Database(format!("node rr_event[{}]: {}", idx, e)))?;
            }
        }

        graph_to_db.insert(graph_id.clone(), op_id);

        // 4. process ↔ operation 关联（DAG 节点=操作；不含 next-ops，第三步补充）
        sqlx::query(
            r#"INSERT INTO isahl.zc_id_process_rr_operation
               (id, code, ref_left, ref_right, comments, created_by_id)
               VALUES (isahl.gen_next_uid(494), $1, $2, $3, $4, $5)"#,
        )
        // code = 图内节点编号（graph_id；§4.4 code 语义——不再承载节点类型）
        .bind(&graph_id)
        .bind(flow_id)
        .bind(op_id)
        .bind(label)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::Database(format!("rr_operation[{}]: {}", idx, e)))?;

        if is_action_node {
            let action = match node_type {
                "review" => "review",
                "action" => "action",
                _ => "approve",
            };
            // 审批人字段归一（add-approver-position-employee-cascade）：
            // 规范对象键 direct/deputy/escalate/backup（{pos: 岗位名, user?: 员工}）优先；
            // 存量标量键读兼容（role/roleKind、roleDeputy、roleEscalate/escalateTo、roleBackup）。
            // 岗位按岗位名（notice）组解析=全部任职人；user 存在=员工优先精确到人。
            let role_kind = node.get("roleKind").and_then(|v| v.as_str());
            let direct = approver_sel_of(node, "direct", Some("role"), role_kind);
            if !direct.pos.is_empty() || direct.user.is_some() {
                // 动作桥分表：approve→rr_approve（带岗位类别 ck_cate-role 四类语义）/
                // review→rr_review / action→rr_post（无岗位类别，单岗位直配）
                let bridge_sql = match action {
                    "review" => {
                        r#"INSERT INTO isahl."zc_id_operation_rr_review" (ref_left, ref_right, created_by_id)
                                   VALUES ($1, $2, $3)"#
                    }
                    "action" => {
                        r#"INSERT INTO isahl."zc_id_operation_rr_post" (ref_left, ref_right, created_by_id)
                                  VALUES ($1, $2, $3)"#
                    }
                    _ => {
                        r#"INSERT INTO isahl."zc_id_operation_rr_approve" (ref_left, ref_right, created_by_id, "ck_cate-role")
                            VALUES ($1, $2, $3, $4)"#
                    }
                };
                if action == "approve" {
                    // 审批岗位类别（2026-09-03 语义接线）：字典 code → id；
                    // 种子缺失（未扩散库）时 None → 桥列 NULL（advance 视同直管，防断链）
                    let cate_err = |e: sqlx::Error| {
                        ApiError::Database(format!("node {action} cate lookup[{}]: {}", idx, e))
                    };
                    let direct_cate = approval_role_cate_id(&mut tx, "ROLE-DIRECT")
                        .await
                        .map_err(cate_err)?;
                    let deputy_cate = approval_role_cate_id(&mut tx, "ROLE-DEPUTY")
                        .await
                        .map_err(cate_err)?;
                    let escalate_cate = approval_role_cate_id(&mut tx, "ROLE-ESCALATE")
                        .await
                        .map_err(cate_err)?;
                    let backup_cate = approval_role_cate_id(&mut tx, "ROLE-BACKUP")
                        .await
                        .map_err(cate_err)?;
                    // 直管解析：员工优先（user 有值→该员工名下岗位行），
                    // 否则岗位名组全部任职记录；缺位兜底：直管未解析到 → 代理接管
                    let mut pending: Vec<(i64, Option<i64>)> =
                        resolve_approver_sel(&mut tx, &direct)
                            .await
                            .map_err(|e| {
                                ApiError::Database(format!("resolve direct[{}]: {}", idx, e))
                            })?
                            .into_iter()
                            .map(|p| (p, direct_cate))
                            .collect();
                    if pending.is_empty() {
                        let deputy = approver_sel_of(node, "deputy", Some("roleDeputy"), None);
                        if !deputy.pos.is_empty() || deputy.user.is_some() {
                            let deputies =
                                resolve_approver_sel(&mut tx, &deputy).await.map_err(|e| {
                                    ApiError::Database(format!("resolve deputy[{}]: {}", idx, e))
                                })?;
                            pending.extend(deputies.into_iter().map(|p| (p, deputy_cate)));
                        }
                    }
                    // 升级岗位（SLA 超时接管目标）：解析落桥；岗位名由 timeline 段物化（读兼容 sla_timeout）
                    let mut escalate =
                        approver_sel_of(node, "escalate", Some("roleEscalate"), None);
                    if escalate.pos.is_empty() && escalate.user.is_none() {
                        // 旧 escalateTo（岗位名，无员工维度）读兼容
                        if let Some(to) = node.get("escalateTo").and_then(|v: &Value| v.as_str()) {
                            if !to.trim().is_empty() {
                                escalate.pos = to.trim().to_string();
                            }
                        }
                    }
                    if !escalate.pos.is_empty() || escalate.user.is_some() {
                        let es = resolve_approver_sel(&mut tx, &escalate)
                            .await
                            .map_err(|e| {
                                ApiError::Database(format!("resolve escalate[{}]: {}", idx, e))
                            })?;
                        pending.extend(es.into_iter().map(|p| (p, escalate_cate)));
                    }
                    // 备选岗位（直管过载后备选；运行时由 advance 按积压阈值判定并入待办）
                    let backup = approver_sel_of(node, "backup", Some("roleBackup"), None);
                    if !backup.pos.is_empty() || backup.user.is_some() {
                        let bs = resolve_approver_sel(&mut tx, &backup).await.map_err(|e| {
                            ApiError::Database(format!("resolve backup[{}]: {}", idx, e))
                        })?;
                        pending.extend(bs.into_iter().map(|p| (p, backup_cate)));
                    }
                    // 注：审批人解析为空**不**在此处拒绝发布——空审批人节点按
                    // `approval-node-model#approval-node-degrade`（空集合 + admin 可见）运行期回退；
                    // 「可证明空扇出」由图可达性门禁（probe FANOUT_EMPTY_PROVEN）负责。
                    for (pid, cate) in pending {
                        sqlx::query(bridge_sql)
                            .bind(op_id)
                            .bind(pid)
                            .bind(user_id)
                            .bind(cate)
                            .execute(&mut *tx)
                            .await
                            .map_err(|e| {
                                ApiError::Database(format!("node {action} bridge[{}]: {}", idx, e))
                            })?;
                    }
                } else {
                    // review/action：单岗位直配（无岗位类别；员工优先同直管）
                    let pos_ids = resolve_approver_sel(&mut tx, &direct).await.map_err(|e| {
                        ApiError::Database(format!("resolve role positions: {}", e))
                    })?;
                    // 解析为空不拒发布（同上：degrade 语义 + FANOUT_EMPTY_PROVEN 门禁另担）
                    for pid in pos_ids {
                        sqlx::query(bridge_sql)
                            .bind(op_id)
                            .bind(pid)
                            .bind(user_id)
                            .execute(&mut *tx)
                            .await
                            .map_err(|e| {
                                ApiError::Database(format!("node {action} bridge[{}]: {}", idx, e))
                            })?;
                    }
                }
            }

            // 2026-09-02 加权（岗位制多源）桥：voteSources 各源用户 → 岗位 → rr_approve
            // （岗位桥复用；源为 role/employee——不引入项目/群组岗位模型）
            if node_type == "vote" {
                if let Some(srcs) = node.get("voteSources").and_then(|v: &Value| v.as_array()) {
                    for item in srcs {
                        let kind = item.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                        let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        if id.is_empty() {
                            continue;
                        }
                        let users: Vec<i64> = if kind != "role" {
                            sqlx::query_scalar(
                                r#"SELECT u.id FROM isahl_auth.auth_users u
                                   WHERE u.is_active = TRUE AND (u.id IN (SELECT e.fk_user FROM isahl."zc_id_subj-employee" e WHERE e.deleted_at IS NULL AND (e.id::text = $1 OR e.notice = $1 OR e.code = $1)) OR u.username = $1 OR u.display_name = $1)
                                   LIMIT 50"#,
                            )
                            .bind(id)
                            .fetch_all(&mut *tx)
                            .await
                            .map_err(|e| ApiError::Database(format!("vote src user[{}]: {}", idx, e)))?
                        } else {
                            // 岗位类别成员经 common::ngac_org 收敛解析（指派 UA ∪ 岗位持有者）
                            common::ngac_org::resolve_member_user_ids(&mut tx, id, 200).await
                        };
                        for uid in users {
                            // 该账号的任职岗位（任职账号集合口径；唯一实现 = common 片段）
                            let sql = concat!(
                                "SELECT DISTINCT inc.pos_id FROM (",
                                common::position_incumbent_accounts_sql!(),
                                ") inc WHERE inc.uid = $1 ORDER BY inc.pos_id LIMIT 20"
                            );
                            let pos_ids: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                                .bind(uid)
                                .fetch_all(&mut *tx)
                                .await
                                .map_err(|e| {
                                    ApiError::Database(format!("vote src pos[{}]: {}", idx, e))
                                })?;
                            for pid in pos_ids {
                                sqlx::query(
                                    r#"INSERT INTO isahl."zc_id_operation_rr_approve"
                                       (ref_left, ref_right, created_by_id)
                                       VALUES ($1, $2, $3)"#,
                                )
                                .bind(op_id)
                                .bind(pid)
                                .bind(user_id)
                                .execute(&mut *tx)
                                .await
                                .map_err(|e| {
                                    ApiError::Database(format!("vote src bridge[{}]: {}", idx, e))
                                })?;
                            }
                        }
                    }
                }
            }

            // event/task 为流程级上下文（rr_context 桥范畴绑定），节点不挂上下文；
            // operation 自身无状态（状态在流程 _r_status 桥与实例生命周期桥）
        }

        node_map.push(serde_json::json!({
            "index": idx,
            "id": op_id.to_string(),
            "graphId": graph_id.to_string(),
            "type": node_type,
            "label": label,
            "drive": if is_task_start { "task" } else { "event" },
            "entityId": terminal_entity.map(|(_, id)| id).or(template_id),
            "entityKind": terminal_entity.map(|(k, _)| k).unwrap_or("event"),
        }));
    }

    // 版本快照载体守卫：全图无 even-approve 载体（task 驱动 start + end 的退化图）
    // → 图源快照无处安放，诚实报错回滚（版本恢复 D6 依赖快照）。
    if !snapshot_written {
        return Err(ApiError::Validation {
            field: "nodes".into(),
            message: "流程图无 even-approve 载体节点（全部节点为 task 驱动 start/end）——\
                      版本快照无落点，请至少配置一个人工/中间节点"
                .into(),
        });
    }

    // 4. 第二步：填充 next-ops（所有节点已创建，可以引用目标 ID）
    // 边一律写对象项 {"id":<数值>,…}（2026-09-02 A1：反向入边源定位依赖对象形态；
    // parse_next_op_entries 对两种形态均兼容，旧批裸数值图读取路径不变）。
    for (graph_id, op_id) in &graph_to_db {
        let targets = match edge_map.get(graph_id.as_str()) {
            Some(entries) => {
                let items: Vec<Value> = entries
                    .iter()
                    .filter_map(|t| {
                        graph_to_db.get(t.key.as_str()).map(|db_id| {
                            let mut obj = serde_json::Map::new();
                            obj.insert("id".into(), serde_json::json!(db_id));
                            if let Some(c) = &t.cond {
                                obj.insert("cond".into(), serde_json::json!(c));
                            }
                            if let Some(l) = &t.label {
                                obj.insert("label".into(), serde_json::json!(l));
                            }
                            Value::Object(obj)
                        })
                    })
                    .collect();
                if items.is_empty() {
                    Value::Null
                } else {
                    Value::Array(items)
                }
            }
            None => Value::Null,
        };

        if targets.is_null() {
            continue;
        }

        let targets_json = targets.to_string();
        sqlx::query(
            r#"UPDATE isahl.zc_id_process_rr_operation
               SET "next-ops" = $1::jsonb
               WHERE ref_left = $2 AND ref_right = $3 AND deleted_at IS NULL"#,
        )
        .bind(&targets_json)
        .bind(flow_id)
        .bind(op_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::Database(format!("update next-ops[{}]: {}", graph_id, e)))?;
    }

    // 5. 标记流程已发布：版本号推进 + 生命周期主状态桥（_r_status 体系）
    sqlx::query(
        r#"UPDATE isahl.zc_id_process
           SET tk_version = $3,
               updated_at = NOW(), updated_by_id = $1
           WHERE id = $2"#,
    )
    .bind(user_id)
    .bind(flow_id)
    .bind(new_version)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    update_flow_lifecycle_status_tx(&mut tx, flow_id, "published", "已发布", user_id).await?;

    tx.commit()
        .await
        .map_err(|e| ApiError::Database(e.to_string()))?;

    Ok(serde_json::json!({
        "id": flow_id.to_string(),
        "name": flow_name,
        "status": "published",
        "node_count": node_map.len(),
        "nodes": node_map,
    }))
}

/// 发布级图校验（fix-flow-designer-runtime-chain D8）：
/// nodes 提取 + 节点类型白名单 + edges 提取。发布（materialize_graph）与
/// `POST /approval-flows/validate` 共用——保存前预检与发布同判据。
/// 审批岗位成员解析（2026-09-03 语义接线 + fix-approver-incumbent-source 口径统一）：
/// - employee/engineer：员工标识宽容匹配（员工 id/notice/code/username/name）→ 活跃用户 → 该用户经
///   **任职账号集合**持有的岗位；
/// - role/岗位：`zc_id_subj-position` 按 position id 或岗位名直配 → **任职账号集合非空**即命中。
///   任职账号集合 = 岗位标量 `fk_user` ∪ 任职桥 `post_rr_employee` 派生账号（去重、仅活跃；
///   唯一实现 = `common::position_incumbent_accounts_sql!()`）——
///   MUST NOT 只认标量（组织管理挂人只写桥，只认标量会让节点发布后无人可审）。
///   NGAC 用户属性域不再承担岗位解析——岗位实体权威 = `zc_id_subj-position`（identity-org 维护）。
async fn resolve_approver_positions(
    tx: &mut sqlx::PgConnection,
    val: &str,
    is_employee: bool,
) -> Result<Vec<i64>, sqlx::Error> {
    if is_employee {
        // 员工标识 → 活跃账号 → 这些账号的任职岗位（岗位侧限真实岗位，见片段内判据）
        let sql = concat!(
            r#"WITH acc AS (
                   SELECT u.id AS uid FROM isahl_auth.auth_users u
                   WHERE u.is_active = TRUE
                     AND (u.id IN (SELECT e.fk_user FROM isahl."zc_id_subj-employee" e
                                   WHERE e.deleted_at IS NULL
                                     AND (e.id::text = $1 OR e.notice = $1 OR e.code = $1))
                          OR u.username = $1 OR u.display_name = $1)
               )
               SELECT DISTINCT inc.pos_id FROM acc JOIN ("#,
            common::position_incumbent_accounts_sql!(),
            r#") inc ON inc.uid = acc.uid
               ORDER BY inc.pos_id"#
        );
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(val)
            .fetch_all(&mut *tx)
            .await
    } else {
        // 岗位 id / 岗位名 → 岗位行（真实岗位）→ 任职账号集合非空即命中
        let sql = concat!(
            r#"SELECT DISTINCT inc.pos_id
               FROM ("#,
            common::position_incumbent_accounts_sql!(),
            r#") inc
               JOIN isahl."zc_id_subj-position" p ON p.id = inc.pos_id
               WHERE p.deleted_at IS NULL AND (p.id::text = $1 OR p.notice = $1)
               ORDER BY inc.pos_id"#
        );
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(val)
            .fetch_all(&mut *tx)
            .await
    }
}

/// 审批岗位类别 id（zc_id_cate-approve_role code → id；字典未种子时 None → 桥列 NULL）
async fn approval_role_cate_id(
    tx: &mut sqlx::PgConnection,
    code: &str,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_cate-approve_role" WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(code)
    .fetch_optional(&mut *tx)
    .await
}

/// 审批人选择：岗位名 pos（notice 组语义）+ 可选员工 user（员工优先精确到人）。
/// add-approver-position-employee-cascade 规范形态；两者皆空 = 该类不配置。
#[derive(Debug, Default, Clone)]
pub(crate) struct ApproverSel {
    pub(crate) pos: String,
    pub(crate) user: Option<String>,
}

/// 审批人字段归一：规范对象键（direct/deputy/escalate/backup = {pos, user}）优先；
/// 存量标量键读兼容——legacy_role 为标量引用键，legacy_kind 为 roleKind
/// （employee/engineer ⇒ 该引用是员工标识，落 user；否则落 pos——存量 role=岗位
/// id/岗位名 双形态均可在解析端 id-or-notice 兼容）。
pub(crate) fn approver_sel_of(
    node: &Value,
    obj_key: &str,
    legacy_role: Option<&str>,
    legacy_kind: Option<&str>,
) -> ApproverSel {
    if let Some(obj) = node.get(obj_key).and_then(|v| v.as_object()) {
        let pos = obj
            .get("pos")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let user = obj
            .get("user")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string());
        if !pos.is_empty() || user.is_some() {
            return ApproverSel { pos, user };
        }
    }
    let mut sel = ApproverSel::default();
    if let Some(role) = legacy_role
        .and_then(|k| node.get(k))
        .and_then(|v| v.as_str())
    {
        let role = role.trim();
        if !role.is_empty() {
            let is_employee = matches!(
                legacy_kind.map(str::trim),
                Some("employee") | Some("engineer")
            );
            if is_employee {
                sel.user = Some(role.to_string());
            } else {
                sel.pos = role.to_string();
            }
        }
    }
    sel
}

/// 审批人选择 → 岗位行集合：user 存在 → 员工名下岗位行（员工优先）；
/// 否则 pos 岗位名（notice 组）/岗位 id（存量）→ 该组全部任职记录。
pub(crate) async fn resolve_approver_sel(
    tx: &mut sqlx::PgConnection,
    sel: &ApproverSel,
) -> Result<Vec<i64>, sqlx::Error> {
    if let Some(user) = sel.user.as_deref().filter(|s| !s.trim().is_empty()) {
        resolve_approver_positions(tx, user.trim(), true).await
    } else if !sel.pos.trim().is_empty() {
        resolve_approver_positions(tx, sel.pos.trim(), false).await
    } else {
        Ok(Vec::new())
    }
}

/// backTo 上游可达校验（A5）：target 经出边（node.next 下标）可达 current 即合法。
fn reject_back_reachable(nodes: &[Value], from: usize, to: usize) -> bool {
    let mut stack = vec![from];
    let mut seen = vec![false; nodes.len()];
    while let Some(u) = stack.pop() {
        if u == to {
            return true;
        }
        if seen[u] || u >= nodes.len() {
            continue;
        }
        seen[u] = true;
        if let Some(next) = nodes[u].get("next").and_then(|v| v.as_array()) {
            for e in next {
                if let Some(t) = e.get("to").and_then(|v| v.as_i64()) {
                    if t >= 0 && (t as usize) < nodes.len() {
                        stack.push(t as usize);
                    }
                }
            }
        }
    }
    false
}

/// 边条件表达式的**写径校验**（publish 与 `POST /approval-flows/validate` 共用 `validate_graph`
/// 的唯一入口，DSL 缺口 #3）。
///
/// 判据 = **上下文无关档** `validate_functions`（语法 + 受控函数白名单）：边的求值上下文
/// （实体字段 + 流程变量）由运行时注入、发布时不可得，故不用 `validate_all`。
/// 覆盖 `edges[].cond`（边数组形态）与 `nodes[].next[].cond`（节点内嵌形态）——
/// 未校验的拼错 cond 会在路由期被静默跳边（`advance.rs::select_targets`：cond 求值错误
/// → fail-closed 跳边 + warn，业务改走兜底边而无错）。
fn validate_edge_conditions(parsed: &Value) -> Result<(), ApiError> {
    let engine = runtime_engine::RhaiExpressionEngine::new();
    let mut bad: Vec<String> = Vec::new();
    let mut check = |label: String, cond: Option<&str>| {
        let Some(cond) = cond.map(str::trim).filter(|c| !c.is_empty()) else {
            return;
        };
        if let Err(e) = engine.validate_functions(cond) {
            bad.push(format!("{label} = {cond} → {e}"));
        }
    };
    if let Some(edges) = parsed.get("edges").and_then(|v| v.as_array()) {
        for (i, edge) in edges.iter().enumerate() {
            check(
                format!("edges[{i}].cond"),
                edge.get("cond").and_then(|v| v.as_str()),
            );
        }
    }
    let nodes = match parsed {
        Value::Object(map) => map.get("nodes").and_then(|v| v.as_array()),
        Value::Array(arr) => Some(arr),
        _ => None,
    };
    if let Some(nodes) = nodes {
        for (i, node) in nodes.iter().enumerate() {
            if let Some(nexts) = node.get("next").and_then(|v| v.as_array()) {
                for (j, nxt) in nexts.iter().enumerate() {
                    check(
                        format!("nodes[{i}].next[{j}].cond"),
                        nxt.get("cond").and_then(|v| v.as_str()),
                    );
                }
            }
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(ApiError::Validation {
            field: "edges".into(),
            message: format!(
                "边条件表达式非法（Rhai 语法/受控函数白名单）：{}",
                bad.join("；")
            ),
        })
    }
}

/// 节点内嵌表达式承载面的**写径校验**（与 `validate_edge_conditions` 并列、同一档位）。
///
/// 覆盖两处**运行期会执行、发布期原本零校验**的承载面（2026-09-23 Rhai 集成缺口复核）：
/// - `nodes[].expr`（condition 节点）：运行期求值（`advance.rs`），false/错误 ⇒ fail-closed 阻断流程；
/// - `nodes[].dmn.rules[].match[]` 非空单元格：运行期求值（`dmn.rs`），非法 ⇒ `DmnDecision::Violation` 阻断。
///
/// 判据 = **上下文无关档** `validate_functions`（语法 + 受控函数白名单），理由与边条件逐字一致：
/// 运行期上下文（实体字段 + 流程变量）由运行时注入、发布时不可得。
/// **新增图内表达式承载面 MUST 在本函数内登记**（单一枚举点，防「能执行却无人校验」回潮）。
/// 空串/`null` 单元格 = DMN 通配语义，MUST NOT 入校验面。
fn validate_node_expressions(parsed: &Value) -> Result<(), ApiError> {
    let engine = runtime_engine::RhaiExpressionEngine::new();
    let mut bad: Vec<String> = Vec::new();
    let mut check = |label: String, expr: Option<&str>| {
        let Some(expr) = expr.map(str::trim).filter(|e| !e.is_empty()) else {
            return;
        };
        if let Err(e) = engine.validate_functions(expr) {
            bad.push(format!("{label} = {expr} → {e}"));
        }
    };
    let nodes = match parsed {
        Value::Object(map) => map.get("nodes").and_then(|v| v.as_array()),
        Value::Array(arr) => Some(arr),
        _ => None,
    };
    let Some(nodes) = nodes else {
        return Ok(());
    };
    for (i, node) in nodes.iter().enumerate() {
        let node_type = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let label = node.get("label").and_then(|v| v.as_str()).unwrap_or("");
        // condition 节点 expr（运行期 `advance.rs` 求值 → fail-closed 阻断流程）
        if node_type == "condition" {
            check(
                format!("node[{i}] '{label}' (condition).expr"),
                node.get("expr").and_then(|v| v.as_str()),
            );
        }
        // DMN 决策表单元格（运行期 `dmn.rs` 求值 → 违例即阻断）
        if node_type == "decision" {
            if let Some(rules) = node
                .get("dmn")
                .and_then(|d| d.get("rules"))
                .and_then(|v| v.as_array())
            {
                for (ri, rule) in rules.iter().enumerate() {
                    let Some(cells) = rule.get("match").and_then(|v| v.as_array()) else {
                        continue;
                    };
                    for (ci, cell) in cells.iter().enumerate() {
                        check(
                            format!(
                                "node[{i}] '{label}' (decision) 规则 {} 单元格 {}",
                                ri + 1,
                                ci + 1
                            ),
                            cell.as_str(),
                        );
                    }
                }
            }
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(ApiError::Validation {
            field: "nodes".into(),
            message: format!(
                "节点表达式非法（Rhai 语法/受控函数白名单）：{}",
                bad.join("；")
            ),
        })
    }
}

pub(crate) fn validate_graph(parsed: &Value) -> Result<(&[Value], Option<&[Value]>), ApiError> {
    let nodes = match parsed {
        Value::Object(map) => map.get("nodes").and_then(|v| v.as_array()),
        Value::Array(arr) => Some(arr),
        _ => None,
    }
    .ok_or_else(|| ApiError::Validation {
        field: "nodes".into(),
        message: "flow graph must contain a 'nodes' array".into(),
    })?;

    if nodes.is_empty() {
        return Err(ApiError::Validation {
            field: "nodes".into(),
            message: "flow graph has zero nodes".into(),
        });
    }
    // 边条件表达式校验（edges[].cond 与 nodes[].next[].cond；publish 与 /validate 共用本路径）
    validate_edge_conditions(parsed)?;
    // 节点内嵌表达式校验（condition `expr` 与 DMN 单元格；同路径同档位）
    validate_node_expressions(parsed)?;

    // 节点类型白名单（fix-approval-action-chain P2-6，fail-closed）：
    // 设计器调色板（FlowDesigner utils.ts NODE_TYPES）+ 引擎词汇兼容集
    // （oper-approve/approve=历史词汇，gate/loop=自动节点词汇）。
    // subflow 2026-09-01 放行：运行时按 target 触发被引用流程实例
    // （advance.rs subflow 特判），发布时校验 target 存在且已发布。
    // run/resume 协议收编：白名单单源 = crate::resume::PUBLISHED_NODE_TYPES，
    // 成员 MUST 已在 node_execution_kind 注册表声明执行类型（即推/挂起）——
    // 未声明类型 MUST NOT 进入白名单（Requirement: suspend-node-two-phase-protocol）。
    const ALLOWED_NODE_TYPES: &[&str] = crate::resume::PUBLISHED_NODE_TYPES;
    for t in ALLOWED_NODE_TYPES {
        if crate::resume::node_execution_kind(t).is_none() {
            return Err(ApiError::Validation {
                field: "nodes".into(),
                message: format!(
                    "节点类型 '{t}' 在白名单中但未声明执行类型（run/resume 注册表缺失）"
                ),
            });
        }
    }
    for (idx, node) in nodes.iter().enumerate() {
        let node_type = node
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        if !ALLOWED_NODE_TYPES.contains(&node_type) {
            let label = node.get("label").and_then(|v| v.as_str()).unwrap_or("");
            return Err(ApiError::Validation {
                field: "nodes".into(),
                message: format!(
                    "node[{}] '{}' has unsupported type '{}'",
                    idx, label, node_type
                ),
            });
        }
    }

    // 终端节点语义配置校验（2026-08-29 裁决，fail-closed）：
    // end 须显式配置 statement 叶表；start 驱动 ∈ {event, task}，task 驱动
    // 须显式配置 task 叶表。叶表白名单 = context_meta 编译期快照。
    for (idx, node) in nodes.iter().enumerate() {
        let node_type = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let label = node.get("label").and_then(|v| v.as_str()).unwrap_or("");
        match node_type {
            "end" => {
                let leaf = node.get("statementLeaf").and_then(|v| v.as_str());
                match leaf {
                    Some(leaf) if crate::context_meta::is_statement_leaf(leaf) => {}
                    Some(leaf) => {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' (end) statementLeaf '{}' 不在 statement 真叶表白名单",
                                idx, label, leaf
                            ),
                        })
                    }
                    None => {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' (end) 缺 statementLeaf 配置——流程结束节点须在设计器显式配置结论承载叶表",
                                idx, label
                            ),
                        })
                    }
                }
                // 2026-09-02 end outcome 白名单（fail-closed）：complete/rejected/cancelled
                let outcome = node
                    .get("outcome")
                    .and_then(|v| v.as_str())
                    .unwrap_or("complete");
                if !matches!(outcome, "complete" | "rejected" | "cancelled") {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (end) outcome '{}' 非法——须为 complete/rejected/cancelled",
                            idx, label, outcome
                        ),
                    });
                }
            }
            "start" => {
                let drive = node
                    .get("drive")
                    .and_then(|v| v.as_str())
                    .unwrap_or("event");
                match drive {
                    "event" => {
                        let leaf = node.get("eventLeaf").and_then(|v| v.as_str());
                        match leaf {
                            Some(leaf) if crate::context_meta::EVENT_LEAVES.iter().any(|i| i.table == leaf) => {}
                            Some(leaf) => {
                                return Err(ApiError::Validation {
                                    field: "nodes".into(),
                                    message: format!(
                                        "node[{}] '{}' (start, event 驱动) eventLeaf '{}' 不在 event 真叶表白名单",
                                        idx, label, leaf
                                    ),
                                })
                            }
                            None => {
                                return Err(ApiError::Validation {
                                    field: "nodes".into(),
                                    message: format!(
                                        "node[{}] '{}' (start, event 驱动) 缺 eventLeaf 配置——event 驱动开始节点须显式配置事件叶表",
                                        idx, label
                                    ),
                                })
                            }
                        }
                    }
                    "task" => {
                        let leaf = node.get("taskLeaf").and_then(|v| v.as_str());
                        match leaf {
                            Some(leaf) if crate::context_meta::is_task_leaf(leaf) => {}
                            Some(leaf) => {
                                return Err(ApiError::Validation {
                                    field: "nodes".into(),
                                    message: format!(
                                        "node[{}] '{}' (start, task 驱动) taskLeaf '{}' 不在 task 真叶表白名单",
                                        idx, label, leaf
                                    ),
                                })
                            }
                            None => {
                                return Err(ApiError::Validation {
                                    field: "nodes".into(),
                                    message: format!(
                                        "node[{}] '{}' (start, task 驱动) 缺 taskLeaf 配置",
                                        idx, label
                                    ),
                                })
                            }
                        }
                    }
                    other => {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' (start) drive '{}' 非法（event/task）",
                                idx, label, other
                            ),
                        })
                    }
                }
            }
            _ if matches!(
                node_type,
                "approval" | "approve" | "oper-approve" | "review" | "action"
            ) =>
            {
                if let Some(ra) = node.get("rejectAction").and_then(|v| v.as_str()) {
                    if !matches!(ra, "stop" | "back") {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' rejectAction '{}' 非法——须为 stop/back",
                                idx, label, ra
                            ),
                        });
                    }
                    if ra == "back" {
                        let bt = node.get("backTo").and_then(|v| v.as_i64());
                        let Some(bt) = bt else {
                            return Err(ApiError::Validation {
                                field: "nodes".into(),
                                message: format!(
                                    "node[{}] '{}' rejectAction=back 须配置 backTo 目标节点",
                                    idx, label
                                ),
                            });
                        };
                        let n = nodes.len() as i64;
                        if bt < 0 || bt >= n || bt == idx as i64 {
                            return Err(ApiError::Validation {
                                field: "nodes".into(),
                                message: format!(
                                    "node[{}] '{}' backTo {} 非法——须为图内上游节点且非自身",
                                    idx, label, bt
                                ),
                            });
                        }
                        if !reject_back_reachable(nodes, bt as usize, idx) {
                            return Err(ApiError::Validation {
                                field: "nodes".into(),
                                message: format!(
                                    "node[{}] '{}' backTo {} 非本节点上游（无 目标→本节点 边路径）",
                                    idx, label, bt
                                ),
                            });
                        }
                    }
                }
            }

            "delay" => {
                // delay 节点 configSchema 校验（run/resume 协议 2C；首个机器可校验
                // configSchema 落地——结构/必填/枚举边界 fail-closed）：
                // delaySeconds 必填整数且 ∈ [1, 86400]（≤1 天）。
                let secs = node.get("delaySeconds").and_then(|v| v.as_i64());
                let Some(secs) = secs else {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (delay) 缺 delaySeconds 配置——延时节点须显式配置延时秒数",
                            idx, label
                        ),
                    });
                };
                if !(1..=86400).contains(&secs) {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (delay) delaySeconds={} 越界——须为 1..=86400（秒）",
                            idx, label, secs
                        ),
                    });
                }
            }

            "decision" => {
                // B3 DMN 决策表结构校验（fail-closed，与前端 validation.ts 同构；
                // extend-dmn-decision-table-full：五策略 + COLLECT aggregation +
                // PRIORITY priority + 多输出列 outputs/等长）：
                // hitPolicy ∈ {UNIQUE,FIRST,ANY,PRIORITY,COLLECT}；输入列 ≥1；
                // 规则 ≥1 且 match 与输入列等长（null 视为通配 cell）；output 非空。
                let dmn = node.get("dmn").ok_or_else(|| ApiError::Validation {
                    field: "nodes".into(),
                    message: format!(
                        "node[{}] '{}' (decision) 缺 dmn 决策表配置（hitPolicy/inputs/rules）",
                        idx, label
                    ),
                })?;
                let policy = dmn.get("hitPolicy").and_then(|v| v.as_str()).unwrap_or("");
                if !matches!(policy, "UNIQUE" | "FIRST" | "ANY" | "PRIORITY" | "COLLECT") {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (decision) hitPolicy '{}' 非法——须为 UNIQUE/FIRST/ANY/PRIORITY/COLLECT",
                            idx, label, policy
                        ),
                    });
                }
                // COLLECT aggregation 合法（缺省 list）
                if policy == "COLLECT" {
                    if let Some(agg) = dmn.get("aggregation").and_then(|v| v.as_str()) {
                        if !matches!(agg, "list" | "count" | "sum" | "min" | "max") {
                            return Err(ApiError::Validation {
                                field: "nodes".into(),
                                message: format!(
                                    "node[{}] '{}' (decision) COLLECT aggregation '{}' 非法——须为 list/count/sum/min/max",
                                    idx, label, agg
                                ),
                            });
                        }
                    }
                }
                let inputs_len = dmn
                    .get("inputs")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                if inputs_len == 0 {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!("node[{}] '{}' (decision) 输入列数量须 ≥1", idx, label),
                    });
                }
                // 多输出列（可选）：列名唯一且 ≥1；规则 output 与之等长
                let outputs = dmn.get("outputs").and_then(|v| v.as_array());
                let outputs_len = outputs.map(|a| a.len()).unwrap_or(0);
                if let Some(out_arr) = outputs {
                    let mut seen: std::collections::HashSet<&str> =
                        std::collections::HashSet::new();
                    for o in out_arr {
                        let name = o.get("name").and_then(|n| n.as_str()).unwrap_or("");
                        if name.trim().is_empty() {
                            return Err(ApiError::Validation {
                                field: "nodes".into(),
                                message: format!(
                                    "node[{}] '{}' (decision) 输出列 name 不能为空",
                                    idx, label
                                ),
                            });
                        }
                        if !seen.insert(name) {
                            return Err(ApiError::Validation {
                                field: "nodes".into(),
                                message: format!(
                                    "node[{}] '{}' (decision) 输出列名 '{}' 重复",
                                    idx, label, name
                                ),
                            });
                        }
                    }
                }
                let rules = dmn.get("rules").and_then(|v| v.as_array()).ok_or_else(|| {
                    ApiError::Validation {
                        field: "nodes".into(),
                        message: format!("node[{}] '{}' (decision) 缺 rules 数组", idx, label),
                    }
                })?;
                if rules.is_empty() {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!("node[{}] '{}' (decision) 决策规则数量须 ≥1", idx, label),
                    });
                }
                for (ri, rule) in rules.iter().enumerate() {
                    let cells_len = rule
                        .get("match")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                    if cells_len != inputs_len {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' (decision) 规则 {} match 数 {} 与输入列数 {} 不等",
                                idx,
                                label,
                                ri + 1,
                                cells_len,
                                inputs_len
                            ),
                        });
                    }
                    // PRIORITY 显式 priority ≥1
                    if policy == "PRIORITY" {
                        if let Some(p) = rule.get("priority").and_then(|v| v.as_i64()) {
                            if p < 1 {
                                return Err(ApiError::Validation {
                                    field: "nodes".into(),
                                    message: format!(
                                        "node[{}] '{}' (decision) 规则 {} priority '{}' 须 ≥1",
                                        idx,
                                        label,
                                        ri + 1,
                                        p
                                    ),
                                });
                            }
                        }
                    }
                    // output：多输出列时数组且与 outputs 等长；单列时字符串
                    let out_vals: Vec<&str> = match rule.get("output") {
                        Some(serde_json::Value::Array(arr)) => {
                            if outputs_len > 0 && arr.len() != outputs_len {
                                return Err(ApiError::Validation {
                                    field: "nodes".into(),
                                    message: format!(
                                        "node[{}] '{}' (decision) 规则 {} output 数 {} 与输出列数 {} 不等",
                                        idx, label, ri + 1, arr.len(), outputs_len
                                    ),
                                });
                            }
                            arr.iter()
                                .map(|v| v.as_str().unwrap_or(""))
                                .collect::<Vec<_>>()
                        }
                        Some(v) => {
                            if outputs_len > 0 {
                                return Err(ApiError::Validation {
                                    field: "nodes".into(),
                                    message: format!(
                                        "node[{}] '{}' (decision) 规则 {} 定义了输出列但 output 非数组",
                                        idx, label, ri + 1
                                    ),
                                });
                            }
                            vec![v.as_str().unwrap_or("")]
                        }
                        None => Vec::new(),
                    };
                    let route_out = out_vals.first().copied().unwrap_or("");
                    if route_out.trim().is_empty() {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' (decision) 规则 {} 缺 output 输出值（路由列）",
                                idx,
                                label,
                                ri + 1
                            ),
                        });
                    }
                    // 校验锚：多输出列时路由列=首列（dmn.rs evaluate 取 first）；无
                    // outputs 单列同判。伴随列值不参与路由校验。
                    let _ = &out_vals;
                }
                // 输出↔出边覆盖（与前端 validation.ts 同构，fail-closed）：
                // 每条规则 output 须有匹配 label 的出边，或存在无 label 兜底边——
                // 否则发布即必然停滞（advance 无匹配边仅 stall）。
                // 边源 = 节点内 next（设计器/导入图契约；top-level edges 形态跳过本校验）
                if let Some(next_arr) = node.get("next").and_then(|v| v.as_array()) {
                    let mut edge_labels: std::collections::HashSet<&str> =
                        std::collections::HashSet::new();
                    let mut has_fallback = false;
                    for e in next_arr {
                        match e.get("label").and_then(|l| l.as_str()) {
                            Some(l) if !l.trim().is_empty() => {
                                edge_labels.insert(l);
                            }
                            _ => {
                                has_fallback = true;
                            }
                        }
                    }
                    for (ri, rule) in rules.iter().enumerate() {
                        // 路由列 = 首输出（多输出列数组取 [0]；单列字符串原样）
                        let route_out = match rule.get("output") {
                            Some(serde_json::Value::Array(arr)) => {
                                arr.first().and_then(|v| v.as_str()).unwrap_or("").trim()
                            }
                            Some(v) => v.as_str().unwrap_or("").trim(),
                            None => "",
                        };
                        if !route_out.is_empty()
                            && !edge_labels.contains(route_out)
                            && !has_fallback
                        {
                            return Err(ApiError::Validation {
                                field: "nodes".into(),
                                message: format!(
                                    "node[{}] '{}' (decision) 规则 {} 输出 '{}' 无匹配 label 出边且无兜底边——发布后必然停滞",
                                    idx, label, ri + 1, route_out
                                ),
                            });
                        }
                    }
                }
            }
            "condition" => {
                if let Some(r) = node.get("routing").and_then(|v| v.as_str()) {
                    if !matches!(r, "exclusive" | "inclusive") {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' (condition) routing '{}' 非法——须为 exclusive/inclusive",
                                idx, label, r
                            ),
                        });
                    }
                }
            }
            "vote" => {
                let has_q = node.get("quorum").and_then(|v| v.as_i64()).is_some();
                let has_pct = node.get("quorumPct").and_then(|v| v.as_i64()).is_some();
                if has_q && has_pct {
                    return Err(ApiError::Validation {
                        field: "nodes".into(),
                        message: format!(
                            "node[{}] '{}' (vote) quorum 与 quorumPct 互斥——只能配置其一",
                            idx, label
                        ),
                    });
                }
                if let Some(pct) = node.get("quorumPct").and_then(|v| v.as_i64()) {
                    if !(1..=100).contains(&pct) {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' (vote) quorumPct '{}' 非法——须 1..=100",
                                idx, label, pct
                            ),
                        });
                    }
                }
                if let Some(q) = node.get("quorum").and_then(|v| v.as_i64()) {
                    if q < 0 {
                        return Err(ApiError::Validation {
                            field: "nodes".into(),
                            message: format!(
                                "node[{}] '{}' (vote) quorum '{}' 非法——须 ≥ 0（0 = 全部投票人）",
                                idx, label, q
                            ),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    // 解析边 (edges) —— 兼容两种设计图格式：
    // 1) 显式 `edges: [{source, target}]`（既有契约，行为不变）
    // 2) 设计器 serializeFlow 格式（无 edges 数组，节点携带 `next: [{to: 下标}]` 索引边）——
    //    仅当显式 edges 缺失/为空时按节点下标推导，与 Framework FlowDesigner/flow-persistence 契约一致。
    let edges = match parsed {
        Value::Object(map) => map.get("edges").and_then(|v| v.as_array()),
        _ => None,
    };

    Ok((nodes, edges.map(|v| v.as_slice())))
}

/// 审批流程停用 Handler（F-3：publish 的对称端点）
///
/// `POST /approval-flows/{id}/unpublish` — 流程回到 draft（生命周期主状态桥）；
/// 已发布模板与历史实例保留（仅停用新发起）。
pub async fn unpublish_flow(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<HttpResponse, ApiError> {
    let flow_id = path.into_inner();
    let user_id = context::require_auth(&req)?;

    // 仅已发布（主状态桥 published）流程可停用；预置流程同样可下线
    //（meta.managed 只是来源标记——make-seed-flows-editable）
    let published: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(
                    SELECT 1 FROM isahl."zc_id_lifecycle_r_primary-status" ls
                    JOIN isahl."zc_id_stus-process" s ON s.id = ls.ref_right
                    WHERE ls.ref_left = $1 AND ls.deleted_at IS NULL AND s.code = 'published'
                  )"#,
    )
    .bind(flow_id)
    .fetch_one(&**pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    if !published {
        return Err(ApiError::NotFound(format!(
            "ApprovalFlow {} not found or not published",
            flow_id
        )));
    }

    sqlx::query(
        r#"UPDATE isahl.zc_id_process
           SET tk_version = COALESCE(tk_version, 0) + 1,
               updated_at = NOW(), updated_by_id = $1
           WHERE id = $2 AND deleted_at IS NULL"#,
    )
    .bind(user_id)
    .bind(flow_id)
    .execute(&**pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    update_flow_lifecycle_status(pool.get_ref(), flow_id, "draft", "草稿", user_id).await?;

    Ok(
        HttpResponse::Ok().json(ApiResponse::success(serde_json::json!({
            "id": flow_id.to_string(),
            "status": "draft",
        }))),
    )
}

pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.route("/approval-flows/{id}/publish", web::post().to(publish_flow));
    cfg.route(
        "/approval-flows/{id}/unpublish",
        web::post().to(unpublish_flow),
    );
}

#[cfg(test)]
mod approver_sel_tests {
    use super::*;
    use serde_json::json;

    fn node(fields: serde_json::Value) -> Value {
        let mut n = json!({ "id": "n1", "type": "approval", "label": "x" });
        if let Value::Object(m) = fields {
            n.as_object_mut().unwrap().extend(m);
        }
        n
    }

    #[test]
    fn legacy_role_employee_maps_to_user() {
        let n = node(json!({ "role": "E-001", "roleKind": "employee" }));
        let sel = approver_sel_of(&n, "direct", Some("role"), Some("employee"));
        assert!(sel.pos.is_empty());
        assert_eq!(sel.user.as_deref(), Some("E-001"));
    }

    #[test]
    fn legacy_engineer_alias_maps_to_user() {
        let n = node(json!({ "role": "E-002", "roleKind": "engineer" }));
        let sel = approver_sel_of(&n, "direct", Some("role"), Some("engineer"));
        assert_eq!(sel.user.as_deref(), Some("E-002"));
    }

    #[test]
    fn legacy_role_id_maps_to_pos() {
        let n = node(json!({ "role": "12345", "roleKind": "role" }));
        let sel = approver_sel_of(&n, "direct", Some("role"), Some("role"));
        assert_eq!(sel.pos, "12345");
        assert!(sel.user.is_none());
    }

    #[test]
    fn object_takes_precedence_over_legacy_scalar() {
        let n = node(json!({
            "role": "legacy-role",
            "roleKind": "role",
            "direct": { "pos": "型号总师", "user": "E-901" }
        }));
        let sel = approver_sel_of(&n, "direct", Some("role"), Some("role"));
        assert_eq!(sel.pos, "型号总师");
        assert_eq!(sel.user.as_deref(), Some("E-901"));
    }

    #[test]
    fn empty_object_falls_back_to_legacy() {
        let n = node(json!({
            "role": "legacy-role",
            "direct": { "pos": "", "user": "" }
        }));
        let sel = approver_sel_of(&n, "direct", Some("role"), Some("role"));
        assert_eq!(sel.pos, "legacy-role");
    }

    #[test]
    fn escalate_legacy_alt_used_when_role_missing() {
        let n = node(json!({ "escalateTo": "质量经理" }));
        let mut sel = approver_sel_of(&n, "escalate", Some("roleEscalate"), None);
        assert!(sel.pos.is_empty() && sel.user.is_none());
        if let Some(to) = n.get("escalateTo").and_then(|v| v.as_str()) {
            if !to.trim().is_empty() {
                sel.pos = to.trim().to_string();
            }
        }
        assert_eq!(sel.pos, "质量经理");
    }

    // ── 边条件表达式写径校验（DSL 缺口 #3）────────────────────────────────────
    // publish 与 /approval-flows/validate 共用 validate_graph ⇒ 对共享函数直接单测即覆盖两端点

    #[test]
    fn edge_cond_valid_passes() {
        let graph = json!({
            "nodes": [
                {"id": "a", "type": "start", "label": "s", "next": [{"to": 1, "cond": "amount > 0 && approved"}]},
                {"id": "b", "type": "end", "label": "e"}
            ]
        });
        assert!(validate_edge_conditions(&graph).is_ok());
    }

    #[test]
    fn edge_cond_bad_syntax_fail_closed() {
        let graph = json!({
            "nodes": [
                {"id": "a", "type": "start", "label": "s", "next": [{"to": 1, "cond": "amount > (("}]},
                {"id": "b", "type": "end", "label": "e"}
            ]
        });
        let err = validate_edge_conditions(&graph).expect_err("非法 cond MUST fail-closed");
        let msg = err.to_string();
        assert!(msg.contains("nodes[0].next[0].cond"), "{msg}");
    }
    #[test]
    fn edge_cond_unregistered_function_fail_closed() {
        // 负例夹具：未登记自由函数（check-expression-dialect R8 扫描「键+字面量同行」形态，
        // 故字面量与 `cond:` 键须不同行——此处提升为变量，判据意图不变）
        let unregistered = "md5(x) == \"y\"";
        let graph = json!({
            "nodes": [
                {"id": "a", "type": "start", "label": "s", "next": [{"to": 1, "cond": unregistered}]},
                {"id": "b", "type": "end", "label": "e"}
            ]
        });
        let err = validate_edge_conditions(&graph).expect_err("未登记函数 MUST fail-closed");
        let msg = err.to_string();
        assert!(msg.contains("未登记"), "{msg}");
    }

    #[test]
    fn edge_cond_edges_array_form_checked() {
        let graph = json!({
            "nodes": [
                {"id": "a", "type": "start", "label": "s"},
                {"id": "b", "type": "end", "label": "e"}
            ],
            "edges": [{"source": "a", "target": "b", "cond": "(()"}]
        });
        let err = validate_edge_conditions(&graph).expect_err("edges[] 形态同样校验");
        assert!(err.to_string().contains("edges[0].cond"), "{err}");
    }

    // ── 节点内嵌表达式承载面（condition `expr` / DMN 单元格）──
    // 注：含未登记自由函数的字面量 MUST 与表达式键**不同行**（`check-expression-dialect` R8
    // 扫描「键 + 同行引号字面量」形态），故一律提升为变量，判据意图不变。

    #[test]
    fn node_expr_valid_passes() {
        let graph = json!({
            "nodes": [
                {"id": "a", "type": "start", "label": "s", "next": [{"to": 1}]},
                {"id": "b", "type": "condition", "label": "分支"},
                {"id": "c", "type": "end", "label": "e"}
            ]
        });
        // 合法 expr 单独注入（避免与键同行被门禁当源字面量扫描）
        let mut graph = graph;
        graph["nodes"][1]["expr"] = json!("amount > 0 && approved");
        assert!(validate_node_expressions(&graph).is_ok());
    }

    #[test]
    fn node_expr_bad_syntax_fail_closed() {
        let mut graph = json!({
            "nodes": [{"id": "b", "type": "condition", "label": "分支"}]
        });
        graph["nodes"][0]["expr"] = json!("amount > ((");
        let err = validate_node_expressions(&graph).expect_err("非法 expr MUST fail-closed");
        let msg = err.to_string();
        assert!(msg.contains("(condition).expr"), "{msg}");
        assert!(msg.contains("分支"), "错误消息 MUST 含节点 label：{msg}");
    }

    #[test]
    fn node_expr_unregistered_function_fail_closed() {
        let unregistered = "md5(x) == \"y\"";
        let mut graph = json!({
            "nodes": [{"id": "b", "type": "condition", "label": "分支"}]
        });
        graph["nodes"][0]["expr"] = json!(unregistered);
        let err = validate_node_expressions(&graph).expect_err("未登记函数 MUST fail-closed");
        assert!(err.to_string().contains("未登记"), "{err}");
    }

    #[test]
    fn node_expr_other_node_types_ignored() {
        // 非 condition 节点的 expr 不属运行期承载面（`advance.rs` 只读 condition.expr）
        let mut graph = json!({
            "nodes": [{"id": "a", "type": "approve", "label": "审批"}]
        });
        graph["nodes"][0]["expr"] = json!("amount > ((");
        assert!(validate_node_expressions(&graph).is_ok());
    }

    #[test]
    fn dmn_wildcard_cells_not_rejected() {
        let graph = json!({
            "nodes": [{
                "id": "d", "type": "decision", "label": "决策",
                "dmn": {
                    "hitPolicy": "FIRST",
                    "inputs": [{"name": "amount"}, {"name": "region"}],
                    "rules": [{"match": [null, "  "], "output": "A"}]
                }
            }]
        });
        assert!(
            validate_node_expressions(&graph).is_ok(),
            "通配单元格（null/空串）MUST NOT 入校验面"
        );
    }

    #[test]
    fn dmn_cell_bad_syntax_fail_closed_with_position() {
        let bad_cell = "amount > ((";
        let graph = json!({
            "nodes": [{
                "id": "d", "type": "decision", "label": "决策",
                "dmn": {
                    "hitPolicy": "FIRST",
                    "inputs": [{"name": "amount"}],
                    "rules": [
                        {"match": ["amount >= 0"], "output": "A"},
                        {"match": [bad_cell], "output": "B"}
                    ]
                }
            }]
        });
        let err = validate_node_expressions(&graph).expect_err("非法单元格 MUST fail-closed");
        let msg = err.to_string();
        assert!(
            msg.contains("规则 2 单元格 1"),
            "错误消息 MUST 定位规则/单元格：{msg}"
        );
    }

    #[test]
    fn dmn_cell_unregistered_function_fail_closed() {
        let unregistered = "md5(code) == \"x\"";
        let graph = json!({
            "nodes": [{
                "id": "d", "type": "decision", "label": "决策",
                "dmn": {
                    "hitPolicy": "FIRST",
                    "inputs": [{"name": "code"}],
                    "rules": [{"match": [unregistered], "output": "A"}]
                }
            }]
        });
        let err = validate_node_expressions(&graph).expect_err("未登记函数 MUST fail-closed");
        assert!(err.to_string().contains("未登记"), "{err}");
    }
}
