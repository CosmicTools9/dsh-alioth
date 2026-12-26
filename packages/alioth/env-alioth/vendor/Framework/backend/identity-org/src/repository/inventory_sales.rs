// InventorySalesRepository（split 自 repository.rs 单体，④ 候选）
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

use crate::models::{CreateInventorySalesRequest, InventorySales, UpdateInventorySalesRequest};

// ═══════════════════════════════════════════════
// InventorySales Repository — zc_id_production_rr_storage（库存统计关系）
// ═══════════════════════════════════════════════

#[derive(Clone)]
pub struct InventorySalesRepository {
    generic: GenericRepository<InventorySales>,
    pool: PgPool,
}

impl InventorySalesRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            generic: GenericRepository::new(pool.clone()),
            pool,
        }
    }

    /// 校验 ref_left：必须是 zc_id_production 的一个有效成员
    async fn validate_ref_left(&self, fk: Option<i64>) -> Result<(), ApiError> {
        if let Some(prod_id) = fk {
            let exists: (bool,) = sqlx::query_as(
                r#"SELECT EXISTS(SELECT 1 FROM isahl.zc_id_production WHERE id = $1 AND deleted_at IS NULL)"#
            )
            .bind(prod_id)
            .fetch_one(&self.pool)
            .await
            .map_err(ApiError::from)?;

            if !exists.0 {
                return Err(ApiError::Validation {
                    field: "ref_left".into(),
                    message: format!(
                        "无效的 production 引用: ref_left={} 不存在或已被删除",
                        prod_id
                    ),
                });
            }
        }
        Ok(())
    }
}

impl From<PgPool> for InventorySalesRepository {
    fn from(pool: PgPool) -> Self {
        Self::new(pool.clone())
    }
}

#[async_trait]
impl
    AliothRepository<
        InventorySales,
        CreateInventorySalesRequest,
        UpdateInventorySalesRequest,
        ApiError,
    > for InventorySalesRepository
{
    async fn list(&self, query: &ListQuery) -> Result<PaginatedResponse<InventorySales>, ApiError> {
        self.generic.list_refs(query).await
    }

    async fn get(&self, id: i64) -> Result<Option<InventorySales>, ApiError> {
        self.generic.get_refs(id, None).await
    }

    async fn create(
        &self,
        req: CreateInventorySalesRequest,
        user_id: i64,
    ) -> Result<InventorySales, ApiError> {
        // 校验 ref_left 必须指向 zc_id_production 的一个有效成员
        self.validate_ref_left(req.ref_left).await?;

        // 载体迁移（用户裁决 2026-09-21，报缺产物 R6）：库存统计关系行原写读在声明语义
        // 「关联-文件↔URL」的桥表上（挪用）；合法载体 = `zc_id_prod-payload_rr_stor-container`
        // （关联-载荷↔容器，⊂ `zc_id_production_rr_storage`）。不显式传 id → 走载体自身
        // uid 段默认 `gen_next_uid(517)`（原借用为 335）；update/delete 走父表故照常可见。
        sqlx::query_as::<_, InventorySales>(
            r#"INSERT INTO "isahl"."zc_id_prod-payload_rr_stor-container" (code, notice, comments, ref_left, ref_right, qk_p_capacity, qk_qty, "sk_unit-pricing", created_by_id)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
               RETURNING id, code, notice, comments, ref_left, ref_right, qk_p_capacity, qk_qty, "sk_unit-pricing", created_at, updated_at, deleted_at"#,
        )
        .bind(req.code)
        .bind(req.notice)
        .bind(req.comments)
        .bind(req.ref_left)
        .bind(req.ref_right)
        .bind(req.qk_p_capacity)
        .bind(req.qk_qty)
        .bind(req.sk_unit)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(ApiError::from)
    }

    async fn update(
        &self,
        id: i64,
        req: UpdateInventorySalesRequest,
        user_id: i64,
    ) -> Result<Option<InventorySales>, ApiError> {
        // 校验 ref_left 必须指向 zc_id_production 的一个有效成员
        self.validate_ref_left(req.ref_left).await?;

        let mut set_cols: Vec<&'static str> = Vec::new();

        if let Some(_v) = &req.code {
            set_cols.push("code");
        }
        if let Some(_v) = &req.notice {
            set_cols.push("notice");
        }
        if let Some(_v) = &req.comments {
            set_cols.push("comments");
        }
        if let Some(_v) = &req.ref_left {
            set_cols.push("ref_left");
        }
        if let Some(_v) = &req.ref_right {
            set_cols.push("ref_right");
        }
        if let Some(_v) = &req.qk_p_capacity {
            set_cols.push("qk_p_capacity");
        }
        if let Some(_v) = &req.qk_qty {
            set_cols.push("qk_qty");
        }
        if let Some(_v) = &req.sk_unit {
            set_cols.push("sk_unit-pricing");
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
            r#"UPDATE "isahl"."zc_id_production_rr_storage" SET {}, updated_at = NOW(), updated_by_id = ${} WHERE id = ${} AND deleted_at IS NULL
               RETURNING id, code, notice, comments, ref_left, ref_right, qk_p_capacity, qk_qty, "sk_unit-pricing", created_at, updated_at, deleted_at"#,
            &[
                SqlPart::Fragment(sets),
                SqlPart::Number(updated_by_param),
                SqlPart::Number(id_param),
            ],
        )
        .map_err(|e| ApiError::Internal(e.to_string()))?;
        let mut q = sqlx::query_as::<_, InventorySales>(sql.sql_safe());
        if let Some(v) = &req.code {
            q = q.bind(v);
        }
        if let Some(v) = &req.notice {
            q = q.bind(v);
        }
        if let Some(v) = &req.comments {
            q = q.bind(v);
        }
        if let Some(v) = &req.ref_left {
            q = q.bind(v);
        }
        if let Some(v) = &req.ref_right {
            q = q.bind(v);
        }
        if let Some(v) = &req.qk_p_capacity {
            q = q.bind(v);
        }
        if let Some(v) = &req.qk_qty {
            q = q.bind(v);
        }
        if let Some(v) = &req.sk_unit {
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
