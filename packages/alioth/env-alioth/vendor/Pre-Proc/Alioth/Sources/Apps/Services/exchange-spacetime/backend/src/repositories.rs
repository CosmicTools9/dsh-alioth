//! exchange-spacetime Repository — 通用 crud 面（GenericRepository 委托读/删，写径带静态本体坐标）
use async_trait::async_trait;
use common::AliothError;
use crud::{AliothRepository, GenericRepository, ListQuery, PaginatedResponse};
use sqlx::PgPool;

use crate::models::{
    CreateExchangeEventRequest, CreateExchangePlaceRequest, ExchangeEvent, ExchangePlace,
    UpdateExchangeEventRequest, UpdateExchangePlaceRequest,
};

/// 时空序还原——place 锚行（id, code, notice；软删过滤；行级可见性谓词；双静态 SQL 分支）。
pub async fn timeline_place_rows<'c, E>(
    db: E,
    pred: &common::visibility::RlsPredicate,
) -> Result<Vec<(i64, Option<String>, Option<String>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    match pred {
        common::visibility::RlsPredicate::Empty => Ok(Vec::new()),
        common::visibility::RlsPredicate::In(ids) => sqlx::query_as(concat!(
            r#"SELECT id, code, notice FROM isahl."zc_id_place" WHERE deleted_at IS NULL AND id = ANY($1) AND "#,
            alioth_service_exchange_ingest::simulated_row_exclusion!(),
            " ORDER BY id"
        ))
        .bind(ids)
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx),
        common::visibility::RlsPredicate::Unrestricted => sqlx::query_as(concat!(
            r#"SELECT id, code, notice FROM isahl."zc_id_place" WHERE deleted_at IS NULL AND "#,
            alioth_service_exchange_ingest::simulated_row_exclusion!(),
            " ORDER BY id"
        ))
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx),
    }
}

/// 时空序还原——事件行（id, code, notice, qk_date, fk_place, timeline；软删过滤；行级可见性谓词；双静态分支）。
pub async fn timeline_event_rows(
    db: &sqlx::PgPool,
    pred: &common::visibility::RlsPredicate,
    statement_pred: &common::visibility::RlsPredicate,
) -> Result<Vec<crate::models::TimelineEventRow>, AliothError> {
    let mut rows: Vec<crate::models::TimelineEventRow> = match pred {
        common::visibility::RlsPredicate::Empty => Vec::new(),
        common::visibility::RlsPredicate::In(ids) => sqlx::query_as(
            concat!(
                r#"SELECT id, code, notice, qk_date, fk_place, timeline FROM isahl."zc_id_event" WHERE deleted_at IS NULL AND id = ANY($1) AND "#,
                alioth_service_exchange_ingest::canonical_exchange_row_filter!(),
                " AND ",
                alioth_service_exchange_ingest::simulated_row_exclusion!(),
                " ORDER BY id"
            ),
        )
        .bind(ids)
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx)?,
        common::visibility::RlsPredicate::Unrestricted => sqlx::query_as(
            concat!(
                r#"SELECT id, code, notice, qk_date, fk_place, timeline FROM isahl."zc_id_event" WHERE deleted_at IS NULL AND "#,
                alioth_service_exchange_ingest::canonical_exchange_row_filter!(),
                " AND ",
                alioth_service_exchange_ingest::simulated_row_exclusion!(),
                " ORDER BY id"
            ),
        )
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx)?,
    };

    let statement_rows: Vec<crate::models::TimelineEventRow> = match statement_pred {
        common::visibility::RlsPredicate::Empty => Vec::new(),
        common::visibility::RlsPredicate::In(ids) => sqlx::query_as(concat!(
            r#"SELECT id, code, notice, qk_date, NULL::bigint AS fk_place, NULL::jsonb AS timeline
                 FROM isahl."zc_id_stat-smt-voucher"
                WHERE deleted_at IS NULL AND id = ANY($1) AND "#,
            alioth_service_exchange_ingest::canonical_statement_row_filter!(),
            " AND ",
            alioth_service_exchange_ingest::simulated_row_exclusion!(),
            r#"
               UNION ALL
               SELECT id, code, notice, qk_date, fk_place, NULL::jsonb AS timeline
                 FROM isahl."zc_id_stat-trade_order"
                WHERE deleted_at IS NULL AND id = ANY($1) AND "#,
            alioth_service_exchange_ingest::canonical_statement_row_filter!(),
            " AND ",
            alioth_service_exchange_ingest::simulated_row_exclusion!(),
            " ORDER BY id"
        ))
        .bind(ids)
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx)?,
        common::visibility::RlsPredicate::Unrestricted => sqlx::query_as(concat!(
            r#"SELECT id, code, notice, qk_date, NULL::bigint AS fk_place, NULL::jsonb AS timeline
                 FROM isahl."zc_id_stat-smt-voucher"
                WHERE deleted_at IS NULL AND "#,
            alioth_service_exchange_ingest::canonical_statement_row_filter!(),
            " AND ",
            alioth_service_exchange_ingest::simulated_row_exclusion!(),
            r#"
               UNION ALL
               SELECT id, code, notice, qk_date, fk_place, NULL::jsonb AS timeline
                 FROM isahl."zc_id_stat-trade_order"
                WHERE deleted_at IS NULL AND "#,
            alioth_service_exchange_ingest::canonical_statement_row_filter!(),
            " AND ",
            alioth_service_exchange_ingest::simulated_row_exclusion!(),
            " ORDER BY id"
        ))
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx)?,
    };
    rows.extend(statement_rows);
    rows.sort_by_key(|row| row.0);
    Ok(rows)
}

// ── 交易链装配（Task 5；只读）────────────────────────────────────────────────
//
// 全部静态 SQL + 参数绑定（禁拼接）；第一段交集（canonical 谓词 + exchange_events 可见集）
// 在 SQL 下推，第二段交集（各派生资源类型可见集）按三态在 SQL/Rust 完成——装配只见可见行
// （语义见 `transaction_chain` 模块文档；筛选口径同 investigation-case observation）。

/// 单链事实上限（截断在 SQL 侧 +1 探测：取到上限+1 行即置 `truncated`，绝不静默丢事实）。
pub const CHAIN_FACT_CAP: i64 = 500;

/// 链事实行（canonical 谓词 + 可见集 + 观察筛选；date = `zc_id_scal-date.mark` 真值文本）。
///
/// 返回 `(rows, truncated)`：SQL `LIMIT CAP+1` 探测截断——第 CAP+1 行不返回，
/// `truncated=true` 由响应显式披露（禁止把截断链伪装成完整链）。
/// `visible: Option<&[i64]>` 三态：None = 无约束（admin/bootstrap），Some = 仅集合内
/// （Some(空) 由调用方短路——空集直接返回空链）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn chain_fact_rows<'c, E>(
    db: E,
    visible: Option<&[i64]>,
    statement_visible: Option<&[i64]>,
    subject_scope: Option<&[i64]>,
    time_from: Option<i64>,
    time_to: Option<i64>,
    amount_min: Option<f64>,
    amount_max: Option<f64>,
) -> Result<(Vec<crate::transaction_chain::ChainFactRow>, bool), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    let mut rows: Vec<crate::transaction_chain::ChainFactRow> = sqlx::query_as(concat!(
        r#"WITH facts AS (
             SELECT e.id, e.code, e.notice, COALESCE(trim_scale(d.mark)::text, to_char(d.date, 'YYYYMMDD')) AS date,
                    e.fk_place, e.fk_subject,
                    ($8::float8 IS NULL OR EXISTS (
                      SELECT 1 FROM jsonb_array_elements(e.timeline) s
                        JOIN isahl."zc_id_scal-amount" a ON a.id::text = s->>'amountId'
                       WHERE a.mark::float8 BETWEEN $8 AND $9
                    )) AS amount_hit, d.mark AS date_mark
               FROM isahl.zc_id_event e
               LEFT JOIN isahl."zc_id_scal-date" d ON d.id = e.qk_date
              WHERE e.deleted_at IS NULL
                AND "#,
        alioth_service_exchange_ingest::canonical_exchange_row_filter!(),
        " AND ",
        alioth_service_exchange_ingest::simulated_row_exclusion!("e.code"),
        r#"
                AND ($2::boolean OR e.id = ANY($1))
             UNION ALL
             SELECT s.id, s.code, s.notice, COALESCE(trim_scale(d.mark)::text, to_char(d.date, 'YYYYMMDD')) AS date,
                    NULL::bigint AS fk_place, s.fk_subject,
                    ($8::float8 IS NULL
                     OR (COALESCE(i.mark, 0) BETWEEN $8 AND $9)
                     OR (COALESCE(o.mark, 0) BETWEEN $8 AND $9)) AS amount_hit,
                    d.mark AS date_mark
               FROM isahl."zc_id_stat-smt-voucher" s
               LEFT JOIN isahl."zc_id_scal-date" d ON d.id = s.qk_date
               LEFT JOIN isahl."zc_id_scal-common" i ON i.id = s.qk_income
               LEFT JOIN isahl."zc_id_scal-common" o ON o.id = s.qk_outgo
              WHERE s.deleted_at IS NULL
                AND "#,
        alioth_service_exchange_ingest::canonical_statement_row_filter!(),
        " AND ",
        alioth_service_exchange_ingest::simulated_row_exclusion!("s.code"),
        r#"
                AND ($4::boolean OR s.id = ANY($3))
             UNION ALL
             SELECT t.id, t.code, t.notice, COALESCE(trim_scale(d.mark)::text, to_char(d.date, 'YYYYMMDD')) AS date,
                    t.fk_place, t.fk_subject,
                    ($8::float8 IS NULL) AS amount_hit, d.mark AS date_mark
               FROM isahl."zc_id_stat-trade_order" t
               LEFT JOIN isahl."zc_id_scal-date" d ON d.id = t.qk_date
              WHERE t.deleted_at IS NULL
                AND "#,
        alioth_service_exchange_ingest::canonical_statement_row_filter!(),
        " AND ",
        alioth_service_exchange_ingest::simulated_row_exclusion!("t.code"),
        r#"
                AND ($4::boolean OR t.id = ANY($3))
           )
           SELECT id, code, notice, date, fk_place, fk_subject
             FROM facts
            WHERE ($5::int8[] IS NULL OR fk_subject = ANY($5))
              AND ($6::numeric IS NULL OR date_mark >= $6)
              AND ($7::numeric IS NULL OR date_mark <= $7)
              AND amount_hit
            ORDER BY id
            LIMIT $10"#
    ))
    .bind(visible)
    .bind(visible.is_none())
    .bind(statement_visible)
    .bind(statement_visible.is_none())
    .bind(subject_scope)
    .bind(time_from)
    .bind(time_to)
    .bind(amount_min)
    .bind(amount_max)
    .bind(CHAIN_FACT_CAP + 1)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    let truncated = rows.len() as i64 > CHAIN_FACT_CAP;
    rows.truncate(CHAIN_FACT_CAP as usize);
    Ok((rows, truncated))
}

/// 按 id 集装载链事实行（provenance 复用；canonical 谓词内联，非 canonical 行永不返回；
/// `visible` 三态交集防 id 探测——调用者不可见的事实不解析回跳、不披露存在性）。
pub(crate) async fn chain_facts_by_ids<'c, E>(
    db: E,
    ids: &[i64],
    visible: Option<&[i64]>,
) -> Result<Vec<crate::transaction_chain::ChainFactRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(concat!(
        r#"SELECT e.id, e.code, e.notice, COALESCE(trim_scale(d.mark)::text, to_char(d.date, 'YYYYMMDD')) AS date, e.fk_place, e.fk_subject
             FROM isahl.zc_id_event e
             LEFT JOIN isahl."zc_id_scal-date" d ON d.id = e.qk_date
            WHERE e.deleted_at IS NULL AND e.id = ANY($1)
              AND ($2::boolean OR e.id = ANY($3))
              AND "#,
        alioth_service_exchange_ingest::canonical_exchange_row_filter!(),
        " AND ",
        alioth_service_exchange_ingest::simulated_row_exclusion!("e.code"),
        " ORDER BY e.id"
    ))
    .bind(ids)
    .bind(visible.is_none())
    .bind(visible)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 候选依赖行（`CF-` 码 + promoted + `factId` 指向链上事实；候选自身永不进入正式读径）。
pub(crate) async fn chain_candidates<'c, E>(
    db: E,
    visible: Option<&[i64]>,
    facts: &[crate::transaction_chain::ChainFactRow],
) -> Result<Vec<crate::transaction_chain::ChainCandidate>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    if facts.is_empty() {
        return Ok(Vec::new());
    }
    let fact_ids: Vec<String> = facts.iter().map(|f| f.id.to_string()).collect();
    let rows: Vec<(i64, serde_json::Value)> = sqlx::query_as(
        r#"SELECT id, timeline FROM ext_cta_extract.candidate_fact
            WHERE deleted_at IS NULL
              AND ($2::boolean OR id = ANY($1))
              AND timeline->>'factId' = ANY($3)
              AND timeline->>'reviewStatus' = 'promoted'
            ORDER BY id"#,
    )
    .bind(visible)
    .bind(visible.is_none())
    .bind(&fact_ids)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, timeline)| {
            let fact_id = timeline.get("factId")?.as_str()?.parse::<i64>().ok()?;
            let run_id = timeline
                .get("runId")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<i64>().ok());
            let fragment_ids = timeline
                .get("fragmentIds")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                        .collect()
                })
                .unwrap_or_default();
            Some(crate::transaction_chain::ChainCandidate {
                id,
                fact_id,
                review_status: timeline
                    .get("reviewStatus")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                promoted_at: timeline
                    .get("promotedAt")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                reviewer_id: timeline.get("reviewerId").and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_i64().map(|_| v.to_string()))
                }),
                run_id,
                fragment_ids,
            })
        })
        .collect())
}

/// 片段行（`FR-` 码；locator 投影）。
pub(crate) async fn chain_fragments<'c, E>(
    db: E,
    visible: Option<&[i64]>,
    ids: &[i64],
) -> Result<Vec<crate::transaction_chain::ChainFragment>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<(i64, serde_json::Value)> = sqlx::query_as(
        r#"SELECT id, timeline FROM ext_cta_extract.content_fragment
            WHERE deleted_at IS NULL
              AND ($2::boolean OR id = ANY($1))
              AND id = ANY($3)
            ORDER BY id"#,
    )
    .bind(visible)
    .bind(visible.is_none())
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(rows
        .into_iter()
        .map(|(id, timeline)| crate::transaction_chain::ChainFragment {
            id,
            locator: timeline.get("locator").cloned().filter(|v| !v.is_null()),
        })
        .collect())
}

/// 抽取运行行（`XR-` 码；meta.pipeline.artifactId 投影）。
pub(crate) async fn chain_runs<'c, E>(
    db: E,
    visible: Option<&[i64]>,
    ids: &[i64],
) -> Result<Vec<crate::transaction_chain::ChainRun>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<(i64, serde_json::Value)> = sqlx::query_as(
        r#"SELECT id, meta FROM ext_cta_extract.extraction_run
            WHERE deleted_at IS NULL
              AND ($2::boolean OR id = ANY($1))
              AND id = ANY($3)
            ORDER BY id"#,
    )
    .bind(visible)
    .bind(visible.is_none())
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(rows
        .into_iter()
        .map(|(id, meta)| crate::transaction_chain::ChainRun {
            id,
            artifact_id: meta
                .get("pipeline")
                .and_then(|p| p.get("artifactId"))
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<i64>().ok()),
        })
        .collect())
}

/// 原件接收回执行（`SA-` 码；id + code）。
pub(crate) async fn chain_artifacts<'c, E>(
    db: E,
    visible: Option<&[i64]>,
    ids: &[i64],
) -> Result<Vec<(i64, Option<String>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        r#"SELECT id, code FROM ext_cta_source.source_artifact
            WHERE deleted_at IS NULL
              AND ($2::boolean OR id = ANY($1))
              AND id = ANY($3)
            ORDER BY id"#,
    )
    .bind(visible)
    .bind(visible.is_none())
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 主体锚引用（`zc_id_subj-org`；可见集三态交集）。
pub(crate) async fn chain_subject_refs<'c, E>(
    db: E,
    visible: Option<&[i64]>,
    ids: &[i64],
) -> Result<Vec<(i64, Option<String>, Option<String>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(concat!(
        r#"SELECT id, code, notice FROM isahl."zc_id_subj-org"
            WHERE deleted_at IS NULL AND "#,
        alioth_service_exchange_ingest::simulated_row_exclusion!(),
        r#"
              AND ($2::boolean OR id = ANY($1))
              AND id = ANY($3)
            ORDER BY id"#
    ))
    .bind(visible)
    .bind(visible.is_none())
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 场所锚引用（`zc_id_place`；可见集三态交集）。
pub(crate) async fn chain_place_refs<'c, E>(
    db: E,
    visible: Option<&[i64]>,
    ids: &[i64],
) -> Result<Vec<(i64, Option<String>, Option<String>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(concat!(
        r#"SELECT id, code, notice FROM isahl.zc_id_place
            WHERE deleted_at IS NULL AND "#,
        alioth_service_exchange_ingest::simulated_row_exclusion!(),
        r#"
              AND ($2::boolean OR id = ANY($1))
              AND id = ANY($3)
            ORDER BY id"#
    ))
    .bind(visible)
    .bind(visible.is_none())
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 人工确认因果结论边（`zc_id_event_rr_reason`；causal_links 可见集三态交集；
/// 端点交集在装配层完成——单端不可见 ⇒ 整边不出现）。
pub(crate) async fn chain_confirmed_links<'c, E>(
    db: E,
    visible: Option<&[i64]>,
) -> Result<Vec<crate::transaction_chain::ChainLink>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    match visible {
        // 显式空授权集（`[]`）⇒ 恒零行（不可见端不产生候选边）。
        Some([]) => Ok(Vec::new()),
        Some(ids) => sqlx::query_as(
            // 关系表无 `code` 列 ⇒ 隔离判据 = 端点行 code 探测（任一端为 `C4D-` 模拟行即整边排除）。
            r#"SELECT l.id, l.ref_left, l.ref_right FROM isahl.zc_id_event_rr_reason l
                WHERE l.deleted_at IS NULL AND l.id = ANY($1)
                  AND NOT EXISTS (SELECT 1 FROM isahl.zc_id_event e
                                   WHERE e.id IN (l.ref_left, l.ref_right) AND e.code LIKE 'C4D-%')
                ORDER BY l.id"#,
        )
        .bind(ids)
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx),
        // 缺键 ⇒ 无约束（RlsPredicate::Unrestricted 同口径）。
        None => sqlx::query_as(
            r#"SELECT l.id, l.ref_left, l.ref_right FROM isahl.zc_id_event_rr_reason l
                WHERE l.deleted_at IS NULL
                  AND NOT EXISTS (SELECT 1 FROM isahl.zc_id_event e
                                   WHERE e.id IN (l.ref_left, l.ref_right) AND e.code LIKE 'C4D-%')
                ORDER BY l.id"#,
        )
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx),
    }
}

/// ExchangeEvent → isahl.zc_id_event
#[derive(Clone)]
pub struct ExchangeEventRepository {
    generic: GenericRepository<ExchangeEvent>,
}

impl ExchangeEventRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for ExchangeEventRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        ExchangeEvent,
        CreateExchangeEventRequest,
        UpdateExchangeEventRequest,
        AliothError,
    > for ExchangeEventRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<ExchangeEvent>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<ExchangeEvent>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<ExchangeEvent>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<ExchangeEvent>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateExchangeEventRequest,
        user_id: i64,
    ) -> Result<ExchangeEvent, AliothError> {
        let _ = (req, user_id);
        Err(AliothError::BadRequest(
            "父表只读：写入请使用叶子实体".into(),
        ))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateExchangeEventRequest,
        user_id: i64,
    ) -> Result<Option<ExchangeEvent>, AliothError> {
        let _ = (id, req, user_id);
        Err(AliothError::BadRequest(
            "父表只读：写入请使用叶子实体".into(),
        ))
    }
    async fn delete(&self, id: i64, user_id: i64) -> Result<(), AliothError> {
        self.generic.delete(id, user_id).await
    }
    async fn batch_delete(&self, ids: Vec<i64>, user_id: i64) -> Result<(), AliothError> {
        self.generic.batch_delete(ids, user_id).await
    }
}

/// ExchangePlace → isahl.zc_id_place
#[derive(Clone)]
pub struct ExchangePlaceRepository {
    generic: GenericRepository<ExchangePlace>,
}

impl ExchangePlaceRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for ExchangePlaceRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        ExchangePlace,
        CreateExchangePlaceRequest,
        UpdateExchangePlaceRequest,
        AliothError,
    > for ExchangePlaceRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<ExchangePlace>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<ExchangePlace>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<ExchangePlace>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<ExchangePlace>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateExchangePlaceRequest,
        user_id: i64,
    ) -> Result<ExchangePlace, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("TX", "PFB", "↓_FH"))
                .await
                .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl."zc_id_stor-plc-area" (code, notice, fk_parent, ck_timezone, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.parent_id)
            .bind(req.timezone_id)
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
            .ok_or_else(|| AliothError::NotFound(format!("exchange_places {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateExchangePlaceRequest,
        user_id: i64,
    ) -> Result<Option<ExchangePlace>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("TX", "PFB", "↓_FH"))
                .await
                .map_err(AliothError::from)?;
        let rows = sqlx::query(r#" UPDATE isahl.zc_id_place SET code = COALESCE($1, code), notice = COALESCE($2, notice), fk_parent = COALESCE($3, fk_parent), ck_timezone = COALESCE($4, ck_timezone), updated_at = NOW(), updated_by_id = $5, dk_scene = $6, dk_factor = $7, dk_function = $8 WHERE id = $9 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.parent_id)
            .bind(req.timezone_id)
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
