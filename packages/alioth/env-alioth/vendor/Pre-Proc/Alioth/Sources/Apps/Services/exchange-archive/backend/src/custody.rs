//! custody — 追加式证据保管链（change `add-cta-investigation-evidence-loop` Task 8）。
//!
//! 载体 = `zc_id_oper-custody`（CTA-MODEL-009 裁决）；证据对象经已声明桥表关联：
//! `zc_id_operation_rr_event`（ref_left=保管记录，ref_right=事件）或
//! `zc_id_operation_rr_statement`（ref_left=保管记录，ref_right=交易凭据）。
//! 链序走 `fk_previous`，动作落 `notice`、理由落 `comments`；**不使用 meta JSON 作链键**。
//!
//! - [`CustodyStore::append`]：三表齐备才写；否则显式 `ServiceUnavailable`，绝不落半条事件。
//! - [`CustodyStore::list`]：`available=false` + 原因，**绝不静默空列表**。

use common::permissions::require_resource_access_with_mode;
use common::AliothError;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

use crate::services::RESOURCE_CUSTODY_EVENTS;

/// 缺失的模型申请编号（错误/降级文案单源）。
pub const MODEL_REQUEST_CUSTODY: &str = "CTA-MODEL-009";

/// 坐标三元组（custody-chain / archive-vault 块声明 = JA/GFA/↓_KA；§6.12 声明即必须）。
const CUSTODY_COORD: (&str, &str, &str) = ("JA", "GFA", "↓_KA");

/// 保管事件叶 + 证据桥探针（三者齐备才可写）。
const CUSTODY_TABLE_PROBE: &str = r#"SELECT table_name
       FROM information_schema.tables
      WHERE table_schema = 'isahl'
        AND table_name IN (
            'zc_id_oper-custody',
            'zc_id_operation_rr_event',
            'zc_id_operation_rr_statement')
      ORDER BY table_name"#;

/// 保管事件动作码（模型就绪后由专用动作字典族承载；当前仅用于请求校验）。
const ACTIONS: &[&str] = &[
    "acquired",
    "sealed",
    "processed",
    "reviewed",
    "transferred",
    "exported",
    "verified",
    "corrected",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustodyProbe {
    pub ready: bool,
    /// 探测到的候选事件叶（`None` = 模型中心尚未物化）。
    pub event_table: Option<String>,
}

/// 保管事件叶就绪探针（只读）。
pub async fn custody_probe(pool: &PgPool) -> Result<CustodyProbe, AliothError> {
    let names: Vec<String> = sqlx::query_scalar(CUSTODY_TABLE_PROBE)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    let has_custody = names.iter().any(|n| n == "zc_id_oper-custody");
    let has_event = names.iter().any(|n| n == "zc_id_operation_rr_event");
    let has_statement = names.iter().any(|n| n == "zc_id_operation_rr_statement");
    Ok(CustodyProbe {
        ready: has_custody && has_event && has_statement,
        event_table: names.first().cloned(),
    })
}

/// 保管链不可用原因（错误与读径共用，单源）。
pub fn custody_unavailable_reason(probe: &CustodyProbe) -> String {
    match &probe.event_table {
        None => format!(
            "{MODEL_REQUEST_CUSTODY} 缺失：保管表或证据桥（operation_rr_event / operation_rr_statement）未物化\
             ⇒ 保管事件追加停止"
        ),
        Some(table) => format!(
            "{MODEL_REQUEST_CUSTODY} 保管表 {table} 已出现，但保管表/证据桥未齐备或列契约未接入\
             ⇒ 保管事件追加停止"
        ),
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustodyAppendRequest {
    /// 证据对象 id（string 承载；事件族行或 statement 事实行）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub evidence_id: Option<i64>,
    /// 证据对象类型（已声明桥：`event` | `exchange-fact` | `statement`；
    /// source-artifact/content-fragment/evidence-selection 无已声明证据桥 ⇒ 显式 400）。
    pub evidence_type: Option<String>,
    /// 动作码（acquired/sealed/processed/reviewed/transferred/exported/verified/corrected）。
    pub action: Option<String>,
    /// 理由（人读；必填）。
    pub reason: Option<String>,
    /// 被修正事件的 id（action=corrected 必填；须为同证据对象当前链头）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub corrects_event_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustodyEventDto {
    /// 事件行 id（字符串承载；corrected 的 correctsEventId 引用此值）。
    pub id: String,
    pub seq: u64,
    pub at: String,
    pub action: String,
    pub actor: String,
    pub evidence_id: String,
    pub evidence_type: String,
    pub reason: String,
    /// 修正链派生：链上以本事件为 fk_previous 的 corrected 事件 id（无 ⇒ null）。
    /// 状态列到位前的显式 superseded 表达（CTA-MODEL-009 跟进）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
}

/// 保管链读页（显式可用性；空列表 != 无保管事件）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustodyPage {
    pub items: Vec<CustodyEventDto>,
    pub available: bool,
    pub unavailable: Vec<String>,
}

/// 追加式保管存储（append 只追加；普通 update/delete 无路由）。
pub struct CustodyStore<'a> {
    pool: &'a PgPool,
}

impl<'a> CustodyStore<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// 追加保管事件：先授权实际写集，再在模型闸门未开时 fail-closed。
    pub async fn append(
        &self,
        user_id: i64,
        standalone: bool,
        req: CustodyAppendRequest,
    ) -> Result<CustodyEventDto, AliothError> {
        let evidence_id = req
            .evidence_id
            .ok_or_else(|| AliothError::BadRequest("缺少 evidenceId（保管对象）".into()))?;
        let evidence_type = req
            .evidence_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AliothError::BadRequest("缺少 evidenceType（保管对象类型）".into()))?;
        let action = req
            .action
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AliothError::BadRequest("缺少 action（保管动作码）".into()))?;
        if !ACTIONS.contains(&action) {
            return Err(AliothError::BadRequest(format!(
                "未知保管动作 {action}（允许：{}）",
                ACTIONS.join(" / ")
            )));
        }
        let reason = req
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AliothError::BadRequest("缺少 reason（保管事件必须记录理由）".into()))?;
        let is_statement = match evidence_type {
            "event" => false,
            "exchange-fact" | "statement" => true,
            _ => {
                return Err(AliothError::BadRequest(format!(
                    "evidenceType {evidence_type} 无已声明证据桥（仅 event / exchange-fact；\
                     {MODEL_REQUEST_CUSTODY} 跟进中）"
                )))
            }
        };
        let exists: Option<i64> = if is_statement {
            sqlx::query_scalar(
                r#"SELECT id FROM isahl.zc_id_statement WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(evidence_id)
            .fetch_optional(self.pool)
            .await
            .map_err(AliothError::from_sqlx)?
        } else {
            sqlx::query_scalar(
                r#"SELECT id FROM isahl.zc_id_event WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(evidence_id)
            .fetch_optional(self.pool)
            .await
            .map_err(AliothError::from_sqlx)?
        };
        if exists.is_none() {
            return Err(AliothError::NotFound(format!(
                "证据对象 {evidence_id} 不存在（{evidence_type}）"
            )));
        }
        let resource_type = if is_statement {
            "statements"
        } else {
            "exchange_events"
        };
        let scope =
            common::ngac_org::resolve_visible_ids(self.pool, user_id, resource_type, "read")
                .await?;
        if let Some(ids) = scope.visible_ids {
            if !ids.contains(&evidence_id) {
                return Err(AliothError::NotFound(format!(
                    "证据对象 {evidence_id} 不存在（{evidence_type}）"
                )));
            }
        }
        require_resource_access_with_mode(
            self.pool,
            user_id,
            resource_type,
            evidence_id,
            "read",
            standalone,
        )
        .await
        .map_err(|err| match err {
            AliothError::Forbidden(_) => {
                AliothError::NotFound(format!("证据对象 {evidence_id} 不存在（{evidence_type}）"))
            }
            other => other,
        })?;

        // 授权实际写集（先授权，再产生状态/事件）。
        require_resource_access_with_mode(
            self.pool,
            user_id,
            RESOURCE_CUSTODY_EVENTS,
            0,
            "create",
            standalone,
        )
        .await?;

        let probe = custody_probe(self.pool).await?;
        if !probe.ready {
            return Err(AliothError::ServiceUnavailable(custody_unavailable_reason(
                &probe,
            )));
        }
        let mut tx = self.pool.begin().await.map_err(AliothError::from)?;

        let previous_id: Option<i64> = if is_statement {
            sqlx::query_scalar(
                r#"SELECT c.id FROM isahl."zc_id_oper-custody" c
                   JOIN isahl.zc_id_operation_rr_statement b
                     ON b.ref_left = c.id AND b.deleted_at IS NULL
                   WHERE c.deleted_at IS NULL AND b.ref_right = $1
                   ORDER BY c.id DESC LIMIT 1"#,
            )
            .bind(evidence_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AliothError::from_sqlx)?
        } else {
            sqlx::query_scalar(
                r#"SELECT c.id FROM isahl."zc_id_oper-custody" c
                   JOIN isahl.zc_id_operation_rr_event b
                     ON b.ref_left = c.id AND b.deleted_at IS NULL
                   WHERE c.deleted_at IS NULL AND b.ref_right = $1
                   ORDER BY c.id DESC LIMIT 1"#,
            )
            .bind(evidence_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AliothError::from_sqlx)?
        };
        // 修正（corrected）：MUST 显式声明被修正事件；校验 = 存在、未删、同证据对象、
        // 且为该证据当前链头（无更晚事件以它为 fk_previous）。链头约束下 fk_previous
        // 与「上一条」重合，但显式声明保证修正意图可审计。
        if action == "corrected" {
            let corrects = req.corrects_event_id.ok_or_else(|| {
                AliothError::BadRequest(
                    "action=corrected 必须携带 correctsEventId（被修正的保管事件）".into(),
                )
            })?;
            if previous_id != Some(corrects) {
                return Err(AliothError::BadRequest(format!(
                    "correctsEventId {corrects} 不是证据 {evidence_id} 的当前链头\
                     （链头 = {:?}）：修正必须指向最新事件",
                    previous_id
                )));
            }
            let target_alive: Option<i64> = sqlx::query_scalar(
                r#"SELECT id FROM isahl."zc_id_oper-custody"
                    WHERE id = $1 AND deleted_at IS NULL"#,
            )
            .bind(corrects)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AliothError::from_sqlx)?;
            if target_alive.is_none() {
                return Err(AliothError::BadRequest(format!(
                    "correctsEventId {corrects} 不存在或已删除（fail-closed，不静默挂链）"
                )));
            }
        } else if req.corrects_event_id.is_some() {
            return Err(AliothError::BadRequest(
                "correctsEventId 仅在 action=corrected 时允许（普通动作不得伪装修正）".into(),
            ));
        }

        let code = format!(
            "CUSTODY-{evidence_id}-{}",
            chrono::Utc::now().timestamp_micros()
        );
        // 叶表铁律 + 坐标契约（§6.12）：custody 是 lifecycle 叶表，INSERT MUST 带 dk_* 三坐标；
        // 坐标取 custody-chain 块声明（JA/GFA/↓_KA），值经 ontology_binding 解析，禁硬编码 ZUID。
        let (Some(dk_scene), Some(dk_factor), Some(dk_function)) =
            ontology_binding::resolve_conn(&mut tx, CUSTODY_COORD)
                .await
                .map_err(AliothError::from_sqlx)?
        else {
            return Err(AliothError::ServiceUnavailable(
                "保管坐标未解析（JA/GFA/↓_KA）⇒ fail-closed，不写无坐标 custody 行".into(),
            ));
        };
        let row = sqlx::query(
            r#"INSERT INTO isahl."zc_id_oper-custody"
                   (code, notice, comments, fk_operator, fk_previous,
                    dk_scene, dk_factor, dk_function,
                    created_by_id, operated_by_id)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $4, $4)
               RETURNING id, created_at"#,
        )
        .bind(&code)
        .bind(action)
        .bind(reason)
        .bind(user_id)
        .bind(previous_id)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
        let id: i64 = row.try_get("id").map_err(AliothError::from_sqlx)?;
        let created_at: chrono::DateTime<chrono::Utc> =
            row.try_get("created_at").map_err(AliothError::from_sqlx)?;

        if is_statement {
            sqlx::query(
                r#"INSERT INTO isahl.zc_id_operation_rr_statement
                       (id, code, ref_left, ref_right, comments, created_by_id)
                   VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5)"#,
            )
            .bind(format!("CBR-{id}"))
            .bind(id)
            .bind(evidence_id)
            .bind(reason)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(AliothError::from_sqlx)?;
        } else {
            sqlx::query(
                r#"INSERT INTO isahl.zc_id_operation_rr_event
                       (id, code, ref_left, ref_right, comments, created_by_id)
                   VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5)"#,
            )
            .bind(format!("CBR-{id}"))
            .bind(id)
            .bind(evidence_id)
            .bind(reason)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(AliothError::from_sqlx)?;
        }

        let seq: i64 = sqlx::query_scalar(
            r#"WITH RECURSIVE chain AS (
                   SELECT id, fk_previous FROM isahl."zc_id_oper-custody" WHERE id = $1
                   UNION ALL
                   SELECT c.id, c.fk_previous
                     FROM isahl."zc_id_oper-custody" c
                     JOIN chain ch ON c.id = ch.fk_previous
               )
               SELECT COUNT(*) FROM chain"#,
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;

        crate::services::register_oa_tx(&mut tx, user_id, RESOURCE_CUSTODY_EVENTS, id, &code)
            .await?;
        tx.commit().await.map_err(AliothError::from)?;

        Ok(CustodyEventDto {
            id: id.to_string(),
            seq: seq as u64,
            at: created_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            action: action.to_string(),
            actor: user_id.to_string(),
            evidence_id: evidence_id.to_string(),
            evidence_type: evidence_type.to_string(),
            reason: reason.to_string(),
            superseded_by: None,
        })
    }

    /// 保管链读径：显式可用性（模型缺失 ⇒ `available=false` + 原因，绝不静默空列表）。
    pub async fn list(
        &self,
        user_id: i64,
        evidence_id: Option<i64>,
    ) -> Result<CustodyPage, AliothError> {
        let visible = common::ngac_org::resolve_visible_ids(
            self.pool,
            user_id,
            RESOURCE_CUSTODY_EVENTS,
            "read",
        )
        .await?
        .visible_ids;
        let probe = custody_probe(self.pool).await?;
        if !probe.ready {
            return Ok(CustodyPage {
                items: Vec::new(),
                available: false,
                unavailable: vec![custody_unavailable_reason(&probe)],
            });
        }

        let visible: Option<std::collections::HashSet<i64>> =
            visible.map(|ids| ids.into_iter().collect());
        let rows = sqlx::query(
            r#"SELECT c.id, c.notice, c.comments, c.fk_operator, c.created_at,
                      COALESCE(e.ref_right, s.ref_right) AS evidence_id,
                      CASE WHEN s.ref_right IS NOT NULL THEN 'exchange-fact'
                           ELSE 'event' END AS evidence_type,
                      corr.corrector_id AS superseded_by
                 FROM isahl."zc_id_oper-custody" c
                 LEFT JOIN isahl.zc_id_operation_rr_event e
                   ON e.ref_left = c.id AND e.deleted_at IS NULL
                 LEFT JOIN isahl.zc_id_operation_rr_statement s
                   ON s.ref_left = c.id AND s.deleted_at IS NULL
                 LEFT JOIN LATERAL (
                   SELECT x.id AS corrector_id
                     FROM isahl."zc_id_oper-custody" x
                    WHERE x.deleted_at IS NULL
                      AND x.fk_previous = c.id
                      AND x.notice = 'corrected'
                    ORDER BY x.id DESC LIMIT 1
                 ) corr ON TRUE
                WHERE c.deleted_at IS NULL
                  AND ($1::bigint IS NULL OR e.ref_right = $1 OR s.ref_right = $1)
                ORDER BY c.created_at, c.id"#,
        )
        .bind(evidence_id)
        .fetch_all(self.pool)
        .await
        .map_err(AliothError::from_sqlx)?;

        let mut items = Vec::new();
        for (idx, row) in rows.into_iter().enumerate() {
            let id: i64 = row.try_get("id").map_err(AliothError::from_sqlx)?;
            if let Some(set) = visible.as_ref() {
                if !set.contains(&id) {
                    continue;
                }
            }
            let at: chrono::DateTime<chrono::Utc> =
                row.try_get("created_at").map_err(AliothError::from_sqlx)?;
            let operator: Option<i64> =
                row.try_get("fk_operator").map_err(AliothError::from_sqlx)?;
            let evidence_id: Option<i64> =
                row.try_get("evidence_id").map_err(AliothError::from_sqlx)?;
            let evidence_type: Option<String> = row
                .try_get("evidence_type")
                .map_err(AliothError::from_sqlx)?;
            let superseded_by: Option<i64> = row
                .try_get("superseded_by")
                .map_err(AliothError::from_sqlx)?;
            items.push(CustodyEventDto {
                id: id.to_string(),
                seq: (idx + 1) as u64,
                at: at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                action: row
                    .try_get::<Option<String>, _>("notice")
                    .map_err(AliothError::from_sqlx)?
                    .unwrap_or_else(|| "unknown".to_string()),
                actor: operator.map(|v| v.to_string()).unwrap_or_default(),
                evidence_id: evidence_id.map(|v| v.to_string()).unwrap_or_default(),
                evidence_type: evidence_type.unwrap_or_else(|| "unknown".to_string()),
                reason: row
                    .try_get::<Option<String>, _>("comments")
                    .map_err(AliothError::from_sqlx)?
                    .unwrap_or_default(),
                superseded_by: superseded_by.map(|v| v.to_string()),
            });
        }

        Ok(CustodyPage {
            items,
            available: true,
            unavailable: Vec::new(),
        })
    }
}
