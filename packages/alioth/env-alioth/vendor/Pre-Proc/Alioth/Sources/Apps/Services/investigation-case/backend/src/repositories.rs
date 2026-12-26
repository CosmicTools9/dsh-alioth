//! investigation-case Repository — 通用 crud 读径（`GenericRepository`）+ 写径（静态本体坐标 + 键级 patch）。
//!
//! 读径严格单源：`SELECT_FIELDS` 投影，无平行 `_SQL_*`。写径按平台既有模式显式 INSERT/UPDATE，
//! `COALESCE` 实现键级 patch（缺键不覆盖）；`ontology_binding::resolve_conn` 解析静态坐标数值 id。
//!
//! Task 6（风险面）：风险规则配置（`zc_id_form-mapping`，`RR-` 码）与风险发现
//! （`zc_id_even-issue`，`RF-` 码）的专用静态 SQL 读/写径（共享表行集由码前缀 +
//! 静态坐标分区，绝不进入 canonical 交易读径）。

use async_trait::async_trait;
use common::AliothError;
use crud::{AliothRepository, GenericRepository, ListQuery, PaginatedResponse};
use sqlx::{PgPool, Row};

use crate::models::{
    Case, CreateCaseRequest, DispositionTask, EvidenceSelection, Lead, RiskFinding, RiskRuleConfig,
    UpdateCaseRequest,
};

/// 本实体静态本体坐标（与 `Case::DK_*` 同值，单源声明于模型层）。
const COORD: (&str, &str, &str) = ("WW", "FBC", "↓_EY");

/// 风险面静态本体坐标（规则配置与发现共用分区三元组；与 canonical `TX/FHC/↓_EP`
/// 和案件 `WW/FBC/↓_EY` 分区隔离——service.json 同值，单源见 models 常量）。
pub(crate) const RISK_COORD: (&str, &str, &str) = ("TX", "FHC", "↓_FF");

/// Case → isahl."zc_id_prjt-inte_ctrl-case"
#[derive(Clone)]
pub struct CaseRepository {
    generic: GenericRepository<Case>,
}

impl CaseRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for CaseRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl AliothRepository<Case, CreateCaseRequest, UpdateCaseRequest, AliothError> for CaseRepository {
    async fn list(&self, query: &ListQuery) -> Result<PaginatedResponse<Case>, AliothError> {
        self.generic.list(query).await
    }

    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<Case>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }

    async fn get(&self, id: i64) -> Result<Option<Case>, AliothError> {
        self.generic.get(id).await
    }

    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<Case>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }

    async fn create(&self, req: CreateCaseRequest, user_id: i64) -> Result<Case, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve_conn(&mut tx, COORD)
            .await
            .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_prjt-inte_ctrl-case"
                   (code, notice, comments, fk_launcher, fk_group, ck_category, qk_progress,
                    lk_health, lk_priority, qk_amount, fk_parent, timeline, ak_attachment,
                    operated_by_id, dk_scene, dk_factor, dk_function, created_by_id)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
               RETURNING id"#,
        )
        .bind(req.code)
        .bind(req.name)
        .bind(req.summary)
        .bind(req.launcher)
        .bind(req.group)
        .bind(req.category)
        .bind(req.progress)
        .bind(req.health)
        .bind(req.priority)
        .bind(req.amount)
        .bind(req.parent)
        .bind(req.timeline)
        .bind(req.attachments)
        .bind(req.operated_by)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from)?;
        tx.commit().await.map_err(AliothError::from)?;
        self.get(id)
            .await?
            .ok_or_else(|| AliothError::NotFound(format!("investigation_cases {id} not found")))
    }

    async fn update(
        &self,
        id: i64,
        req: UpdateCaseRequest,
        user_id: i64,
    ) -> Result<Option<Case>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve_conn(&mut tx, COORD)
            .await
            .map_err(AliothError::from)?;
        let rows = sqlx::query(
            r#"UPDATE isahl."zc_id_prjt-inte_ctrl-case"
                  SET code = COALESCE($1, code),
                      notice = COALESCE($2, notice),
                      comments = COALESCE($3, comments),
                      fk_launcher = COALESCE($4, fk_launcher),
                      fk_group = COALESCE($5, fk_group),
                      ck_category = COALESCE($6, ck_category),
                      qk_progress = COALESCE($7, qk_progress),
                      lk_health = COALESCE($8, lk_health),
                      lk_priority = COALESCE($9, lk_priority),
                      qk_amount = COALESCE($10, qk_amount),
                      fk_parent = COALESCE($11, fk_parent),
                      timeline = COALESCE($12, timeline),
                      ak_attachment = COALESCE($13, ak_attachment),
                      operated_by_id = COALESCE($14, operated_by_id),
                      updated_at = NOW(),
                      updated_by_id = $15,
                      dk_scene = $16,
                      dk_factor = $17,
                      dk_function = $18
                WHERE id = $19 AND deleted_at IS NULL"#,
        )
        .bind(req.code)
        .bind(req.name)
        .bind(req.summary)
        .bind(req.launcher)
        .bind(req.group)
        .bind(req.category)
        .bind(req.progress)
        .bind(req.health)
        .bind(req.priority)
        .bind(req.amount)
        .bind(req.parent)
        .bind(req.timeline)
        .bind(req.attachments)
        .bind(req.operated_by)
        .bind(user_id)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from)?;
        tx.commit().await.map_err(AliothError::from)?;
        if rows.rows_affected() == 0 {
            return Ok(None);
        }
        self.get(id).await
    }

    async fn delete(&self, id: i64, user_id: i64) -> Result<(), AliothError> {
        self.generic.delete(id, user_id).await
    }

    async fn batch_delete(&self, ids: Vec<i64>, user_id: i64) -> Result<(), AliothError> {
        self.generic.batch_delete(ids, user_id).await
    }
}

// ── Task 6：风险面（规则配置 / 风险发现）专用读/写径 ─────────────────────────
//
// 共享表分区：规则配置 = `zc_id_form-mapping`（`RR-` 码，本 change 专用载体）；
// 风险发现 = `zc_id_even-issue`（`RF-` 码）。行集以码前缀 + 静态坐标 `TX/FHC/↓_FF`
// 双重分区（timeline 对象形态永不满足 canonical 数组判据），绝不进入 canonical
// 交易读径 / causal derive-rules。

/// 规则配置行（最新优先；三态 visible 集）。
pub(crate) async fn risk_rule_config_rows(
    pool: &PgPool,
    visible: Option<&[i64]>,
    kind_code: Option<&str>,
) -> Result<Vec<RiskRuleConfig>, AliothError> {
    sqlx::query_as(
        r#"SELECT id, code, notice AS name, context, active, valid_at AS "validAt"
             FROM isahl."zc_id_form-mapping"
            WHERE deleted_at IS NULL AND code LIKE 'RR-%'
              AND ($2::boolean OR id = ANY($1))
              AND ($3::text IS NULL OR context->>'kind' = $3)
            ORDER BY id DESC"#,
    )
    .bind(visible)
    .bind(visible.is_none())
    .bind(kind_code)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 单条规则配置（存在 + 可见性；404 语义由编排层统一）。
pub(crate) async fn risk_rule_config_by_id(
    pool: &PgPool,
    id: i64,
    visible: Option<&[i64]>,
) -> Result<Option<RiskRuleConfig>, AliothError> {
    sqlx::query_as(
        r#"SELECT id, code, notice AS name, context, active, valid_at AS "validAt"
             FROM isahl."zc_id_form-mapping"
            WHERE deleted_at IS NULL AND id = $1 AND code LIKE 'RR-%'
              AND ($2::boolean OR id = ANY($3))
            LIMIT 1"#,
    )
    .bind(id)
    .bind(visible.is_none())
    .bind(visible)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 同 kind 已有最大版本（context.version；缺省 0）。
pub(crate) async fn risk_rule_max_version(
    pool: &PgPool,
    kind_code: &str,
) -> Result<u32, AliothError> {
    let raw: Option<i64> = sqlx::query_scalar(
        r#"SELECT COALESCE(MAX((context->>'version')::bigint), 0)
             FROM isahl."zc_id_form-mapping"
            WHERE deleted_at IS NULL AND code LIKE 'RR-%' AND context->>'kind' = $1"#,
    )
    .bind(kind_code)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(raw.unwrap_or(0).max(0) as u32)
}

/// 写入规则配置版本行（表无 dk_* 列 ⇒ ROW_FILTER（`RR-` 码）承担分区；返回行 id）。
pub(crate) async fn insert_risk_rule_config(
    pool: &PgPool,
    code: &str,
    name: &str,
    context: serde_json::Value,
    active: bool,
    user_id: i64,
) -> Result<i64, AliothError> {
    // 表达式承载表写径：落库前按规则类别解析并校验参数（与编排层同一校验源）。
    let kind = context
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .and_then(crate::risk_rules::RiskRuleKind::parse)
        .ok_or_else(|| AliothError::BadRequest("规则类别非法".to_string()))?;
    let params = context.get("params").cloned().unwrap_or_default();
    crate::risk_rules::RuleParams::parse_for(kind, &params)
        .and_then(|parsed| parsed.validate())
        .map_err(AliothError::BadRequest)?;
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_form-mapping"
               (id, code, notice, context, active, valid_at, created_by_id)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, NOW(), $5)
           RETURNING id"#,
    )
    .bind(code)
    .bind(name)
    .bind(context)
    .bind(active)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(id)
}

/// 停用某 kind 的既有 active 配置（新版本生效语义；历史行保留——版本不覆盖）。
pub(crate) async fn deactivate_risk_rule_configs(
    pool: &PgPool,
    kind_code: &str,
    keep_id: i64,
    user_id: i64,
) -> Result<u64, AliothError> {
    sqlx::query(
        r#"UPDATE isahl."zc_id_form-mapping"
              SET active = FALSE, updated_at = NOW(), updated_by_id = $3
            WHERE deleted_at IS NULL AND code LIKE 'RR-%'
              AND context->>'kind' = $1 AND id <> $2 AND COALESCE(active, FALSE)"#,
    )
    .bind(kind_code)
    .bind(keep_id)
    .bind(user_id)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
    .map_err(AliothError::from_sqlx)
}

/// 风险发现行写入（`RF-` 码；静态坐标；行 + 初始状态桥**同事务**——业务写入与状态
/// 桥保持原子；行 OA 锚点由编排层后置注册——crud create 同语义）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_risk_finding(
    pool: &PgPool,
    notice: &str,
    comments: &str,
    timeline: serde_json::Value,
    lk_severity: Option<i64>,
    ck_category: Option<i64>,
    user_id: i64,
    status_id: Option<i64>,
) -> Result<i64, AliothError> {
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve_conn(&mut tx, RISK_COORD)
        .await
        .map_err(AliothError::from)?;
    let id: i64 = sqlx::query_scalar(r#"SELECT isahl.gen_next_zuid()"#)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    let code = format!("RF-{id}");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-issue"
               (id, code, notice, comments, timeline, lk_severity, ck_category,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"#,
    )
    .bind(id)
    .bind(&code)
    .bind(notice)
    .bind(comments)
    .bind(timeline)
    .bind(lk_severity)
    .bind(ck_category)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    // 初始状态桥（`zc_id_stus-event` 族；主状态桥唯一写径；行缺失时编排层传 None ⇒ 跳过）。
    if let Some(status_id) = status_id {
        write_risk_status_bridge_tx(&mut tx, id, status_id, user_id).await?;
    }
    tx.commit().await.map_err(AliothError::from)?;
    Ok(id)
}

/// 风险发现行读取（`RF-` 码 + 三态 visible 集；kind 过滤 = timeline.kind）。
pub(crate) async fn risk_finding_rows(
    pool: &PgPool,
    visible: Option<&[i64]>,
    kind_code: Option<&str>,
    limit: i64,
) -> Result<Vec<RiskFinding>, AliothError> {
    sqlx::query_as(
        r#"SELECT id, code, notice AS name, comments, timeline, lk_severity, ck_category, created_at
             FROM isahl."zc_id_even-issue"
            WHERE deleted_at IS NULL AND code LIKE 'RF-%'
              AND ($2::boolean OR id = ANY($1))
              AND ($3::text IS NULL OR timeline->>'ruleKind' = $3)
            ORDER BY id DESC
            LIMIT $4"#,
    )
    .bind(visible)
    .bind(visible.is_none())
    .bind(kind_code)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 风险发现行数（同读径谓词；分页 total）。
pub(crate) async fn risk_finding_count(
    pool: &PgPool,
    visible: Option<&[i64]>,
    kind_code: Option<&str>,
) -> Result<i64, AliothError> {
    sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_even-issue"
            WHERE deleted_at IS NULL AND code LIKE 'RF-%'
              AND ($2::boolean OR id = ANY($1))
              AND ($3::text IS NULL OR timeline->>'ruleKind' = $3)"#,
    )
    .bind(visible)
    .bind(visible.is_none())
    .bind(kind_code)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 字典行 id（按 code；行只由种子供给 ⇒ 未命中返回 None，编排层显式降级）。
pub(crate) async fn dict_id_by_code(
    pool: &PgPool,
    dict_table: DictTable,
    code: &str,
) -> Result<Option<i64>, AliothError> {
    let id: Option<i64> = match dict_table {
        DictTable::Severity => sqlx::query_scalar(
            r#"SELECT id FROM isahl."zc_id_leve-severity"
                    WHERE code = $1 AND deleted_at IS NULL ORDER BY id DESC LIMIT 1"#,
        )
        .bind(code)
        .fetch_optional(pool)
        .await
        .map_err(AliothError::from_sqlx)?,
        DictTable::Category => sqlx::query_scalar(
            r#"SELECT id FROM isahl."zc_id_cate-issue"
                    WHERE code = $1 AND deleted_at IS NULL ORDER BY id DESC LIMIT 1"#,
        )
        .bind(code)
        .fetch_optional(pool)
        .await
        .map_err(AliothError::from_sqlx)?,
        DictTable::RiskStatus => sqlx::query_scalar(
            r#"SELECT id FROM isahl."zc_id_stus-event"
                    WHERE code = $1 AND deleted_at IS NULL ORDER BY id DESC LIMIT 1"#,
        )
        .bind(code)
        .fetch_optional(pool)
        .await
        .map_err(AliothError::from_sqlx)?,
        DictTable::TaskStatus => sqlx::query_scalar(
            r#"SELECT id FROM isahl."zc_id_stus-task"
                    WHERE code = $1 AND deleted_at IS NULL ORDER BY id DESC LIMIT 1"#,
        )
        .bind(code)
        .fetch_optional(pool)
        .await
        .map_err(AliothError::from_sqlx)?,
    };
    Ok(id)
}

/// 风险面只读字典族（静态枚举杜绝动态表名拼串）。
#[derive(Debug, Clone, Copy)]
pub(crate) enum DictTable {
    /// `zc_id_leve-severity`（严重度）。
    Severity,
    /// `zc_id_cate-issue`（风险类别）。
    Category,
    /// `zc_id_stus-event`（风险生命周期；Task 6 落初始态 `risk-new`，Task 7 迁移）。
    RiskStatus,
    /// `zc_id_stus-task`（处置任务状态族；行由 ns 种子供给，namespace 级）。
    TaskStatus,
}

/// 初始状态桥写入（主状态桥唯一写径 `common::status::upsert_status_tx`；
/// `zc_id_stus-event` 族不在 common 白名单内 ⇒ 本处静态 SQL 解析 id，写入复用单源）。
pub(crate) async fn write_risk_status_bridge_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    finding_id: i64,
    status_id: i64,
    user_id: i64,
) -> Result<(), AliothError> {
    common::status::upsert_status_tx(tx, finding_id, status_id, user_id).await
}

/// 风险发现当前状态码（`zc_id_stus-event` 族桥；无桥 ⇒ None）。
pub(crate) async fn risk_finding_status_codes(
    pool: &PgPool,
    finding_ids: &[i64],
) -> Result<std::collections::BTreeMap<i64, String>, AliothError> {
    let rows = sqlx::query(
        r#"SELECT ps.ref_left, st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps
             JOIN isahl."zc_id_stus-event" st ON st.id = ps.ref_right AND st.deleted_at IS NULL
            WHERE ps.deleted_at IS NULL AND ps.ref_left = ANY($1)
            ORDER BY ps.id DESC"#,
    )
    .bind(finding_ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let mut map = std::collections::BTreeMap::new();
    for row in rows {
        let id: i64 = row.try_get(0).map_err(AliothError::from_sqlx)?;
        let code: String = row
            .try_get::<Option<String>, _>(1)
            .map_err(AliothError::from_sqlx)?
            .unwrap_or_default();
        map.entry(id).or_insert(code);
    }
    Ok(map)
}

// ── Task 7/8：处置任务、线索、选材草稿的静态 SQL ─────────────────────────────

/// 处置任务静态本体坐标（`zc_id_task-commission`；`DT-` 码 + 三元组双分区）。
pub(crate) const DISPOSITION_COORD: (&str, &str, &str) = ("TX", "FHB", "↓_FH");

/// 线索静态本体坐标（`zc_id_even-issue`；`LD-` 码，与风险 `RF-` 分区隔离）。
pub(crate) const LEAD_COORD: (&str, &str, &str) = ("TX", "FHA", "↓_FA");

/// 选材草稿静态本体坐标（读径 `zc_id_prod-investigation` 按 `ES-` 码分区）。
pub(crate) const SELECTION_COORD: (&str, &str, &str) = ("TX", "FJA", "↓_FA");

/// 单条风险发现（`RF-` 码 + 三态可见集；不可见与不存在同形）。
pub(crate) async fn risk_finding_by_id(
    pool: &PgPool,
    id: i64,
    visible: Option<&[i64]>,
) -> Result<Option<RiskFinding>, AliothError> {
    sqlx::query_as(
        r#"SELECT id, code, notice AS name, comments, timeline, lk_severity, ck_category, created_at
             FROM isahl."zc_id_even-issue"
            WHERE deleted_at IS NULL AND id = $1 AND code LIKE 'RF-%'
              AND ($2::boolean OR id = ANY($3))
            LIMIT 1"#,
    )
    .bind(id)
    .bind(visible.is_none())
    .bind(visible)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 迁移事件追加（timeline.transitions 数组；对象形态——风险行不进 canonical 读径）。
pub(crate) async fn append_risk_transition_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    finding_id: i64,
    from: &str,
    to: &str,
    reason: String,
    user_id: i64,
) -> Result<(), AliothError> {
    let event = serde_json::json!({
        "event": "transition",
        "from": from,
        "to": to,
        "reason": reason,
        "actor": format!("user:{user_id}"),
        "at": chrono::Utc::now().to_rfc3339(),
    });
    sqlx::query(
        r#"UPDATE isahl."zc_id_even-issue"
              SET timeline = jsonb_set(
                      COALESCE(timeline, '{}'::jsonb),
                      '{transitions}',
                      COALESCE(timeline->'transitions', '[]'::jsonb) || $2::jsonb,
                      true),
                  updated_at = NOW(), updated_by_id = $3
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'RF-%'"#,
    )
    .bind(finding_id)
    .bind(serde_json::Value::Array(vec![event]))
    .bind(user_id)
    .execute(&mut **tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// 处置任务读行（`DT-` 码 + 可见集 + `fk_parent` 过滤）。
pub(crate) async fn disposition_task_rows(
    pool: &PgPool,
    visible: Option<&[i64]>,
    finding_id: i64,
) -> Result<Vec<DispositionTask>, AliothError> {
    sqlx::query_as(
        r#"SELECT id, code, notice AS name, comments, fk_subject AS owner, fk_parent AS parent,
                  qk_period AS period, lk_priority AS priority, timeline, created_at
             FROM isahl."zc_id_task-commission"
            WHERE deleted_at IS NULL AND code LIKE 'DT-%' AND fk_parent = $1
              AND (code IS NULL OR code NOT LIKE 'C4D-%')
              AND ($2::boolean OR id = ANY($3))
            ORDER BY id"#,
    )
    .bind(finding_id)
    .bind(visible.is_none())
    .bind(visible)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 线索行写入（`LD-` 码 + 静态坐标；对象形态 timeline）。
pub(crate) async fn insert_lead(
    pool: &PgPool,
    name: &str,
    comments: Option<&str>,
    category: Option<i64>,
    timeline: serde_json::Value,
    user_id: i64,
) -> Result<Lead, AliothError> {
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve_conn(&mut tx, LEAD_COORD)
        .await
        .map_err(AliothError::from)?;
    let id: i64 = sqlx::query_scalar("SELECT isahl.gen_next_zuid()")
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    let code = format!("LD-{id}");
    let created_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_even-issue"
               (id, code, notice, comments, ck_category, timeline,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
           RETURNING created_at"#,
    )
    .bind(id)
    .bind(&code)
    .bind(name)
    .bind(comments)
    .bind(category)
    .bind(&timeline)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    tx.commit().await.map_err(AliothError::from)?;
    Ok(Lead {
        id,
        code: Some(code),
        name: Some(name.to_string()),
        comments: comments.map(str::to_string),
        category,
        timeline: Some(timeline),
        created_at,
    })
}

/// 线索读行（`LD-` 码 + 可见集 + 可选案件过滤）。
pub(crate) async fn lead_rows(
    pool: &PgPool,
    visible: Option<&[i64]>,
    case_id: Option<i64>,
) -> Result<Vec<Lead>, AliothError> {
    sqlx::query_as(
        r#"SELECT id, code, notice AS name, comments, ck_category AS category, timeline, created_at
             FROM isahl."zc_id_even-issue"
            WHERE deleted_at IS NULL AND code LIKE 'LD-%'
              AND (code IS NULL OR code NOT LIKE 'C4D-%')
              AND ($2::boolean OR id = ANY($1))
              AND ($3::text IS NULL OR timeline->>'caseId' = $3)
            ORDER BY id DESC"#,
    )
    .bind(visible)
    .bind(visible.is_none())
    .bind(case_id.map(|c| c.to_string()))
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 选材草稿行写入（叶 `zc_id_prod-survey-request`；`ES-` 码 + 静态坐标；meta 只存草稿元数据）。
pub(crate) async fn insert_evidence_selection(
    pool: &PgPool,
    name: &str,
    comments: Option<&str>,
    operator: i64,
    subject: Option<i64>,
    _meta: serde_json::Value,
    user_id: i64,
) -> Result<EvidenceSelection, AliothError> {
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve_conn(&mut tx, SELECTION_COORD)
            .await
            .map_err(AliothError::from)?;
    let id: i64 = sqlx::query_scalar("SELECT isahl.gen_next_zuid()")
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    let code = format!("ES-{id}");
    let created_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prod-survey-request"
               (id, code, notice, comments, operated_by_id,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
           RETURNING created_at"#,
    )
    .bind(id)
    .bind(&code)
    .bind(name)
    .bind(comments)
    .bind(operator)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;

    if let Some(case_id) = subject {
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_prod-request_rr_project"
                   (id, code, ref_left, ref_right, comments, created_by_id)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5)"#,
        )
        .bind(format!("ESR-{id}"))
        .bind(id)
        .bind(case_id)
        .bind("selection-case")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    }

    tx.commit().await.map_err(AliothError::from)?;
    Ok(EvidenceSelection {
        id,
        code: Some(code),
        name: Some(name.to_string()),
        comments: comments.map(str::to_string),
        operator: Some(operator),
        subject,
        meta: None,
        created_at,
    })
}

/// 选材草稿读行（`ES-` 码 + 可见集）。
pub(crate) async fn evidence_selection_rows(
    pool: &PgPool,
    visible: Option<&[i64]>,
) -> Result<Vec<EvidenceSelection>, AliothError> {
    sqlx::query_as(
        r#"SELECT p.id, p.code, p.notice AS name, p.comments,
                  p.operated_by_id AS operator, r.ref_right AS subject,
                  NULL::jsonb AS meta, p.created_at
             FROM isahl."zc_id_prod-investigation" p
             LEFT JOIN LATERAL (
                  SELECT ref_right FROM isahl.zc_id_production_rr_project rp
                   WHERE rp.ref_left = p.id AND rp.deleted_at IS NULL
                   ORDER BY rp.id DESC LIMIT 1
             ) r ON true
            WHERE p.deleted_at IS NULL AND p.code LIKE 'ES-%'
              AND ($2::boolean OR p.id = ANY($1))
            ORDER BY p.id DESC"#,
    )
    .bind(visible)
    .bind(visible.is_none())
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 单条选材草稿（`ES-` 码 + 可见集）。
pub(crate) async fn evidence_selection_by_id(
    pool: &PgPool,
    id: i64,
    visible: Option<&[i64]>,
) -> Result<Option<EvidenceSelection>, AliothError> {
    sqlx::query_as(
        r#"SELECT p.id, p.code, p.notice AS name, p.comments,
                  p.operated_by_id AS operator, r.ref_right AS subject,
                  NULL::jsonb AS meta, p.created_at
             FROM isahl."zc_id_prod-investigation" p
             LEFT JOIN LATERAL (
                  SELECT ref_right FROM isahl.zc_id_production_rr_project rp
                   WHERE rp.ref_left = p.id AND rp.deleted_at IS NULL
                   ORDER BY rp.id DESC LIMIT 1
             ) r ON true
            WHERE p.deleted_at IS NULL AND p.id = $1 AND p.code LIKE 'ES-%'
              AND ($2::boolean OR p.id = ANY($3))
            LIMIT 1"#,
    )
    .bind(id)
    .bind(visible.is_none())
    .bind(visible)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)
}
