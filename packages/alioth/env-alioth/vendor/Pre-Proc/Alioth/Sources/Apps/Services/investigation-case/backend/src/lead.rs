//! lead — 线索扩查（change `add-cta-investigation-evidence-loop` Task 7）。
//!
//! 语义（design D6 + delta「Lead investigation and evidence relevance」）：
//! - 线索落 `zc_id_even-issue`（`LD-` 码 + 独立静态坐标 `TX/FHA/↓_FA`）——与风险
//!   `RF-` 分区隔离，对象形态 timeline 永不满足 canonical 数组判据。
//! - **来源可追溯**：`timeline.sources` 记录目标类型/目标 id/（可见时解析的）版本；
//!   每个来源 MUST 对调用者可见，否则 404/400——**不以缺失或隐藏对象推断关系不存在**
//!   （绝不泄露不可见 id 的存在性）。
//! - 线索只表达调查方向，不生成违法/犯罪结论；状态码写 timeline（`zc_id_stus-event`
//!   线索码由 ns 种子供给，缺失 ⇒ 显式 degrade，不伪造解析成功）。
//! - 失控/升级迁移可创建线索，但创建是显式动作（迁移响应只给入口标志）。

use common::AliothError;
use crud::AliothRepository;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use alioth_service_exchange_ingest::simulated_row_exclusion;

use crate::repositories::{self, DictTable};
use crate::services::{RESOURCE_INVESTIGATION_CASES, RESOURCE_LEADS, RESOURCE_RISK_FINDINGS};

/// 线索初始状态码（`zc_id_stus-event` 族；行由 ns 种子供给，namespace 级）。
pub const LEAD_VERIFYING: &str = "lead-verifying";

/// 允许的线索来源资源类型（静态白名单；与注册面 ResourceTypeDef 同名）。
const LEAD_SOURCE_TYPES: &[&str] = &[
    RESOURCE_INVESTIGATION_CASES,
    RESOURCE_RISK_FINDINGS,
    "exchange_events",
    "source_artifacts",
    "content_fragments",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadSourceInput {
    /// 来源资源类型（静态白名单）。
    pub resource_type: Option<String>,
    /// 来源对象 id（string 承载）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub id: Option<i64>,
    /// 来源版本（事实版本/映射版本；可选）。
    pub version: Option<String>,
    /// 该来源与线索的关联说明。
    pub note: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateLeadRequest {
    /// 所属案件（string 承载；必须可见）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub case_id: Option<i64>,
    pub title: Option<String>,
    pub summary: Option<String>,
    /// 类别码（`zc_id_cate-issue` code；未供给 ⇒ NULL + 降级）。
    pub category_code: Option<String>,
    /// 关联风险发现（可选；必须可见）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub risk_finding_id: Option<i64>,
    /// 来源清单（至少一项）。
    #[serde(default)]
    pub sources: Vec<LeadSourceInput>,
    /// 复核/调查笔记（人读）。
    pub notes: Option<String>,
    /// 下一步调查动作。
    pub next_action: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadSourceDto {
    pub resource_type: String,
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub title: String,
    pub summary: Option<String>,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub case_id: Option<i64>,
    pub category_code: Option<String>,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub category: Option<i64>,
    pub category_resolved: bool,
    pub status: String,
    pub status_resolved: bool,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub risk_finding_id: Option<i64>,
    pub sources: Vec<LeadSourceDto>,
    pub notes: Option<String>,
    pub next_action: Option<String>,
    pub created_at: String,
    pub degrade: Vec<String>,
}

/// `POST /leads`：建线索（可见性先行 → 授权 → 落行）。
pub async fn create_lead(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    req: CreateLeadRequest,
) -> Result<LeadDto, AliothError> {
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AliothError::BadRequest("缺少 title（线索标题）".into()))?;
    let case_id = req
        .case_id
        .ok_or_else(|| AliothError::BadRequest("缺少 caseId（线索必须归属案件）".into()))?;
    if req.sources.is_empty() {
        return Err(AliothError::BadRequest(
            "缺少 sources（线索至少需要一项可见来源对象）".into(),
        ));
    }

    // 案件可见性（404 与不存在同形）。
    let case_visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_INVESTIGATION_CASES, "read")
            .await?
            .visible_ids;
    repositories::CaseRepository::new(pool.clone())
        .get_with_rls(case_id, case_visible.as_deref(), None)
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!("{RESOURCE_INVESTIGATION_CASES} {case_id} 不存在"))
        })?;

    common::permissions::require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_LEADS,
        0,
        "create",
        standalone,
    )
    .await?;

    let mut degrade: Vec<String> = Vec::new();

    // 关联风险（可选；不可见 ⇒ 404，不泄露存在性）。
    if let Some(risk_id) = req.risk_finding_id {
        let risk_visible =
            common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_RISK_FINDINGS, "read")
                .await?
                .visible_ids;
        if repositories::risk_finding_by_id(pool, risk_id, risk_visible.as_deref())
            .await?
            .is_none()
        {
            return Err(AliothError::NotFound(format!(
                "{RESOURCE_RISK_FINDINGS} {risk_id} 不存在"
            )));
        }
    }

    // 来源逐项可见性求交（每类型解析一次可见集）。
    let mut resolved_sources: Vec<LeadSourceDto> = Vec::with_capacity(req.sources.len());
    for source in &req.sources {
        let resource_type = source
            .resource_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AliothError::BadRequest("来源缺少 resourceType".into()))?;
        if !LEAD_SOURCE_TYPES.contains(&resource_type) {
            return Err(AliothError::BadRequest(format!(
                "不支持的线索来源类型 {resource_type}（允许：{}）",
                LEAD_SOURCE_TYPES.join(" / ")
            )));
        }
        let id = source
            .id
            .ok_or_else(|| AliothError::BadRequest("来源缺少 id".into()))?;
        let visible = common::ngac_org::resolve_visible_ids(pool, user_id, resource_type, "read")
            .await?
            .visible_ids;
        if !source_object_visible(pool, resource_type, id, visible.as_deref()).await? {
            return Err(AliothError::NotFound(format!(
                "线索来源 {resource_type} {id} 不存在或不可见"
            )));
        }
        resolved_sources.push(LeadSourceDto {
            resource_type: resource_type.to_string(),
            id,
            version: source.version.clone(),
            note: source.note.clone(),
        });
    }

    // 类别字典（行由模型级种子供给；缺失 ⇒ NULL + 显式降级）。
    let (category, category_code) = match req
        .category_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => (None, None),
        Some(code) => {
            let id = repositories::dict_id_by_code(pool, DictTable::Category, code).await?;
            if id.is_none() {
                degrade.push(format!(
                    "类别字典行 {code} 未供给（zc_id_cate-issue）⇒ ck_category 落空；行由模型级种子供给"
                ));
            }
            (id, Some(code.to_string()))
        }
    };

    let status = LEAD_VERIFYING;
    let status_id = repositories::dict_id_by_code(pool, DictTable::RiskStatus, status).await?;
    if status_id.is_none() {
        degrade.push(format!(
            "线索状态字典行 {status} 未供给（zc_id_stus-event）⇒ 状态未解析；行由 ns 种子供给"
        ));
    }

    let sources_json: Vec<serde_json::Value> = resolved_sources
        .iter()
        .map(|s| {
            serde_json::json!({
                "resourceType": s.resource_type,
                "id": s.id.to_string(),
                "version": s.version,
                "note": s.note,
            })
        })
        .collect();
    let timeline = serde_json::json!({
        "kind": "lead",
        "caseId": case_id.to_string(),
        "riskFindingId": req.risk_finding_id.map(|v| v.to_string()),
        "status": status,
        "statusResolved": status_id.is_some(),
        "sources": sources_json,
        "nextAction": req.next_action,
        "createdBy": format!("user:{user_id}"),
    });

    let row = repositories::insert_lead(
        pool,
        title,
        req.summary.as_deref(),
        category,
        timeline,
        user_id,
    )
    .await?;
    let _ = common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("{RESOURCE_LEADS}-{}", row.id),
            resource_type: RESOURCE_LEADS,
            resource_id: row.id,
            resource_identifier: row.code.as_deref(),
            created_by: Some(user_id),
            policy_class_name: None,
        },
    )
    .await;

    Ok(LeadDto {
        id: row.id,
        code: row.code,
        title: title.to_string(),
        summary: req.summary,
        case_id: Some(case_id),
        category_code,
        category,
        category_resolved: category.is_some(),
        status: status.to_string(),
        status_resolved: status_id.is_some(),
        risk_finding_id: req.risk_finding_id,
        sources: resolved_sources,
        notes: req.notes,
        next_action: req.next_action,
        created_at: row.created_at.to_rfc3339(),
        degrade,
    })
}

/// 来源对象存在且可见（按资源类型分派静态 SQL；不可见与不存在同形）。
async fn source_object_visible(
    pool: &PgPool,
    resource_type: &str,
    id: i64,
    visible: Option<&[i64]>,
) -> Result<bool, AliothError> {
    if visible.map(|v| !v.contains(&id)).unwrap_or(false) {
        return Ok(false);
    }
    let exists: Option<i64> = match resource_type {
        "exchange_events" => {
            sqlx::query_scalar(concat!(
                r#"SELECT id FROM isahl.zc_id_event WHERE id = $1 AND deleted_at IS NULL AND "#,
                simulated_row_exclusion!()
            ))
            .bind(id)
            .fetch_optional(pool)
            .await
        }
        "source_artifacts" => {
            sqlx::query_scalar(
                r#"SELECT id FROM ext_cta_source.source_artifact
                    WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(id)
            .fetch_optional(pool)
            .await
        }
        "content_fragments" => {
            sqlx::query_scalar(
                r#"SELECT id FROM ext_cta_extract.content_fragment
                    WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(id)
            .fetch_optional(pool)
            .await
        }
        RESOURCE_RISK_FINDINGS => {
            sqlx::query_scalar(
                r#"SELECT id FROM isahl."zc_id_even-issue"
                    WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'RF-%'"#,
            )
            .bind(id)
            .fetch_optional(pool)
            .await
        }
        RESOURCE_INVESTIGATION_CASES => {
            sqlx::query_scalar(concat!(
                r#"SELECT id FROM isahl."zc_id_prjt-inte_ctrl-case"
                    WHERE id = $1 AND deleted_at IS NULL AND "#,
                simulated_row_exclusion!()
            ))
            .bind(id)
            .fetch_optional(pool)
            .await
        }
        other => {
            return Err(AliothError::BadRequest(format!(
                "不支持的线索来源类型 {other}"
            )))
        }
    }
    .map_err(AliothError::from_sqlx)?;
    Ok(exists.is_some())
}

/// `GET /leads`：可见线索（可选 `caseId` 过滤）。
pub async fn list_leads(
    pool: &PgPool,
    user_id: i64,
    case_id: Option<i64>,
) -> Result<Vec<LeadDto>, AliothError> {
    let visible = common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_LEADS, "read")
        .await?
        .visible_ids;
    let rows = repositories::lead_rows(pool, visible.as_deref(), case_id).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let timeline = row.timeline.clone().unwrap_or(serde_json::Value::Null);
            let sources = timeline
                .get("sources")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            let resource_type = item.get("resourceType")?.as_str()?.to_string();
                            let id = item.get("id")?.as_str()?.parse::<i64>().ok()?;
                            Some(LeadSourceDto {
                                resource_type,
                                id,
                                version: item
                                    .get("version")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string),
                                note: item
                                    .get("note")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            LeadDto {
                id: row.id,
                code: row.code,
                title: row.name.clone().unwrap_or_default(),
                summary: None,
                case_id: timeline
                    .get("caseId")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<i64>().ok()),
                category_code: None,
                category: row.category,
                category_resolved: row.category.is_some(),
                status: timeline
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or(LEAD_VERIFYING)
                    .to_string(),
                status_resolved: timeline
                    .get("statusResolved")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                risk_finding_id: timeline
                    .get("riskFindingId")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<i64>().ok()),
                sources,
                notes: row.comments.clone(),
                next_action: timeline
                    .get("nextAction")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                created_at: row.created_at.to_rfc3339(),
                degrade: Vec::new(),
            }
        })
        .collect())
}
