// EnvironmentRepository（split 自 repository.rs 单体，④ 候选）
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

use crate::models::{CreateEnvironmentRequest, Environment, UpdateEnvironmentRequest};
use trigger_registry::lifecycle::derive_form_type;

use super::ontology_binding;

// ═══════════════════════════════════════════════════════════════════════════════
// 本体维度绑定辅助（Ontology Binding）
//
// 坐标 code 来自 factor.json 的 ontology.entities[].coordinates，运行时通过 DB
// 维度表解析为 ZUID，再注入 create 语句的 dk_scene/dk_factor/dk_function。
// 注意：IdentityRepository 实际写入的是 zc_id_subjects 叶表，仍复用 Identity
// 实体的坐标（scene=JE, factor=FJA, function=↑_DA）。
// ═══════════════════════════════════════════════
// Environment — isahl.zc_id_prot-env_config
// ═══════════════════════════════════════════════

#[derive(Clone)]
pub struct EnvironmentRepository {
    generic: GenericRepository<Environment>,
    pool: PgPool,
}

impl EnvironmentRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool.clone()),
            pool,
        }
    }

    /// 同一范式补洞：裸 SQL 写径不经 CRUD 触发器 ⇒ update 时按 `derive_form_type`
    /// 回填类列，并按实体绑定回填缺失坐标（COALESCE，不覆盖已有值）。
    async fn backfill_ontology(&self, id: i64) -> Result<(), ApiError> {
        let coords = ontology_binding::coords_for_entity("Environment")?;
        let (form, layer) = derive_form_type(coords.2).ok_or_else(|| {
            ApiError::Internal(format!(
                "Environment 的 function code {} 无法派生类列",
                coords.2
            ))
        })?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve(&self.pool, "Environment").await?;
        sqlx::query(
            r#"UPDATE isahl."zc_id_prot-env_config"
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

impl From<PgPool> for EnvironmentRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool.clone())
    }
}

#[async_trait]
impl AliothRepository<Environment, CreateEnvironmentRequest, UpdateEnvironmentRequest, ApiError>
    for EnvironmentRepository
{
    async fn list(&self, query: &ListQuery) -> Result<PaginatedResponse<Environment>, ApiError> {
        self.generic.list_refs(query).await
    }

    async fn get(&self, id: i64) -> Result<Option<Environment>, ApiError> {
        self.generic.get_refs(id, None).await
    }

    async fn create(
        &self,
        req: CreateEnvironmentRequest,
        user_id: i64,
    ) -> Result<Environment, ApiError> {
        let coords = ontology_binding::coords_for_entity("Environment")?;
        let (form, layer) = derive_form_type(coords.2).ok_or_else(|| {
            ApiError::Internal(format!(
                "Environment 的 function code {} 无法派生类列",
                coords.2
            ))
        })?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve(&self.pool, "Environment").await?;
        sqlx::query_as::<_, Environment>(
            r#"INSERT INTO "isahl"."zc_id_prot-env_config"
                 (notice, created_by_id, dk_scene, dk_factor, dk_function, _f_, _t_)
               VALUES ($1, $2, $3, $4, $5, $6, $7)
               RETURNING id, notice AS name, created_at, updated_at, deleted_at"#,
        )
        .bind(&req.name)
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
        req: UpdateEnvironmentRequest,
        user_id: i64,
    ) -> Result<Option<Environment>, ApiError> {
        // 无字段变更也要回填坐标/类列（存量写径遗留）。
        self.backfill_ontology(id).await?;
        let mut set_cols: Vec<&'static str> = Vec::new();

        if req.name.is_some() {
            set_cols.push("notice");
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
            r#"UPDATE isahl."zc_id_prot-env_config" SET {}, updated_at = NOW(), updated_by_id = ${} WHERE id = ${} AND deleted_at IS NULL
               RETURNING id, notice AS name, created_at, updated_at, deleted_at"#,
            &[
                SqlPart::Fragment(sets),
                SqlPart::Number(updated_by_param),
                SqlPart::Number(id_param),
            ],
        )
        .map_err(|e| ApiError::Internal(e.to_string()))?;

        let mut q = sqlx::query_as::<_, Environment>(sql.sql_safe());
        if let Some(ref v) = req.name {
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
