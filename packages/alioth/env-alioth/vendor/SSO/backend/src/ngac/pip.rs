use actix_web::{web, HttpRequest, HttpResponse};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use sqlx::PgPool;

use common::sql_dispatch::{DynamicSql, SqlFragment, SqlPart};

use crate::auth::AuthState;

// B-0 consolidate-ngac-cognition-source：认知/委托派生链唯一实现上提 common
// （NGAC_SPEC §2.2.3/§2.2.4），本模块与 /auth/me 矩阵、permissions.rs、Gateway
// resolve_user_permissions 一律消费 common 常量/函数，禁止本地副本。
use common::ngac_org::ensure_cognition_uas;

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct NgacUserAttribute {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub o_name: String,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub fk_policy_class: Option<i64>,
    #[serde(with = "common::serde_zuid::seq")]
    pub ancestor_ids: Vec<i64>,
    #[serde(with = "common::serde_zuid::seq")]
    pub children_ids: Vec<i64>,
    /// jsonb NULLABLE（DB 真值）——按 Option 解码（NULL ⇒ None，勿拒整行）。
    #[serde(default)]
    pub property: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct NgacObjectAttribute {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub o_name: String,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub fk_policy_class: Option<i64>,
    #[serde(with = "common::serde_zuid::seq")]
    pub ancestor_ids: Vec<i64>,
    #[serde(with = "common::serde_zuid::seq")]
    pub children_ids: Vec<i64>,
    pub resource_type: String,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub fk_resource: Option<i64>,
    pub resource_identifier: Option<String>,
    /// jsonb NULLABLE（DB 真值）——按 Option 解码（NULL ⇒ None，勿拒整行）。
    #[serde(default)]
    pub property: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct NgacUserRrAttribute {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub created_by_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub updated_by_id: Option<i64>,
    pub o_name: Option<String>,
    #[serde(with = "common::serde_zuid")]
    pub fk_user: i64,
    #[serde(with = "common::serde_zuid")]
    pub fk_user_attribute: i64,
    pub assigned_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub conditions: serde_json::Value,
}

#[derive(Debug, Deserialize)]
pub struct AssignUserAttributeRequest {
    #[serde(with = "common::serde_zuid")]
    pub fk_user_attribute: i64,
    pub conditions: Option<serde_json::Value>,
    pub expires_at: Option<DateTime<Utc>>,
}

// Type alias for backward compatibility
pub type NgacUserAttributeAssignment = NgacUserRrAttribute;

#[derive(Debug, Deserialize)]
pub struct CreateNgacUserAttributeRequest {
    pub o_name: String,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub fk_policy_class: Option<i64>,
    #[serde(with = "common::serde_zuid::seq")]
    pub ancestor_ids: Vec<i64>,
    pub property: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct AttributeResponse {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    pub error: String,
}

#[async_trait::async_trait]
pub trait Pip: Send + Sync {
    async fn get_user_attributes(&self, fk_user: i64) -> sqlx::Result<Vec<NgacUserAttribute>>;
    async fn get_object_attributes(
        &self,
        resource_type: &str,
        fk_resource: i64,
    ) -> sqlx::Result<Vec<NgacObjectAttribute>>;
    async fn assign_user_attribute(
        &self,
        fk_user: i64,
        fk_user_attribute: i64,
        conditions: Option<serde_json::Value>,
    ) -> sqlx::Result<i64>;
    async fn remove_user_attribute(&self, fk_user: i64, fk_user_attribute: i64)
        -> sqlx::Result<()>;
    async fn get_all_user_attributes_with_inheritance(
        &self,
        fk_user: i64,
    ) -> sqlx::Result<Vec<NgacUserAttribute>>;
    async fn get_all_object_attributes_with_inheritance(
        &self,
        resource_type: &str,
        fk_resource: i64,
    ) -> sqlx::Result<Vec<NgacObjectAttribute>>;
    /// Get resource IDs accessible by a user for a given resource type and action.
    async fn get_accessible_resource_ids(
        &self,
        fk_user: i64,
        resource_type: &str,
        action: &str,
    ) -> sqlx::Result<Vec<i64>>;
}

#[derive(Clone)]
pub struct PostgresPip {
    pool: PgPool,
}

impl PostgresPip {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// 用户继承有效 UA 行（直派 ∪ 认知派生 ∪ 委托派生 ∪ 祖先闭包）——**唯一实现** =
    /// `common::ngac_org::inherited_user_attributes`（openspec add-ai-agent-relation-search
    /// D1-A 移入）；本处薄转发 + 行型映射（`NgacUserAttribute` = 本模块 wire 行型），
    /// 禁止本地 SQL 副本。
    async fn get_inherited_user_attributes(
        &self,
        fk_user: i64,
    ) -> sqlx::Result<Vec<NgacUserAttribute>> {
        Ok(
            common::ngac_org::inherited_user_attributes(&self.pool, fk_user)
                .await?
                .into_iter()
                .map(|r| NgacUserAttribute {
                    id: r.id,
                    o_name: r.o_name,
                    fk_policy_class: r.fk_policy_class,
                    ancestor_ids: r.ancestor_ids,
                    children_ids: r.children_ids,
                    property: r.property,
                    created_at: r.created_at,
                })
                .collect(),
        )
    }

    async fn get_inherited_object_attributes(
        &self,
        resource_type: &str,
        fk_resource: i64,
    ) -> sqlx::Result<Vec<NgacObjectAttribute>> {
        let attributes = sqlx::query_as::<_, NgacObjectAttribute>(
            r#"
            WITH RECURSIVE object_attr_inheritance AS (
                SELECT id, o_name, fk_policy_class, ancestor_ids, children_ids, resource_type, fk_resource, resource_identifier, property, created_at
                FROM isahl_auth.ngac_object_attribute
                WHERE resource_type = $1 AND fk_resource = $2
                  AND deleted_at IS NULL

                UNION ALL

                -- 通配对象属性（resource_type = '*'）：对全部资源类型生效。与 Framework
                -- `permissions::require_resource_access` 的 resource_attrs 同义（M16 判定链对齐）。
                SELECT id, o_name, fk_policy_class, ancestor_ids, children_ids, resource_type, fk_resource, resource_identifier, property, created_at
                FROM isahl_auth.ngac_object_attribute
                WHERE resource_type = '*' AND deleted_at IS NULL

                UNION ALL

                SELECT ua.id, ua.o_name, ua.fk_policy_class, ua.ancestor_ids, ua.children_ids, ua.resource_type, ua.fk_resource, ua.resource_identifier, ua.property, ua.created_at
                FROM isahl_auth.ngac_object_attribute ua
                INNER JOIN object_attr_inheritance oai ON ua.id = ANY(oai.ancestor_ids)
                WHERE ua.deleted_at IS NULL
            )
            SELECT DISTINCT id, o_name, fk_policy_class, ancestor_ids, children_ids, resource_type, fk_resource, resource_identifier, property, created_at
            FROM object_attr_inheritance
            ORDER BY id
            "#
        )
        .bind(resource_type)
        .bind(fk_resource)
        .fetch_all(&self.pool)
        .await?;

        Ok(attributes)
    }

    /// 资源受限有效 UA 解析（NGAC_SPEC §2.2 属权派生 + §2.5 同源义务）。
    ///
    /// 语义 = [`Self::get_inherited_user_attributes`]（直派 ∪ 认知派生 ∪ 委托派生 ∪ 祖先闭包）
    /// **∪ 属权派生**——属权按 `(fk_user, resource_type, fk_resource)` 从
    /// `ngac_host::ownership_cte` 取四路属性 id（owner / benefit / permit / access），
    /// 并展开其祖先闭包（与全局闭包同口径）。
    ///
    /// 为什么必须**资源受限**：属权 UA 的取值随资源行变化（`r.id = $3`），不属于用户全局
    /// 有效 UA 集 ⇒ MUST NOT 并入 `effective_ua_ids`（全局函数）或
    /// [`Self::get_inherited_user_attributes`]；只能由**有资源上下文**的判定点（decide /
    /// explain / list 候选超集 / review / impact）叠加。SQL 单源 = `ngac_org::ownership_cte`，
    /// 消费方 MUST NOT 复制。
    pub async fn get_resource_scoped_user_attributes(
        &self,
        fk_user: i64,
        resource_type: &str,
        fk_resource: i64,
    ) -> sqlx::Result<Vec<NgacUserAttribute>> {
        // 认知派生 UA 先物化（幂等），与全局入口同序
        ensure_cognition_uas(&self.pool, fk_user).await;
        let mut attrs = self.get_inherited_user_attributes(fk_user).await?;
        // 运行期来源：ngac_host::ownership_cte()（编译期常量派生的属权 CTE 文本，非用户输入；
        // 整段 CTE 片段槽位表达不了，故经 runtime 受控文本通道）
        let ownership_frag = SqlFragment::runtime(ngac_host::ownership_cte());
        let sql = DynamicSql::build(
            r#"
            WITH RECURSIVE {},
            ownership_tree AS (
                SELECT ua.id, ua.o_name, ua.fk_policy_class, ua.ancestor_ids, ua.children_ids, ua.property, ua.created_at
                FROM isahl_auth.ngac_user_attribute ua
                WHERE ua.deleted_at IS NULL
                  AND ua.id IN (SELECT ua_id FROM ownership_ua)

                UNION ALL

                SELECT parent.id, parent.o_name, parent.fk_policy_class, parent.ancestor_ids, parent.children_ids, parent.property, parent.created_at
                FROM isahl_auth.ngac_user_attribute parent
                INNER JOIN ownership_tree child ON parent.id = ANY(child.ancestor_ids)
                WHERE parent.deleted_at IS NULL
            )
            SELECT DISTINCT id, o_name, fk_policy_class, ancestor_ids, children_ids, property, created_at
            FROM ownership_tree
            ORDER BY id
            "#,
            &[SqlPart::Fragment(ownership_frag)],
        )
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        let resource_table = crate::ngac::pdp::resolve_table(resource_type, None);
        let extra: Vec<NgacUserAttribute> = sqlx::query_as(sql.sql_safe())
            .bind(fk_user)
            .bind(resource_type)
            .bind(fk_resource)
            .bind(resource_table) // $4 = p_table（lifecycle_own_res）；不可解析 ⇒ 空集 fail-closed
            .fetch_all(&self.pool)
            .await?;
        let mut seen: std::collections::HashSet<i64> = attrs.iter().map(|a| a.id).collect();
        for a in extra {
            if seen.insert(a.id) {
                attrs.push(a);
            }
        }
        Ok(attrs)
    }

    /// 用户有效 UA 名集（wire-obligations-into-pep-audit 响应义务求值上下文）：
    /// 委托同 impl 私有 `get_inherited_user_attributes`（判定链同源）——pub 薄转发，
    /// 非第二实现。
    pub async fn inherited_ua_names(&self, fk_user: i64) -> sqlx::Result<Vec<String>> {
        Ok(self
            .get_inherited_user_attributes(fk_user)
            .await?
            .into_iter()
            .map(|ua| ua.o_name)
            .collect())
    }
}

#[async_trait::async_trait]
impl Pip for PostgresPip {
    async fn get_user_attributes(&self, fk_user: i64) -> sqlx::Result<Vec<NgacUserAttribute>> {
        sqlx::query_as::<_, NgacUserAttribute>(
            r#"
            SELECT ua.id, ua.o_name, ua.fk_policy_class, ua.ancestor_ids, ua.children_ids, ua.property, ua.created_at
            FROM isahl_auth.ngac_user_attribute ua
            INNER JOIN isahl_auth.ngac_user_rr_attribute ura ON ua.id = ura.fk_user_attribute
            WHERE ura.fk_user = $1
              AND ura.deleted_at IS NULL
              AND (ura.expires_at IS NULL OR ura.expires_at > NOW())
            "#
        )
        .bind(fk_user)
        .fetch_all(&self.pool)
        .await
    }

    async fn get_object_attributes(
        &self,
        resource_type: &str,
        fk_resource: i64,
    ) -> sqlx::Result<Vec<NgacObjectAttribute>> {
        sqlx::query_as::<_, NgacObjectAttribute>(
            "SELECT id, o_name, fk_policy_class, ancestor_ids, children_ids, resource_type, fk_resource, resource_identifier, property, created_at FROM isahl_auth.ngac_object_attribute WHERE resource_type = $1 AND fk_resource = $2 AND deleted_at IS NULL"
        )
        .bind(resource_type)
        .bind(fk_resource)
        .fetch_all(&self.pool)
        .await
    }

    async fn assign_user_attribute(
        &self,
        fk_user: i64,
        fk_user_attribute: i64,
        conditions: Option<serde_json::Value>,
    ) -> sqlx::Result<i64> {
        // 唯一键 `(fk_user, fk_user_attribute)` 覆盖软删行：
        // - 无行：插入；
        // - 仅软删行：恢复同一行（`deleted_at = NULL`、`updated_at = NOW()`、写入本次 conditions）；
        // - 有效绑定已存在：冲突更新被 WHERE 跳过，回查现有 id 幂等返回（不改写业务行）。
        let restored: Option<i64> = sqlx::query_scalar(
            "INSERT INTO isahl_auth.ngac_user_rr_attribute (fk_user, fk_user_attribute, conditions) \
             VALUES ($1, $2, $3) \
             ON CONFLICT (fk_user, fk_user_attribute) DO UPDATE \
             SET deleted_at = NULL, updated_at = NOW(), conditions = EXCLUDED.conditions \
             WHERE ngac_user_rr_attribute.deleted_at IS NOT NULL \
             RETURNING id",
        )
        .bind(fk_user)
        .bind(fk_user_attribute)
        .bind(&conditions)
        .fetch_optional(&self.pool)
        .await?;
        if let Some(id) = restored {
            return Ok(id);
        }
        sqlx::query_scalar(
            "SELECT id FROM isahl_auth.ngac_user_rr_attribute \
             WHERE fk_user = $1 AND fk_user_attribute = $2",
        )
        .bind(fk_user)
        .bind(fk_user_attribute)
        .fetch_one(&self.pool)
        .await
    }

    async fn remove_user_attribute(
        &self,
        fk_user: i64,
        fk_user_attribute: i64,
    ) -> sqlx::Result<()> {
        // 与 NGAC user_rr 软删语义一致：保留行并置 deleted_at，供后续重绑恢复。
        sqlx::query(
            "UPDATE isahl_auth.ngac_user_rr_attribute \
             SET deleted_at = NOW(), updated_at = NOW() \
             WHERE fk_user = $1 AND fk_user_attribute = $2 AND deleted_at IS NULL",
        )
        .bind(fk_user)
        .bind(fk_user_attribute)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_all_user_attributes_with_inheritance(
        &self,
        fk_user: i64,
    ) -> sqlx::Result<Vec<NgacUserAttribute>> {
        self.get_inherited_user_attributes(fk_user).await
    }

    async fn get_all_object_attributes_with_inheritance(
        &self,
        resource_type: &str,
        fk_resource: i64,
    ) -> sqlx::Result<Vec<NgacObjectAttribute>> {
        self.get_inherited_object_attributes(resource_type, fk_resource)
            .await
    }

    /// RLS 可见行解析（deny-overrides 同源化，fix-ngac-decision-consistency D2）——
    /// **唯一实现** = `common::ngac_org::accessible_resource_ids`（openspec
    /// add-ai-agent-relation-search D1-A 移入：候选超集 SQL + 逐资源闭包/属权/Rhai
    /// 条件/deny-overrides/creator 派生循环，与单条 decide 严格同一语义）；本处薄转发 +
    /// SQL 单源消费，禁止本地副本。
    async fn get_accessible_resource_ids(
        &self,
        fk_user: i64,
        resource_type: &str,
        action: &str,
    ) -> sqlx::Result<Vec<i64>> {
        let resource_table = crate::ngac::pdp::resolve_table(resource_type, None);
        common::ngac_org::accessible_resource_ids_scoped(
            &self.pool,
            fk_user,
            resource_type,
            action,
            resource_table.as_deref(),
        )
        .await
    }
}

pub type NgacPip = PostgresPip;

/// 指派审计上下文（收拢 actor/session/ip，add-ngac-access-request D3）。
#[derive(Debug, Clone, Default)]
pub struct AuditContext {
    pub actor: i64,
    pub session_id: Option<String>,
    pub ip_address: Option<String>,
}

/// UA 指派 + 同事务审计（add-ngac-access-request D3 提取）——唯一实现，
/// `set_user_attribute` 与 access-request approve 共用；禁止第二份实现。
/// 唯一键覆盖软删行：先锁行判定现有绑定状态——
/// - 有效绑定已存在：幂等返回现有 id，不写审计；
/// - 仅软删行存在：恢复同一行（`deleted_at = NULL`、`updated_at = NOW()`、
///   `updated_by_id = audit.actor`、`conditions`/`expires_at` 取本次请求值），写
///   `entity_type=user_assignment`、`action=update` 的 old/new 双镜像审计；
/// - 无行：插入并写 `action=insert` 审计。
///
/// 审计写入失败随调用方事务整体回滚。
///
/// 指派级 `conditions` 的写径校验（唯一实现 = [`validate_assignment_conditions`]）由调用方
/// 在进入本函数前执行（HTTP 面 ⇒ 400）。
pub async fn assign_ua_with_audit_tx(
    tx: &mut sqlx::PgConnection,
    fk_user: i64,
    fk_user_attribute: i64,
    conditions: Option<serde_json::Value>,
    expires_at: Option<DateTime<Utc>>,
    audit: &AuditContext,
) -> sqlx::Result<i64> {
    // 先锁行判定现有绑定状态：唯一键覆盖软删行，`ON CONFLICT DO NOTHING`
    // 无法区分「有效绑定已存在」与「仅软删行存在」（后者必须恢复而非静默成功无写入）。
    let existing: Option<(i64, bool)> = sqlx::query_as(
        "SELECT id, (deleted_at IS NOT NULL) FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user = $1 AND fk_user_attribute = $2 FOR UPDATE",
    )
    .bind(fk_user)
    .bind(fk_user_attribute)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((binding_id, is_deleted)) = existing {
        if !is_deleted {
            // 有效绑定已存在：幂等返回现有 id，零写入零审计。
            return Ok(binding_id);
        }
        let old_values =
            crate::ngac::audit_writer::user_rr_mirror_tx(&mut *tx, fk_user, fk_user_attribute)
                .await?;
        let r = sqlx::query(
            "UPDATE isahl_auth.ngac_user_rr_attribute \
             SET deleted_at = NULL, updated_at = NOW(), updated_by_id = $2, \
                 conditions = $3, expires_at = $4 \
             WHERE id = $1 AND deleted_at IS NOT NULL",
        )
        .bind(binding_id)
        .bind(audit.actor)
        .bind(&conditions)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        if r.rows_affected() == 0 {
            return Ok(binding_id);
        }
        let new_values =
            crate::ngac::audit_writer::user_rr_mirror_tx(&mut *tx, fk_user, fk_user_attribute)
                .await?;
        crate::ngac::audit_writer::write_audit_tx(
            &mut *tx,
            &crate::ngac::audit_writer::AuditRecord {
                action: "update",
                entity_type: "user_assignment",
                entity_id: binding_id,
                old_values,
                new_values,
                actor: audit.actor,
                session_id: audit.session_id.clone(),
                ip_address: audit.ip_address.clone(),
            },
        )
        .await?;
        return Ok(binding_id);
    }
    let id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO isahl_auth.ngac_user_rr_attribute (fk_user, fk_user_attribute, conditions, expires_at) VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(fk_user)
    .bind(fk_user_attribute)
    .bind(&conditions)
    .bind(expires_at)
    .fetch_one(&mut *tx)
    .await?;
    let new_values =
        crate::ngac::audit_writer::user_rr_mirror_tx(&mut *tx, fk_user, fk_user_attribute).await?;
    crate::ngac::audit_writer::write_audit_tx(
        &mut *tx,
        &crate::ngac::audit_writer::AuditRecord {
            action: "insert",
            entity_type: "user_assignment",
            entity_id: id,
            old_values: None,
            new_values,
            actor: audit.actor,
            session_id: audit.session_id.clone(),
            ip_address: audit.ip_address.clone(),
        },
    )
    .await?;
    Ok(id)
}

/// 指派级 `conditions` 写径校验（**唯一实现**；NGAC_SPEC §2.4 子集）。
///
/// 键集 MUST ⊆ §2.4 合法键集（`ngac_decision::CONDITION_KEYS`，经
/// `ngac_host::validate_condition_keys`），且 MUST 仅含**解析点可求值**的键：
/// `isahl_auth.effective_ua_ids` 在该点无资源/动作上下文，故仅 `not_before` / `not_after`
/// 可求值；其余键（`rhai` / `user_attr_in` / `object_attr_in`）在此不可求值 ⇒ 接受即
/// 「写入成功却静默失效」（解析期失败封闭 ⇒ 该 UA 被丢弃）⇒ 写径 MUST 显式拒绝。
/// 两侧（本校验 + 闭包 SQL 谓词）合并即指派级条件的**键集契约**。
pub fn validate_assignment_conditions(conditions: &serde_json::Value) -> Result<(), String> {
    ngac_host::validate_condition_keys(conditions)?;
    if let Some(obj) = conditions.as_object() {
        for k in obj.keys() {
            if k != "not_before" && k != "not_after" {
                return Err(format!(
                    "指派级 conditions 仅支持时间窗键（not_before / not_after）；`{k}` 在有效 UA 解析点不可求值（NGAC_SPEC §2.4 子集）"
                ));
            }
        }
    }
    Ok(())
}

pub async fn get_user_attributes(pool: web::Data<PgPool>, path: web::Path<i64>) -> HttpResponse {
    let fk_user = path.into_inner();

    let pip = PostgresPip::new(pool.get_ref().clone());

    match pip.get_user_attributes(fk_user).await {
        Ok(attributes) => HttpResponse::Ok().json(attributes),
        Err(e) => {
            log::error!("Failed to get user attributes: {}", e);
            HttpResponse::InternalServerError().json(ErrorResponse {
                error: format!("Failed to get user attributes: {}", e),
            })
        }
    }
}

pub async fn set_user_attribute(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    state: web::Data<AuthState>,
    path: web::Path<i64>,
    body: web::Json<AssignUserAttributeRequest>,
) -> HttpResponse {
    let fk_user = path.into_inner();
    let assign_req = body.into_inner();

    // 审计 actor/session 取自 JWT（外层 RequireAuth + NgacPep 已校验；
    // 本 handler 不强制 admin UA——sso_admin OA 决策为边界）
    let claims =
        match crate::auth::jwt::validate_access_token(&req, &state.verification_keys()).await {
            Ok(c) => c,
            Err(e) => {
                log::error!("set_user_attribute: token validation failed: {}", e);
                return HttpResponse::Unauthorized().json(ErrorResponse {
                    error: "Invalid or missing authentication token".to_string(),
                });
            }
        };
    // 审计署名的主体 id：无法解析自然人主体（服务令牌 `client:*` / 畸形 sub）即拒绝该写操作，
    // MUST NOT 以 actor=0 写审计行（判定唯一实现 = common::context::natural_subject_id）。
    let Some(actor) = common::context::natural_subject_id(&claims.sub) else {
        log::warn!(
            "set_user_attribute: sub 非自然人主体 id，拒绝写操作: {}",
            claims.sub
        );
        return HttpResponse::Unauthorized().json(ErrorResponse {
            error: "Subject is not a natural-person principal".to_string(),
        });
    };
    let session_id = if claims.sid.is_empty() {
        None
    } else {
        Some(claims.sid)
    };
    let ip = crate::ngac::audit_writer::client_ip(&req);

    // 指派级 `conditions` 写径校验（NGAC_SPEC §2.4 子集；`wire-ngac-zero-consumer-faces`）：
    // 有效 UA 解析点无资源/动作上下文 ⇒ 仅时间窗键可求值；其余键（含 `rhai`）MUST 在此拒绝
    // （400），否则 = 静默失效条件（解析期失败封闭 ⇒ 该 UA 被静默丢弃）。
    if let Some(c) = assign_req.conditions.as_ref() {
        if let Err(e) = validate_assignment_conditions(c) {
            return HttpResponse::BadRequest().json(ErrorResponse { error: e });
        }
    }

    // 同事务审计（change add-ngac-audit-trail-view D1/W-2）
    let mut tx = match pool.get_ref().begin().await {
        Ok(tx) => tx,
        Err(e) => {
            log::error!("set_user_attribute tx begin error: {}", e);
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: format!("Failed to assign user attribute: {}", e),
            });
        }
    };
    let result: sqlx::Result<i64> = async {
        let id = assign_ua_with_audit_tx(
            &mut tx,
            fk_user,
            assign_req.fk_user_attribute,
            assign_req.conditions,
            assign_req.expires_at,
            &AuditContext {
                actor,
                session_id,
                ip_address: ip,
            },
        )
        .await?;
        tx.commit().await?;
        sqlx::Result::Ok(id)
    }
    .await;

    match result {
        Ok(id) => HttpResponse::Created().json(AttributeResponse {
            id,
            message: "User attribute assigned successfully".to_string(),
        }),
        Err(e) => {
            log::error!("Failed to assign user attribute: {}", e);
            HttpResponse::InternalServerError().json(ErrorResponse {
                error: format!("Failed to assign user attribute: {}", e),
            })
        }
    }
}

pub async fn get_object_attributes(
    pool: web::Data<PgPool>,
    path: web::Path<(String, i64)>,
) -> HttpResponse {
    let (resource_type, fk_resource) = path.into_inner();

    let pip = PostgresPip::new(pool.get_ref().clone());

    match pip.get_object_attributes(&resource_type, fk_resource).await {
        Ok(attributes) => HttpResponse::Ok().json(attributes),
        Err(e) => {
            log::error!("Failed to get object attributes: {}", e);
            HttpResponse::InternalServerError().json(ErrorResponse {
                error: format!("Failed to get object attributes: {}", e),
            })
        }
    }
}

/// 注册 PIP 管理面路由（挂载于 `/api/admin/ngac/pip`，见 lib.rs）。
///
/// 安全：PIP 写端点（用户属性指派）MUST 仅经 `/api/admin/*` 管理面访问——
/// 外层 `RequireAuth`（JWT）+ `NgacPep`（sso_admin OA 决策）双重保护。
/// 不再挂载于 `/api/ngac` noauth 前缀（SECURITY_SPEC §3.4 豁免最小化）。
pub fn configure_routes(cfg: &mut web::ServiceConfig) {
    cfg.route(
        "/users/{user_id}/attributes",
        web::get().to(get_user_attributes),
    )
    .route(
        "/users/{user_id}/attributes",
        web::post().to(set_user_attribute),
    )
    .route(
        "/objects/{resource_type}/{resource_id}/attributes",
        web::get().to(get_object_attributes),
    );
}
