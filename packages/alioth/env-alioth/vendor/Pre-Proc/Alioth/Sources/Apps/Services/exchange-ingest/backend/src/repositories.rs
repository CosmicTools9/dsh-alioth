//! exchange-ingest Repository — 通用 crud 面（GenericRepository 委托读/删，写径带静态本体坐标）
use async_trait::async_trait;
use common::AliothError;
use crud::{AliothRepository, GenericRepository, ListQuery, PaginatedResponse};
use sqlx::PgPool;

use crate::models::{
    CreateIngestJobRequest, CreateIngestRecordRequest, CreateTransformRuleRequest, IngestJob,
    IngestRecord, TransformRule, UpdateIngestJobRequest, UpdateIngestRecordRequest,
    UpdateTransformRuleRequest,
};
use crate::rule_script::validate_functions;
use serde_json::Value;

/// 接入任务 `meta` 的运行期保留键：运行摘要七键（服务端执行后写回）与文件装配内部事实。
/// 通用创建 / 更新端点 MUST NOT 接受——否则客户端可以伪造 `lastRun` 或内部装配状态。
const JOB_META_RESERVED_KEYS: &[&str] = &[
    "jobId",
    "rulesApplied",
    "recordsTotal",
    "recordsTransformed",
    "fieldsMapped",
    "skipped",
    "recordsDropped",
    "recordsRestored",
    "pipeline",
    "adapter",
    "fileLoad",
];

/// 接入任务编码不得落入的同叶异分区前缀：`LB-` 定位补全运行行、`C4D-` 想定模拟行。
const JOB_FOREIGN_CODE_PREFIXES: &[&str] = &["LB-", "C4D-"];

/// 任务写径共用的分区谓词（与 `IngestJob::ROW_FILTER` 同文；`concat!` 只收字面量 ⇒ 宏形态）。
macro_rules! job_partition_predicate {
    () => {
        r#"(code IS NULL OR (code NOT LIKE 'C4D-%' AND code NOT LIKE 'LB-%'))"#
    };
}

fn job_required<'a>(value: Option<&'a str>, field: &str) -> Result<&'a str, AliothError> {
    value
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .ok_or_else(|| AliothError::BadRequest(format!("接入任务缺少必填字段：{field}")))
}

fn reject_foreign_job_code(code: &str) -> Result<(), AliothError> {
    for prefix in JOB_FOREIGN_CODE_PREFIXES {
        if code.starts_with(prefix) {
            return Err(AliothError::BadRequest(format!(
                "接入任务编码不得使用 {prefix} 前缀（同叶异分区）"
            )));
        }
    }
    Ok(())
}

/// 通用写径的 `meta` 校验：必须是对象；拒绝运行期保留键；编排键做类型校验
/// （`sourceKind/runMode/owner` 为非空字符串或 null，`schedule` 为对象或 null）。未知键放行但不投影。
pub(crate) fn validate_job_meta(meta: Option<Value>) -> Result<Option<Value>, AliothError> {
    let Some(value) = meta else {
        return Ok(None);
    };
    let Value::Object(map) = &value else {
        return Err(AliothError::BadRequest("接入任务 meta 必须是对象".into()));
    };
    for key in map.keys() {
        if JOB_META_RESERVED_KEYS.contains(&key.as_str()) {
            return Err(AliothError::BadRequest(format!(
                "接入任务 meta 不得携带运行期保留键：{key}"
            )));
        }
    }
    for key in ["sourceKind", "runMode", "owner"] {
        match map.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) if !text.trim().is_empty() => {}
            Some(_) => {
                return Err(AliothError::BadRequest(format!(
                    "接入任务 meta.{key} 必须为非空字符串"
                )));
            }
        }
    }
    match map.get("schedule") {
        None | Some(Value::Null) | Some(Value::Object(_)) => {}
        Some(_) => {
            return Err(AliothError::BadRequest(
                "接入任务 meta.schedule 必须为对象".into(),
            ));
        }
    }
    Ok(Some(value))
}

/// 规则绑定的接入任务存在性：`context` 为 null ⇒ 通用规则放行；非对象 ⇒ 400；
/// `context.jobId` 存在时 MUST 解析为活动接入任务（含分区排除）。
async fn ensure_rule_job_exists(
    tx: &mut sqlx::PgConnection,
    context: Option<&Value>,
) -> Result<(), AliothError> {
    let Some(context) = context else {
        return Ok(());
    };
    let Value::Object(map) = context else {
        return Err(AliothError::BadRequest(
            "转化规则 context 必须是对象".into(),
        ));
    };
    let Some(raw) = map.get("jobId").filter(|value| !value.is_null()) else {
        return Ok(());
    };
    let job_id = match raw {
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Number(number) => number.as_i64(),
        _ => None,
    }
    .ok_or_else(|| {
        AliothError::BadRequest(format!("转化规则 context.jobId 必须为接入任务 id：{raw}"))
    })?;
    if !ingest_job_exists(&mut *tx, job_id).await? {
        return Err(AliothError::BadRequest(format!(
            "转化规则绑定的接入任务不存在：{job_id}"
        )));
    }
    Ok(())
}

/// 转化执行——job 存在性（软删过滤 + 分区排除：想定模拟行与定位补全运行行不算接入任务）。
pub async fn ingest_job_exists<'c, E>(db: E, job_id: i64) -> Result<bool, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_scalar::<_, i64>(
        concat!(
            r#"SELECT 1::bigint FROM isahl."zc_id_oper-action_prj" WHERE id = $1 AND deleted_at IS NULL AND "#,
            crate::simulated_row_exclusion!(),
            " AND ",
            crate::foreign_run_exclusion!()
        ),
    )
    .bind(job_id)
    .fetch_optional(db)
    .await
    .map(|r| r.is_some())
    .map_err(AliothError::from_sqlx)
}

/// 转化执行——**本作业绑定**的生效规则行（id, code, expression）。
///
/// 绑定形态 = `zc_id_form-mapping.context->>'jobId'`（assemble 写入）。历史/手工规则没有
/// `jobId` ⇒ 只在作业**没有任何绑定规则**时作为通用规则参与（向后兼容）；
/// 有绑定规则的作业 MUST NOT 被全局规则二次映射（否则跨作业串味：
/// 实测作业 2 的 48 行被作业 1 的规则打上 `voucherDate`，且 `skipped` 被污染）。
pub async fn ingest_rule_rows_for_job<'c, E>(
    db: E,
    job_id: i64,
) -> Result<Vec<(i64, Option<String>, Option<String>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT id, code, expression FROM isahl."zc_id_form-mapping"
            WHERE active = TRUE AND expression IS NOT NULL AND deleted_at IS NULL
              AND context->>'jobId' = $1
            ORDER BY id"#,
    )
    .bind(job_id.to_string())
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 转化执行——**通用**规则行（无 `jobId` 绑定；历史/手工规则的向后兼容通道）。
pub async fn ingest_unbound_rule_rows<'c, E>(
    db: E,
) -> Result<Vec<(i64, Option<String>, Option<String>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT id, code, expression FROM isahl."zc_id_form-mapping"
            WHERE active = TRUE AND expression IS NOT NULL AND deleted_at IS NULL
              AND context->>'jobId' IS NULL
            ORDER BY id"#,
    )
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 转化执行——脏行（`drop-if-empty` 命中）软删并在**同一语句**留失败原因：不进记录清单、
/// 不被下游消费；`timeline._failure` = {reason, fields, ruleId, at}（change
/// `add-ingest-failure-trail-and-rerun-failed`）。映射值仍不回写。
pub async fn ingest_soft_delete_record<'c, E>(
    db: E,
    record_id: i64,
    user_id: i64,
    fields: &serde_json::Value,
    rule_id: i64,
) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"UPDATE ext_cta_extract.file_load
              SET deleted_at = NOW(), deleted_by_id = $2, updated_at = NOW(),
                  timeline = CASE WHEN jsonb_typeof(timeline) = 'object'
                                  THEN timeline || jsonb_build_object(
                                          '_failure',
                                          jsonb_build_object(
                                              'reason', 'drop-if-empty',
                                              'fields', $3::jsonb,
                                              'ruleId', $4::bigint,
                                              'at', NOW()))
                                  ELSE timeline END
            WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(record_id)
    .bind(user_id)
    .bind(fields)
    .bind(rule_id)
    .execute(db)
    .await
    .map(|_| ())
    .map_err(AliothError::from_sqlx)
}

/// 失败重跑——本作业带失败标记的软删行（id, timeline）。
pub async fn ingest_job_failed_records<'c, E>(
    db: E,
    job_id: i64,
) -> Result<Vec<(i64, Option<serde_json::Value>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT id, timeline FROM ext_cta_extract.file_load
            WHERE $1 = ANY(ak_source) AND deleted_at IS NOT NULL AND timeline ? '_failure'"#,
    )
    .bind(job_id)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 失败重跑——恢复一行：剥离 `_failure`，把上次失败（含恢复时间）追加进 `_attempts`
/// （结果追加留痕），行回到记录清单后再参与重新转化。
pub async fn ingest_restore_failed_record<'c, E>(
    db: E,
    record_id: i64,
    user_id: i64,
) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    let rows = sqlx::query(
        r#"UPDATE ext_cta_extract.file_load
              SET deleted_at = NULL, deleted_by_id = NULL, updated_at = NOW(), updated_by_id = $2,
                  timeline = (COALESCE(timeline, '{}'::jsonb) - '_failure')
                             || jsonb_build_object(
                                    '_attempts',
                                    COALESCE(timeline->'_attempts', '[]'::jsonb)
                                      || jsonb_build_array(
                                             COALESCE(timeline->'_failure', '{}'::jsonb)
                                               || jsonb_build_object('restoredAt', NOW())))
            WHERE id = $1 AND deleted_at IS NOT NULL AND timeline ? '_failure'"#,
    )
    .bind(record_id)
    .bind(user_id)
    .execute(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    if rows.rows_affected() == 0 {
        return Err(AliothError::NotFound(format!(
            "ingest_records {record_id} 不是带失败标记的软删行"
        )));
    }
    Ok(())
}

/// 转化执行——归属记录行（ak_source 含 job id ⇒ 属本作业；软删过滤）。
pub async fn ingest_job_record_rows<'c, E>(
    db: E,
    job_id: i64,
) -> Result<Vec<(i64, Option<serde_json::Value>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT id, timeline FROM ext_cta_extract.file_load
            WHERE $1 = ANY(ak_source) AND deleted_at IS NULL"#,
    )
    .bind(job_id)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 转化执行——回写记录 timeline。
pub async fn ingest_update_record_timeline<'c, E>(
    db: E,
    record_id: i64,
    timeline: &serde_json::Value,
    user_id: i64,
) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"UPDATE ext_cta_extract.file_load SET timeline = $1, updated_at = NOW(), updated_by_id = $2 WHERE id = $3 AND deleted_at IS NULL"#,
    )
    .bind(timeline)
    .bind(user_id)
    .bind(record_id)
    .execute(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// 转化执行——运行摘要写回 job `meta`。
pub async fn ingest_update_job_meta<'c, E>(
    db: E,
    job_id: i64,
    meta: &serde_json::Value,
    user_id: i64,
) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"UPDATE isahl."zc_id_oper-action_prj" SET meta = $1, updated_at = NOW(), updated_by_id = $2 WHERE id = $3 AND deleted_at IS NULL"#,
    )
    .bind(meta)
    .bind(user_id)
    .bind(job_id)
    .execute(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// 转化执行——job `meta`（软删过滤；file job 的 pipeline/adapter/fileLoad 承载）。
pub async fn ingest_job_meta<'c, E>(
    db: E,
    job_id: i64,
) -> Result<Option<serde_json::Value>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_scalar(
        concat!(
            r#"SELECT meta FROM isahl."zc_id_oper-action_prj" WHERE id = $1 AND deleted_at IS NULL AND "#,
            crate::simulated_row_exclusion!(),
            " AND ",
            crate::foreign_run_exclusion!()
        ),
    )
    .bind(job_id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 转化执行——锁 job 行（同 job 并发 run 串行化；file 装载防重的前提）。
pub async fn ingest_lock_job<'c, E>(db: E, job_id: i64) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    let found: Option<i64> = sqlx::query_scalar(concat!(
        r#"SELECT id FROM isahl."zc_id_oper-action_prj" WHERE id = $1 AND deleted_at IS NULL AND "#,
        crate::simulated_row_exclusion!(),
        " AND ",
        crate::foreign_run_exclusion!(),
        " FOR UPDATE"
    ))
    .bind(job_id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    found
        .map(|_| ())
        .ok_or_else(|| AliothError::NotFound(format!("ingest_jobs {job_id} not found")))
}

/// 转化执行——锚点 run `meta`（file 发现 run 的指纹集）。
pub async fn ingest_discovery_run_meta<'c, E>(
    db: E,
    run_id: i64,
) -> Result<Option<serde_json::Value>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_scalar(
        r#"SELECT meta FROM isahl."zc_id_oper-observe_prj" WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(run_id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 转化执行——connection endpoint `settings`（白名单根来源）。
pub async fn ingest_endpoint_settings<'c, E>(
    db: E,
    endpoint_id: i64,
) -> Result<Option<serde_json::Value>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_scalar(r#"SELECT settings FROM isahl."zc_id_prot-openapi_config" WHERE id = $1"#)
        .bind(endpoint_id)
        .fetch_optional(db)
        .await
        .map_err(AliothError::from_sqlx)
}

/// 转化执行——file 装载行落 `ext_cta_extract.file_load`（归属本 job；返回新 id）。
pub async fn ingest_insert_file_record(
    conn: &mut sqlx::PgConnection,
    job_id: i64,
    run_ref: i64,
    index: usize,
    timeline: &serde_json::Value,
    user_id: i64,
) -> Result<i64, AliothError> {
    sqlx::query_scalar(
        r#"INSERT INTO ext_cta_extract.file_load
               (code, notice, timeline, ak_source, created_by_id)
           VALUES ($1, $2, $3, $4, $5)
           RETURNING id"#,
    )
    .bind(format!("FILEADP-REC-{run_ref}-{index}"))
    .bind(format!("文件导入记录 锚点 {run_ref} #{index}"))
    .bind(timeline)
    .bind(vec![job_id])
    .bind(user_id)
    .fetch_one(conn)
    .await
    .map_err(AliothError::from_sqlx)
}

/// IngestJob → isahl."zc_id_oper-action_prj"
#[derive(Clone)]
pub struct IngestJobRepository {
    generic: GenericRepository<IngestJob>,
}

impl IngestJobRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }

    /// 活动行内编码占用检查（排除 `exclude_id` 自身与同叶异分区行）。编码是任务的身份键，
    /// 唯一性只在服务层保证（部分唯一索引属 DDL，归模型中心）。
    async fn ensure_code_available(
        tx: &mut sqlx::PgConnection,
        code: &str,
        exclude_id: i64,
    ) -> Result<(), AliothError> {
        let taken = sqlx::query_scalar::<_, bool>(
            concat!(
                r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_oper-action_prj" WHERE code = $1 AND deleted_at IS NULL AND id <> $2 AND "#,
                job_partition_predicate!(),
                r#")"#
            ),
        )
        .bind(code)
        .bind(exclude_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
        if taken {
            return Err(AliothError::Conflict(format!("接入任务编码已占用：{code}")));
        }
        Ok(())
    }
}

impl From<PgPool> for IngestJobRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl AliothRepository<IngestJob, CreateIngestJobRequest, UpdateIngestJobRequest, AliothError>
    for IngestJobRepository
{
    async fn list(&self, query: &ListQuery) -> Result<PaginatedResponse<IngestJob>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<IngestJob>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<IngestJob>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<IngestJob>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateIngestJobRequest,
        user_id: i64,
    ) -> Result<IngestJob, AliothError> {
        let code = job_required(req.code.as_deref(), "code")?;
        let name = job_required(req.name.as_deref(), "name")?;
        reject_foreign_job_code(code)?;
        let meta = validate_job_meta(req.meta)?;
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        Self::ensure_code_available(&mut tx, code, 0).await?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("JB", "FHC", "↓_GG"))
                .await
                .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl."zc_id_oper-action_prj" (code, notice, tk_batch_no, qk_period, fk_subject, meta, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING id"#)
            .bind(code)
            .bind(name)
            .bind(req.batch_no)
            .bind(req.period)
            .bind(req.subject_id)
            .bind(meta)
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
            .ok_or_else(|| AliothError::NotFound(format!("ingest_jobs {} not found", id)))
    }
    /// `meta` 合并写（`meta || $6`）：改编排键不抹运行摘要；保留键已在入参拒绝。
    /// 编码入参非空才查重并排除自身；分区外行（`LB-` / `C4D-`）不可经本端点改写。
    async fn update(
        &self,
        id: i64,
        req: UpdateIngestJobRequest,
        user_id: i64,
    ) -> Result<Option<IngestJob>, AliothError> {
        let code = match req.code.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => {
                reject_foreign_job_code(raw)?;
                Some(raw)
            }
            _ => None,
        };
        let meta = validate_job_meta(req.meta)?;
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        if let Some(code) = code {
            Self::ensure_code_available(&mut tx, code, id).await?;
        }
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("JB", "FHC", "↓_GG"))
                .await
                .map_err(AliothError::from)?;
        let rows = sqlx::query(concat!(
            r#" UPDATE isahl."zc_id_oper-action_prj" SET code = COALESCE($1, code), notice = COALESCE($2, notice), tk_batch_no = COALESCE($3, tk_batch_no), qk_period = COALESCE($4, qk_period), fk_subject = COALESCE($5, fk_subject), meta = CASE WHEN $6::jsonb IS NULL THEN meta ELSE COALESCE(meta, '{}'::jsonb) || $6::jsonb END, updated_at = NOW(), updated_by_id = $7, dk_scene = $8, dk_factor = $9, dk_function = $10 WHERE id = $11 AND deleted_at IS NULL AND "#,
            job_partition_predicate!()
        ))
            .bind(code)
            .bind(req.name)
            .bind(req.batch_no)
            .bind(req.period)
            .bind(req.subject_id)
            .bind(meta)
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

/// TransformRule → isahl."zc_id_form-mapping"
#[derive(Clone)]
pub struct TransformRuleRepository {
    generic: GenericRepository<TransformRule>,
}

impl TransformRuleRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for TransformRuleRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        TransformRule,
        CreateTransformRuleRequest,
        UpdateTransformRuleRequest,
        AliothError,
    > for TransformRuleRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<TransformRule>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<TransformRule>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<TransformRule>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<TransformRule>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateTransformRuleRequest,
        user_id: i64,
    ) -> Result<TransformRule, AliothError> {
        // 写入期校验自证：与 assemble / 运行期同源（平台 Rhai 引擎；语法 + 白名单），
        // 非法脚本在此失败，不留给运行期逐行静默跳过。
        if let Some(expression) = req.expression.as_deref() {
            validate_functions(expression)?;
        }
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        ensure_rule_job_exists(&mut tx, req.context.as_ref()).await?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl."zc_id_form-mapping" (code, notice, expression, context, active, valid_at, created_by_id) VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.expression)
            .bind(req.context)
            .bind(req.active)
            .bind(req.valid_at)
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AliothError::from)?;
        tx.commit().await.map_err(AliothError::from)?;
        self.get(id)
            .await?
            .ok_or_else(|| AliothError::NotFound(format!("transform_rules {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateTransformRuleRequest,
        user_id: i64,
    ) -> Result<Option<TransformRule>, AliothError> {
        // 写入期校验自证（同 create；`expression = COALESCE($3, expression)` 只写传入值）。
        if let Some(expression) = req.expression.as_deref() {
            validate_functions(expression)?;
        }
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        ensure_rule_job_exists(&mut tx, req.context.as_ref()).await?;
        let rows = sqlx::query(r#" UPDATE isahl."zc_id_form-mapping" SET code = COALESCE($1, code), notice = COALESCE($2, notice), expression = COALESCE($3, expression), context = COALESCE($4, context), active = COALESCE($5, active), valid_at = COALESCE($6, valid_at), updated_at = NOW(), updated_by_id = $7 WHERE id = $8 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.expression)
            .bind(req.context)
            .bind(req.active)
            .bind(req.valid_at)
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

/// IngestRecord → ext_cta_extract.file_load（ext-adapter 管线记录）
#[derive(Clone)]
pub struct IngestRecordRepository {
    generic: GenericRepository<IngestRecord>,
}

impl IngestRecordRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for IngestRecordRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        IngestRecord,
        CreateIngestRecordRequest,
        UpdateIngestRecordRequest,
        AliothError,
    > for IngestRecordRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<IngestRecord>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<IngestRecord>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<IngestRecord>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<IngestRecord>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateIngestRecordRequest,
        user_id: i64,
    ) -> Result<IngestRecord, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO ext_cta_extract.file_load
                   (code, notice, qk_date, fk_place, timeline, ak_source, created_by_id)
               VALUES ($1, $2, $3, $4, $5, $6, $7)
               RETURNING id"#,
        )
        .bind(req.code)
        .bind(req.name)
        .bind(req.date)
        .bind(req.place_id)
        .bind(req.timeline)
        .bind(req.source)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from)?;
        tx.commit().await.map_err(AliothError::from)?;
        self.get(id)
            .await?
            .ok_or_else(|| AliothError::NotFound(format!("ingest_records {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateIngestRecordRequest,
        user_id: i64,
    ) -> Result<Option<IngestRecord>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let rows = sqlx::query(
            r#"UPDATE ext_cta_extract.file_load
                  SET code = COALESCE($1, code),
                      notice = COALESCE($2, notice),
                      qk_date = COALESCE($3, qk_date),
                      fk_place = COALESCE($4, fk_place),
                      timeline = COALESCE($5, timeline),
                      ak_source = COALESCE($6, ak_source),
                      updated_at = NOW(),
                      updated_by_id = $7
                WHERE id = $8 AND deleted_at IS NULL"#,
        )
        .bind(req.code)
        .bind(req.name)
        .bind(req.date)
        .bind(req.place_id)
        .bind(req.timeline)
        .bind(req.source)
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

// ── Canonical 交易事实（change `add-cta-investigation-evidence-loop` Task 1）──────────
//
// 写径 SQL 的唯一住所：`canonical_fact::materialize_exchange_fact` 只编排事务、
// 标量与桥；行级 SQL 在此以静态语句 + 参数绑定落地（禁动态拼 SQL）。

/// canonical 事实——同 `code` 最新**canonical** 非软删行（先套谓词再 ORDER BY/LIMIT；
/// 同 code 的更新非 canonical 行不得影响重放判定）。
pub async fn canonical_latest_fact_by_code<'c, E>(
    db: E,
    code: &str,
) -> Result<
    Option<(
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<serde_json::Value>,
    )>,
    AliothError,
>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(concat!(
        r#"SELECT id, qk_date, fk_place, fk_subject, timeline
             FROM isahl."zc_id_even-log"
            WHERE code = $1 AND deleted_at IS NULL AND "#,
        crate::canonical_exchange_row_filter!(),
        " AND ",
        crate::simulated_row_exclusion!(),
        " ORDER BY id DESC LIMIT 1"
    ))
    .bind(code)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// canonical 事实——写 statement 叶（现有列；金额只落 income/outgo，trade_order 无金额）。
pub async fn insert_statement_fact<'c, E>(
    db: E,
    input: &crate::canonical_fact::CanonicalFactInput,
    date_id: i64,
    income_id: Option<i64>,
    outgo_id: Option<i64>,
    coords: (Option<i64>, Option<i64>, Option<i64>),
    user_id: i64,
) -> Result<i64, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    macro_rules! insert_amount_leaf {
        ($table:literal) => {
            sqlx::query_scalar(concat!(
                r#"INSERT INTO isahl."#,
                '"',
                $table,
                '"',
                r#"
                   (code, notice, comments, qk_date, fk_subject, fk_object,
                    qk_income, qk_outgo, dk_scene, dk_factor, dk_function, created_by_id)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                   RETURNING id"#
            ))
        };
    }
    macro_rules! insert_plain_leaf {
        ($table:literal) => {
            sqlx::query_scalar(concat!(
                r#"INSERT INTO isahl."#,
                '"',
                $table,
                '"',
                r#"
                   (code, notice, comments, qk_date, fk_subject, fk_object,
                    dk_scene, dk_factor, dk_function, created_by_id)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                   RETURNING id"#
            ))
        };
    }
    let leaf = input.leaf.as_str();
    // 订单七叶：无金额列（金额只落流水三叶）；与父表 `zc_id_stat-trade_order` 区分。
    let plain = match leaf {
        "orde-consult" => Some(insert_plain_leaf!("zc_id_orde-consult")),
        "orde-manual" => Some(insert_plain_leaf!("zc_id_orde-manual")),
        "orde-payment" => Some(insert_plain_leaf!("zc_id_orde-payment")),
        "orde-retail" => Some(insert_plain_leaf!("zc_id_orde-retail")),
        "orde-storage" => Some(insert_plain_leaf!("zc_id_orde-storage")),
        "orde-traffic" => Some(insert_plain_leaf!("zc_id_orde-traffic")),
        "order-after-sales" => Some(insert_plain_leaf!("zc_id_order-after_sales")),
        _ => None,
    };
    if let Some(query) = plain {
        return query
            .bind(&input.code)
            .bind(&input.name)
            .bind(&input.comments)
            .bind(date_id)
            .bind(input.subject_id)
            .bind(input.account_id)
            .bind(coords.0)
            .bind(coords.1)
            .bind(coords.2)
            .bind(user_id)
            .fetch_one(db)
            .await
            .map_err(AliothError::from_sqlx);
    }
    let query = match leaf {
        "bank" => insert_amount_leaf!("zc_id_stat-smt-bank"),
        "cash" => insert_amount_leaf!("zc_id_stat-smt-cash"),
        "channel" => insert_amount_leaf!("zc_id_stat-smt-channel"),
        other => {
            return Err(AliothError::BadRequest(format!(
                "未知叶名 \"{other}\"（CTA-MODEL-004 白名单；父表不可写）"
            )))
        }
    };
    query
        .bind(&input.code)
        .bind(&input.name)
        .bind(&input.comments)
        .bind(date_id)
        .bind(input.subject_id)
        .bind(input.account_id)
        .bind(income_id)
        .bind(outgo_id)
        .bind(coords.0)
        .bind(coords.1)
        .bind(coords.2)
        .bind(user_id)
        .fetch_one(db)
        .await
        .map_err(AliothError::from_sqlx)
}

/// canonical 事实——同 code 在声明叶的最新行（日期/主体/对象）。
pub async fn latest_statement_fact<'c, E>(
    db: E,
    leaf: &str,
    code: &str,
) -> Result<
    Option<(
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    )>,
    AliothError,
>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    macro_rules! select_leaf {
        ($table:literal, $amounts:literal) => {
            sqlx::query_as(concat!(
                r#"SELECT id, qk_date, fk_subject, fk_object"#,
                $amounts,
                r#" FROM isahl."#,
                '"',
                $table,
                '"',
                r#" WHERE code = $1 AND deleted_at IS NULL AND "#,
                crate::canonical_statement_row_filter!(),
                r#" ORDER BY id DESC LIMIT 1"#
            ))
        };
    }
    let query = match leaf {
        "bank" => select_leaf!("zc_id_stat-smt-bank", ", qk_income, qk_outgo"),
        "cash" => select_leaf!("zc_id_stat-smt-cash", ", qk_income, qk_outgo"),
        "channel" => select_leaf!("zc_id_stat-smt-channel", ", qk_income, qk_outgo"),
        "orde-consult" => select_leaf!("zc_id_orde-consult", ", NULL::bigint, NULL::bigint"),
        "orde-manual" => select_leaf!("zc_id_orde-manual", ", NULL::bigint, NULL::bigint"),
        "orde-payment" => select_leaf!("zc_id_orde-payment", ", NULL::bigint, NULL::bigint"),
        "orde-retail" => select_leaf!("zc_id_orde-retail", ", NULL::bigint, NULL::bigint"),
        "orde-storage" => select_leaf!("zc_id_orde-storage", ", NULL::bigint, NULL::bigint"),
        "orde-traffic" => select_leaf!("zc_id_orde-traffic", ", NULL::bigint, NULL::bigint"),
        "order-after-sales" => {
            select_leaf!("zc_id_order-after_sales", ", NULL::bigint, NULL::bigint")
        }
        other => {
            return Err(AliothError::BadRequest(format!(
                "未知叶名 \"{other}\"（CTA-MODEL-004 白名单；父表不可写）"
            )))
        }
    };
    query
        .bind(code)
        .fetch_optional(db)
        .await
        .map_err(AliothError::from_sqlx)
}

/// canonical 事实——主体↔账户有效关系桥（幂等：同 `(ref_left, ref_right)` 只一行）。
pub async fn insert_subject_account_bridge<'c, E>(
    db: E,
    subject_id: i64,
    account_id: i64,
    code: &str,
    user_id: i64,
) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_subjects_rr_account (ref_left, ref_right, code, notice, created_by_id)
           SELECT $1, $2, $3, '事实账户有效关系', $4
           WHERE NOT EXISTS (
               SELECT 1 FROM isahl.zc_id_subjects_rr_account
                WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL
           )"#,
    )
    .bind(subject_id)
    .bind(account_id)
    .bind(code)
    .bind(user_id)
    .execute(db)
    .await
    .map(|_| ())
    .map_err(AliothError::from_sqlx)
}

// ── 片段抽取 / 候选复核（ext-adapter 自有载体；change migrate-extraction-store-to-ext-adapter）──
//
// ExtractionRun / ContentFragment / CandidateFact = `ext_cta_extract` 三表
// （`XR-` / `FR-` / `CF-` 码保留——wire 契约与 NGAC 钉死码段不变；D2/D8：管线
// 机械数据不入 isahl，isahl 只承载晋级后人工确认事实）。DDL 唯一源 =
// `crate::ext_schema`（幂等自愈，不触碰 isahl）。

/// 调用者 per-user 直派 UA（`user-{id}`；授权判定时刻派生所需的 user 轴，
/// 与 exchange-source 同口径——写径不物化授权，MUST NOT 扇出 grant_rights）。
pub async fn ensure_extraction_user_ua(
    db: &mut sqlx::PgConnection,
    user_id: i64,
) -> Result<(), AliothError> {
    let ua = format!("user-{user_id}");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_attribute
               (id, o_name, fk_policy_class, created_at, updated_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1,
                  (SELECT fk_policy_class FROM isahl_auth.ngac_user_attribute
                    WHERE o_name = 'admin' AND deleted_at IS NULL LIMIT 1),
                  NOW(), NOW(), $2
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_user_attribute
                 WHERE o_name = $1 AND deleted_at IS NULL)"#,
    )
    .bind(&ua)
    .bind(user_id)
    .execute(&mut *db)
    .await
    .map_err(AliothError::from_sqlx)?;
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, ua.id, NOW(), $2
             FROM isahl_auth.ngac_user_attribute ua
            WHERE ua.o_name = $3 AND NOT EXISTS (
                  SELECT 1 FROM isahl_auth.ngac_user_rr_attribute r
                   WHERE r.fk_user = $2 AND r.fk_user_attribute = ua.id AND r.deleted_at IS NULL)"#,
    )
    .bind(format!("{ua}-assign"))
    .bind(user_id)
    .bind(&ua)
    .execute(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// 抽取运行行（`XR-` 码 + 软删过滤；不存在 ⇒ None）。
pub async fn extraction_run_row<'c, E>(
    db: E,
    id: i64,
) -> Result<Option<sqlx::postgres::PgRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"SELECT id, code, notice, meta, created_by_id, created_at
             FROM ext_cta_extract.extraction_run
            WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 新建抽取运行行（`XR-` 码；meta 承载 artifactId/fileId），返回新 id。
pub async fn insert_extraction_run<'c, E>(
    db: E,
    name: &str,
    artifact_id: i64,
    file_id: i64,
    user_id: i64,
) -> Result<(i64, String), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    let meta = serde_json::json!({
        "pipeline": {
            "kind": "extraction-run",
            "steps": ["create", "execute", "review", "promote"],
            "artifactId": artifact_id.to_string(),
            "fileId": file_id.to_string(),
        },
        "sourceKind": "artifact",
    });
    let (id, code): (i64, String) = sqlx::query_as(
        r#"INSERT INTO ext_cta_extract.extraction_run
               (id, code, notice, meta, created_by_id, updated_by_id)
           VALUES (isahl.gen_next_zuid(), 'XR-' || isahl.gen_next_zuid()::text, $1,
                   $2, $3, $3)
           RETURNING id, code"#,
    )
    .bind(name)
    .bind(meta)
    .bind(user_id)
    .fetch_one(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok((id, code))
}

/// 抽取运行行锁（同 run 并发 execute 串行化；锁内复检幂等标记）。
pub async fn extraction_lock_run<'c, E>(db: E, run_id: i64) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(r#"SELECT id FROM ext_cta_extract.extraction_run WHERE id = $1 FOR UPDATE"#)
        .bind(run_id)
        .fetch_optional(db)
        .await
        .map_err(AliothError::from_sqlx)?
        .ok_or_else(|| AliothError::NotFound(format!("extraction_runs {run_id} not found")))?;
    Ok(())
}

/// 运行 meta 读取。
pub async fn extraction_run_meta<'c, E>(
    db: E,
    run_id: i64,
) -> Result<Option<serde_json::Value>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_scalar(
        r#"SELECT meta FROM ext_cta_extract.extraction_run WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(run_id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 运行 meta 写回（事务内）。
pub async fn extraction_update_run_meta<'c, E>(
    db: E,
    run_id: i64,
    meta: &serde_json::Value,
    user_id: i64,
) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"UPDATE ext_cta_extract.extraction_run
              SET meta = $1, updated_at = NOW(), updated_by_id = $2
            WHERE id = $3"#,
    )
    .bind(meta)
    .bind(user_id)
    .bind(run_id)
    .execute(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// 原件回执行（ext_cta_source 载体；`SA-` 码；跨服务受权共享读——exchange-source 同形 SQL）。
/// 返回 (回执 id, 平台文件 id)（标量列，原数组 ak_attachment[1] 归一）。
pub async fn source_artifact_receipt<'c, E>(
    db: E,
    id: i64,
) -> Result<Option<(i64, i64)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT id, file_id FROM ext_cta_source.source_artifact
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'SA-%'"#,
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 同一原件回执已有的成功抽取运行 + 其内容哈希（批量抽取幂等跳过判据）。
pub async fn succeeded_run_for_artifact<'c, E>(
    db: E,
    artifact_id: i64,
) -> Result<Option<(i64, String)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as::<_, (i64, String)>(
        r#"SELECT id, COALESCE(meta->'extraction'->>'fileSha256', '')
             FROM ext_cta_extract.extraction_run
            WHERE deleted_at IS NULL
              AND meta->'pipeline'->>'artifactId' = $1
              AND meta->'extraction'->>'status' = 'succeeded'
            ORDER BY created_at DESC
            LIMIT 1"#,
    )
    .bind(artifact_id.to_string())
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 新建片段行（`FR-` 码；dk_* 留空 + object timeline `kind=extraction-fragment`），返回新 id。
#[allow(clippy::too_many_arguments)]
pub async fn insert_content_fragment<'c, E>(
    db: E,
    run_id: i64,
    file_id: i64,
    notice: &str,
    text: &str,
    timeline: &serde_json::Value,
    user_id: i64,
) -> Result<i64, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO ext_cta_extract.content_fragment
               (id, code, run_id, file_id, notice, body, timeline, created_by_id)
           VALUES (isahl.gen_next_zuid(), 'FR-' || isahl.gen_next_zuid()::text, $1, $2,
                   $3, $4, $5, $6)
           RETURNING id"#,
    )
    .bind(run_id)
    .bind(file_id)
    .bind(crate::extraction::sanitize_db_text(notice).as_ref())
    .bind(crate::extraction::sanitize_db_text(text).as_ref())
    .bind(timeline)
    .bind(user_id)
    .fetch_one(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(id)
}

/// 新建候选行（`CF-` 码；object timeline `kind=candidate-fact`），返回新 id。
pub async fn insert_candidate_fact<'c, E>(
    db: E,
    run_id: i64,
    file_id: i64,
    notice: &str,
    summary: &str,
    timeline: &serde_json::Value,
    user_id: i64,
) -> Result<i64, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO ext_cta_extract.candidate_fact
               (id, code, run_id, file_id, notice, summary, timeline, created_by_id)
           VALUES (isahl.gen_next_zuid(), 'CF-' || isahl.gen_next_zuid()::text, $1, $2,
                   $3, $4, $5, $6)
           RETURNING id"#,
    )
    .bind(run_id)
    .bind(file_id)
    .bind(notice)
    .bind(summary)
    .bind(timeline)
    .bind(user_id)
    .fetch_one(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(id)
}

/// 候选行（`CF-` 码；不存在 ⇒ None）。
pub async fn candidate_fact_row<'c, E>(
    db: E,
    id: i64,
) -> Result<Option<sqlx::postgres::PgRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"SELECT id, code, notice, summary, file_id, run_id, timeline
             FROM ext_cta_extract.candidate_fact
            WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 运行片段行（`ak_source` 含 run id；按 id 升序）。
pub async fn fragment_rows_for_run<'c, E>(
    db: E,
    run_id: i64,
) -> Result<Vec<sqlx::postgres::PgRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        // body AS comments：片段文本列随 ext 载体归一为 body，服务层读列名保持。
        r#"SELECT id, notice, body AS comments, timeline
             FROM ext_cta_extract.content_fragment
            WHERE deleted_at IS NULL AND run_id = $1
            ORDER BY id"#,
    )
    .bind(run_id)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 运行候选行（`ak_source` 含 run id；按 id 升序）。
pub async fn candidate_rows_for_run<'c, E>(
    db: E,
    run_id: i64,
) -> Result<Vec<sqlx::postgres::PgRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"SELECT id, notice, summary AS comments, timeline
             FROM ext_cta_extract.candidate_fact
            WHERE deleted_at IS NULL AND run_id = $1
            ORDER BY id"#,
    )
    .bind(run_id)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 晋级回写候选 timeline（reviewStatus=promoted + factId + 复核人/时间，可审计）。
pub async fn mark_candidate_promoted<'c, E>(
    db: E,
    candidate_id: i64,
    fact_id: i64,
    reviewer_id: i64,
) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"UPDATE ext_cta_extract.candidate_fact
              SET timeline = jsonb_set(
                      jsonb_set(
                          jsonb_set(
                              jsonb_set(timeline, '{reviewStatus}', '"promoted"'::jsonb, true),
                              '{factId}', to_jsonb($2::text), true),
                          '{promotedAt}', to_jsonb(NOW()::text), true),
                      '{reviewerId}', to_jsonb($3::text), true),
                  updated_at = NOW(), updated_by_id = $3
            WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(candidate_id)
    .bind(fact_id.to_string())
    .bind(reviewer_id)
    .execute(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}
