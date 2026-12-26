//! exchange-archive Repository — 通用 crud 面（GenericRepository 委托读/删，写径带静态本体坐标）
use async_trait::async_trait;
use common::AliothError;
use crud::{AliothRepository, GenericRepository, ListQuery, PaginatedResponse};
use sqlx::PgPool;

use crate::models::{
    ArchiveBatch, ArchiveVault, CreateArchiveBatchRequest, CreateArchiveVaultRequest,
    CreateRestoreRunRequest, RestoreRun, SnapshotRowDto, UpdateArchiveBatchRequest,
    UpdateArchiveVaultRequest, UpdateRestoreRunRequest,
};

/// 归档/还原——vault 行（url, comments, qk_capacity；软删过滤；不存在 ⇒ None）。
pub async fn archive_vault_row<'c, E>(
    db: E,
    vault_id: i64,
) -> Result<Option<(Option<String>, Option<String>, Option<i64>)>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_as(
        r#"SELECT url, comments, qk_capacity FROM isahl."zc_id_stor-plc-repository" WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(vault_id)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 归档——按源指针读**canonical** 源行（源表恒为 `zc_id_even-log`；列白名单分派静态 SQL，值绑定参数）。
///
/// 只接纳正式交易事实（`canonical_exchange_row_filter!()`，父/叶同谓词）：原始源行/候选/归档/回放行
/// 不进入归档源集；回插保留 canonical 坐标与数组 timeline（还原后仍在 canonical 读径）。
pub async fn archive_source_rows<'c, E>(
    db: E,
    column: &'static str,
    value: i64,
) -> Result<Vec<SnapshotRowDto>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    match column {
        "id" => {
            sqlx::query_as::<_, SnapshotRowDto>(concat!(
                r#"SELECT id, code, notice AS name, qk_date AS date, timeline FROM isahl."zc_id_even-log" WHERE id = $1 AND deleted_at IS NULL AND "#,
                alioth_service_exchange_ingest::canonical_exchange_row_filter!(),
                " AND ",
                alioth_service_exchange_ingest::simulated_row_exclusion!(),
                r#" ORDER BY id"#,
            ))
            .bind(value)
            .fetch_all(db)
            .await
        }
        "fk_subject" => {
            sqlx::query_as::<_, SnapshotRowDto>(concat!(
                r#"SELECT id, code, notice AS name, qk_date AS date, timeline FROM isahl."zc_id_even-log" WHERE fk_subject = $1 AND deleted_at IS NULL AND "#,
                alioth_service_exchange_ingest::canonical_exchange_row_filter!(),
                " AND ",
                alioth_service_exchange_ingest::simulated_row_exclusion!(),
                r#" ORDER BY id"#,
            ))
            .bind(value)
            .fetch_all(db)
            .await
        }
        // parse_source_pointer 白名单保证不可达
        _ => unreachable!("archive_source_rows: 非白名单列 {column}"),
    }
    .map_err(AliothError::from_sqlx)
}

/// 归档——源指针原始命中数（不套 canonical 谓词；用于区分「零行」与「仅命中非 canonical 行」）。
pub async fn archive_source_row_count<'c, E>(
    db: E,
    column: &'static str,
    value: i64,
) -> Result<i64, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    match column {
        "id" => {
            sqlx::query_scalar::<_, i64>(concat!(
                r#"SELECT COUNT(*) FROM isahl."zc_id_even-log" WHERE id = $1 AND deleted_at IS NULL AND "#,
                alioth_service_exchange_ingest::simulated_row_exclusion!()
            ))
            .bind(value)
            .fetch_one(db)
            .await
        }
        "fk_subject" => {
            sqlx::query_scalar::<_, i64>(concat!(
                r#"SELECT COUNT(*) FROM isahl."zc_id_even-log" WHERE fk_subject = $1 AND deleted_at IS NULL AND "#,
                alioth_service_exchange_ingest::simulated_row_exclusion!()
            ))
            .bind(value)
            .fetch_one(db)
            .await
        }
        _ => unreachable!("archive_source_row_count: 非白名单列 {column}"),
    }
    .map_err(AliothError::from_sqlx)
}

/// 归档——vault 容量事实写回（`qk_capacity`）。
///
/// **新写不再向 `comments` 写 JSON**（design D3：快照载体迁到 `zc_id_even-log.timeline`），
/// 该列仅保留旧快照供只读兼容。
pub async fn archive_update_vault_capacity(
    conn: &mut sqlx::PgConnection,
    vault_id: i64,
    capacity: i64,
    user_id: i64,
) -> Result<(), AliothError> {
    sqlx::query(
        r#"UPDATE isahl."zc_id_stor-plc-repository" SET qk_capacity = $1, updated_at = NOW(), updated_by_id = $2 WHERE id = $3 AND deleted_at IS NULL"#,
    )
    .bind(capacity)
    .bind(user_id)
    .bind(vault_id)
    .execute(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// 归档——写入一条新快照行（`zc_id_even-log`，`fk_place = vault_id`，坐标沿用既有三元组）。
///
/// `timeline` 由调用方装配（`kind = archive-snapshot` + `vaultId` + `rows` 原义）；本函数
/// 只做静态列写入，不新增表/列/资源类型。
pub async fn archive_insert_snapshot_row(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
    vault_id: i64,
    timeline: &serde_json::Value,
) -> Result<i64, AliothError> {
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve_conn(&mut *conn, ("TX", "FHC", "↓_EX"))
            .await
            .map_err(AliothError::from)?;
    sqlx::query_scalar::<_, i64>(
        r#"INSERT INTO isahl."zc_id_even-log"
               (code, notice, timeline, fk_place, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id"#,
    )
    .bind(crate::models::SNAPSHOT_KIND)
    .bind("CTA 归档快照")
    .bind(timeline)
    .bind(vault_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 归档——读取最新**合法**快照行（`timeline.kind = archive-snapshot` 且 `fk_place = vault_id`）。
pub async fn archive_latest_snapshot_rows<'c, E>(
    db: E,
    vault_id: i64,
) -> Result<Option<Vec<SnapshotRowDto>>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    let timeline: Option<serde_json::Value> = sqlx::query_scalar(concat!(
        r#"SELECT timeline FROM isahl."zc_id_even-log"
            WHERE fk_place = $1 AND deleted_at IS NULL AND timeline ->> 'kind' = $2
              AND "#,
        alioth_service_exchange_ingest::simulated_row_exclusion!(),
        " ORDER BY id DESC LIMIT 1"
    ))
    .bind(vault_id)
    .bind(crate::models::SNAPSHOT_KIND)
    .fetch_optional(db)
    .await
    .map_err(AliothError::from_sqlx)?;
    let Some(timeline) = timeline else {
        return Ok(None);
    };
    let rows: Vec<SnapshotRowDto> = serde_json::from_value(
        timeline
            .get("rows")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
    )
    .map_err(|e| {
        AliothError::BadRequest(format!(
            "exchange_archive: 合法快照行解析失败（fk_place={vault_id}）: {e}"
        ))
    })?;
    Ok(Some(rows))
}

/// 还原——目标 id 中已存在（未软删）的集合（冲突行 / 幂等判据）。
pub async fn archive_existing_ids<'c, E>(db: E, ids: &[i64]) -> Result<Vec<i64>, AliothError>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::query_scalar(concat!(
        r#"SELECT id FROM isahl."zc_id_even-log" WHERE id = ANY($1) AND deleted_at IS NULL AND "#,
        alioth_service_exchange_ingest::simulated_row_exclusion!()
    ))
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 还原——快照行回插源表（ON CONFLICT DO NOTHING；返回是否实际插入）。
/// 坐标 = IngestRecord 实体静态坐标（TX/FHC/↓_EP，声明面同源）。
///
/// 事务由调用方持有（design D5：业务写/快照/摘要/OA 同事务），本函数不自行开事务。
pub async fn archive_insert_source_row(
    conn: &mut sqlx::PgConnection,
    row: &SnapshotRowDto,
    user_id: i64,
) -> Result<bool, AliothError> {
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve_conn(&mut *conn, ("TX", "FHC", "↓_EP"))
            .await
            .map_err(AliothError::from)?;
    let inserted = sqlx::query_scalar::<_, i64>(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, qk_date, timeline, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
           ON CONFLICT (id) DO NOTHING
           RETURNING id"#,
    )
    .bind(row.id)
    .bind(&row.code)
    .bind(&row.name)
    .bind(row.date)
    .bind(&row.timeline)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?
    .is_some();
    Ok(inserted)
}

/// 还原——落一条 RestoreRun（`timeline.kind = restore-summary`、`fk_place = vault_id`；
/// 坐标同 RestoreRun 实体声明）。事务由调用方持有。
pub async fn archive_insert_restore_run(
    conn: &mut sqlx::PgConnection,
    user_id: i64,
    vault_id: i64,
    timeline: &serde_json::Value,
) -> Result<i64, AliothError> {
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve_conn(&mut *conn, ("TX", "FHC", "↓_EX"))
            .await
            .map_err(AliothError::from)?;
    sqlx::query_scalar::<_, i64>(
        r#"INSERT INTO isahl."zc_id_even-log"
               (code, notice, timeline, fk_place, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id"#,
    )
    .bind("restore-run")
    .bind("CTA 归档还原回放")
    .bind(timeline)
    .bind(vault_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)
}

/// ArchiveBatch → isahl."zc_id_stor-ctn-fold"（容器-文件夹叶；读径只含批次行）
#[derive(Clone)]
pub struct ArchiveBatchRepository {
    generic: GenericRepository<ArchiveBatch>,
}

/// 创建必填字段（trim 后非空）。
fn batch_required<'a>(value: Option<&'a str>, field: &str) -> Result<&'a str, AliothError> {
    value
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .ok_or_else(|| AliothError::BadRequest(format!("归档批次缺少必填字段：{field}")))
}

impl ArchiveBatchRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }

    /// 活动行内编码占用检查（叶表；排除 `exclude_id` 自身）。编码是批次的身份键，
    /// 唯一性只在服务层保证（部分唯一索引属 DDL，归模型中心）。
    async fn ensure_code_available(
        tx: &mut sqlx::PgConnection,
        code: &str,
        exclude_id: i64,
    ) -> Result<(), AliothError> {
        let taken = sqlx::query_scalar::<_, bool>(
            r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_stor-ctn-fold"
                               WHERE code = $1 AND deleted_at IS NULL AND id <> $2)"#,
        )
        .bind(code)
        .bind(exclude_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
        if taken {
            return Err(AliothError::Conflict(format!("归档批次编码已占用：{code}")));
        }
        Ok(())
    }

    /// 编码落 `C4D-` 分区会让行从读径消失（想定模拟行静态排除）⇒ 拒绝。
    fn reject_scenario_partition(code: &str) -> Result<(), AliothError> {
        if code.starts_with("C4D-") {
            return Err(AliothError::BadRequest(
                "归档批次编码不得使用 C4D- 前缀（想定模拟行分区）".into(),
            ));
        }
        Ok(())
    }
}

impl From<PgPool> for ArchiveBatchRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        ArchiveBatch,
        CreateArchiveBatchRequest,
        UpdateArchiveBatchRequest,
        AliothError,
    > for ArchiveBatchRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<ArchiveBatch>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<ArchiveBatch>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<ArchiveBatch>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<ArchiveBatch>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    /// 叶表写径（照 ArchiveVault 先例）：事务内解析本体坐标后 INSERT，回读走 `get`。
    /// `path`（落 `url` 列）原文只写不读（DTO allowlist 不发布）。
    async fn create(
        &self,
        req: CreateArchiveBatchRequest,
        user_id: i64,
    ) -> Result<ArchiveBatch, AliothError> {
        let code = batch_required(req.code.as_deref(), "code")?;
        let name = batch_required(req.name.as_deref(), "name")?;
        Self::reject_scenario_partition(code)?;
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from_sqlx)?;
        Self::ensure_code_available(&mut tx, code, 0).await?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("JA", "GFA", "↓_KA"))
                .await
                .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(
            r#" INSERT INTO isahl."zc_id_stor-ctn-fold" (code, notice, url, fk_config, qk_capacity, ak_attachment, dk_scene, dk_factor, dk_function, created_by_id, updated_by_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) RETURNING id"#,
        )
        .bind(code)
        .bind(name)
        .bind(req.path)
        .bind(req.config_id)
        .bind(req.capacity)
        .bind(req.attachments)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .bind(user_id)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
        tx.commit().await.map_err(AliothError::from_sqlx)?;
        self.get(id)
            .await?
            .ok_or_else(|| AliothError::NotFound(format!("archive_batches {} not found", id)))
    }
    /// 叶表写径：目标活动行不存在 ⇒ `None`（路由落 404）；编码入参非空才查重并排除自身。
    async fn update(
        &self,
        id: i64,
        req: UpdateArchiveBatchRequest,
        user_id: i64,
    ) -> Result<Option<ArchiveBatch>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from_sqlx)?;
        if let Some(code) = req.code.as_deref().filter(|raw| !raw.trim().is_empty()) {
            Self::reject_scenario_partition(code)?;
            Self::ensure_code_available(&mut tx, code, id).await?;
        }
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("JA", "GFA", "↓_KA"))
                .await
                .map_err(AliothError::from)?;
        let rows = sqlx::query(
            r#" UPDATE isahl."zc_id_stor-ctn-fold" SET code = COALESCE($1, code), notice = COALESCE($2, notice), url = COALESCE($3, url), fk_config = COALESCE($4, fk_config), qk_capacity = COALESCE($5, qk_capacity), ak_attachment = COALESCE($6, ak_attachment), updated_at = NOW(), updated_by_id = $7, dk_scene = $8, dk_factor = $9, dk_function = $10 WHERE id = $11 AND deleted_at IS NULL AND (code IS NULL OR code NOT LIKE 'C4D-%')"#,
        )
        .bind(req.code)
        .bind(req.name)
        .bind(req.path)
        .bind(req.config_id)
        .bind(req.capacity)
        .bind(req.attachments)
        .bind(user_id)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
        tx.commit().await.map_err(AliothError::from_sqlx)?;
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

/// ArchiveVault → isahl."zc_id_stor-plc-repository"
#[derive(Clone)]
pub struct ArchiveVaultRepository {
    generic: GenericRepository<ArchiveVault>,
}

impl ArchiveVaultRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for ArchiveVaultRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl
    AliothRepository<
        ArchiveVault,
        CreateArchiveVaultRequest,
        UpdateArchiveVaultRequest,
        AliothError,
    > for ArchiveVaultRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<ArchiveVault>, AliothError> {
        let mut page = self.generic.list(query).await?;
        for vault in &mut page.items {
            vault.apply_derived();
        }
        Ok(page)
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<ArchiveVault>, AliothError> {
        let mut page = self
            .generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await?;
        for vault in &mut page.items {
            vault.apply_derived();
        }
        Ok(page)
    }
    async fn get(&self, id: i64) -> Result<Option<ArchiveVault>, AliothError> {
        let mut vault = self.generic.get(id).await?;
        if let Some(vault) = vault.as_mut() {
            vault.apply_derived();
        }
        Ok(vault)
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<ArchiveVault>, AliothError> {
        let mut vault = self
            .generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await?;
        if let Some(vault) = vault.as_mut() {
            vault.apply_derived();
        }
        Ok(vault)
    }
    async fn create(
        &self,
        req: CreateArchiveVaultRequest,
        user_id: i64,
    ) -> Result<ArchiveVault, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("JA", "CDA", "↓_FH"))
                .await
                .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl."zc_id_stor-plc-repository" (code, notice, url, ck_timezone, qk_capacity, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.path)
            .bind(req.timezone_id)
            .bind(req.capacity)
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
            .ok_or_else(|| AliothError::NotFound(format!("archive_vaults {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateArchiveVaultRequest,
        user_id: i64,
    ) -> Result<Option<ArchiveVault>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("JA", "CDA", "↓_FH"))
                .await
                .map_err(AliothError::from)?;
        let rows = sqlx::query(r#" UPDATE isahl."zc_id_stor-plc-repository" SET code = COALESCE($1, code), notice = COALESCE($2, notice), url = COALESCE($3, url), ck_timezone = COALESCE($4, ck_timezone), qk_capacity = COALESCE($5, qk_capacity), updated_at = NOW(), updated_by_id = $6, dk_scene = $7, dk_factor = $8, dk_function = $9 WHERE id = $10 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.path)
            .bind(req.timezone_id)
            .bind(req.capacity)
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

/// RestoreRun → isahl."zc_id_even-log"
#[derive(Clone)]
pub struct RestoreRunRepository {
    generic: GenericRepository<RestoreRun>,
}

impl RestoreRunRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool),
        }
    }
}

impl From<PgPool> for RestoreRunRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool)
    }
}

#[async_trait]
impl AliothRepository<RestoreRun, CreateRestoreRunRequest, UpdateRestoreRunRequest, AliothError>
    for RestoreRunRepository
{
    async fn list(&self, query: &ListQuery) -> Result<PaginatedResponse<RestoreRun>, AliothError> {
        self.generic.list(query).await
    }
    async fn list_with_rls(
        &self,
        query: &ListQuery,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<PaginatedResponse<RestoreRun>, AliothError> {
        self.generic
            .list_with_rls(query, visible_ids, authorized_columns)
            .await
    }
    async fn get(&self, id: i64) -> Result<Option<RestoreRun>, AliothError> {
        self.generic.get(id).await
    }
    async fn get_with_rls(
        &self,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<RestoreRun>, AliothError> {
        self.generic
            .get_with_rls(id, visible_ids, authorized_columns)
            .await
    }
    async fn create(
        &self,
        req: CreateRestoreRunRequest,
        user_id: i64,
    ) -> Result<RestoreRun, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("TX", "FHC", "↓_EX"))
                .await
                .map_err(AliothError::from)?;
        let id: i64 = sqlx::query_scalar(r#" INSERT INTO isahl."zc_id_even-log" (code, notice, qk_date, fk_place, timeline, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.date)
            .bind(req.place_id)
            .bind(req.timeline)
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
            .ok_or_else(|| AliothError::NotFound(format!("restore_runs {} not found", id)))
    }
    async fn update(
        &self,
        id: i64,
        req: UpdateRestoreRunRequest,
        user_id: i64,
    ) -> Result<Option<RestoreRun>, AliothError> {
        let mut tx = self
            .generic
            .pool()
            .begin()
            .await
            .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("TX", "FHC", "↓_EX"))
                .await
                .map_err(AliothError::from)?;
        let rows = sqlx::query(r#" UPDATE isahl."zc_id_even-log" SET code = COALESCE($1, code), notice = COALESCE($2, notice), qk_date = COALESCE($3, qk_date), fk_place = COALESCE($4, fk_place), timeline = COALESCE($5, timeline), updated_at = NOW(), updated_by_id = $6, dk_scene = $7, dk_factor = $8, dk_function = $9 WHERE id = $10 AND deleted_at IS NULL"#)
            .bind(req.code)
            .bind(req.name)
            .bind(req.date)
            .bind(req.place_id)
            .bind(req.timeline)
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
