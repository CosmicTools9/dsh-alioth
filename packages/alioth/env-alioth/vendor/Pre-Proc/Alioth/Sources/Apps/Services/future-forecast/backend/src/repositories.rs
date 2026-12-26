//! future-forecast Repository — 通用 crud 面（GenericRepository 委托读/删，写径带静态本体坐标）
use async_trait::async_trait;
use common::AliothError;
use crud::{AliothRepository, GenericRepository, ListQuery, PaginatedResponse};
use sqlx::PgPool;

use crate::models::{
    CreateForecastAccuracyRequest, CreateForecastLinkRequest, CreateForecastScenarioRequest,
    CreateForecastSignalRequest, ForecastAccuracy, ForecastLink, ForecastScenario, ForecastSignal,
    UpdateForecastAccuracyRequest, UpdateForecastLinkRequest, UpdateForecastScenarioRequest,
    UpdateForecastSignalRequest,
};

/// 精度计算——scenario 行（code, notice, `qk_date-segm` 引用 id, 截止日期真值 yyyymmdd）。
///
/// 日期真值经 `zc_id_scal-date` JOIN 取（`mark` 缺失时按 UTC 日期补算）；`qk_*` 是标量引用 id，
/// MUST NOT 直接比较（ALIOTH_ONTOLOGY_SPEC §五）。软删过滤；不存在 ⇒ None。
pub async fn forecast_scenario_deadline<'c, E>(
    db: E,
    scenario_id: i64,
) -> Result<Option<(Option<String>, Option<String>, Option<i64>, Option<i64>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT p.code, p.notice, p."qk_date-segm",
                  COALESCE(d.mark, to_char(d.date AT TIME ZONE 'UTC', 'YYYYMMDD')::numeric)::bigint
             FROM isahl.zc_id_plan p
             LEFT JOIN isahl."zc_id_scal-date" d ON d.id = p."qk_date-segm"
            WHERE p.id = $1 AND p.deleted_at IS NULL"#,
    )
    .bind(scenario_id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 精度计算——链接触达事件 `(id, 日期真值 yyyymmdd)`（软删过滤；事件端缺失的链接不计；
/// 事件无日期或日期标量缺失 ⇒ 日期真值 None）。
///
/// 日期真值经 `zc_id_scal-date` JOIN 取，MUST NOT 比较 `qk_*` 标量引用 id。
/// 单次取数同时供给可见性过滤（`exchange_events` 谓词）与因果链计数——原
/// `forecast_linked_event_dates` / `forecast_linked_event_ids` 两次同 JOIN 查询合并为一次。
pub async fn forecast_linked_events<'c, E>(
    db: E,
    scenario_id: i64,
) -> Result<Vec<(i64, Option<i64>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT e.id,
                  COALESCE(d.mark, to_char(d.date AT TIME ZONE 'UTC', 'YYYYMMDD')::numeric)::bigint
             FROM isahl."zc_id_plan_rr_event" l
             JOIN isahl.zc_id_event e ON e.id = l.ref_right AND e.deleted_at IS NULL
             LEFT JOIN isahl."zc_id_scal-date" d ON d.id = e.qk_date
            WHERE l.ref_left = $1 AND l.deleted_at IS NULL
            ORDER BY e.id"#,
    )
    .bind(scenario_id)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 精度计算——等级标准行（id, code, lv_value；按 lv_value 降序）。
pub async fn forecast_standard_rows<'c, E>(
    db: E,
) -> Result<Vec<(i64, Option<String>, rust_decimal::Decimal)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT id, code, lv_value FROM isahl."zc_id_leve-standard" WHERE deleted_at IS NULL ORDER BY lv_value DESC"#,
    )
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 预测链接两端的载体表与存在性查询（软删过滤）：链接行 MUST NOT 落悬空引用。
const LINK_REF_SIDES: [(&str, &str); 2] = [
    (
        "zc_id_plan",
        r#"SELECT EXISTS (SELECT 1 FROM isahl.zc_id_plan WHERE id = $1 AND deleted_at IS NULL)"#,
    ),
    (
        "zc_id_event",
        r#"SELECT EXISTS (SELECT 1 FROM isahl.zc_id_event WHERE id = $1 AND deleted_at IS NULL)"#,
    ),
];

/// 链接单端引用校验：缺省 ⇒ 400（创建时两端必填），不存在或已软删 ⇒ 400。
async fn require_link_ref(
    tx: &mut sqlx::PgConnection,
    side: (&'static str, &'static str),
    id: Option<i64>,
) -> Result<(), AliothError> {
    let (table, sql) = side;
    let id = id.ok_or_else(|| {
        AliothError::BadRequest(format!(
            "forecast_links 必须同时提供 planId 与 eventId（缺 {table}）"
        ))
    })?;
    let exists: bool = sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    if !exists {
        return Err(AliothError::BadRequest(format!(
            "{table} 引用 id 非法: {id}"
        )));
    }
    Ok(())
}

/// 因果链计数——引用给定事件集的 zc_id_event_rr_reason 行数
/// （兑现 future-forecast → causal-analysis 声明依赖；读侧，空集 ⇒ 0）。
pub async fn causal_link_count_for_events<'c, E>(
    db: E,
    event_ids: &[i64],
) -> Result<i64, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_event_rr_reason"
           WHERE deleted_at IS NULL AND (ref_left = ANY($1) OR ref_right = ANY($1))"#,
    )
    .bind(event_ids)
    .fetch_one(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// ForecastScenario → isahl.zc_id_plan
#[derive(Clone)]
pub struct ForecastScenarioRepository {
    generic: GenericRepository<ForecastScenario>,
}

impl ForecastScenarioRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for ForecastScenarioRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        ForecastScenario,
        CreateForecastScenarioRequest,
        UpdateForecastScenarioRequest,
        AliothError,
    > for ForecastScenarioRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<ForecastScenario>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<ForecastScenario>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<ForecastScenario>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<ForecastScenario>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateForecastScenarioRequest,
        user_id: i64,
    ) -> Result<ForecastScenario, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("WF", "FMA", "!.BA"))
                .await
                .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl."zc_id_plan-mili-scenario" (code, notice, cron, "qk_date-segm", "qk_time-segm", qk_progress, lk_health, lk_priority, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.cron)
            .bind(req.deadline)
            .bind(req.period)
            .bind(req.progress)
            .bind(req.health)
            .bind(req.priority)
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
            .ok_or_else(|| AliothError::NotFound(format!("forecast_scenarios {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateForecastScenarioRequest,
        user_id: i64,
    ) -> Result<Option<ForecastScenario>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("WF", "FMA", "!.BA"))
                .await
                .map_err(AliothError::from)?;
        let rows = sqlx::query(r#" UPDATE isahl.zc_id_plan SET code = COALESCE($1, code), notice = COALESCE($2, notice), cron = COALESCE($3, cron), "qk_time-segm" = COALESCE($4, "qk_time-segm"), qk_progress = COALESCE($5, qk_progress), lk_health = COALESCE($6, lk_health), lk_priority = COALESCE($7, lk_priority), updated_at = NOW(), updated_by_id = $8, dk_scene = $9, dk_factor = $10, dk_function = $11, "qk_date-segm" = COALESCE($13, "qk_date-segm") WHERE id = $12 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.cron)
            .bind(req.period)
            .bind(req.progress)
            .bind(req.health)
            .bind(req.priority)
            .bind(user_id)
            .bind(dk_scene)
            .bind(dk_factor)
            .bind(dk_function)
            .bind(id)
            .bind(req.deadline)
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

/// ForecastSignal → isahl."zc_id_oper-orient_prj"
#[derive(Clone)]
pub struct ForecastSignalRepository {
    generic: GenericRepository<ForecastSignal>,
}

impl ForecastSignalRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for ForecastSignalRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        ForecastSignal,
        CreateForecastSignalRequest,
        UpdateForecastSignalRequest,
        AliothError,
    > for ForecastSignalRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<ForecastSignal>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<ForecastSignal>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<ForecastSignal>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<ForecastSignal>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateForecastSignalRequest,
        user_id: i64,
    ) -> Result<ForecastSignal, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("WF", "FMA", "↓_GG"))
                .await
                .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl."zc_id_oper-orient_prj" (code, notice, qk_period, qk_effort, meta, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.period)
            .bind(req.work_duration)
            .bind(req.meta)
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
            .ok_or_else(|| AliothError::NotFound(format!("forecast_signals {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateForecastSignalRequest,
        user_id: i64,
    ) -> Result<Option<ForecastSignal>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("WF", "FMA", "↓_GG"))
                .await
                .map_err(AliothError::from)?;
        let rows = sqlx::query(r#" UPDATE isahl."zc_id_oper-orient_prj" SET code = COALESCE($1, code), notice = COALESCE($2, notice), qk_period = COALESCE($3, qk_period), qk_effort = COALESCE($4, qk_effort), meta = COALESCE($5, meta), updated_at = NOW(), updated_by_id = $6, dk_scene = $7, dk_factor = $8, dk_function = $9 WHERE id = $10 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.period)
            .bind(req.work_duration)
            .bind(req.meta)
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

/// ForecastLink → isahl.zc_id_plan_rr_event
#[derive(Clone)]
pub struct ForecastLinkRepository {
    generic: GenericRepository<ForecastLink>,
}

impl ForecastLinkRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for ForecastLinkRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        ForecastLink,
        CreateForecastLinkRequest,
        UpdateForecastLinkRequest,
        AliothError,
    > for ForecastLinkRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<ForecastLink>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<ForecastLink>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<ForecastLink>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<ForecastLink>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateForecastLinkRequest,
        user_id: i64,
    ) -> Result<ForecastLink, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        // 创建：两端必填且必须真实存在；缺任一端 ⇒ 400，不落 NULL 引用行。
        require_link_ref(&mut tx, LINK_REF_SIDES[0], req.plan_id).await?;
        require_link_ref(&mut tx, LINK_REF_SIDES[1], req.event_id).await?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl.zc_id_plan_rr_event (code, ref_left, ref_right, created_by_id) VALUES ($1, $2, $3, $4) RETURNING id"#)
            .bind(req.code)
            .bind(req.plan_id)
            .bind(req.event_id)
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AliothError::from)?;
        tx.commit().await.map_err(AliothError::from)?;
        self.get(id)
            .await?
            .ok_or_else(|| AliothError::NotFound(format!("forecast_links {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateForecastLinkRequest,
        user_id: i64,
    ) -> Result<Option<ForecastLink>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        // 更新：省略的一端保留既有引用；显式提供的一端必须真实存在。
        for (side, provided) in LINK_REF_SIDES.into_iter().zip([req.plan_id, req.event_id]) {
            if provided.is_some() {
                require_link_ref(&mut tx, side, provided).await?;
            }
        }
        let rows = sqlx::query(r#" UPDATE isahl.zc_id_plan_rr_event SET code = COALESCE($1, code), ref_left = COALESCE($2, ref_left), ref_right = COALESCE($3, ref_right), updated_at = NOW(), updated_by_id = $4 WHERE id = $5 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.plan_id)
            .bind(req.event_id)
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

/// ForecastAccuracy → isahl."zc_id_leve-standard"
#[derive(Clone)]
pub struct ForecastAccuracyRepository {
    generic: GenericRepository<ForecastAccuracy>,
}

impl ForecastAccuracyRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for ForecastAccuracyRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        ForecastAccuracy,
        CreateForecastAccuracyRequest,
        UpdateForecastAccuracyRequest,
        AliothError,
    > for ForecastAccuracyRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<ForecastAccuracy>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<ForecastAccuracy>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<ForecastAccuracy>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<ForecastAccuracy>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateForecastAccuracyRequest,
        user_id: i64,
    ) -> Result<ForecastAccuracy, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl."zc_id_leve-standard" (code, notice, lv_value, created_by_id) VALUES ($1, $2, $3, $4) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.value)
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AliothError::from)?;
        tx.commit().await.map_err(AliothError::from)?;
        self.get(id)
            .await?
            .ok_or_else(|| AliothError::NotFound(format!("forecast_accuracy {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateForecastAccuracyRequest,
        user_id: i64,
    ) -> Result<Option<ForecastAccuracy>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let rows = sqlx::query(r#" UPDATE isahl."zc_id_leve-standard" SET code = COALESCE($1, code), notice = COALESCE($2, notice), lv_value = COALESCE($3, lv_value), updated_at = NOW(), updated_by_id = $4 WHERE id = $5 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.value)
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
