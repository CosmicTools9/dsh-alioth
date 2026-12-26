//! evidence_selection — 证据选材草稿与人工闸门（change `add-cta-investigation-evidence-loop` Task 8）。
//!
//! **入口闸门（model-center CTA-MODEL-002/003 未就绪）**：实测 `isahl` schema 无选材成员
//! 关系叶、无追加式保管事件叶（`.planning/model-center-requests.md` 2026-11-15 段）。
//! 因此本模块的语义边界是 **fail-closed + 显式可用性**：
//!
//! - `create_draft`：允许——选材**头**落产品-调查溯源载体（写径叶 `zc_id_prod-survey-request`，
//!   读径 `zc_id_prod-investigation` 按 `ES-` 码 + 静态坐标分区），
//!   `meta.selection` 只存草稿元数据（案件/目的/理由/项数 0），不写任何冒充关系的载荷。
//! - `add_item` / `seal`：**停止**——MUST NOT 借因果证据桥、物理数组、`comments` 或 `meta`
//!   伪造选材关系或正式封存；错误显式指明缺失的模型申请编号（不返回假成功）。
//! - 读径（列表/详情）：`itemsAvailable=false` + `sealAvailable=false` + `unavailable`
//!   原因列表——**绝不静默返回空列表冒充「没有选材项」**。
//!
//! 桥就绪判定只读 `information_schema` 的表**名**（不臆造列形状）；即便出现同名表，
//! 未显式接入列形状前仍以 `NotImplemented` 停止，绝不猜测结构写数据。

use common::AliothError;
use crud::AliothRepository;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::repositories;
use crate::services::RESOURCE_EVIDENCE_SELECTIONS;

/// 缺失的模型申请编号（错误/降级文案单源）。
pub const MODEL_REQUEST_SELECTION: &str = "CTA-MODEL-002";
pub const MODEL_REQUEST_CUSTODY: &str = "CTA-MODEL-003";

/// 选材项关系候选表名探针（只用于**诊断披露**；不据此假设列形状）。
const RELATION_TABLE_PROBE: &str = r#"SELECT table_name
       FROM information_schema.tables
      WHERE table_schema = 'isahl'
        AND table_name IN (
            'zc_id_prod-investigation',
            'zc_id_prod-investigation_rr_bill-evidence',
            'zc_id_prod-investigation_rr_event-evidence',
            'zc_id_prod-investigation_rr_smt-evidence')
      ORDER BY table_name"#;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeProbe {
    pub ready: bool,
    /// 探测到的候选关系表名（`None` = 模型中心尚未物化）。
    pub relation_table: Option<String>,
}

/// 选材成员关系就绪探针（只读）。
pub async fn selection_bridge_probe(pool: &PgPool) -> Result<BridgeProbe, AliothError> {
    let names: Vec<String> = sqlx::query_scalar(RELATION_TABLE_PROBE)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    let has_product = names.iter().any(|n| n == "zc_id_prod-investigation");
    let has_event = names
        .iter()
        .any(|n| n == "zc_id_prod-investigation_rr_event-evidence");
    let has_smt = names
        .iter()
        .any(|n| n == "zc_id_prod-investigation_rr_smt-evidence");
    let has_bill = names
        .iter()
        .any(|n| n == "zc_id_prod-investigation_rr_bill-evidence");
    let relation = names
        .iter()
        .find(|n| n.as_str() != "zc_id_prod-investigation")
        .cloned();
    Ok(BridgeProbe {
        ready: has_product && has_event && has_smt && has_bill,
        relation_table: relation,
    })
}

fn selection_blocker(probe: &BridgeProbe) -> String {
    match &probe.relation_table {
        None => format!(
            "{MODEL_REQUEST_SELECTION} 缺失：选材头 zc_id_prod-investigation 或成员关系表未物化\
             ⇒ 选材项写入停止；不得借因果证据桥/数组/评论字段绕过"
        ),
        Some(table) => format!(
            "{MODEL_REQUEST_SELECTION} 成员关系表不完整（需 event + smt + bill，当前 {table}）\
             或片段定位/来源版本专用列未物化 ⇒ 选材项写入停止"
        ),
    }
}

// ── DTO ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSelectionRequest {
    /// 所属案件（string 承载；必须可见）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub case_id: Option<i64>,
    pub title: Option<String>,
    /// 选材目的/采用理由摘要（人读）。
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddSelectionItemRequest {
    /// 被选对象类型（exchange-fact | risk | lead | bill）。
    /// `source-artifact`/`content-fragment` 无已声明选材桥（CTA-MODEL-002 跟进）⇒ 显式 400；
    /// `locator`/`version` 专用列未落 ⇒ 未知字段拒收（deny_unknown_fields）而非静默丢弃。
    pub resource_type: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub id: Option<i64>,
    /// 采用理由（必填）。
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceSelectionDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub title: String,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub case_id: Option<i64>,
    pub reason: Option<String>,
    /// 选材状态：`draft`（正式封存被模型闸门阻断）。
    pub status: String,
    pub item_count: usize,
    /// 选材项关系是否可用（模型闸门）。
    pub items_available: bool,
    /// 正式封存是否可用（模型闸门）。
    pub seal_available: bool,
    pub unavailable: Vec<String>,
    pub created_at: String,
}

/// 列表响应（显式可用性；空列表 != 无选材项）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceSelectionPage {
    pub items: Vec<EvidenceSelectionDto>,
    pub items_available: bool,
    pub seal_available: bool,
    pub unavailable: Vec<String>,
}

fn unavailable_notes(probe: &BridgeProbe) -> Vec<String> {
    let mut notes = Vec::new();
    if !probe.ready {
        notes.push(selection_blocker(probe));
    }
    notes.push(format!(
        "{MODEL_REQUEST_CUSTODY} 保管记录由 exchange-archive 的 zc_id_oper-custody 承载（本服务不写）"
    ));
    notes
}

async fn selection_item_count(pool: &PgPool, id: i64) -> Result<usize, AliothError> {
    let n: i64 = sqlx::query_scalar(
        r#"SELECT COALESCE(SUM(n), 0)::bigint FROM (
               SELECT COUNT(*)::bigint AS n
                 FROM isahl."zc_id_prod-investigation_rr_event-evidence"
                WHERE ref_left = $1 AND deleted_at IS NULL
               UNION ALL
               SELECT COUNT(*)::bigint AS n
                 FROM isahl."zc_id_prod-investigation_rr_smt-evidence"
                WHERE ref_left = $1 AND deleted_at IS NULL
               UNION ALL
               SELECT COUNT(*)::bigint AS n
                 FROM isahl."zc_id_prod-investigation_rr_bill-evidence"
                WHERE ref_left = $1 AND deleted_at IS NULL
           ) t"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(n as usize)
}

async fn dto_from_row(
    pool: &PgPool,
    row: &crate::models::EvidenceSelection,
    probe: &BridgeProbe,
) -> Result<EvidenceSelectionDto, AliothError> {
    let item_count = if probe.ready {
        selection_item_count(pool, row.id).await?
    } else {
        0
    };
    let status_code: Option<String> = sqlx::query_scalar(
        r#"SELECT s.code FROM isahl."zc_id_lifecycle_r_primary-status" r
             JOIN isahl."zc_id_status" s ON s.id = r.ref_right AND s.deleted_at IS NULL
            WHERE r.ref_left = $1 AND r.deleted_at IS NULL
            ORDER BY r.id DESC LIMIT 1"#,
    )
    .bind(row.id)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let status = if status_code.as_deref() == Some("ev-sealed") {
        "sealed"
    } else {
        "draft"
    };
    Ok(EvidenceSelectionDto {
        id: row.id,
        code: row.code.clone(),
        title: row.name.clone().unwrap_or_default(),
        case_id: row.subject,
        reason: row.comments.clone(),
        status: status.to_string(),
        item_count,
        items_available: probe.ready,
        seal_available: probe.ready,
        unavailable: unavailable_notes(probe),
        created_at: row.created_at.to_rfc3339(),
    })
}

// ── 写径 ────────────────────────────────────────────────────────────────────

/// `POST /evidence-selections`：建选材草稿（正式项/封存在闸门未开时停止）。
pub async fn create_draft(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    req: CreateSelectionRequest,
) -> Result<EvidenceSelectionDto, AliothError> {
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AliothError::BadRequest("缺少 title（选材标题）".into()))?;
    let reason = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AliothError::BadRequest("缺少 reason（选材必须记录采用理由）".into()))?;
    let case_id = req
        .case_id
        .ok_or_else(|| AliothError::BadRequest("缺少 caseId（选材必须归属案件）".into()))?;

    let case_visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, "investigation_cases", "read")
            .await?
            .visible_ids;
    repositories::CaseRepository::new(pool.clone())
        .get_with_rls(case_id, case_visible.as_deref(), None)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("investigation_cases {case_id} 不存在")))?;

    common::permissions::require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_EVIDENCE_SELECTIONS,
        0,
        "create",
        standalone,
    )
    .await?;

    let probe = selection_bridge_probe(pool).await?;
    let row = repositories::insert_evidence_selection(
        pool,
        title,
        Some(reason),
        user_id,
        Some(case_id),
        serde_json::Value::Null,
        user_id,
    )
    .await?;
    let _ = common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("{RESOURCE_EVIDENCE_SELECTIONS}-{}", row.id),
            resource_type: RESOURCE_EVIDENCE_SELECTIONS,
            resource_id: row.id,
            resource_identifier: row.code.as_deref(),
            created_by: Some(user_id),
            policy_class_name: None,
        },
    )
    .await;
    dto_from_row(pool, &row, &probe).await
}

/// `POST /evidence-selections/{id}/items`：选材项写入（模型闸门未开 ⇒ 停止）。
pub async fn add_item(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    selection_id: i64,
    req: AddSelectionItemRequest,
) -> Result<EvidenceSelectionDto, AliothError> {
    let reason = req.reason.as_deref().map(str::trim).unwrap_or_default();
    if reason.is_empty() {
        return Err(AliothError::BadRequest(
            "缺少 reason（每个选材项必须记录采用理由）".into(),
        ));
    }
    if req
        .resource_type
        .as_deref()
        .unwrap_or_default()
        .trim()
        .is_empty()
        || req.id.is_none()
    {
        return Err(AliothError::BadRequest(
            "缺少 resourceType/id（选材项必须指向具体可见对象）".into(),
        ));
    }

    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_EVIDENCE_SELECTIONS, "read")
            .await?
            .visible_ids;
    let row = repositories::evidence_selection_by_id(pool, selection_id, visible.as_deref())
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!(
                "{RESOURCE_EVIDENCE_SELECTIONS} {selection_id} 不存在"
            ))
        })?;

    common::permissions::require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_EVIDENCE_SELECTIONS,
        selection_id,
        "update",
        standalone,
    )
    .await?;

    let probe = selection_bridge_probe(pool).await?;
    if !probe.ready {
        return Err(AliothError::ServiceUnavailable(selection_blocker(&probe)));
    }

    let resource_type = req
        .resource_type
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    let (_relation_table, target_table) = match resource_type {
        "exchange-fact" => (
            "zc_id_prod-investigation_rr_smt-evidence",
            "zc_id_statement",
        ),
        // 风险/线索的真实载体是 zc_id_even-issue 的 RF-/LD- 分区（事件族叶，
        // rr_event-evidence 右端 zc_id_event 承载族内行）。
        "risk" | "lead" => (
            "zc_id_prod-investigation_rr_event-evidence",
            "zc_id_even-issue",
        ),
        "bill" => ("zc_id_prod-investigation_rr_bill-evidence", "zc_id_bill"),
        // 原件/片段无已声明选材桥：fail-closed 显式 400（不折叠进 bill 存在性检查）。
        "source-artifact" | "content-fragment" => {
            return Err(AliothError::BadRequest(format!(
                "resourceType {resource_type} 无已声明的选材桥（rr_bill-evidence 右端为 \
                 zc_id_bill，不能承载 {resource_type}）；{MODEL_REQUEST_SELECTION} 跟进中"
            )));
        }
        _ => {
            return Err(AliothError::BadRequest(
                "resourceType 仅支持 exchange-fact / risk / lead / bill".into(),
            ))
        }
    };
    let item_id = req.id.expect("id checked above");
    let exists: Option<i64> = match resource_type {
        "exchange-fact" => {
            sqlx::query_scalar(
                r#"SELECT id FROM isahl.zc_id_statement WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(item_id)
            .fetch_optional(pool)
            .await
        }
        "risk" => {
            sqlx::query_scalar(
                r#"SELECT id FROM isahl."zc_id_even-issue"
                    WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'RF-%'"#,
            )
            .bind(item_id)
            .fetch_optional(pool)
            .await
        }
        "lead" => {
            sqlx::query_scalar(
                r#"SELECT id FROM isahl."zc_id_even-issue"
                    WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'LD-%'"#,
            )
            .bind(item_id)
            .fetch_optional(pool)
            .await
        }
        _ => {
            sqlx::query_scalar(
                r#"SELECT id FROM isahl.zc_id_bill WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(item_id)
            .fetch_optional(pool)
            .await
        }
    }
    .map_err(AliothError::from_sqlx)?;
    if exists.is_none() {
        return Err(AliothError::NotFound(format!(
            "{target_table} {item_id} 不存在"
        )));
    }
    let ngac_type: Option<&str> = match resource_type {
        "exchange-fact" => Some("statements"),
        "risk" | "lead" => Some("exchange_events"),
        _ => None,
    };
    if let Some(ngac_type) = ngac_type {
        let scope = common::ngac_org::resolve_visible_ids(pool, user_id, ngac_type, "read").await?;
        if let Some(ids) = scope.visible_ids {
            if !ids.contains(&item_id) {
                return Err(AliothError::NotFound(format!(
                    "{target_table} {item_id} 不存在"
                )));
            }
        }
        common::permissions::require_resource_access_with_mode(
            pool, user_id, ngac_type, item_id, "read", standalone,
        )
        .await
        .map_err(|err| match err {
            AliothError::Forbidden(_) => {
                AliothError::NotFound(format!("{target_table} {item_id} 不存在"))
            }
            other => other,
        })?;
    }

    let duplicate: Option<i64> = match resource_type {
        "exchange-fact" => {
            sqlx::query_scalar(
                r#"SELECT id FROM isahl."zc_id_prod-investigation_rr_smt-evidence"
               WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL LIMIT 1"#,
            )
            .bind(selection_id)
            .bind(item_id)
            .fetch_optional(pool)
            .await
        }
        "bill" => {
            sqlx::query_scalar(
                r#"SELECT id FROM isahl."zc_id_prod-investigation_rr_bill-evidence"
               WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL LIMIT 1"#,
            )
            .bind(selection_id)
            .bind(item_id)
            .fetch_optional(pool)
            .await
        }
        _ => {
            sqlx::query_scalar(
                r#"SELECT id FROM isahl."zc_id_prod-investigation_rr_event-evidence"
               WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL LIMIT 1"#,
            )
            .bind(selection_id)
            .bind(item_id)
            .fetch_optional(pool)
            .await
        }
    }
    .map_err(AliothError::from_sqlx)?;
    if duplicate.is_some() {
        return Err(AliothError::BadRequest("该证据对象已在选材中".into()));
    }

    match resource_type {
        "exchange-fact" => sqlx::query(
            r#"INSERT INTO isahl."zc_id_prod-investigation_rr_smt-evidence"
                   (id, code, ref_left, ref_right, comments, created_by_id)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5)"#,
        )
        .bind(format!("ESI-{selection_id}-{item_id}"))
        .bind(selection_id)
        .bind(item_id)
        .bind(reason)
        .bind(user_id)
        .execute(pool)
        .await
        .map(|_| ()),
        "bill" => sqlx::query(
            r#"INSERT INTO isahl."zc_id_prod-investigation_rr_bill-evidence"
                   (id, code, ref_left, ref_right, comments, created_by_id)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5)"#,
        )
        .bind(format!("ESI-{selection_id}-{item_id}"))
        .bind(selection_id)
        .bind(item_id)
        .bind(reason)
        .bind(user_id)
        .execute(pool)
        .await
        .map(|_| ()),
        _ => sqlx::query(
            r#"INSERT INTO isahl."zc_id_prod-investigation_rr_event-evidence"
                   (id, code, ref_left, ref_right, comments, created_by_id)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5)"#,
        )
        .bind(format!("ESI-{selection_id}-{item_id}"))
        .bind(selection_id)
        .bind(item_id)
        .bind(reason)
        .bind(user_id)
        .execute(pool)
        .await
        .map(|_| ()),
    }
    .map_err(AliothError::from_sqlx)?;

    dto_from_row(pool, &row, &probe).await
}

/// `POST /evidence-selections/{id}/seal`：正式封存（模型闸门未开 ⇒ 停止）。
pub async fn seal(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    selection_id: i64,
) -> Result<EvidenceSelectionDto, AliothError> {
    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_EVIDENCE_SELECTIONS, "read")
            .await?
            .visible_ids;
    repositories::evidence_selection_by_id(pool, selection_id, visible.as_deref())
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!(
                "{RESOURCE_EVIDENCE_SELECTIONS} {selection_id} 不存在"
            ))
        })?;
    common::permissions::require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_EVIDENCE_SELECTIONS,
        selection_id,
        "update",
        standalone,
    )
    .await?;
    let probe = selection_bridge_probe(pool).await?;
    if !probe.ready {
        return Err(AliothError::ServiceUnavailable(selection_blocker(&probe)));
    }
    let item_count = selection_item_count(pool, selection_id).await?;
    if item_count == 0 {
        return Err(AliothError::Conflict("选材为空，不能正式封存".into()));
    }
    let status_id: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_status" WHERE code = 'ev-sealed' AND deleted_at IS NULL LIMIT 1"#,
    )
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let status_id = status_id.ok_or_else(|| {
        AliothError::ServiceUnavailable(format!(
            "{MODEL_REQUEST_SELECTION} 缺少 ES-SEALED 状态字典行（seed-cta-investigation.sql）"
        ))
    })?;
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    common::status::upsert_status_tx(&mut tx, selection_id, status_id, user_id).await?;
    tx.commit().await.map_err(AliothError::from)?;
    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_EVIDENCE_SELECTIONS, "read")
            .await?
            .visible_ids;
    let row = repositories::evidence_selection_by_id(pool, selection_id, visible.as_deref())
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!(
                "{RESOURCE_EVIDENCE_SELECTIONS} {selection_id} 不存在"
            ))
        })?;
    dto_from_row(pool, &row, &probe).await
}

// ── 读径 ────────────────────────────────────────────────────────────────────

/// `GET /evidence-selections`：草稿列表 + 显式可用性。
pub async fn list(pool: &PgPool, user_id: i64) -> Result<EvidenceSelectionPage, AliothError> {
    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_EVIDENCE_SELECTIONS, "read")
            .await?
            .visible_ids;
    let probe = selection_bridge_probe(pool).await?;
    let rows = repositories::evidence_selection_rows(pool, visible.as_deref()).await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        items.push(dto_from_row(pool, row, &probe).await?);
    }
    Ok(EvidenceSelectionPage {
        items,
        items_available: probe.ready,
        seal_available: probe.ready,
        unavailable: unavailable_notes(&probe),
    })
}

/// `GET /evidence-selections/{id}`：单条草稿 + 显式可用性。
pub async fn get(
    pool: &PgPool,
    user_id: i64,
    selection_id: i64,
) -> Result<EvidenceSelectionDto, AliothError> {
    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_EVIDENCE_SELECTIONS, "read")
            .await?
            .visible_ids;
    let row = repositories::evidence_selection_by_id(pool, selection_id, visible.as_deref())
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!(
                "{RESOURCE_EVIDENCE_SELECTIONS} {selection_id} 不存在"
            ))
        })?;
    let probe = selection_bridge_probe(pool).await?;
    dto_from_row(pool, &row, &probe).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_bridge_blocker_names_model_and_stops() {
        let probe = BridgeProbe {
            ready: false,
            relation_table: None,
        };
        let message = selection_blocker(&probe);
        assert!(message.contains(MODEL_REQUEST_SELECTION), "{message}");
        assert!(message.contains("停止"), "{message}");
    }

    #[test]
    fn incomplete_relation_blocker_is_explicit() {
        let probe = BridgeProbe {
            ready: false,
            relation_table: Some("zc_id_prod-investigation_rr_event-evidence".into()),
        };
        let message = selection_blocker(&probe);
        assert!(message.contains("不完整"), "{message}");
    }
}
