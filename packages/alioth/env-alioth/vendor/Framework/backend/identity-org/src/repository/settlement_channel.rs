// SettlementChannelRepository（split 自 repository.rs 单体，④ 候选）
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

use crate::models::{
    CreateSettlementChannelRequest, SettlementChannel, UpdateSettlementChannelRequest,
};

use super::ontology_binding;

// ═══════════════════════════════════════════════
// SettlementChannel — "isahl"."zc_id_stat-smt-channel"
// ═══════════════════════════════════════════════

#[derive(Clone)]
pub struct SettlementChannelRepository {
    generic: GenericRepository<SettlementChannel>,
    pool: PgPool,
}

impl SettlementChannelRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool.clone()),
            pool,
        }
    }
}

impl From<PgPool> for SettlementChannelRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool.clone())
    }
}

#[async_trait]
impl
    AliothRepository<
        SettlementChannel,
        CreateSettlementChannelRequest,
        UpdateSettlementChannelRequest,
        ApiError,
    > for SettlementChannelRepository
{
    async fn list(
        &self,
        query: &ListQuery,
    ) -> Result<PaginatedResponse<SettlementChannel>, ApiError> {
        self.generic.list_refs(query).await
    }

    async fn get(&self, id: i64) -> Result<Option<SettlementChannel>, ApiError> {
        self.generic.get_refs(id, None).await
    }

    async fn create(
        &self,
        req: CreateSettlementChannelRequest,
        user_id: i64,
    ) -> Result<SettlementChannel, ApiError> {
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve(&self.pool, "SettlementChannel").await?;
        let (form, layer) = ontology_binding::form_layer("SettlementChannel")?;
        sqlx::query_as::<_, SettlementChannel>(
            r#"INSERT INTO "isahl"."zc_id_stat-smt-channel" (qk_date, qk_income, qk_outgo, qk_amount, "qk_exchange-rate", created_by_id, dk_scene, dk_factor, dk_function, _f_, _t_)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
               RETURNING id, qk_date, qk_income, qk_outgo, qk_amount, "qk_exchange-rate", created_at, updated_at, deleted_at"#,
        )
        .bind(req.qk_date).bind(req.qk_income).bind(req.qk_outgo)
        .bind(req.qk_amount).bind(req.qk_exchange_rate)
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
        req: UpdateSettlementChannelRequest,
        user_id: i64,
    ) -> Result<Option<SettlementChannel>, ApiError> {
        ontology_binding::backfill_entity(
            &self.pool,
            r#"UPDATE isahl."zc_id_stat-smt-channel" SET dk_scene = COALESCE(dk_scene, $2), dk_factor = COALESCE(dk_factor, $3), dk_function = COALESCE(dk_function, $4), _f_ = COALESCE(_f_, $5), _t_ = COALESCE(_t_, $6), updated_at = NOW() WHERE id = $1 AND deleted_at IS NULL"#,
            id,
            "SettlementChannel",
        )
        .await?;
        let mut set_cols: Vec<&'static str> = Vec::new();

        if req.qk_date.is_some() {
            set_cols.push("qk_date");
        }
        if req.qk_income.is_some() {
            set_cols.push("qk_income");
        }
        if req.qk_outgo.is_some() {
            set_cols.push("qk_outgo");
        }

        if req.qk_exchange_rate.is_some() {
            set_cols.push("qk_exchange-rate");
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
            r#"UPDATE "isahl"."zc_id_stat-smt-channel" SET {}, updated_at = NOW(), updated_by_id = ${} WHERE id = ${} AND deleted_at IS NULL
               RETURNING id, qk_date, qk_income, qk_outgo, qk_amount, "qk_exchange-rate", created_at, updated_at, deleted_at"#,
            &[
                SqlPart::Fragment(sets),
                SqlPart::Number(updated_by_param),
                SqlPart::Number(id_param),
            ],
        )
        .map_err(|e| ApiError::Internal(e.to_string()))?;

        let mut q = sqlx::query_as::<_, SettlementChannel>(sql.sql_safe());
        if let Some(ref v) = req.qk_date {
            q = q.bind(v);
        }
        if let Some(ref v) = req.qk_income {
            q = q.bind(v);
        }
        if let Some(ref v) = req.qk_outgo {
            q = q.bind(v);
        }
        if let Some(ref v) = req.qk_amount {
            q = q.bind(v);
        }
        if let Some(ref v) = req.qk_exchange_rate {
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
