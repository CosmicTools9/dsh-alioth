// FreightProductRepository（split 自 repository.rs 单体，④ 候选）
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

use crate::models::{CreateFreightProductRequest, FreightProduct, UpdateFreightProductRequest};

use super::ontology_binding;

// ═══════════════════════════════════════════════
// FreightProduct Repository — zc_id_prod-freight_road-sales
// ═══════════════════════════════════════════════

#[derive(Clone)]
pub struct FreightProductRepository {
    generic: GenericRepository<FreightProduct>,
    pool: PgPool,
}

impl FreightProductRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool.clone()),
            pool,
        }
    }
}

impl From<PgPool> for FreightProductRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool.clone())
    }
}

#[async_trait]
impl
    AliothRepository<
        FreightProduct,
        CreateFreightProductRequest,
        UpdateFreightProductRequest,
        ApiError,
    > for FreightProductRepository
{
    async fn list(&self, query: &ListQuery) -> Result<PaginatedResponse<FreightProduct>, ApiError> {
        self.generic.list_refs(query).await
    }
    async fn get(&self, id: i64) -> Result<Option<FreightProduct>, ApiError> {
        self.generic.get_refs(id, None).await
    }
    async fn create(
        &self,
        req: CreateFreightProductRequest,
        user_id: i64,
    ) -> Result<FreightProduct, ApiError> {
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve(&self.pool, "FreightProduct").await?;
        let (form, layer) = ontology_binding::form_layer("FreightProduct")?;

        sqlx::query_as::<_, FreightProduct>(
            r#"INSERT INTO "isahl"."zc_id_prod-freight_road-sales"
               (code, notice, comments, fk_previous, "ck_vehicle-form", qk_price, created_by_id, dk_scene, dk_factor, dk_function, _f_, _t_)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
               RETURNING id, code, notice, comments, fk_previous, "ck_vehicle-form", qk_price, created_at, updated_at, deleted_at"#,
        )
        .bind(&req.code).bind(&req.notice).bind(&req.comments)
        .bind(req.fk_previous)
        .bind(req.ck_vehicle_form).bind(req.qk_price)
        .bind(user_id)
        .bind(dk_scene).bind(dk_factor).bind(dk_function)
        .bind(form).bind(layer)
        .fetch_one(&self.pool)
        .await
        .map_err(ApiError::from)
    }

    async fn update(
        &self,
        id: i64,
        req: UpdateFreightProductRequest,
        user_id: i64,
    ) -> Result<Option<FreightProduct>, ApiError> {
        ontology_binding::backfill_entity(
            &self.pool,
            r#"UPDATE isahl."zc_id_prod-freight_road-sales" SET dk_scene = COALESCE(dk_scene, $2), dk_factor = COALESCE(dk_factor, $3), dk_function = COALESCE(dk_function, $4), _f_ = COALESCE(_f_, $5), _t_ = COALESCE(_t_, $6), updated_at = NOW() WHERE id = $1 AND deleted_at IS NULL"#,
            id,
            "FreightProduct",
        )
        .await?;
        let mut set_cols: Vec<&'static str> = Vec::new();

        if req.code.is_some() {
            set_cols.push("code");
        }
        if req.notice.is_some() {
            set_cols.push("notice");
        }
        if req.fk_previous.is_some() {
            set_cols.push("fk_previous");
        }
        if req.ck_vehicle_form.is_some() {
            set_cols.push("ck_vehicle-form");
        }
        if req.qk_price.is_some() {
            set_cols.push("qk_price");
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
            r#"UPDATE "isahl"."zc_id_prod-freight_road-sales" SET {}, updated_at = NOW(), updated_by_id = ${} WHERE id = ${} AND deleted_at IS NULL
               RETURNING id, code, notice, comments, fk_previous, "ck_vehicle-form", qk_price, created_at, updated_at, deleted_at"#,
            &[
                SqlPart::Fragment(sets),
                SqlPart::Number(updated_by_param),
                SqlPart::Number(id_param),
            ],
        )
        .map_err(|e| ApiError::Internal(e.to_string()))?;

        let mut q = sqlx::query_as::<_, FreightProduct>(sql.sql_safe());
        if let Some(ref v) = req.code {
            q = q.bind(v);
        }
        if let Some(ref v) = req.notice {
            q = q.bind(v);
        }
        if let Some(ref v) = req.comments {
            q = q.bind(v);
        }
        if let Some(v) = req.fk_previous {
            q = q.bind(v);
        }
        if let Some(v) = req.ck_vehicle_form {
            q = q.bind(v);
        }
        if let Some(v) = req.qk_price {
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
