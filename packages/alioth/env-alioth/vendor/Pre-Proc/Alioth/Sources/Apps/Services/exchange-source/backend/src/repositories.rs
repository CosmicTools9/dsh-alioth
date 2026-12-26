//! exchange-source Repository — 通用 crud 面（GenericRepository 委托读/删，写径带静态本体坐标）
use async_trait::async_trait;
use common::AliothError;
use crud::{AliothRepository, GenericRepository, ListQuery, PaginatedResponse};
use sqlx::PgPool;

use crate::models::{
    validate_encrypted_fields, ConnectionEndpoint, CreateConnectionEndpointRequest,
    CreateDiscoveryRunRequest, CreateExternalSystemRequest, DiscoveryRun, ExternalSystem,
    UpdateConnectionEndpointRequest, UpdateDiscoveryRunRequest, UpdateExternalSystemRequest,
};

/// 发现探测——run 的 fk_subject（软删过滤；run 不存在 ⇒ None；未声明 ⇒ Some(None)）。
pub async fn discovery_run_subject<'c, E>(
    db: E,
    run_id: i64,
) -> Result<Option<Option<i64>>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_scalar::<_, Option<i64>>(
        r#"SELECT fk_subject FROM isahl."zc_id_oper-observe_prj" WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(run_id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 发现探测——ConnectionEndpoint 的（code, settings）（软删过滤；不存在 ⇒ None）。
pub async fn discovery_endpoint_settings<'c, E>(
    db: E,
    endpoint_id: i64,
) -> Result<Option<(Option<String>, Option<serde_json::Value>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT code, settings FROM isahl."zc_id_prot-openapi_config" WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(endpoint_id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 发现探测——结果合并写回 run `meta`（键级 `||`）：创建时写入的 `scope`、文件发现的指纹锚点
/// （`filePath`/`sha256`/…）与探测摘要共存于同一对象，MUST NOT 被探测结果整体替换。
pub async fn discovery_update_run_meta<'c, E>(
    db: E,
    run_id: i64,
    meta: &serde_json::Value,
    user_id: i64,
) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"UPDATE isahl."zc_id_oper-observe_prj" SET meta = CASE WHEN jsonb_typeof(meta) = 'object' THEN meta ELSE '{}'::jsonb END || $1, updated_at = NOW(), updated_by_id = $2 WHERE id = $3 AND deleted_at IS NULL"#,
    )
    .bind(meta)
    .bind(user_id)
    .bind(run_id)
    .execute(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// ExternalSystem → isahl.zc_id_protocol
#[derive(Clone)]
pub struct ExternalSystemRepository {
    generic: GenericRepository<ExternalSystem>,
}

impl ExternalSystemRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for ExternalSystemRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        ExternalSystem,
        CreateExternalSystemRequest,
        UpdateExternalSystemRequest,
        AliothError,
    > for ExternalSystemRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<ExternalSystem>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<ExternalSystem>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<ExternalSystem>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<ExternalSystem>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateExternalSystemRequest,
        user_id: i64,
    ) -> Result<ExternalSystem, AliothError> {
        let _ = (req, user_id);
        Err(AliothError::BadRequest(
            "父表只读：写入请使用叶子实体".into(),
        ))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateExternalSystemRequest,
        user_id: i64,
    ) -> Result<Option<ExternalSystem>, AliothError> {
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

/// DiscoveryRun → isahl."zc_id_oper-observe_prj"
#[derive(Clone)]
pub struct DiscoveryRunRepository {
    generic: GenericRepository<DiscoveryRun>,
}

impl DiscoveryRunRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for DiscoveryRunRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        DiscoveryRun,
        CreateDiscoveryRunRequest,
        UpdateDiscoveryRunRequest,
        AliothError,
    > for DiscoveryRunRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<DiscoveryRun>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<DiscoveryRun>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<DiscoveryRun>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<DiscoveryRun>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateDiscoveryRunRequest,
        user_id: i64,
    ) -> Result<DiscoveryRun, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("JB", "FRA", "↑_HF"))
                .await
                .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl."zc_id_oper-observe_prj" (code, notice, qk_period, fk_subject, fk_operator, meta, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.period)
            .bind(req.subject_id)
            .bind(req.operator_id)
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
            .ok_or_else(|| AliothError::NotFound(format!("discovery_runs {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateDiscoveryRunRequest,
        user_id: i64,
    ) -> Result<Option<DiscoveryRun>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("JB", "FRA", "↑_HF"))
                .await
                .map_err(AliothError::from)?;
        let rows = sqlx::query(r#" UPDATE isahl."zc_id_oper-observe_prj" SET code = COALESCE($1, code), notice = COALESCE($2, notice), qk_period = COALESCE($3, qk_period), fk_subject = COALESCE($4, fk_subject), fk_operator = COALESCE($5, fk_operator), meta = COALESCE($6, meta), updated_at = NOW(), updated_by_id = $7, dk_scene = $8, dk_factor = $9, dk_function = $10 WHERE id = $11 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.period)
            .bind(req.subject_id)
            .bind(req.operator_id)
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

/// ConnectionEndpoint → isahl."zc_id_prot-openapi_config"
#[derive(Clone)]
pub struct ConnectionEndpointRepository {
    generic: GenericRepository<ConnectionEndpoint>,
}

impl ConnectionEndpointRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for ConnectionEndpointRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        ConnectionEndpoint,
        CreateConnectionEndpointRequest,
        UpdateConnectionEndpointRequest,
        AliothError,
    > for ConnectionEndpointRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<ConnectionEndpoint>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<ConnectionEndpoint>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<ConnectionEndpoint>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<ConnectionEndpoint>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateConnectionEndpointRequest,
        user_id: i64,
    ) -> Result<ConnectionEndpoint, AliothError> {
        // 凭据写侧校验（Task 2）：明文/伪加密 fail-closed，且早于任何 DB 写。
        if let Some(enc) = req.enc_fields.as_ref() {
            validate_encrypted_fields(enc)?;
        }
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("JB", "GEA", "↓_HF"))
                .await
                .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl."zc_id_prot-openapi_config" (code, notice, settings, enc_fields, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.settings)
            .bind(req.enc_fields)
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
            .ok_or_else(|| AliothError::NotFound(format!("connection_endpoints {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateConnectionEndpointRequest,
        user_id: i64,
    ) -> Result<Option<ConnectionEndpoint>, AliothError> {
        // 凭据写侧校验（Task 2）：非法形态拒绝先于任何 DB 写（既有密文零变化）。
        if let Some(enc) = req.enc_fields.as_ref() {
            validate_encrypted_fields(enc)?;
        }
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("JB", "GEA", "↓_HF"))
                .await
                .map_err(AliothError::from)?;
        let rows = sqlx::query(r#" UPDATE isahl."zc_id_prot-openapi_config" SET code = COALESCE($1, code), notice = COALESCE($2, notice), settings = COALESCE($3, settings), enc_fields = COALESCE($4, enc_fields), updated_at = NOW(), updated_by_id = $5, dk_scene = $6, dk_factor = $7, dk_function = $8 WHERE id = $9 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.settings)
            .bind(req.enc_fields)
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

// ── 原件接收回执（source_artifacts）SQL 单源 ────────────────────────────
//
// 分层判据 `service-granularity` ④：`services/` 层 MUST NOT 直接持有 `sqlx::query*`
// （薄壳服务只编排）。本模块承接回执/文件授权面的全部 SQL。

/// 文件行三授权列（软删过滤；不存在 ⇒ None）。
pub async fn file_authorization_ids<'c, E>(
    db: E,
    file_id: i64,
) -> Result<Option<(Option<Vec<i64>>, Option<Vec<i64>>, Option<Vec<i64>>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT ak_benefit_user, ak_permit_user, ak_access_user
             FROM isahl."zc_id_file-document"
            WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(file_id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 确保 per-user 直派 UA 存在并挂接到该用户（幂等；UA 行与指派行各一）。
pub async fn ensure_user_ua(pool: &PgPool, user_id: i64) -> Result<(), AliothError> {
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
    .execute(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, ua.id, NOW(), $2
             FROM isahl_auth.ngac_user_attribute ua
            WHERE ua.o_name = $3 AND ua.deleted_at IS NULL
              AND NOT EXISTS (
                    SELECT 1 FROM isahl_auth.ngac_user_rr_attribute r
                     WHERE r.fk_user = $2 AND r.fk_user_attribute = ua.id
                       AND r.deleted_at IS NULL)"#,
    )
    .bind(format!("{ua}-assign"))
    .bind(user_id)
    .bind(&ua)
    .execute(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// 单条回执行（ext-adapter 载体 `ext_cta_source.source_artifact`；`SA-` 码；软删过滤）。
pub async fn receipt_row<'c, E>(
    db: E,
    id: i64,
) -> Result<Option<sqlx::postgres::PgRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"SELECT id, classification, file_id, source_endpoint_id, timeline
             FROM ext_cta_source.source_artifact
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'SA-%'"#,
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 回执行（按 id 倒序；上限由调用方给定）。
pub async fn receipt_rows<'c, E>(
    db: E,
    limit: i64,
) -> Result<Vec<sqlx::postgres::PgRow>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"SELECT id, classification, file_id, source_endpoint_id, timeline
             FROM ext_cta_source.source_artifact
            WHERE deleted_at IS NULL AND code LIKE 'SA-%'
            ORDER BY id DESC
            LIMIT $1"#,
    )
    .bind(limit)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 新建回执行（ext-adapter 载体；`SA-` 码 + acquired 时间线），返回新 id。
#[allow(clippy::too_many_arguments)]
pub async fn insert_receipt<'c, E>(
    db: E,
    classification: &str,
    comments: &str,
    file_id: i64,
    source_endpoint_id: i64,
    timeline: &serde_json::Value,
    user_id: i64,
) -> Result<i64, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_scalar(
        r#"INSERT INTO ext_cta_source.source_artifact
               (id, code, classification, comments, file_id, source_endpoint_id, timeline, created_by_id)
           VALUES (isahl.gen_next_zuid(), 'SA-' || isahl.gen_next_zuid()::text, $1, $2, $3, $4, $5, $6)
           RETURNING id"#,
    )
    .bind(classification)
    .bind(comments)
    .bind(file_id)
    .bind(source_endpoint_id)
    .bind(timeline)
    .bind(user_id)
    .fetch_one(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 追加封存步骤（已存在 `sealed` 步骤 ⇒ 0 行；返回影响行数）。
pub async fn append_seal_step<'c, E>(
    db: E,
    step: &serde_json::Value,
    user_id: i64,
    id: i64,
) -> Result<u64, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    let updated = sqlx::query(
        r#"UPDATE ext_cta_source.source_artifact
              SET timeline = COALESCE(timeline, '[]'::jsonb) || $1::jsonb,
                  updated_at = NOW(),
                  updated_by_id = $2
            WHERE id = $3 AND deleted_at IS NULL
              AND NOT (COALESCE(timeline, '[]'::jsonb) @> '[{"label":"sealed"}]'::jsonb)"#,
    )
    .bind(step)
    .bind(user_id)
    .bind(id)
    .execute(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(updated.rows_affected())
}

/// 封存态文件归系统保全主体（三授权列清空、created_by 改系统）。
pub async fn seal_file_to_system<'c, E>(
    db: E,
    user_id: i64,
    file_id: i64,
) -> Result<(), AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"UPDATE isahl."zc_id_file-document"
              SET created_by_id = $1,
                  ak_benefit_user = '{}',
                  ak_permit_user = '{}',
                  ak_access_user = '{}',
                  updated_at = NOW(),
                  updated_by_id = $2
            WHERE id = $3 AND deleted_at IS NULL"#,
    )
    .bind(common::SYSTEM_USER_ID)
    .bind(user_id)
    .bind(file_id)
    .execute(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// ext 载体行门（change migrate-extraction-store-to-ext-adapter；区分对待）：
/// isahl lifecycle 属权推导对 ext 表结构性不可用（`lifecycle_own_res` 只认 isahl 表），
/// 且业务写径禁物化授权（`check-ngac-creator-grant-single-write`）⇒ 行级判定由服务自持：
/// 创建者（ext 表自有 created_by_id）或行 OA 显式关联。静态 SQL（零动态拼接）。
static ARTIFACT_ROW_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "SELECT EXISTS(SELECT 1 FROM ext_cta_source.source_artifact r WHERE {PREDICATE})",
        PREDICATE = ROW_PREDICATE
    )
});
const ROW_PREDICATE: &str = r#"r.id = $1 AND r.deleted_at IS NULL
                  AND (r.created_by_id = $2
                       OR EXISTS(
                           SELECT 1 FROM isahl_auth.ngac_association a
                             JOIN isahl_auth.ngac_object_attribute oa
                               ON oa.id = a.fk_object_attribute
                            WHERE oa.resource_type = $3 AND oa.fk_resource = $1
                              AND oa.deleted_at IS NULL AND a.deleted_at IS NULL
                              AND a.fk_user_attribute = ANY(
                                  SELECT ua_id FROM isahl_auth.effective_ua_ids($2))))"#;

/// ext 回执行可及（创建者 ∪ 行关联）。
pub async fn artifact_row_accessible(
    pool: &PgPool,
    user_id: i64,
    receipt_id: i64,
) -> Result<bool, AliothError> {
    sqlx::query_scalar::<_, bool>(ARTIFACT_ROW_SQL.as_str())
        .bind(receipt_id)
        .bind(user_id)
        .bind("source_artifacts")
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)
}
