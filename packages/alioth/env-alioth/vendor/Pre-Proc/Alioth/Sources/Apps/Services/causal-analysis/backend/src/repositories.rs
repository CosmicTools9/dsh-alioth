//! causal-analysis Repository — 通用 crud 面（GenericRepository 委托读/删，写径带静态本体坐标）
use async_trait::async_trait;
use common::AliothError;
use crud::{AliothRepository, GenericRepository, ListQuery, PaginatedResponse};
use sqlx::PgPool;

use crate::models::{
    CausalEvidence, CausalLink, CreateCausalEvidenceRequest, CreateCausalLinkRequest,
    UpdateCausalEvidenceRequest, UpdateCausalLinkRequest,
};

/// 因果图派生——link 行（id, ref_left, ref_right, qk_period；软删过滤；行级可见性谓词）。
///
/// 行级可见性（change `fix-cta-architecture-deepening`；grilling Q6/Q5）：
/// - `In(ids)` ⇒ SQL 下推 `id = ANY($1)`：不可见边在库内即被排除，装配与置信度评分只处理
///   可见行（不再整表读入后内存过滤）；
/// - `Empty` ⇒ 零行短路（不触库：不可见边既不装配也不评分）；
/// - `Unrestricted` ⇒ 原全量查询（缺键/无上下文，向后兼容）。
///
/// Derive 的 Q5「已存在」压制集 MUST 传 `Unrestricted`：排除语义独立于查看者可见性，
/// 不可见边仍须压制重复候选（不得改成可见边集合）。
pub async fn causal_link_rows<'c, E>(
    db: E,
    pred: &common::visibility::RlsPredicate,
) -> Result<Vec<crate::models::CausalLinkRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    match pred {
        common::visibility::RlsPredicate::Empty => Ok(Vec::new()),
        common::visibility::RlsPredicate::In(ids) => sqlx::query_as(
            r#"SELECT id, ref_left, ref_right, qk_period FROM isahl."zc_id_event_rr_reason" WHERE deleted_at IS NULL AND (code IS NULL OR code NOT LIKE 'C4D-%') AND id = ANY($1)"#,
        )
        .bind(ids)
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx),
        common::visibility::RlsPredicate::Unrestricted => sqlx::query_as(
            r#"SELECT id, ref_left, ref_right, qk_period FROM isahl."zc_id_event_rr_reason" WHERE deleted_at IS NULL AND (code IS NULL OR code NOT LIKE 'C4D-%')"#,
        )
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx),
    }
}

/// 因果图派生——evidence 行（ref_left, ref_right；软删过滤）。
pub async fn causal_evidence_rows<'c, E>(
    db: E,
) -> Result<Vec<crate::models::CausalEvidenceRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT ref_left, ref_right FROM isahl."zc_id_operation_rr_event" WHERE deleted_at IS NULL AND (code IS NULL OR code NOT LIKE 'C4D-%')"#,
    )
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 节点语义 enrich——事件标签行（id, notice, fk_place；**无 ONLY** ⇒ zc_id_event 继承族
/// 全量可见，含 ingest 写入的 zc_id_even-log 叶行；软删过滤；ANY($1) 批量）。
pub async fn event_label_rows<'c, E>(
    db: E,
    ids: &[i64],
) -> Result<Vec<crate::models::EventLabelRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(concat!(
        r#"SELECT id, notice, fk_place FROM isahl.zc_id_event WHERE id = ANY($1) AND deleted_at IS NULL AND "#,
        crate::models::canonical_exchange_row_filter!(),
        r#"
           UNION ALL
           SELECT id, notice, NULL::bigint AS fk_place FROM isahl."zc_id_stat-smt-voucher"
            WHERE id = ANY($1) AND deleted_at IS NULL AND "#,
        crate::models::canonical_statement_row_filter!(),
        r#"
           UNION ALL
           SELECT id, notice, fk_place FROM isahl."zc_id_stat-trade_order"
            WHERE id = ANY($1) AND deleted_at IS NULL AND "#,
        crate::models::canonical_statement_row_filter!(),
    ))
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 因果推导——事件行（id, notice, fk_place, timeline；**无 ONLY** ⇒ `zc_id_event` 继承族全量
/// 可见，含 ingest 写入的 `zc_id_even-log` 叶行；软删过滤；`ORDER BY id DESC LIMIT $1` 截断事件集）。
///
/// 父表只读：本查询零写径，仅投影既有时序/空间锚。
pub async fn derive_event_rows(
    db: &sqlx::PgPool,
    limit: i64,
    pred: &common::visibility::RlsPredicate,
    statement_pred: &common::visibility::RlsPredicate,
) -> Result<Vec<crate::models::DeriveEventRow>, AliothError> {
    let mut rows: Vec<crate::models::DeriveEventRow> = match pred {
        common::visibility::RlsPredicate::Empty => Vec::new(),
        common::visibility::RlsPredicate::In(ids) => sqlx::query_as(concat!(
            r#"SELECT id, notice, fk_place, timeline FROM isahl.zc_id_event WHERE deleted_at IS NULL AND id = ANY($1) AND "#,
            crate::models::canonical_exchange_row_filter!(),
            " ORDER BY id DESC LIMIT $2",
        ))
        .bind(ids)
        .bind(limit)
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx)?,
        common::visibility::RlsPredicate::Unrestricted => sqlx::query_as(concat!(
            r#"SELECT id, notice, fk_place, timeline FROM isahl.zc_id_event WHERE deleted_at IS NULL AND "#,
            crate::models::canonical_exchange_row_filter!(),
            " ORDER BY id DESC LIMIT $1",
        ))
        .bind(limit)
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx)?,
    };

    let statement_rows: Vec<crate::models::DeriveEventRow> = match statement_pred {
        common::visibility::RlsPredicate::Empty => Vec::new(),
        common::visibility::RlsPredicate::In(ids) => sqlx::query_as(concat!(
            r#"SELECT id, notice, NULL::bigint AS fk_place, NULL::jsonb AS timeline
                 FROM isahl."zc_id_stat-smt-voucher"
                WHERE deleted_at IS NULL AND id = ANY($1) AND "#,
            crate::models::canonical_statement_row_filter!(),
            r#"
               UNION ALL
               SELECT id, notice, fk_place, NULL::jsonb AS timeline
                 FROM isahl."zc_id_stat-trade_order"
                WHERE deleted_at IS NULL AND id = ANY($1) AND "#,
            crate::models::canonical_statement_row_filter!(),
            " ORDER BY id DESC LIMIT $2"
        ))
        .bind(ids)
        .bind(limit)
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx)?,
        common::visibility::RlsPredicate::Unrestricted => sqlx::query_as(concat!(
            r#"SELECT id, notice, NULL::bigint AS fk_place, NULL::jsonb AS timeline
                 FROM isahl."zc_id_stat-smt-voucher"
                WHERE deleted_at IS NULL AND "#,
            crate::models::canonical_statement_row_filter!(),
            r#"
               UNION ALL
               SELECT id, notice, fk_place, NULL::jsonb AS timeline
                 FROM isahl."zc_id_stat-trade_order"
                WHERE deleted_at IS NULL AND "#,
            crate::models::canonical_statement_row_filter!(),
            " ORDER BY id DESC LIMIT $1"
        ))
        .bind(limit)
        .fetch_all(db)
        .await
        .map_err(AliothError::from_sqlx)?,
    };
    rows.extend(statement_rows);
    rows.sort_by_key(|row| std::cmp::Reverse(row.0));
    rows.truncate(limit as usize);
    Ok(rows)
}

/// 因果推导——金额行（id, mark；软删过滤；ANY($1) 批量）。
///
/// `mark` 可空 ⇒ `Option<Decimal>` 承载，消费侧跳过 NULL（金额只参与服务端比值计算）。
pub async fn amount_marks<'c, E>(
    db: E,
    ids: &[i64],
) -> Result<Vec<crate::models::AmountRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT id, mark FROM isahl."zc_id_scal-amount" WHERE id = ANY($1) AND deleted_at IS NULL"#,
    )
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 节点语义 enrich——场所标签行（id, notice；软删过滤）。
pub async fn place_label_rows<'c, E>(
    db: E,
    ids: &[i64],
) -> Result<Vec<crate::models::PlaceLabelRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT id, notice FROM isahl."zc_id_place" WHERE id = ANY($1) AND deleted_at IS NULL"#,
    )
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// CausalLink → isahl.zc_id_event_rr_reason
#[derive(Clone)]
pub struct CausalLinkRepository {
    generic: GenericRepository<CausalLink>,
}

impl CausalLinkRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for CausalLinkRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl AliothRepository<CausalLink, CreateCausalLinkRequest, UpdateCausalLinkRequest, AliothError>
    for CausalLinkRepository
{
    async fn list(&self, query: &ListQuery) -> Result<PaginatedResponse<CausalLink>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<CausalLink>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<CausalLink>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<CausalLink>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateCausalLinkRequest,
        user_id: i64,
    ) -> Result<CausalLink, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl.zc_id_event_rr_reason (code, notice, ref_left, ref_right, qk_period, created_by_id) VALUES ($1, $2, $3, $4, $5, $6) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.cause_event_id)
            .bind(req.effect_event_id)
            .bind(req.period)
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AliothError::from)?;
        tx.commit().await.map_err(AliothError::from)?;
        self.get(id)
            .await?
            .ok_or_else(|| AliothError::NotFound(format!("causal_links {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateCausalLinkRequest,
        user_id: i64,
    ) -> Result<Option<CausalLink>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let rows = sqlx::query(r#" UPDATE isahl.zc_id_event_rr_reason SET code = COALESCE($1, code), notice = COALESCE($2, notice), ref_left = COALESCE($3, ref_left), ref_right = COALESCE($4, ref_right), qk_period = COALESCE($5, qk_period), updated_at = NOW(), updated_by_id = $6 WHERE id = $7 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.cause_event_id)
            .bind(req.effect_event_id)
            .bind(req.period)
            .bind(user_id)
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

/// CausalEvidence → isahl.zc_id_operation_rr_event
#[derive(Clone)]
pub struct CausalEvidenceRepository {
    generic: GenericRepository<CausalEvidence>,
}

impl CausalEvidenceRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for CausalEvidenceRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        CausalEvidence,
        CreateCausalEvidenceRequest,
        UpdateCausalEvidenceRequest,
        AliothError,
    > for CausalEvidenceRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<CausalEvidence>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<CausalEvidence>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<CausalEvidence>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<CausalEvidence>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateCausalEvidenceRequest,
        user_id: i64,
    ) -> Result<CausalEvidence, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl.zc_id_operation_rr_event (code, notice, ref_left, ref_right, qk_period, created_by_id) VALUES ($1, $2, $3, $4, $5, $6) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.operation_id)
            .bind(req.event_id)
            .bind(req.period)
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AliothError::from)?;
        tx.commit().await.map_err(AliothError::from)?;
        self.get(id)
            .await?
            .ok_or_else(|| AliothError::NotFound(format!("causal_evidence {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateCausalEvidenceRequest,
        user_id: i64,
    ) -> Result<Option<CausalEvidence>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let rows = sqlx::query(r#" UPDATE isahl.zc_id_operation_rr_event SET code = COALESCE($1, code), notice = COALESCE($2, notice), ref_left = COALESCE($3, ref_left), ref_right = COALESCE($4, ref_right), qk_period = COALESCE($5, qk_period), updated_at = NOW(), updated_by_id = $6 WHERE id = $7 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.operation_id)
            .bind(req.event_id)
            .bind(req.period)
            .bind(user_id)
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
