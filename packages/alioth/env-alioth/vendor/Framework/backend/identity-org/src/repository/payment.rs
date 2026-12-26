// PaymentRepository（split 自 repository.rs 单体，④ 候选）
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

use crate::models::{CreatePaymentRequest, Payment, UpdatePaymentRequest};

use super::ontology_binding;

// ═══════════════════════════════════════════════
// Payment — "isahl"."zc_id_oper-payment"
// ═══════════════════════════════════════════════

#[derive(Clone)]
pub struct PaymentRepository {
    generic: GenericRepository<Payment>,
    pool: PgPool,
}

impl PaymentRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool.clone()),
            pool,
        }
    }
}

impl From<PgPool> for PaymentRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool.clone())
    }
}

#[async_trait]
impl AliothRepository<Payment, CreatePaymentRequest, UpdatePaymentRequest, ApiError>
    for PaymentRepository
{
    async fn list(&self, query: &ListQuery) -> Result<PaginatedResponse<Payment>, ApiError> {
        self.generic.list_refs(query).await
    }

    async fn get(&self, id: i64) -> Result<Option<Payment>, ApiError> {
        self.generic.get_refs(id, None).await
    }

    async fn create(&self, req: CreatePaymentRequest, user_id: i64) -> Result<Payment, ApiError> {
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve(&self.pool, "Payment").await?;
        let (form, layer) = ontology_binding::form_layer("Payment")?;
        // fix-fk-approve-residual-consumers：fk_approve 物理列已移除——
        // 创建后写 rr_event 桥行承载审批事件关联
        let created: Payment = sqlx::query_as::<_, Payment>(
            r#"INSERT INTO "isahl"."zc_id_oper-payment" (code, notice, comments, fk_operator, fk_subject, "ck_cate-wh", "ck_cate-biz", created_by_id, dk_scene, dk_factor, dk_function, _f_, _t_)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
               RETURNING id, code, notice, comments, fk_operator, fk_subject, NULL::bigint AS fk_approve, "ck_cate-wh", "ck_cate-biz", created_at, updated_at, deleted_at"#,
        )
        .bind(&req.code).bind(&req.notice).bind(&req.comments)
        .bind(req.fk_operator).bind(req.fk_subject)
        .bind(req.ck_cate_wh).bind(req.ck_cate_biz)
        .bind(user_id)
        .bind(dk_scene).bind(dk_factor).bind(dk_function)
        .bind(form).bind(layer)
        .fetch_one(&self.pool)
        .await
        .map_err(ApiError::from)?;
        if let Some(ev) = req.fk_approve {
            sqlx::query(
                r#"INSERT INTO isahl.zc_id_operation_rr_event (id, ref_left, ref_right, created_by_id)
                   SELECT isahl.gen_next_uid(329), $1, $2, $3
                   WHERE NOT EXISTS (
                       SELECT 1 FROM isahl.zc_id_operation_rr_event rr
                       WHERE rr.ref_left = $1 AND rr.ref_right = $2 AND rr.deleted_at IS NULL
                   )"#,
            )
            .bind(created.id)
            .bind(ev)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(ApiError::from)?;
            // fk_approve 为桥派生值——桥行已落库，回显请求值（与 get 派生同口径）
            return Ok(Payment {
                fk_approve: req.fk_approve,
                ..created
            });
        }
        Ok(created)
    }

    async fn update(
        &self,
        id: i64,
        req: UpdatePaymentRequest,
        user_id: i64,
    ) -> Result<Option<Payment>, ApiError> {
        ontology_binding::backfill_entity(
            &self.pool,
            r#"UPDATE isahl."zc_id_oper-payment" SET dk_scene = COALESCE(dk_scene, $2), dk_factor = COALESCE(dk_factor, $3), dk_function = COALESCE(dk_function, $4), _f_ = COALESCE(_f_, $5), _t_ = COALESCE(_t_, $6), updated_at = NOW() WHERE id = $1 AND deleted_at IS NULL"#,
            id,
            "Payment",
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

        if req.fk_operator.is_some() {
            set_cols.push("fk_operator");
        }
        if req.fk_subject.is_some() {
            set_cols.push("fk_subject");
        }
        if req.ck_cate_wh.is_some() {
            set_cols.push("ck_cate-wh");
        }
        if req.ck_cate_biz.is_some() {
            set_cols.push("ck_cate-biz");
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
            r#"UPDATE "isahl"."zc_id_oper-payment" SET {}, updated_at = NOW(), updated_by_id = ${} WHERE id = ${} AND deleted_at IS NULL
               RETURNING id, code, notice, comments, fk_operator, fk_subject, NULL::bigint AS fk_approve, "ck_cate-wh", "ck_cate-biz", created_at, updated_at, deleted_at"#,
            &[
                SqlPart::Fragment(sets),
                SqlPart::Number(updated_by_param),
                SqlPart::Number(id_param),
            ],
        )
        .map_err(|e| ApiError::Internal(e.to_string()))?;

        let mut q = sqlx::query_as::<_, Payment>(sql.sql_safe());
        if let Some(ref v) = req.code {
            q = q.bind(v);
        }
        if let Some(ref v) = req.notice {
            q = q.bind(v);
        }
        if let Some(ref v) = req.comments {
            q = q.bind(v);
        }

        if let Some(v) = req.fk_operator {
            q = q.bind(v);
        }
        if let Some(v) = req.fk_subject {
            q = q.bind(v);
        }
        if let Some(ref v) = req.ck_cate_wh {
            q = q.bind(v);
        }
        if let Some(ref v) = req.ck_cate_biz {
            q = q.bind(v);
        }
        q = q.bind(user_id);
        q = q.bind(id);

        let row = q.fetch_optional(&self.pool).await.map_err(ApiError::from)?;
        // fix-fk-approve-residual-consumers：审批事件关联改 rr_event 桥——
        // 有值时软删旧桥行后重建（update 带 fk_approve 即重绑）
        if row.is_some() {
            if let Some(ev) = req.fk_approve {
                sqlx::query(
                    r#"UPDATE isahl.zc_id_operation_rr_event SET deleted_at = NOW()
                       WHERE ref_left = $1 AND deleted_at IS NULL"#,
                )
                .bind(id)
                .execute(&self.pool)
                .await
                .map_err(ApiError::from)?;
                sqlx::query(
                    r#"INSERT INTO isahl.zc_id_operation_rr_event (id, ref_left, ref_right, created_by_id)
                       VALUES (isahl.gen_next_uid(329), $1, $2, $3)"#,
                )
                .bind(id)
                .bind(ev)
                .bind(user_id)
                .execute(&self.pool)
                .await
                .map_err(ApiError::from)?;
                return self.get(id).await;
            }
        }
        Ok(row)
    }

    async fn delete(&self, id: i64, user_id: i64) -> Result<(), ApiError> {
        self.generic.delete(id, user_id).await
    }
}
