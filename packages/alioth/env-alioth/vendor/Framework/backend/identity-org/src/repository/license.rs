// LicenseRepository（split 自 repository.rs 单体，④ 候选）
//! 身份实体 Repository — 标准 CRUD 实现
//!
//! Identity 使用自定义 Repository，其余实体组合 GenericRepository，
//! 仅自定义 create/update 的 INSERT/UPDATE SQL。

use async_trait::async_trait;
use common::data::{ListQuery, PaginatedResponse};
use common::sql_dispatch::{fragment_join2, DynamicSql, Ident, SqlPart};
use common::AliothError as ApiError;
use crud::repository::AliothRepository;
use crud::GenericRepository;
use sqlx::PgPool;

use crate::models::{CreateLicenseRequest, License, UpdateLicenseRequest};
use trigger_registry::lifecycle::derive_form_type;

use super::ontology_binding;

// ═══════════════════════════════════════════════
// License — isahl.zc_id_prod-license-purchase
// ═══════════════════════════════════════════════

#[derive(Clone)]
pub struct LicenseRepository {
    generic: GenericRepository<License>,
    pool: PgPool,
}

impl LicenseRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool.clone()),
            pool,
        }
    }

    /// 同一范式补洞：裸 SQL 写径不经 CRUD 触发器 ⇒ update 时按 `derive_form_type`
    /// 回填类列，并按实体绑定回填缺失坐标（COALESCE，不覆盖已有值）。
    async fn backfill_ontology(&self, id: i64) -> Result<(), ApiError> {
        let coords = ontology_binding::coords_for_entity("License")?;
        let (form, layer) = derive_form_type(coords.2).ok_or_else(|| {
            ApiError::Internal(format!(
                "License 的 function code {} 无法派生类列",
                coords.2
            ))
        })?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve(&self.pool, "License").await?;
        sqlx::query(
            r#"UPDATE isahl."zc_id_prod-license-purchase"
                  SET dk_scene = COALESCE(dk_scene, $2),
                      dk_factor = COALESCE(dk_factor, $3),
                      dk_function = COALESCE(dk_function, $4),
                      _f_ = COALESCE(_f_, $5),
                      _t_ = COALESCE(_t_, $6),
                      updated_at = NOW()
                WHERE id = $1 AND deleted_at IS NULL"#,
        )
        .bind(id)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .bind(form)
        .bind(layer)
        .execute(&self.pool)
        .await
        .map_err(ApiError::from)?;
        Ok(())
    }
}

impl From<PgPool> for LicenseRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool.clone())
    }
}

#[async_trait]
impl AliothRepository<License, CreateLicenseRequest, UpdateLicenseRequest, ApiError>
    for LicenseRepository
{
    async fn list(&self, query: &ListQuery) -> Result<PaginatedResponse<License>, ApiError> {
        self.generic.list_refs(query).await
    }

    async fn get(&self, id: i64) -> Result<Option<License>, ApiError> {
        self.generic.get_refs(id, None).await
    }

    async fn create(&self, req: CreateLicenseRequest, user_id: i64) -> Result<License, ApiError> {
        let coords = ontology_binding::coords_for_entity("License")?;
        let (form, layer) = derive_form_type(coords.2).ok_or_else(|| {
            ApiError::Internal(format!(
                "License 的 function code {} 无法派生类列",
                coords.2
            ))
        })?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve(&self.pool, "License").await?;
        sqlx::query_as::<_, License>(
            r#"INSERT INTO "isahl"."zc_id_prod-license-purchase"
                 (notice, qk_capacity, qk_period, created_by_id,
                  dk_scene, dk_factor, dk_function, _f_, _t_)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
               RETURNING id, notice AS name, qk_capacity AS qk_qty, qk_period, created_at, updated_at, deleted_at"#,
        )
        .bind(&req.name)
        .bind(req.qk_qty)
        .bind(req.qk_period)
        .bind(user_id)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .bind(form)
        .bind(layer)
        .fetch_one(&self.pool)
        .await
        .map_err(ApiError::from)
    }

    async fn update(
        &self,
        id: i64,
        req: UpdateLicenseRequest,
        user_id: i64,
    ) -> Result<Option<License>, ApiError> {
        // 无字段变更也要回填坐标/类列（存量写径遗留）。
        self.backfill_ontology(id).await?;
        let mut set_cols: Vec<&'static str> = Vec::new();

        if req.name.is_some() {
            set_cols.push("notice");
        }
        if req.qk_qty.is_some() {
            set_cols.push("qk_capacity");
        }
        if req.qk_period.is_some() {
            set_cols.push("qk_period");
        }

        if set_cols.is_empty() {
            return self.get(id).await;
        }

        let set_pairs = set_cols
            .iter()
            .enumerate()
            .map(|(i, col)| Ident::parse(col).map(|ident| (ident, (i + 1) as i64)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        let sets = fragment_join2("{} = ${}", ", ", &set_pairs)
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        let updated_by_param = set_cols.len() as i64 + 1;
        let id_param = updated_by_param + 1;
        let sql = DynamicSql::build(
            r#"UPDATE isahl."zc_id_prod-license-purchase" SET {}, updated_at = NOW(), updated_by_id = ${} WHERE id = ${} AND deleted_at IS NULL
               RETURNING id, notice AS name, qk_capacity AS qk_qty, qk_period, created_at, updated_at, deleted_at"#,
            &[
                SqlPart::Fragment(sets),
                SqlPart::Number(updated_by_param),
                SqlPart::Number(id_param),
            ],
        )
        .map_err(|e| ApiError::Internal(e.to_string()))?;
        let mut q = sqlx::query_as::<_, License>(sql.sql_safe());
        if let Some(ref v) = req.name {
            q = q.bind(v);
        }
        if let Some(ref v) = req.qk_qty {
            q = q.bind(v);
        }
        if let Some(ref v) = req.qk_period {
            q = q.bind(v);
        }
        q = q.bind(user_id);
        q = q.bind(id);

        q.fetch_optional(&self.pool).await.map_err(ApiError::from)
    }

    async fn delete(&self, id: i64, user_id: i64) -> Result<(), ApiError> {
        self.generic.delete(id, user_id).await
    }
}
