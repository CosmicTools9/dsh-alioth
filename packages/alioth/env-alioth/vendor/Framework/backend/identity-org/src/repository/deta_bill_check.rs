// DetaBillCheckRepository（split 自 repository.rs 单体，④ 候选）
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

use crate::models::{CreateDetaBillCheckRequest, DetaBillCheck, UpdateDetaBillCheckRequest};

use super::ontology_binding;

// ═══════════════════════════════════════════════
// DetaBillCheck — "isahl"."zc_id_deta-bill-check"
// ═══════════════════════════════════════════════

#[derive(Clone)]
pub struct DetaBillCheckRepository {
    generic: GenericRepository<DetaBillCheck>,
    pool: PgPool,
}

impl DetaBillCheckRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool.clone()),
            pool,
        }
    }
}

impl From<PgPool> for DetaBillCheckRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool.clone())
    }
}

#[async_trait]
impl
    AliothRepository<
        DetaBillCheck,
        CreateDetaBillCheckRequest,
        UpdateDetaBillCheckRequest,
        ApiError,
    > for DetaBillCheckRepository
{
    async fn list(&self, query: &ListQuery) -> Result<PaginatedResponse<DetaBillCheck>, ApiError> {
        self.generic.list_refs(query).await
    }

    async fn get(&self, id: i64) -> Result<Option<DetaBillCheck>, ApiError> {
        self.generic.get_refs(id, None).await
    }

    async fn create(
        &self,
        req: CreateDetaBillCheckRequest,
        user_id: i64,
    ) -> Result<DetaBillCheck, ApiError> {
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve(&self.pool, "DetaBillCheck").await?;
        let (form, layer) = ontology_binding::form_layer("DetaBillCheck")?;
        sqlx::query_as::<_, DetaBillCheck>(
            r#"INSERT INTO "isahl"."zc_id_deta-bill-check" (code, notice, comments, fk_list, ck_category, qk_qty, qk_price, qk_amount, created_by_id, dk_scene, dk_factor, dk_function, _f_, _t_)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
               RETURNING id, code, notice, comments, fk_list, ck_category, qk_qty, qk_price, qk_amount, created_at, updated_at, deleted_at"#,
        )
        .bind(&req.code).bind(&req.notice).bind(&req.comments)
        .bind(req.fk_list)
        .bind(req.ck_category)
        .bind(req.qk_qty).bind(req.qk_price).bind(req.qk_amount)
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
        req: UpdateDetaBillCheckRequest,
        user_id: i64,
    ) -> Result<Option<DetaBillCheck>, ApiError> {
        ontology_binding::backfill_entity(
            &self.pool,
            r#"UPDATE isahl."zc_id_deta-bill-check" SET dk_scene = COALESCE(dk_scene, $2), dk_factor = COALESCE(dk_factor, $3), dk_function = COALESCE(dk_function, $4), _f_ = COALESCE(_f_, $5), _t_ = COALESCE(_t_, $6), updated_at = NOW() WHERE id = $1 AND deleted_at IS NULL"#,
            id,
            "DetaBillCheck",
        )
        .await?;
        let mut set_cols: Vec<&'static str> = Vec::new();

        if req.code.is_some() {
            set_cols.push("code");
        }
        if req.notice.is_some() {
            set_cols.push("notice");
        }
        if req.comments.is_some() {
            set_cols.push("comments");
        }
        if req.fk_list.is_some() {
            set_cols.push("fk_list");
        }
        if req.ck_category.is_some() {
            set_cols.push("ck_category");
        }
        if req.qk_qty.is_some() {
            set_cols.push("qk_qty");
        }
        if req.qk_price.is_some() {
            set_cols.push("qk_price");
        }
        if req.qk_amount.is_some() {
            set_cols.push("qk_amount");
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
            r#"UPDATE "isahl"."zc_id_deta-bill-check" SET {}, updated_at = NOW(), updated_by_id = ${} WHERE id = ${} AND deleted_at IS NULL
               RETURNING id, code, notice, comments, fk_list, ck_category, qk_qty, qk_price, qk_amount, created_at, updated_at, deleted_at"#,
            &[
                SqlPart::Fragment(sets),
                SqlPart::Number(updated_by_param),
                SqlPart::Number(id_param),
            ],
        )
        .map_err(|e| ApiError::Internal(e.to_string()))?;

        let mut q = sqlx::query_as::<_, DetaBillCheck>(sql.sql_safe());
        if let Some(ref v) = req.code {
            q = q.bind(v);
        }
        if let Some(ref v) = req.notice {
            q = q.bind(v);
        }
        if let Some(ref v) = req.comments {
            q = q.bind(v);
        }
        if let Some(v) = req.fk_list {
            q = q.bind(v);
        }
        if let Some(ref v) = req.ck_category {
            q = q.bind(v);
        }
        if let Some(ref v) = req.qk_qty {
            q = q.bind(v);
        }
        if let Some(ref v) = req.qk_price {
            q = q.bind(v);
        }
        if let Some(ref v) = req.qk_amount {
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
