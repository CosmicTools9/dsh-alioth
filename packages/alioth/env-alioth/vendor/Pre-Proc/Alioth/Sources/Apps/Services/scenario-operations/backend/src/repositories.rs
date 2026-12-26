//! scenario-operations repositories — 通用 crud 读径 + C4D 分区写径。
//!
//! 写径只接受 `C4D-` code（隔离 fail-closed），code 缺省时由 id 生成
//! `<prefix>-<id>`；坐标 = 独立三元组 `CA/FBD/↓_EX`（运行期 code→ZUID）。

use alioth_service_measurement::evaluation::{effect_spec, repository as effect_repository};
use async_trait::async_trait;
use common::AliothError;
use crud::reference::fetch_refs_json;
use crud::{AliothDbEntity, AliothRepository, GenericRepository, ListQuery, PaginatedResponse};
use sqlx::{PgPool, Row};
use std::collections::HashMap;

use crate::models::RefsCarrier;
use crate::models::*;

/// 绑定值（静态 SQL + 类型化绑定；避免动态拼串）。
#[derive(Debug, Clone)]
pub(crate) enum Val {
    S(Option<String>),
    I(Option<i64>),
    J(Option<serde_json::Value>),
    A(Option<Vec<i64>>),
}

fn bind<'q>(
    mut q: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    v: &'q Val,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    q = match v {
        Val::S(s) => q.bind(s.clone()),
        Val::I(i) => q.bind(*i),
        Val::J(j) => q.bind(j.clone()),
        Val::A(a) => q.bind(a.clone()),
    };
    q
}

/// 独立坐标 ZUID（写径唯一入口）。
async fn dk(pool: &PgPool) -> Result<(i64, i64, i64), AliothError> {
    let (s, f, fn_) = ontology_binding::resolve(pool, C4D_COORD)
        .await
        .map_err(AliothError::from_sqlx)?;
    match (s, f, fn_) {
        (Some(s), Some(f), Some(fn_)) => Ok((s, f, fn_)),
        _ => Err(AliothError::Conflict(
            "本体坐标 CA/FBD/↓_EX 未在库中解析（模型字典缺失）⇒ 想定写径停止".into(),
        )),
    }
}

/// 校验/生成 code：显式 code 必须是 `C4D-`；缺省用 `<prefix>` 占位，插入后补 id 后缀。
fn settle_code(kind: &str, code: Option<String>) -> Result<(String, bool), AliothError> {
    let trimmed = code.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    match trimmed {
        Some(c) if c.starts_with("C4D-") => Ok((c, false)),
        Some(c) => Err(AliothError::BadRequest(format!(
            "code {c} 不属于 C4D- 想想定分区（模拟数据隔离 fail-closed）"
        ))),
        None => Ok((kind.to_string(), true)),
    }
}

async fn write_create(
    tx: &mut sqlx::PgConnection,
    insert_sql: &'static str,
    code_sql: &'static str,
    kind: &str,
    code: Option<String>,
    vals: Vec<Val>,
    user_id: i64,
) -> Result<i64, AliothError> {
    let (code, generated) = settle_code(kind, code)?;
    let (s, f, fn_) = dk_tx_for(tx, kind).await?;
    let mut q = sqlx::query(insert_sql).bind(Some(code.clone()));
    for v in &vals {
        q = bind(q, v);
    }
    let id: i64 = q
        .bind(Some(s))
        .bind(Some(f))
        .bind(Some(fn_))
        .bind(Some(user_id))
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?
        .try_get("id")
        .map_err(AliothError::from_sqlx)?;
    if generated {
        sqlx::query(code_sql)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(AliothError::from_sqlx)?;
    }
    Ok(id)
}

async fn write_update(
    tx: &mut sqlx::PgConnection,
    update_sql: &'static str,
    kind: &str,
    code: Option<String>,
    vals: Vec<Val>,
    id: i64,
    user_id: i64,
) -> Result<u64, AliothError> {
    let (code, generated) = settle_code(kind, code)?;
    // 更新未显式给 code 时 MUST 保持原 code；settle_code 的缺省前缀只用于创建。
    let code = if generated { None } else { Some(code) };
    let mut q = sqlx::query(update_sql).bind(code);
    for v in &vals {
        q = bind(q, v);
    }
    let res = q
        .bind(Some(user_id))
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(res.rows_affected())
}

/// IntelRequirement 的 `timeline.c4d` 载荷：仅结构化业务字段。
///
/// 状态不是写入口：`status` 只是既有 lifecycle 桥的只读投影，更新 SQL 会剥离它。
fn requirement_timeline(req: &CreateIntelRequirementRequest) -> serde_json::Value {
    let mut c4d = serde_json::Map::new();
    if let Some(scenario_id) = req
        .scenario_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        c4d.insert("scenarioId".into(), serde_json::json!(scenario_id));
    }
    if let Some(priority) = req
        .priority
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        c4d.insert("priority".into(), serde_json::json!(priority));
    }
    if let Some(window) = &req.window {
        c4d.insert("window".into(), window.clone());
    }
    if let Some(target_ids) = &req.target_ids {
        c4d.insert("targetIds".into(), serde_json::json!(target_ids));
    }
    if let Some(zone_id) = req
        .zone_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        c4d.insert("zoneId".into(), serde_json::json!(zone_id));
    }
    if let Some(eei) = &req.eei {
        c4d.insert("eei".into(), serde_json::json!(eei));
    }
    serde_json::json!({ "c4d": c4d })
}

/// 产品 `timeline.c4d` 载荷；`requirementIds` 仅在请求显式提供时写入，
/// 更新省略时保留既有引用。
fn product_timeline(req: &CreateIntelProductRequest) -> serde_json::Value {
    let mut c4d = serde_json::Map::new();
    c4d.insert("scenarioId".into(), serde_json::json!(req.scenario_id));
    c4d.insert("productType".into(), serde_json::json!(req.product_type));
    c4d.insert("confidence".into(), serde_json::json!(req.confidence));
    c4d.insert("exchangeId".into(), serde_json::json!(req.exchange_id));
    c4d.insert("occurredAt".into(), serde_json::json!(req.occurred_at));
    if let Some(requirement_ids) = &req.requirement_ids {
        c4d.insert("requirementIds".into(), serde_json::json!(requirement_ids));
    }
    serde_json::json!({ "c4d": c4d })
}

/// `_f_` / `_t_` 单一派生源（`dk_function.code` 前缀）；禁在业务代码写死形态字面量。
fn requirement_form_type() -> (&'static str, &'static str) {
    trigger_registry::lifecycle::derive_form_type(C4D_REQ_COORD.2)
        .expect("C4D_REQ_COORD 必须是六象限之一")
}

const REQUIREMENT_INSERT_SQL: &str = r#"INSERT INTO isahl."zc_id_mili-observation" (code, notice, comments, ck_category, timeline, _f_, _t_, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING id"#;

/// 创建 PIR/IR：写径固定 `CI/FBI/↑_IQ`，`_f_/_t_` 由共享派生源从 function code 计算。
pub async fn create_intel_requirement(
    pool: &PgPool,
    req: &CreateIntelRequirementRequest,
    user_id: i64,
) -> Result<IntelRequirement, AliothError> {
    if req
        .scenario_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        return Err(AliothError::BadRequest(
            "情报需求必须归属想定（scenarioId）".into(),
        ));
    }
    if let Some(priority) = req
        .priority
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !matches!(priority, "high" | "medium" | "low") {
            return Err(AliothError::BadRequest(format!(
                "priority 只能是 high / medium / low，收到 {priority}"
            )));
        }
    }
    if let Some(category_id) = req.category_id {
        let carrier: Option<String> =
            sqlx::query_scalar(r#"SELECT to_regclass('isahl."zc_id_cate-observation"')::text"#)
                .fetch_one(pool)
                .await
                .map_err(AliothError::from_sqlx)?;
        if carrier.is_none() {
            return Err(AliothError::Conflict(
                "PIR/IR 类目载体 zc_id_cate-observation 未下发（0.7 类目种子）".into(),
            ));
        }
        let exists: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_cate-observation" WHERE id = $1 AND deleted_at IS NULL)"#,
        )
        .bind(category_id)
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
        if !exists {
            return Err(AliothError::BadRequest(format!(
                "PIR/IR 类目 {category_id} 不存在"
            )));
        }
    }

    let (code, generated) = settle_code("C4D-REQ", req.code.clone())?;
    let (form, mode) = requirement_form_type();
    let timeline = requirement_timeline(req);

    let mut tx = pool.begin().await.map_err(AliothError::from_sqlx)?;
    if let Some(raw) = given(&req.zone_id) {
        resolve_carrier(&mut tx, CARRIER_ZONE, raw).await?;
    }
    if let Some(ids) = &req.target_ids {
        for raw in ids {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            resolve_carrier(&mut tx, CARRIER_TARGET, raw).await?;
        }
    }
    let (s, f, fn_) = dk_tx_for(&mut tx, "C4D-REQ").await?;
    let id: i64 = sqlx::query(REQUIREMENT_INSERT_SQL)
        .bind(Some(code))
        .bind(req.name.clone())
        .bind(req.comments.clone())
        .bind(req.category_id)
        .bind(timeline)
        .bind(form)
        .bind(mode)
        .bind(s)
        .bind(f)
        .bind(fn_)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?
        .try_get("id")
        .map_err(AliothError::from_sqlx)?;
    if generated {
        sqlx::query(
            r#"UPDATE isahl."zc_id_mili-observation" SET code = 'C4D-REQ-' || id WHERE id = $1"#,
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    }
    tx.commit().await.map_err(AliothError::from_sqlx)?;

    read_entity::<IntelRequirement>(pool, id)
        .await?
        .ok_or_else(|| AliothError::Internal("情报需求写入后读取失败".into()))
}

/// 请求 DTO 的载体关系写径（同一事务内；缺省实现 = 无关系）。
///
/// 校验失败返回 `BadRequest` ⇒ 事务回滚，行写入不落库（"no write"）。
#[async_trait]
pub(crate) trait RowBridges {
    async fn write_bridges(
        &self,
        _tx: &mut sqlx::PgConnection,
        _left: i64,
        _user_id: i64,
    ) -> Result<(), AliothError> {
        Ok(())
    }
}

/// 解析 string id 并确认其落在对应载体的 `C4D-` 分区；不存在/越界 ⇒ 400。
pub(crate) async fn resolve_carrier(
    tx: &mut sqlx::PgConnection,
    carrier: (&'static str, &'static str),
    raw: &str,
) -> Result<i64, AliothError> {
    let (table, prefix) = carrier;
    let id: i64 = raw
        .trim()
        .parse()
        .map_err(|_| AliothError::BadRequest(format!("{table} 引用 id 非法: {raw}")))?;
    let exists: bool = match table {
        "devi-sensor" => sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_devi-sensor" WHERE id = $1 AND deleted_at IS NULL AND code LIKE $2)"#,
        )
        .bind(id)
        .bind(prefix)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "geog-polygon" => sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_geog-polygon" WHERE id = $1 AND deleted_at IS NULL AND code LIKE $2)"#,
        )
        .bind(id)
        .bind(prefix)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "subj-position" => sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_subj-position" WHERE id = $1 AND deleted_at IS NULL AND code LIKE $2)"#,
        )
        .bind(id)
        .bind(prefix)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "standard" => sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_standard" WHERE id = $1 AND deleted_at IS NULL AND code LIKE $2)"#,
        )
        .bind(id)
        .bind(prefix)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "prod-material-made" => sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_prod-material-made" WHERE id = $1 AND deleted_at IS NULL AND code LIKE $2)"#,
        )
        .bind(id)
        .bind(prefix)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        other => {
            return Err(AliothError::Internal(format!(
                "未注册的载体引用 {other}（fail-closed）"
            )))
        }
    };
    if exists {
        Ok(id)
    } else {
        Err(AliothError::BadRequest(format!(
            "{table} 引用 {raw} 不存在或不属于 {prefix} 想定分区"
        )))
    }
}

/// 生成 `Repository` + `AliothRepository` 实现的宏（写径差异只在 SQL 与值列表）。
macro_rules! impl_repo {
    ($repo:ident, $entity:ty, $create:ty, $update:ty, $kind:literal, $insert_sql:expr,
     $code_sql:expr, $update_sql:expr, |$req:ident| $vals:expr) => {
        #[derive(Clone)]
        pub struct $repo {
            generic: GenericRepository<$entity>,
            pool: PgPool,
        }

        impl $repo {
            pub fn new(pool: PgPool) -> Self {
                Self {
                    generic: GenericRepository::new(pool.clone()),
                    pool,
                }
            }
            pub fn pool(&self) -> &PgPool {
                &self.pool
            }
            /// 事务内创建（供需要与其它写入同事务的调用方使用）；不写载体关系桥。
            pub async fn create_tx(
                &self,
                tx: &mut sqlx::PgConnection,
                req: &$create,
                user_id: i64,
            ) -> Result<i64, AliothError> {
                let $req = req;
                let vals = $vals;
                write_create(
                    tx,
                    $insert_sql,
                    $code_sql,
                    $kind,
                    $req.code.clone(),
                    vals,
                    user_id,
                )
                .await
            }
        }

        impl From<PgPool> for $repo {
            fn from(pool: PgPool) -> Self {
                Self::new(pool)
            }
        }

        #[async_trait]
        impl AliothRepository<$entity, $create, $update, AliothError> for $repo {
            async fn list(
                &self,
                query: &ListQuery,
            ) -> Result<PaginatedResponse<$entity>, AliothError> {
                self.generic.list_refs(query).await
            }
            async fn list_with_rls(
                &self,
                query: &ListQuery,
                visible_ids: Option<&[i64]>,
                authorized_columns: Option<&[String]>,
            ) -> Result<PaginatedResponse<$entity>, AliothError> {
                self.generic
                    .list_refs_with_rls(query, visible_ids, authorized_columns)
                    .await
            }
            async fn get(&self, id: i64) -> Result<Option<$entity>, AliothError> {
                self.generic.get_refs(id, None).await
            }
            async fn get_with_rls(
                &self,
                id: i64,
                visible_ids: Option<&[i64]>,
                authorized_columns: Option<&[String]>,
            ) -> Result<Option<$entity>, AliothError> {
                let mut row = self
                    .generic
                    .get_with_rls(id, visible_ids, authorized_columns)
                    .await?;
                if let Some(item) = row.as_mut() {
                    if let Ok(Some(refs)) = fetch_refs_json::<$entity>(&self.pool, id).await {
                        *item.refs_mut() = Some(refs);
                    }
                }
                Ok(row)
            }
            async fn create(&self, req: $create, user_id: i64) -> Result<$entity, AliothError> {
                let $req = &req;
                let vals = $vals;
                let mut tx = self.pool.begin().await.map_err(AliothError::from_sqlx)?;
                let id = write_create(
                    &mut tx,
                    $insert_sql,
                    $code_sql,
                    $kind,
                    $req.code.clone(),
                    vals,
                    user_id,
                )
                .await?;
                $req.write_bridges(&mut tx, id, user_id).await?;
                tx.commit().await.map_err(AliothError::from_sqlx)?;
                self.get(id)
                    .await?
                    .ok_or_else(|| AliothError::NotFound(format!("{id} not found")))
            }
            async fn update(
                &self,
                id: i64,
                req: $update,
                user_id: i64,
            ) -> Result<Option<$entity>, AliothError> {
                let $req = &req;
                let vals = $vals;
                let mut tx = self.pool.begin().await.map_err(AliothError::from_sqlx)?;
                let rows = write_update(
                    &mut tx,
                    $update_sql,
                    $kind,
                    $req.code.clone(),
                    vals,
                    id,
                    user_id,
                )
                .await?;
                if rows == 0 {
                    return Ok(None);
                }
                $req.write_bridges(&mut tx, id, user_id).await?;
                tx.commit().await.map_err(AliothError::from_sqlx)?;
                self.get(id).await
            }
            async fn delete(&self, id: i64, user_id: i64) -> Result<(), AliothError> {
                self.generic.delete(id, user_id).await
            }
            async fn batch_delete(&self, ids: Vec<i64>, user_id: i64) -> Result<(), AliothError> {
                self.generic.batch_delete(ids, user_id).await
            }
        }
    };
}

// ── 载体关系（create/update 同事务） ────────────────────────────────────────

/// `Some` 且非空白才视为给出引用（`null`/缺省 = 不改关系）。
fn given(raw: &Option<String>) -> Option<&str> {
    raw.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// 校验 JSON 引用指向一条同想定的 `C4D-REQ` 行（不做状态校验）。
async fn validate_requirement_ref(
    tx: &mut sqlx::PgConnection,
    raw: &str,
    scenario: Option<&str>,
) -> Result<(), AliothError> {
    let id: i64 = raw
        .trim()
        .parse()
        .map_err(|_| AliothError::BadRequest(format!("情报需求 id 非法：{raw}")))?;
    let owner: Option<Option<String>> = sqlx::query_scalar(
        r#"SELECT timeline->'c4d'->>'scenarioId' FROM isahl."zc_id_mili-observation"
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-REQ%'"#,
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    let owner = owner.flatten().ok_or_else(|| {
        AliothError::BadRequest(format!("情报需求 {id} 不存在或不属于 C4D-REQ 分区"))
    })?;
    if Some(owner.as_str()) != scenario {
        return Err(AliothError::BadRequest(format!(
            "情报需求 {id} 属于想定 {owner}，与当前想定 {} 不一致",
            scenario.unwrap_or("")
        )));
    }
    Ok(())
}

async fn validate_requirement_ids(
    tx: &mut sqlx::PgConnection,
    ids: &[String],
    scenario: Option<&str>,
) -> Result<(), AliothError> {
    for raw in ids {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        validate_requirement_ref(tx, raw, scenario).await?;
    }
    Ok(())
}

#[async_trait]
impl RowBridges for CreateTargetRequest {
    async fn write_bridges(
        &self,
        tx: &mut sqlx::PgConnection,
        left: i64,
        user_id: i64,
    ) -> Result<(), AliothError> {
        if let Some(raw) = given(&self.zone_id) {
            let right = resolve_carrier(tx, CARRIER_ZONE, raw).await?;
            replace_bridge_tx(
                tx,
                "zc_id_production_r_zone",
                CODE_ZONE_BRIDGE,
                left,
                right,
                user_id,
            )
            .await?;
        }
        if let Some(raw) = given(&self.standard_id) {
            let right = resolve_carrier(tx, CARRIER_STANDARD, raw).await?;
            replace_bridge_tx(
                tx,
                "zc_id_production_rr_standard",
                CODE_STANDARD_BRIDGE,
                left,
                right,
                user_id,
            )
            .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl RowBridges for CreateMissionRequest {
    async fn write_bridges(
        &self,
        tx: &mut sqlx::PgConnection,
        left: i64,
        user_id: i64,
    ) -> Result<(), AliothError> {
        if let Some(raw) = given(&self.authorization_post_id) {
            let right = resolve_carrier(tx, CARRIER_POSITION, raw).await?;
            replace_bridge_tx(
                tx,
                "zc_id_operation_rr_approve",
                CODE_APPROVE_BRIDGE,
                left,
                right,
                user_id,
            )
            .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl RowBridges for CreateIntelProductRequest {
    async fn write_bridges(
        &self,
        tx: &mut sqlx::PgConnection,
        left: i64,
        user_id: i64,
    ) -> Result<(), AliothError> {
        if let Some(ids) = &self.requirement_ids {
            let scenario = match self
                .scenario_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(s) => Some(s.to_string()),
                None => sqlx::query_scalar(
                    r#"SELECT timeline->'c4d'->>'scenarioId' FROM isahl."zc_id_prod-conclusion" WHERE id = $1"#,
                )
                .bind(left)
                .fetch_optional(&mut *tx)
                .await
                .map_err(AliothError::from_sqlx)?
                .flatten(),
            };
            validate_requirement_ids(tx, ids, scenario.as_deref()).await?;
        }
        if let Some(raw) = given(&self.standard_id) {
            let right = resolve_carrier(tx, CARRIER_STANDARD, raw).await?;
            replace_bridge_tx(
                tx,
                "zc_id_production_rr_standard",
                CODE_STANDARD_BRIDGE,
                left,
                right,
                user_id,
            )
            .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl RowBridges for CreateIntelRequirementRequest {}

#[async_trait]
impl RowBridges for CreateReconTaskRequest {
    async fn write_bridges(
        &self,
        tx: &mut sqlx::PgConnection,
        left: i64,
        _user_id: i64,
    ) -> Result<(), AliothError> {
        if let Some(raw) = given(&self.requirement_id) {
            let scenario = match self
                .scenario_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(s) => Some(s.to_string()),
                None => sqlx::query_scalar(
                    r#"SELECT timeline->'c4d'->>'scenarioId' FROM isahl."zc_id_task-commission" WHERE id = $1"#,
                )
                .bind(left)
                .fetch_optional(&mut *tx)
                .await
                .map_err(AliothError::from_sqlx)?
                .flatten(),
            };
            validate_requirement_ref(tx, raw, scenario.as_deref()).await?;
        }
        if let Some(raw) = given(&self.sensor_id) {
            resolve_carrier(tx, CARRIER_SENSOR, raw).await?;
        }
        if let Some(raw) = given(&self.region_id) {
            resolve_carrier(tx, CARRIER_ZONE, raw).await?;
        }
        Ok(())
    }
}

/// 无载体关系的实体：沿用缺省空实现。
macro_rules! no_bridges {
    ($($t:ty),+ $(,)?) => {
        $(#[async_trait]
        impl RowBridges for $t {})+
    };
}

no_bridges!(CreateScenarioRequest, CreateExchangeRequest, SnapshotCreate,);

#[async_trait]
impl RowBridges for CreateScenarioEventRequest {
    async fn write_bridges(
        &self,
        tx: &mut sqlx::PgConnection,
        left: i64,
        user_id: i64,
    ) -> Result<(), AliothError> {
        let Some(correlations) = self.correlations.as_ref() else {
            return Ok(());
        };
        // 出边全量替换：唯一索引含 `deleted_at IS NULL` ⇒ 先软删旧行再插入。
        sqlx::query(
            r#"UPDATE isahl."zc_id_event_rr_corr-event"
                  SET deleted_at = NOW(), deleted_by_id = $2
                WHERE ref_left = $1 AND deleted_at IS NULL"#,
        )
        .bind(left)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
        for correlation in correlations {
            let Some(event_id) = correlation.event_id else {
                continue;
            };
            if event_id == left {
                return Err(AliothError::BadRequest("事件相关件不能指向自身".into()));
            }
            let exists: bool = sqlx::query_scalar(
                r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_even-log"
                                   WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-EVT%')"#,
            )
            .bind(event_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AliothError::from_sqlx)?;
            if !exists {
                return Err(AliothError::BadRequest(format!(
                    "相关件事件不存在或不在 C4D-EVT% 分区: {event_id}"
                )));
            }
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_event_rr_corr-event"
                       (code, ref_left, ref_right, ck_correlation, "qk_correlation-coeff", qk_period, created_by_id, updated_by_id)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $7)"#,
            )
            .bind(format!("C4D-EVT-CORR-{left}-{event_id}"))
            .bind(left)
            .bind(event_id)
            .bind(correlation.category_id)
            .bind(correlation.coeff_id)
            .bind(correlation.period_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(AliothError::from_sqlx)?;
        }
        Ok(())
    }
}

#[async_trait]
impl RowBridges for CreateObservationRequest {
    async fn write_bridges(
        &self,
        tx: &mut sqlx::PgConnection,
        left: i64,
        user_id: i64,
    ) -> Result<(), AliothError> {
        if let Some(raw) = given(&self.sensor_id) {
            resolve_carrier(tx, CARRIER_SENSOR, raw).await?;
        }
        let target = match given(&self.target_id) {
            Some(raw) => Some(resolve_carrier(tx, CARRIER_TARGET, raw).await?),
            None => None,
        };
        if let Some(target) = target {
            // 观测↔目标 typed 关系（`zc_id_oper-observe_prj_rr_target`）；唯一索引含
            // `deleted_at IS NULL` ⇒ 先软删旧关系再插入，更新语义 = 以最新提交为准。
            sqlx::query(
                r#"UPDATE isahl."zc_id_oper-observe_prj_rr_target"
                      SET deleted_at = NOW(), deleted_by_id = $2
                    WHERE ref_left = $1 AND deleted_at IS NULL"#,
            )
            .bind(left)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(AliothError::from_sqlx)?;
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_oper-observe_prj_rr_target"
                       (code, ref_left, ref_right, created_by_id, updated_by_id)
                   VALUES ($1, $2, $3, $4, $4)"#,
            )
            .bind(format!("C4D-OBS-TGT-{left}"))
            .bind(left)
            .bind(target)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(AliothError::from_sqlx)?;
        }
        Ok(())
    }
}

// ── Scenario ───────────────────────────────────────────────────────────────

impl_repo!(
    ScenarioRepository,
    Scenario,
    CreateScenarioRequest,
    UpdateScenarioRequest,
    "C4D-SCN",
    // 写径落 `zc_id_plan-mili-scenario` 叶表（leaf-insert 铁律 §8.5；模型裁定 = mili×plan
    // 双继承叶，军演想定语义）；读径仍走父表 `zc_id_plan`（继承查询含叶行）。
    r#"INSERT INTO isahl."zc_id_plan-mili-scenario" (code, notice, comments, qk_progress, lk_health, lk_priority, exclude, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING id"#,
    r#"UPDATE isahl."zc_id_plan-mili-scenario" SET code = 'C4D-SCN-' || id WHERE id = $1"#,
    r#"UPDATE isahl."zc_id_plan-mili-scenario" SET code = COALESCE($1, code), notice = COALESCE($2, notice), comments = COALESCE($3, comments), qk_progress = COALESCE($4, qk_progress), lk_health = COALESCE($5, lk_health), lk_priority = COALESCE($6, lk_priority), exclude = jsonb_set(COALESCE(exclude::jsonb, '{}'::jsonb), '{c4d}', COALESCE(exclude::jsonb->'c4d', '{}'::jsonb) || jsonb_strip_nulls(($7::jsonb)->'c4d'), true)::json, updated_at = NOW(), updated_by_id = $8 WHERE id = $9 AND deleted_at IS NULL AND code LIKE 'C4D-SCN%'"#,
    |req| vec![
        Val::S(req.name.clone()),
        Val::S(req.comments.clone()),
        Val::I(req.progress),
        Val::I(req.health),
        Val::I(req.priority),
        Val::J(Some(serde_json::json!({"c4d": {
            "parentScenarioId": req.parent_scenario_id,
            "domains": req.domains,
        }}))),
    ]
);

// ── ScenarioSnapshot ───────────────────────────────────────────────────────

impl_repo!(
    ScenarioSnapshotRepository,
    ScenarioSnapshot,
    SnapshotCreate,
    SnapshotCreate,
    "C4D-SNP",
    r#"INSERT INTO isahl."zc_id_stor-plc-url" (code, notice, url, comments, ak_attachment, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING id"#,
    r#"UPDATE isahl."zc_id_stor-plc-url" SET code = 'C4D-SNP-' || id WHERE id = $1"#,
    r#"UPDATE isahl."zc_id_stor-plc-url" SET code = COALESCE($1, code), notice = COALESCE($2, notice), url = COALESCE($3, url), comments = COALESCE($4, comments), ak_attachment = COALESCE($5, ak_attachment), updated_at = NOW(), updated_by_id = $6 WHERE id = $7 AND deleted_at IS NULL AND code LIKE 'C4D-SNP%'"#,
    |req| vec![
        Val::S(req.name.clone()),
        Val::S(req.url.clone()),
        Val::S(req.comments.clone()),
        Val::A(req.attachments.clone()),
    ]
);

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotCreate {
    pub code: Option<String>,
    pub name: Option<String>,
    pub url: Option<String>,
    /// 人读备注；快照载荷落 `zc_id_even-log.timeline.c4d`，本列 MUST NOT 承载 JSON。
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
}

// ── Target ─────────────────────────────────────────────────────────────────

impl_repo!(
    TargetRepository,
    Target,
    CreateTargetRequest,
    UpdateTargetRequest,
    "C4D-TGT",
    r#"INSERT INTO isahl."zc_id_prod-material-made" (code, notice, comments, ck_variant, ak_attachment, timeline, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING id"#,
    r#"UPDATE isahl."zc_id_prod-material-made" SET code = 'C4D-TGT-' || id WHERE id = $1"#,
    r#"UPDATE isahl."zc_id_prod-material-made" SET code = COALESCE($1, code), notice = COALESCE($2, notice), comments = COALESCE($3, comments), ck_variant = COALESCE($4, ck_variant), ak_attachment = COALESCE($5, ak_attachment), timeline = jsonb_set(COALESCE(timeline, '{}'::jsonb), '{c4d}', COALESCE(timeline->'c4d', '{}'::jsonb) || jsonb_strip_nulls(((($6::jsonb)->'c4d'))), true), updated_at = NOW(), updated_by_id = $7 WHERE id = $8 AND deleted_at IS NULL AND code LIKE 'C4D-TGT%'"#,
    |req| vec![
        Val::S(req.name.clone()),
        Val::S(req.comments.clone()),
        Val::I(req.variant),
        Val::A(req.attachments.clone()),
        Val::J(Some(serde_json::json!({"c4d": {
            "scenarioId": req.scenario_id,
            "parentTargetId": req.parent_target_id,
            "domains": req.domains,
            "loadout": req.loadout,
            "stage": req.stage,
            "occurredAt": req.occurred_at,
        }}))),
    ]
);

// ── ScenarioEvent ──────────────────────────────────────────────────────────

impl_repo!(
    ScenarioEventRepository,
    ScenarioEvent,
    CreateScenarioEventRequest,
    UpdateScenarioEventRequest,
    "C4D-EVT",
    r#"INSERT INTO isahl."zc_id_even-log" (code, notice, comments, timeline, qk_date, fk_place, fk_subject, ak_source, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING id"#,
    r#"UPDATE isahl."zc_id_even-log" SET code = 'C4D-EVT-' || id WHERE id = $1"#,
    r#"UPDATE isahl."zc_id_even-log" SET code = COALESCE($1, code), notice = COALESCE($2, notice), comments = COALESCE($3, comments), timeline = COALESCE($4, timeline), qk_date = COALESCE($5, qk_date), fk_place = COALESCE($6, fk_place), fk_subject = COALESCE($7, fk_subject), ak_source = COALESCE($8, ak_source), updated_at = NOW(), updated_by_id = $9 WHERE id = $10 AND deleted_at IS NULL AND code LIKE 'C4D-EVT%'"#,
    |req| vec![
        Val::S(req.name.clone()),
        Val::S(req.comments.clone()),
        Val::J(Some(serde_json::json!({"c4d": {
            "scenarioId": req.scenario_id,
            "eventType": req.event_type,
            "occurredAt": req.occurred_at,
            "targetId": req.target_id,
            "detail": req.detail,
        }}))),
        Val::I(None),
        Val::I(req.place),
        Val::I(req.subject),
        Val::A(req.source_ids.clone()),
    ]
);

// ── ReconTask ──────────────────────────────────────────────────────────────

impl_repo!(
    ReconTaskRepository,
    ReconTask,
    CreateReconTaskRequest,
    UpdateReconTaskRequest,
    "C4D-RCN",
    r#"INSERT INTO isahl."zc_id_task-commission" (code, notice, comments, fk_subject, fk_parent, qk_period, lk_priority, ak_attachment, timeline, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) RETURNING id"#,
    r#"UPDATE isahl."zc_id_task-commission" SET code = 'C4D-RCN-' || id WHERE id = $1"#,
    r#"UPDATE isahl."zc_id_task-commission" SET code = COALESCE($1, code), notice = COALESCE($2, notice), comments = COALESCE($3, comments), fk_subject = COALESCE($4, fk_subject), fk_parent = COALESCE($5, fk_parent), qk_period = COALESCE($6, qk_period), lk_priority = COALESCE($7, lk_priority), ak_attachment = COALESCE($8, ak_attachment), timeline = jsonb_set(COALESCE(timeline, '{}'::jsonb), '{c4d}', COALESCE(timeline->'c4d', '{}'::jsonb) || jsonb_strip_nulls((((($9::jsonb)->'c4d')) - 'status' - 'latestReportId' - 'latestObservationId' - 'reportedAt' - 'reportCount')), true), updated_at = NOW(), updated_by_id = $10 WHERE id = $11 AND deleted_at IS NULL AND code LIKE 'C4D-RCN%'"#,
    |req| vec![
        Val::S(req.name.clone()),
        Val::S(req.comments.clone()),
        Val::I(req.subject),
        Val::I(req.parent),
        Val::I(req.period),
        Val::I(req.priority),
        Val::A(req.attachments.clone()),
        Val::J(Some(serde_json::json!({"c4d": {
            "scenarioId": req.scenario_id,
            "requirementId": req.requirement_id,
            "regionId": req.region_id,
            "authorizationBasis": req.authorization_basis,
            "sensorId": req.sensor_id,
            "periodStart": req.period_start,
            "periodEnd": req.period_end,
            "reportCount": 0,
        }}))),
    ]
);

// ── IntelProduct ───────────────────────────────────────────────────────────

impl_repo!(
    IntelProductRepository,
    IntelProduct,
    CreateIntelProductRequest,
    UpdateIntelProductRequest,
    "C4D-INT",
    r#"INSERT INTO isahl."zc_id_prod-conclusion" (code, notice, comments, ck_variant, qk_price, ak_attachment, timeline, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING id"#,
    r#"UPDATE isahl."zc_id_prod-conclusion" SET code = 'C4D-INT-' || id WHERE id = $1"#,
    r#"UPDATE isahl."zc_id_prod-conclusion" SET code = COALESCE($1, code), notice = COALESCE($2, notice), comments = COALESCE($3, comments), ck_variant = COALESCE($4, ck_variant), qk_price = COALESCE($5, qk_price), ak_attachment = COALESCE($6, ak_attachment), timeline = jsonb_set(COALESCE(timeline, '{}'::jsonb), '{c4d}', COALESCE(timeline->'c4d', '{}'::jsonb) || jsonb_strip_nulls(((($7::jsonb)->'c4d')) - 'sourceCount' - 'reviewLog'), true), updated_at = NOW(), updated_by_id = $8 WHERE id = $9 AND deleted_at IS NULL AND code LIKE 'C4D-INT%'"#,
    |req| vec![
        Val::S(req.name.clone()),
        Val::S(req.comments.clone()),
        Val::I(req.variant),
        Val::I(req.price),
        Val::A(req.attachments.clone()),
        Val::J(Some(product_timeline(req))),
    ]
);

// ── Mission ────────────────────────────────────────────────────────────────

impl_repo!(
    MissionRepository,
    Mission,
    CreateMissionRequest,
    UpdateMissionRequest,
    "C4D-MSN",
    r#"INSERT INTO isahl."zc_id_oper-action_prj" (code, notice, comments, fk_operator, fk_subject, qk_period, qk_effort, meta, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING id"#,
    r#"UPDATE isahl."zc_id_oper-action_prj" SET code = 'C4D-MSN-' || id WHERE id = $1"#,
    r#"UPDATE isahl."zc_id_oper-action_prj" SET code = COALESCE($1, code), notice = COALESCE($2, notice), comments = COALESCE($3, comments), fk_operator = COALESCE($4, fk_operator), fk_subject = COALESCE($5, fk_subject), qk_period = COALESCE($6, qk_period), qk_effort = COALESCE($7, qk_effort), meta = jsonb_set(COALESCE(meta, '{}'::jsonb), '{c4d}', COALESCE(meta->'c4d', '{}'::jsonb) || jsonb_strip_nulls((((($8::jsonb)->'c4d')) - 'status')), true), updated_at = NOW(), updated_by_id = $9 WHERE id = $10 AND deleted_at IS NULL AND code LIKE 'C4D-MSN%'"#,
    |req| vec![
        Val::S(req.notice.clone()),
        Val::S(req.comments.clone()),
        Val::I(req.operator),
        Val::I(req.subject),
        Val::I(req.period),
        Val::I(req.effort),
        Val::J(Some(serde_json::json!({"c4d": {
            "scenarioId": req.scenario_id,
            "placeId": req.place_id.map(|v| v.to_string()),
            "assignedUserId": req.assigned_user_id,
            "status": "scenario-draft",
            "targetId": req.target_id,
            "intelProductId": req.intel_product_id,
            "exchangeId": req.exchange_id,
            "authorizationBasis": req.authorization_basis,
            "expectedObservation": req.expected_observation,
            "actionSide": req.action_side,
            "mettTc": req.mett_tc,
            "occurredAt": req.occurred_at,
            "replanOfMissionId": req.replan_of_mission_id,
        }}))),
    ]
);

/// 将新建任务的行级 OA 挂到 `missions:0` 集合 OA 之下（幂等、fail-visible）。
///
/// 集合 OA 由种子/启动自愈预先持有角色矩阵；行级 OA 通过 `ancestor_ids` 继承该矩阵
/// （与既有部门/岗位 OA 层级同构），不为新任务扇出行级关联（`derive-creator-grants-from-lifecycle`）。
pub async fn attach_mission_to_collection_scope(
    pool: &PgPool,
    mission_id: i64,
) -> Result<(), AliothError> {
    let collection_id = common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: "missions-collection".to_string(),
            resource_type: "missions",
            resource_id: 0,
            resource_identifier: None,
            created_by: None,
            policy_class_name: None,
        },
    )
    .await
    .map_err(|e| AliothError::Internal(format!("任务集合 NGAC 锚点确保失败: {e}")))?
    .ok_or_else(|| AliothError::Internal("任务集合 NGAC 锚点不可用".to_string()))?;

    let affected = sqlx::query(
        r#"UPDATE isahl_auth.ngac_object_attribute
              SET ancestor_ids = ARRAY[$2::bigint], updated_at = NOW()
            WHERE resource_type = 'missions'
              AND fk_resource = $1
              AND deleted_at IS NULL"#,
    )
    .bind(mission_id)
    .bind(collection_id)
    .execute(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    if affected.rows_affected() == 0 {
        return Err(AliothError::Internal(format!(
            "任务 {mission_id} 行级 NGAC 锚点未能挂接集合授权"
        )));
    }
    Ok(())
}

// ── IntelRequirement（`zc_id_mili-observation` 的 C4D-REQ 分区） ─────────────

impl_repo!(
    IntelRequirementRepository,
    IntelRequirement,
    CreateIntelRequirementRequest,
    UpdateIntelRequirementRequest,
    "C4D-REQ",
    REQUIREMENT_INSERT_SQL,
    r#"UPDATE isahl."zc_id_mili-observation" SET code = 'C4D-REQ-' || id WHERE id = $1"#,
    r#"UPDATE isahl."zc_id_mili-observation" SET code = COALESCE($1, code), notice = COALESCE($2, notice), comments = COALESCE($3, comments), ck_category = COALESCE($4, ck_category), timeline = jsonb_set(COALESCE(timeline, '{}'::jsonb), '{c4d}', COALESCE(timeline->'c4d', '{}'::jsonb) || jsonb_strip_nulls((($5::jsonb)->'c4d') - 'status'), true), _f_ = COALESCE($6, _f_), _t_ = COALESCE($7, _t_), updated_at = NOW(), updated_by_id = $8 WHERE id = $9 AND deleted_at IS NULL AND code LIKE 'C4D-REQ%'"#,
    |req| {
        let (form, mode) = requirement_form_type();
        vec![
            Val::S(req.name.clone()),
            Val::S(req.comments.clone()),
            Val::I(req.category_id),
            Val::J(Some(requirement_timeline(req))),
            Val::S(Some(form.to_string())),
            Val::S(Some(mode.to_string())),
        ]
    }
);

// ── Observation ────────────────────────────────────────────────────────────

impl_repo!(
    ObservationRepository,
    Observation,
    CreateObservationRequest,
    UpdateObservationRequest,
    "C4D-OBS",
    r#"INSERT INTO isahl."zc_id_oper-observe_prj" (code, notice, comments, fk_operator, fk_subject, qk_period, meta, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING id"#,
    r#"UPDATE isahl."zc_id_oper-observe_prj" SET code = 'C4D-OBS-' || id WHERE id = $1"#,
    r#"UPDATE isahl."zc_id_oper-observe_prj" SET code = COALESCE($1, code), notice = COALESCE($2, notice), comments = COALESCE($3, comments), fk_operator = COALESCE($4, fk_operator), fk_subject = COALESCE($5, fk_subject), qk_period = COALESCE($6, qk_period), meta = jsonb_set(COALESCE(meta, '{}'::jsonb), '{c4d}', COALESCE(meta->'c4d', '{}'::jsonb) || jsonb_strip_nulls(($7::jsonb)->'c4d'), true), updated_at = NOW(), updated_by_id = $8 WHERE id = $9 AND deleted_at IS NULL AND code LIKE 'C4D-OBS%'"#,
    |req| {
        let text = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let mut c4d = serde_json::json!({
            "scenarioId": text(&req.scenario_id),
            "exchangeId": text(&req.exchange_id),
            "missionId": text(&req.mission_id),
            "targetId": text(&req.target_id),
            "sensorId": text(&req.sensor_id),
            "observed": req.observed,
            "observedAt": text(&req.observed_at),
            "quality": req.quality,
            "track": req.track,
            "interruption": req.interruption,
            // 附件 id 为 zuid 量级（ID_JSON_PRECISION）：meta 落库面也以 string 承载，
            // 与请求 wire（serde_zuid::opt_seq）及前端 `attachments: string[]` 同形。
            "attachments": req.attachments.as_ref().map(|ids| {
                serde_json::Value::Array(
                    ids.iter().map(|id| serde_json::Value::String(id.to_string())).collect(),
                )
            }),
            "voice": req.voice,
        });
        if let Some(key) = text(&req.client_request_id) {
            c4d["clientRequestId"] = serde_json::Value::String(key);
        }
        vec![
            Val::S(req.name.clone()),
            Val::S(req.comments.clone()),
            Val::I(req.operator),
            Val::I(req.subject),
            Val::I(req.period),
            Val::J(Some(serde_json::json!({"c4d": c4d}))),
        ]
    }
);

// ── Exchange ───────────────────────────────────────────────────────────────

impl_repo!(
    ExchangeRepository,
    ExchangeRecord,
    CreateExchangeRequest,
    UpdateExchangeRequest,
    "C4D-EXC",
    r#"INSERT INTO isahl."zc_id_even-log" (code, notice, comments, timeline, dk_scene, dk_factor, dk_function, created_by_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id"#,
    r#"UPDATE isahl."zc_id_even-log" SET code = 'C4D-EXC-' || id WHERE id = $1"#,
    r#"UPDATE isahl."zc_id_even-log" SET code = COALESCE($1, code), notice = COALESCE($2, notice), comments = COALESCE($3, comments), timeline = COALESCE($4, timeline), updated_at = NOW(), updated_by_id = $5 WHERE id = $6 AND deleted_at IS NULL AND code LIKE 'C4D-EXC%'"#,
    |req| vec![
        Val::S(req.name.clone()),
        Val::S(req.comments.clone()),
        Val::J(Some(serde_json::json!({"c4d": {
            "missionId": req.mission_id,
            "scenarioId": req.scenario_id,
            "exchangeType": req.exchange_type,
            "occurredAt": req.occurred_at,
            "action": req.action,
            "expected": req.expected,
        }}))),
    ]
);

// ── 共享载体写入（固定分区码；事件/回执/报告/决策/评估/回放） ────────────────

/// 往 even-log 追加一行 C4D 分区记录，返回 zuid。
pub(crate) async fn append_even_log(
    pool: &PgPool,
    code: &'static str,
    notice: Option<&str>,
    comments: Option<&str>,
    payload: serde_json::Value,
    user_id: i64,
) -> Result<i64, AliothError> {
    let (s, f, fn_) = dk(pool).await?;
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_even-log" (code, notice, comments, timeline, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id"#,
    )
    .bind(code)
    .bind(notice)
    .bind(comments)
    .bind(serde_json::json!({"c4d": payload}))
    .bind(s)
    .bind(f)
    .bind(fn_)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(id)
}

// ── 事务内写径（Assessment 的 K-effect 证据链同事务落库） ────────────────────

pub(crate) type Dk = (i64, i64, i64);

/// 实体分区 → 静态坐标三元组。新增写径按 kind 在此登记，禁止在业务代码里硬编码坐标。
fn coord_for(kind: &str) -> (&'static str, &'static str, &'static str) {
    match kind {
        "C4D-REQ" => C4D_REQ_COORD,
        _ => C4D_COORD,
    }
}

/// 事务内按实体分区解析坐标；`C4D-REQ` 走设计·实例，其余想定实体走 `CA/FBD/↓_EX`。
pub(crate) async fn dk_tx_for(tx: &mut sqlx::PgConnection, kind: &str) -> Result<Dk, AliothError> {
    let (scene, factor, function) = coord_for(kind);
    let (s, f, fn_) = ontology_binding::resolve_conn(tx, (scene, factor, function))
        .await
        .map_err(AliothError::from_sqlx)?;
    match (s, f, fn_) {
        (Some(s), Some(f), Some(fn_)) => Ok((s, f, fn_)),
        _ => Err(AliothError::Conflict(format!(
            "本体坐标 {scene}/{factor}/{function} 未在库中解析（模型字典缺失）⇒ 写径停止"
        ))),
    }
}

/// 事务内本体坐标解析（与 [`dk`] 同口径、同失败语义）。
pub(crate) async fn dk_tx(tx: &mut sqlx::PgConnection) -> Result<Dk, AliothError> {
    let (s, f, fn_) = ontology_binding::resolve_conn(tx, C4D_COORD)
        .await
        .map_err(AliothError::from_sqlx)?;
    match (s, f, fn_) {
        (Some(s), Some(f), Some(fn_)) => Ok((s, f, fn_)),
        _ => Err(AliothError::Conflict(
            "本体坐标 CA/FBD/↓_EX 未在库中解析（模型字典缺失）⇒ 想定写径停止".into(),
        )),
    }
}

/// 事务内往 even-log 追加一行 C4D 分区记录（[`append_even_log`] 的事务版）。
pub(crate) async fn append_even_log_tx(
    tx: &mut sqlx::PgConnection,
    dk: Dk,
    code: &'static str,
    notice: Option<&str>,
    comments: Option<&str>,
    payload: serde_json::Value,
    user_id: i64,
) -> Result<i64, AliothError> {
    let (s, f, fn_) = dk;
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_even-log" (code, notice, comments, timeline, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id"#,
    )
    .bind(code)
    .bind(notice)
    .bind(comments)
    .bind(serde_json::json!({"c4d": payload}))
    .bind(s)
    .bind(f)
    .bind(fn_)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 事务内写关系桥（表名白名单 = 编译期常量；不接受运行期拼装）。
pub(crate) async fn append_bridge_tx(
    tx: &mut sqlx::PgConnection,
    table: &'static str,
    code: &'static str,
    left: i64,
    right: i64,
    user_id: i64,
) -> Result<i64, AliothError> {
    let id: i64 = match table {
        "zc_id_operation_rr_dependency" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_operation_rr_dependency" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_operation_rr_event" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_operation_rr_event" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_operation_rr_statement" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_operation_rr_statement" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_operation_rr_standard" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_operation_rr_standard" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_operation_rr_review" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_operation_rr_review" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_operation_rr_reason" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_operation_rr_reason" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_event_rr_prod-obj" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_event_rr_prod-obj" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_production_r_zone" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_production_r_zone" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_operation_rr_approve" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_operation_rr_approve" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_production_rr_standard" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_production_rr_standard" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        other => {
            return Err(AliothError::Internal(format!(
                "未注册的事务桥表 {other}（fail-closed）"
            )))
        }
    };
    Ok(id)
}

/// 替换载体关系（同一事务）：软删同 `code` + `ref_left` 的旧行，再插入新行。
pub(crate) async fn replace_bridge_tx(
    tx: &mut sqlx::PgConnection,
    table: &'static str,
    code: &'static str,
    left: i64,
    right: i64,
    user_id: i64,
) -> Result<i64, AliothError> {
    match table {
        "zc_id_production_r_zone" => sqlx::query(
            r#"UPDATE isahl."zc_id_production_r_zone" SET deleted_at = NOW(), deleted_by_id = $3, updated_at = NOW(), updated_by_id = $3 WHERE code = $1 AND ref_left = $2 AND deleted_at IS NULL"#,
        )
        .bind(code)
        .bind(left)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_operation_rr_approve" => sqlx::query(
            r#"UPDATE isahl."zc_id_operation_rr_approve" SET deleted_at = NOW(), deleted_by_id = $3, updated_at = NOW(), updated_by_id = $3 WHERE code = $1 AND ref_left = $2 AND deleted_at IS NULL"#,
        )
        .bind(code)
        .bind(left)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_production_rr_standard" => sqlx::query(
            r#"UPDATE isahl."zc_id_production_rr_standard" SET deleted_at = NOW(), deleted_by_id = $3, updated_at = NOW(), updated_by_id = $3 WHERE code = $1 AND ref_left = $2 AND deleted_at IS NULL"#,
        )
        .bind(code)
        .bind(left)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?,
        other => {
            return Err(AliothError::Internal(format!(
                "未注册的可替换桥表 {other}（fail-closed）"
            )))
        }
    };
    append_bridge_tx(tx, table, code, left, right, user_id).await
}

/// 事务内写 `zc_id_scal-cpe`（效果代价；无 dk 列，`C4D-CPE-*` 分区）。
pub(crate) async fn insert_effect_cost_tx(
    tx: &mut sqlx::PgConnection,
    code: &str,
    mark: rust_decimal::Decimal,
    unit: Option<i64>,
    precision: Option<i64>,
    retain_signal: Option<bool>,
    user_id: i64,
) -> Result<i64, AliothError> {
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-cpe" (code, mark, sk_unit, precision_, retain_signal, created_by_id)
           VALUES ($1,$2,$3,$4,$5,$6) RETURNING id"#,
    )
    .bind(code)
    .bind(mark)
    .bind(unit)
    .bind(precision)
    .bind(retain_signal)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 事务内写 `zc_id_oper-effect_evaluate`（`C4D-EFF-<id>`；坐标 CA/FBD/↓_EX）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_effect_evaluate_tx(
    tx: &mut sqlx::PgConnection,
    dk: Dk,
    fk_operator: Option<i64>,
    fk_subject: Option<i64>,
    qk_period: Option<i64>,
    qk_sla: Option<i64>,
    qk_effort: Option<i64>,
    meta: serde_json::Value,
    user_id: i64,
) -> Result<i64, AliothError> {
    let (s, f, fn_) = dk;
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-effect_evaluate"
             (code, fk_operator, fk_subject, qk_period, qk_sla, qk_effort,
              dk_scene, dk_factor, dk_function, meta, created_by_id)
           VALUES ('C4D-EFF', $1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING id"#,
    )
    .bind(fk_operator)
    .bind(fk_subject)
    .bind(qk_period)
    .bind(qk_sla)
    .bind(qk_effort)
    .bind(s)
    .bind(f)
    .bind(fn_)
    .bind(meta)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    sqlx::query(
        r#"UPDATE isahl."zc_id_oper-effect_evaluate" SET code = 'C4D-EFF-' || id WHERE id = $1"#,
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(id)
}

/// 事务内写 `zc_id_even-tar_damage`（`C4D-DMG-<id>`）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_damage_event_tx(
    tx: &mut sqlx::PgConnection,
    dk: Dk,
    notice: Option<&str>,
    payload: serde_json::Value,
    qk_date: Option<i64>,
    fk_subject: Option<i64>,
    user_id: i64,
) -> Result<i64, AliothError> {
    let (s, f, fn_) = dk;
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_even-tar_damage"
             (code, notice, timeline, qk_date, fk_subject, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ('C4D-DMG', $1,$2,$3,$4,$5,$6,$7,$8) RETURNING id"#,
    )
    .bind(notice)
    .bind(serde_json::json!({"c4d": payload}))
    .bind(qk_date)
    .bind(fk_subject)
    .bind(s)
    .bind(f)
    .bind(fn_)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    sqlx::query(
        r#"UPDATE isahl."zc_id_even-tar_damage" SET code = 'C4D-DMG-' || id WHERE id = $1"#,
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(id)
}

pub(crate) async fn append_bridge(
    pool: &PgPool,
    table: &'static str,
    code: &'static str,
    left: i64,
    right: i64,
    user_id: i64,
) -> Result<i64, AliothError> {
    let id: i64 = match table {
        "zc_id_operation_rr_event" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_operation_rr_event" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_operation_rr_task" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_operation_rr_task" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_plan_rr_event" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_plan_rr_event" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)?,
        "zc_id_plan_rr_task" => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_plan_rr_task" (code, ref_left, ref_right, created_by_id) VALUES ($1,$2,$3,$4) RETURNING id"#,
        )
        .bind(code)
        .bind(left)
        .bind(right)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)?,
        other => {
            return Err(AliothError::Internal(format!(
                "未注册的桥表 {other}（fail-closed）"
            )))
        }
    };
    Ok(id)
}

/// 情报来源桥（`zc_id_event_rr_prod-obj`）：left=产品，right=来源事件。
pub async fn add_intel_source(
    pool: &PgPool,
    product_id: i64,
    source_event_id: i64,
    user_id: i64,
) -> Result<i64, AliothError> {
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_event_rr_prod-obj" (code, ref_left, ref_right, created_by_id)
           VALUES ($1,$2,$3,$4) RETURNING id"#,
    )
    .bind(CODE_INTEL_SOURCE)
    .bind(product_id)
    .bind(source_event_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(id)
}

/// 取观测的完整语音载荷（含 base64；调用方负责 NGAC/RLS 前置）。
pub async fn fetch_voice_payload(
    pool: &PgPool,
    id: i64,
) -> Result<Option<serde_json::Value>, AliothError> {
    let voice: Option<Option<serde_json::Value>> = sqlx::query_scalar(
        r#"SELECT meta->'c4d'->'voice' FROM isahl."zc_id_oper-observe_prj"
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-OBS%'"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(match voice {
        Some(Some(value)) => Some(value),
        _ => None,
    })
}

/// 把转写文本并入 `meta.c4d.voice.transcript`（调用方负责 NGAC/RLS 前置）。
pub async fn save_voice_transcript(
    pool: &PgPool,
    id: i64,
    text: &str,
) -> Result<Option<serde_json::Value>, AliothError> {
    sqlx::query_scalar(
        r#"UPDATE isahl."zc_id_oper-observe_prj"
              SET meta = jsonb_set(
                    jsonb_set(meta, '{c4d,voice,transcript}', to_jsonb($2::text), true),
                    '{c4d,voice,transcriptAt}', to_jsonb(now()::text), true),
                  updated_at = NOW()
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-OBS%'
              AND meta->'c4d'->'voice' IS NOT NULL
          RETURNING CASE WHEN jsonb_typeof(meta->'c4d'->'voice') = 'object' THEN (meta->'c4d'->'voice') - 'base64' END"#,
    )
    .bind(id)
    .bind(text)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 通用只读取单行（受 ROW_FILTER 约束）。
pub(crate) async fn read_entity<E: AliothDbEntity>(
    pool: &PgPool,
    id: i64,
) -> Result<Option<E>, AliothError> {
    GenericRepository::<E>::new(pool.clone()).get(id).await
}

/// 想定当前指引 + 想定行 updated_at（不存在或非 C4D-SCN 分区 ⇒ None）。
pub async fn scenario_guidance(
    pool: &PgPool,
    id: i64,
) -> Result<Option<(Option<serde_json::Value>, chrono::DateTime<chrono::Utc>)>, AliothError> {
    sqlx::query_as(
        r#"SELECT exclude->'c4d'->'guidance', updated_at FROM isahl."zc_id_plan"
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-SCN%'"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 幂等写径的事务级 advisory lock 键（`actor × kind × clientRequestId` 稳定 FNV-1a 哈希）。
fn advisory_lock_key(actor_id: i64, kind: &str, key: &str) -> i64 {
    let material = format!("{kind}:{actor_id}:{key}");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in material.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash as i64
}

/// 事务级 advisory lock：同 `(actor, kind, clientRequestId)` 的并发写径串行化（事务结束释放）。
pub async fn lock_client_request(
    tx: &mut sqlx::PgConnection,
    actor_id: i64,
    kind: &str,
    key: &str,
) -> Result<(), AliothError> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(advisory_lock_key(actor_id, kind, key))
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// 同一操作者已用 `clientRequestId` 创建过的观测行 id（`meta.c4d.clientRequestId`）。
pub async fn observation_client_request_duplicate(
    tx: &mut sqlx::PgConnection,
    actor_id: i64,
    key: &str,
) -> Result<Option<i64>, AliothError> {
    sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_oper-observe_prj"
            WHERE created_by_id = $1 AND code LIKE 'C4D-OBS%' AND deleted_at IS NULL
              AND meta->'c4d'->>'clientRequestId' = $2
            ORDER BY id LIMIT 1"#,
    )
    .bind(actor_id)
    .bind(key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 同一操作者已用 `clientRequestId` 追加过的回执行（id + `timeline.c4d` 载荷）。
pub async fn mission_receipt_by_client_request(
    tx: &mut sqlx::PgConnection,
    actor_id: i64,
    key: &str,
) -> Result<Option<(i64, serde_json::Value)>, AliothError> {
    let row = sqlx::query(
        r#"SELECT id, timeline->'c4d' AS payload FROM isahl."zc_id_even-log"
            WHERE created_by_id = $1 AND code = 'C4D-RCPT' AND deleted_at IS NULL
              AND timeline->'c4d'->>'clientRequestId' = $2
            ORDER BY id LIMIT 1"#,
    )
    .bind(actor_id)
    .bind(key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    row.map(|row| {
        let id: i64 = row.try_get("id").map_err(AliothError::from_sqlx)?;
        let payload: Option<serde_json::Value> =
            row.try_get("payload").map_err(AliothError::from_sqlx)?;
        Ok((id, payload.unwrap_or(serde_json::Value::Null)))
    })
    .transpose()
}

/// 未删除的 C4D 想定是否存在。
pub async fn scenario_exists_alive(pool: &PgPool, id: i64) -> Result<bool, AliothError> {
    sqlx::query_scalar(
        r#"SELECT EXISTS (
             SELECT 1 FROM isahl."zc_id_plan"
              WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-SCN%'
           )"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// `missionId` 是否指向当前想定（`scenario_id`）内存活的 C4D 任务。
pub async fn c4d_mission_in_scenario(
    pool: &PgPool,
    id: i64,
    scenario_id: &str,
) -> Result<bool, AliothError> {
    sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_oper-action_prj"
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-MSN%'
              AND meta->'c4d'->>'scenarioId' = $2)"#,
    )
    .bind(id)
    .bind(scenario_id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 最新共享控制快照（`timeline.c4d`）；无 `C4D-CTRL` 行 ⇒ None。
pub async fn scenario_control_latest(
    pool: &PgPool,
) -> Result<Option<serde_json::Value>, AliothError> {
    let row: Option<Option<serde_json::Value>> = sqlx::query_scalar(
        r#"SELECT timeline->'c4d' FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-CTRL' AND deleted_at IS NULL
            ORDER BY created_at DESC, id DESC LIMIT 1"#,
    )
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(row.flatten())
}

/// 控制写径结果：追加成功（带行 id 与服务端快照）或并发基准不匹配。
pub enum ScenarioControlWrite {
    Created {
        id: i64,
        snapshot: serde_json::Value,
    },
    Conflict {
        current_updated_at: Option<String>,
    },
}

/// 事务内锁 + 基准比较 + append-only 追加一行 `C4D-CTRL` 控制快照。
pub async fn write_scenario_control(
    pool: &PgPool,
    active_scenario_id: &str,
    focus: Option<serde_json::Value>,
    base_updated_at: Option<&str>,
    user_id: i64,
) -> Result<ScenarioControlWrite, AliothError> {
    let mut tx = pool.begin().await.map_err(AliothError::from_sqlx)?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(advisory_lock_key(0, "scenario-control", "global"))
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    let current: Option<serde_json::Value> = sqlx::query_scalar(
        r#"SELECT timeline->'c4d' FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-CTRL' AND deleted_at IS NULL
            ORDER BY created_at DESC, id DESC LIMIT 1"#,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?
    .flatten();
    let current_updated_at = current
        .as_ref()
        .and_then(|value| value.get("updatedAt"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    if current_updated_at.as_deref() != base_updated_at {
        return Ok(ScenarioControlWrite::Conflict { current_updated_at });
    }
    let snapshot = serde_json::json!({
        "activeScenarioId": active_scenario_id, // id-json-ok: 值本身已是 &str
        "focus": focus,
        "updatedAt": chrono::Utc::now().to_rfc3339(),
        "updatedBy": format!("user:{user_id}"),
    });
    let dk = dk_tx(&mut tx).await?;
    let id = append_even_log_tx(
        &mut tx,
        dk,
        CODE_CONTROL,
        None,
        None,
        snapshot.clone(),
        user_id,
    )
    .await?;
    tx.commit().await.map_err(AliothError::from_sqlx)?;
    Ok(ScenarioControlWrite::Created { id, snapshot })
}

/// 整份覆盖想定当前指引（返回行 updated_at；想定不存在 ⇒ None）。
pub async fn update_scenario_guidance(
    pool: &PgPool,
    id: i64,
    guidance: &serde_json::Value,
    user_id: i64,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, AliothError> {
    sqlx::query_scalar(
        r#"UPDATE isahl."zc_id_plan"
              SET exclude = jsonb_set(COALESCE(exclude::jsonb, '{}'::jsonb), '{c4d,guidance}', $2::jsonb, true)::json,
                  updated_at = NOW(), updated_by_id = $3
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-SCN%'
            RETURNING updated_at"#,
    )
    .bind(id)
    .bind(guidance.clone())
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// `targetId` 必须指向一条存活的 C4D 目标。
pub async fn c4d_target_exists(pool: &PgPool, id: i64) -> Result<bool, AliothError> {
    sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_prod-made"
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-TGT%')"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// `targetId` 必须指向当前想定（`scenario_id`）内存活的 C4D 目标（同想定归属校验）。
pub async fn c4d_target_in_scenario(
    pool: &PgPool,
    id: i64,
    scenario_id: i64,
) -> Result<bool, AliothError> {
    sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_prod-made"
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-TGT%'
              AND timeline->'c4d'->>'scenarioId' = $2)"#,
    )
    .bind(id)
    .bind(scenario_id.to_string())
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 需求删除保护：任务（`requirementId`）与产品（`requirementIds`）的引用计数。
pub async fn intel_requirement_reference_counts(
    pool: &PgPool,
    id: i64,
) -> Result<(i64, i64), AliothError> {
    let key = id.to_string();
    let tasks: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_task-commission" WHERE deleted_at IS NULL AND timeline->'c4d'->>'requirementId' = $1"#,
    )
    .bind(&key)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let products: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_prod-conclusion" WHERE deleted_at IS NULL AND timeline->'c4d'->'requirementIds' @> jsonb_build_array($1::text)"#,
    )
    .bind(&key)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok((tasks, products))
}

#[derive(Debug, Default)]
pub struct RequirementLinks {
    pub task_ids: Vec<String>,
    pub product_ids: Vec<String>,
}

/// 需求的关联任务/产品 id（供详情读模型复用；不做状态判定）。
pub async fn requirement_links(pool: &PgPool, id: i64) -> Result<RequirementLinks, AliothError> {
    let key = id.to_string();
    let tasks: Vec<String> = sqlx::query_scalar(
        r#"SELECT t.id::text FROM isahl."zc_id_task-commission" t
            WHERE t.deleted_at IS NULL AND t.timeline->'c4d'->>'requirementId' = $1
            ORDER BY t.id"#,
    )
    .bind(&key)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let products: Vec<String> = sqlx::query_scalar(
        r#"SELECT id::text FROM isahl."zc_id_prod-conclusion"
            WHERE deleted_at IS NULL AND timeline->'c4d'->'requirementIds' @> jsonb_build_array($1::text)
            ORDER BY id"#,
    )
    .bind(&key)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(RequirementLinks {
        task_ids: tasks,
        product_ids: products,
    })
}

/// 事件行是否存在且属于 C4D 分区（来源校验）。
pub(crate) async fn scenario_event_exists(pool: &PgPool, id: i64) -> Result<bool, AliothError> {
    let exists: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_even-log" WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-EVT%')"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(exists)
}

/// 快照载荷的唯一载体 = `zc_id_even-log` 的 `C4D-SNPP` 行（`timeline->'c4d'`）。
/// `zc_id_stor-plc-url` 行只存元数据，`url` 指向载荷行 id（`c4d://snapshot-payload/<id>`），
/// `ak_attachment` 保持 `bigint[]` 文件引用语义（不塞 JSON）。
pub(crate) async fn snapshot_payload(
    pool: &PgPool,
    id: i64,
) -> Result<Option<(ScenarioSnapshot, serde_json::Value)>, AliothError> {
    let snap = read_entity::<ScenarioSnapshot>(pool, id).await?;
    let Some(snap) = snap else {
        return Ok(None);
    };
    let payload: Option<serde_json::Value> = sqlx::query_scalar(
        r#"SELECT timeline->'c4d' FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-SNPP' AND deleted_at IS NULL
              AND timeline->'c4d'->>'snapshotId' = $1
            ORDER BY id LIMIT 1"#,
    )
    .bind(id.to_string())
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(Some((snap, payload.unwrap_or(serde_json::Value::Null))))
}

/// 快照载荷行追加（返回载荷行 id）。
pub(crate) async fn append_snapshot_payload(
    pool: &PgPool,
    payload: serde_json::Value,
    user_id: i64,
) -> Result<i64, AliothError> {
    append_even_log(
        pool,
        CODE_SNAPSHOT_PAYLOAD,
        Some("snapshot-payload"),
        None,
        payload,
        user_id,
    )
    .await
}

// ── 读模型：typed list（scenarioId 过滤 + occurredAt 倒序 + RLS） ────────────

use common::sql_dispatch::{DynamicSql, SqlPart, StaticSql};
use sqlx::FromRow;

/// 复用 `SELECT_FIELDS` 的 typed list（同 RLS 语义：X-Visible-Ids）。
type Axes = (Option<String>, Option<String>, Option<String>);

#[allow(clippy::too_many_arguments)]
async fn list_by_scenario<E>(
    pool: &PgPool,
    scenario_expr: &'static str,
    occurred_expr: &'static str,
    scenario: Option<String>,
    search: Option<String>,
    axes: Axes,
    visible: Option<&[i64]>,
    page: i64,
    page_size: i64,
) -> Result<PaginatedResponse<E>, AliothError>
where
    E: AliothDbEntity + for<'r> FromRow<'r, sqlx::postgres::PgRow> + Send + Unpin,
{
    let rows_sql = DynamicSql::build(
        "SELECT {} FROM {} e WHERE e.deleted_at IS NULL AND {} AND ($1::text IS NULL OR {} = $1) AND ($2::text IS NULL OR e.notice ILIKE '%' || $2 || '%' OR e.code ILIKE '%' || $2 || '%') AND ($3::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_scene\" d WHERE d.id = e.dk_scene AND d.code = $3)) AND ($4::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_factor\" d WHERE d.id = e.dk_factor AND d.code = $4)) AND ($5::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_function\" d WHERE d.id = e.dk_function AND d.code = $5)) AND ($6::boolean OR e.id = ANY($7::bigint[])) ORDER BY CASE WHEN {} ~ '^[0-9]{4}-' THEN ({})::timestamptz END DESC NULLS LAST, e.created_at DESC, e.id DESC LIMIT $8 OFFSET $9",
        &[
            SqlPart::Static(StaticSql::new(E::SELECT_FIELDS)),
            SqlPart::Static(StaticSql::new(E::table_name())),
            SqlPart::Static(StaticSql::new(E::ROW_FILTER)),
            SqlPart::Static(StaticSql::new(scenario_expr)),
            SqlPart::Static(StaticSql::new(occurred_expr)),
            SqlPart::Static(StaticSql::new(occurred_expr)),
        ],
    );
    let rows_sql =
        rows_sql.map_err(|_| AliothError::Internal("typed list SQL build failed".into()))?;
    let count_sql = DynamicSql::build(
        "SELECT COUNT(*) FROM {} e WHERE e.deleted_at IS NULL AND {} AND ($1::text IS NULL OR {} = $1) AND ($2::text IS NULL OR e.notice ILIKE '%' || $2 || '%' OR e.code ILIKE '%' || $2 || '%') AND ($3::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_scene\" d WHERE d.id = e.dk_scene AND d.code = $3)) AND ($4::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_factor\" d WHERE d.id = e.dk_factor AND d.code = $4)) AND ($5::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_function\" d WHERE d.id = e.dk_function AND d.code = $5)) AND ($6::boolean OR e.id = ANY($7::bigint[]))",
        &[
            SqlPart::Static(StaticSql::new(E::table_name())),
            SqlPart::Static(StaticSql::new(E::ROW_FILTER)),
            SqlPart::Static(StaticSql::new(scenario_expr)),
        ],
    );
    let count_sql =
        count_sql.map_err(|_| AliothError::Internal("typed count SQL build failed".into()))?;

    let (scene, factor, function) = axes;
    let items: Vec<E> = sqlx::query_as(rows_sql.sql_safe())
        .bind(scenario.clone())
        .bind(search.clone())
        .bind(scene.clone())
        .bind(factor.clone())
        .bind(function.clone())
        .bind(visible.is_none())
        .bind(visible.map(|v| v.to_vec()))
        .bind(page_size)
        .bind((page - 1) * page_size)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    let total: i64 = sqlx::query_scalar(count_sql.sql_safe())
        .bind(scenario)
        .bind(search)
        .bind(scene)
        .bind(factor)
        .bind(function)
        .bind(visible.is_none())
        .bind(visible.map(|v| v.to_vec()))
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(PaginatedResponse::new(items, total, page, page_size))
}

pub async fn list_scenario_events(
    pool: &PgPool,
    scenario: Option<String>,
    search: Option<String>,
    axes: Axes,
    visible: Option<&[i64]>,
    page: i64,
    page_size: i64,
) -> Result<PaginatedResponse<ScenarioEvent>, AliothError> {
    list_by_scenario::<ScenarioEvent>(
        pool,
        "e.timeline->'c4d'->>'scenarioId'",
        "e.timeline->'c4d'->>'occurredAt'",
        scenario,
        search,
        axes,
        visible,
        page,
        page_size,
    )
    .await
}

pub async fn list_missions(
    pool: &PgPool,
    scenario: Option<String>,
    search: Option<String>,
    axes: Axes,
    visible: Option<&[i64]>,
    page: i64,
    page_size: i64,
) -> Result<PaginatedResponse<Mission>, AliothError> {
    list_by_scenario::<Mission>(
        pool,
        "e.meta->'c4d'->>'scenarioId'",
        "e.meta->'c4d'->>'occurredAt'",
        scenario,
        search,
        axes,
        visible,
        page,
        page_size,
    )
    .await
}

/// 侦察任务 typed list：`scenarioId` 过滤 + search + 轴过滤 + RLS + 分页（total 完整）。
pub async fn list_recon_tasks(
    pool: &PgPool,
    scenario: Option<String>,
    search: Option<String>,
    axes: Axes,
    visible: Option<&[i64]>,
    page: i64,
    page_size: i64,
) -> Result<PaginatedResponse<ReconTask>, AliothError> {
    list_by_scenario::<ReconTask>(
        pool,
        "e.timeline->'c4d'->>'scenarioId'",
        "e.timeline->'c4d'->>'periodStart'",
        scenario,
        search,
        axes,
        visible,
        page,
        page_size,
    )
    .await
}

/// 任务场所环境现象读投影：按 `meta.c4d.placeId` 批量取每个场所最新的天气/地形/地质灾害行。
///
/// 现象族含继承子表；直接查子表并对齐父行，避免父表全量扫描。
pub async fn mission_environments(
    pool: &PgPool,
    place_ids: &[i64],
) -> Result<HashMap<i64, MissionEnvironment>, AliothError> {
    if place_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query(
        r#"SELECT p.fk_place AS place_id, k.kind,
                  p.id, p.code, p.notice AS name, p.comments,
                  pl.code AS place_code, pl.notice AS place_name,
                  c.code AS category_code, c.notice AS category_name
             FROM (
                 SELECT 'weather'::text AS kind, w.id, w.ck_category
                   FROM isahl."zc_id_phen-weather" w
                 UNION ALL
                 SELECT 'terrain'::text, t.id, NULL::bigint
                   FROM isahl."zc_id_phen-terrain" t
                 UNION ALL
                 SELECT 'geohazard'::text, g.id, NULL::bigint
                   FROM isahl."zc_id_phen-geohazard" g
             ) k
             JOIN isahl.zc_id_phenomena p ON p.id = k.id
             JOIN isahl.zc_id_place pl ON pl.id = p.fk_place
             LEFT JOIN isahl."zc_id_cons-weather-cate" c ON c.id = k.ck_category
            WHERE p.fk_place = ANY($1) AND p.deleted_at IS NULL
            ORDER BY p.fk_place, k.kind, p.created_at DESC NULLS LAST, p.id DESC"#,
    )
    .bind(place_ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;

    let mut out: HashMap<i64, MissionEnvironment> = HashMap::new();
    for row in rows {
        let place_id: i64 = row.try_get("place_id")?;
        let kind: String = row.try_get("kind")?;
        let entry = out.entry(place_id).or_insert_with(|| MissionEnvironment {
            place: Some(EnvironmentPlace {
                id: place_id.to_string(),
                code: row
                    .try_get::<Option<String>, _>("place_code")
                    .ok()
                    .flatten(),
                name: row
                    .try_get::<Option<String>, _>("place_name")
                    .ok()
                    .flatten(),
            }),
            weather: None,
            terrain: None,
            geohazard: None,
        });
        let item = EnvironmentPhenomenon {
            id: row.try_get::<i64, _>("id")?.to_string(),
            code: row.try_get("code")?,
            name: row.try_get("name")?,
            category: row.try_get("category_code")?,
            category_name: row.try_get("category_name")?,
            comments: row.try_get("comments")?,
        };
        match kind.as_str() {
            "weather" if entry.weather.is_none() => entry.weather = Some(item),
            "terrain" if entry.terrain.is_none() => entry.terrain = Some(item),
            "geohazard" if entry.geohazard.is_none() => entry.geohazard = Some(item),
            _ => {}
        }
    }
    Ok(out)
}

pub async fn list_intel_requirements(
    pool: &PgPool,
    scenario: Option<String>,
    search: Option<String>,
    axes: Axes,
    visible: Option<&[i64]>,
    page: i64,
    page_size: i64,
) -> Result<PaginatedResponse<IntelRequirement>, AliothError> {
    list_by_scenario::<IntelRequirement>(
        pool,
        "e.timeline->'c4d'->>'scenarioId'",
        "e.created_at::text",
        scenario,
        search,
        axes,
        visible,
        page,
        page_size,
    )
    .await
}

pub async fn list_intel_products(
    pool: &PgPool,
    scenario: Option<String>,
    search: Option<String>,
    axes: Axes,
    visible: Option<&[i64]>,
    page: i64,
    page_size: i64,
) -> Result<PaginatedResponse<IntelProduct>, AliothError> {
    list_by_scenario::<IntelProduct>(
        pool,
        "e.timeline->'c4d'->>'scenarioId'",
        "e.timeline->'c4d'->>'occurredAt'",
        scenario,
        search,
        axes,
        visible,
        page,
        page_size,
    )
    .await
}

pub async fn list_exchanges(
    pool: &PgPool,
    scenario: Option<String>,
    search: Option<String>,
    axes: Axes,
    visible: Option<&[i64]>,
    page: i64,
    page_size: i64,
) -> Result<PaginatedResponse<ExchangeRecord>, AliothError> {
    list_by_scenario::<ExchangeRecord>(
        pool,
        "e.timeline->'c4d'->>'scenarioId'",
        "e.timeline->'c4d'->>'occurredAt'",
        scenario,
        search,
        axes,
        visible,
        page,
        page_size,
    )
    .await
}

/// Targets：额外支持 `status` 过滤（主状态桥族），默认 occurredAt 倒序。
#[allow(clippy::too_many_arguments)]
pub async fn list_targets(
    pool: &PgPool,
    scenario: Option<String>,
    status: Option<String>,
    search: Option<String>,
    axes: Axes,
    visible: Option<&[i64]>,
    page: i64,
    page_size: i64,
) -> Result<PaginatedResponse<Target>, AliothError> {
    let rows_sql = DynamicSql::build(
        "SELECT {} FROM {} e WHERE e.deleted_at IS NULL AND {} AND ($1::text IS NULL OR e.timeline->'c4d'->>'scenarioId' = $1) AND ($2::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_lifecycle_r_primary-status\" ps JOIN isahl.\"zc_id_stus-prod-made\" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = e.id AND ps.deleted_at IS NULL AND st.code = $2)) AND ($3::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_scene\" d WHERE d.id = e.dk_scene AND d.code = $3)) AND ($4::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_factor\" d WHERE d.id = e.dk_factor AND d.code = $4)) AND ($5::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_function\" d WHERE d.id = e.dk_function AND d.code = $5)) AND ($6::text IS NULL OR e.notice ILIKE '%' || $6 || '%' OR e.code ILIKE '%' || $6 || '%') AND ($7::boolean OR e.id = ANY($8::bigint[])) ORDER BY CASE WHEN e.timeline->'c4d'->>'occurredAt' ~ '^[0-9]{4}-' THEN (e.timeline->'c4d'->>'occurredAt')::timestamptz END DESC NULLS LAST, e.created_at DESC, e.id DESC LIMIT $9 OFFSET $10",
        &[
            SqlPart::Static(StaticSql::new(Target::SELECT_FIELDS)),
            SqlPart::Static(StaticSql::new(Target::table_name())),
            SqlPart::Static(StaticSql::new(Target::ROW_FILTER)),
        ],
    );
    let rows_sql =
        rows_sql.map_err(|_| AliothError::Internal("target list SQL build failed".into()))?;
    let count_sql = DynamicSql::build(
        "SELECT COUNT(*) FROM {} e WHERE e.deleted_at IS NULL AND {} AND ($1::text IS NULL OR e.timeline->'c4d'->>'scenarioId' = $1) AND ($2::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_lifecycle_r_primary-status\" ps JOIN isahl.\"zc_id_stus-prod-made\" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = e.id AND ps.deleted_at IS NULL AND st.code = $2)) AND ($3::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_scene\" d WHERE d.id = e.dk_scene AND d.code = $3)) AND ($4::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_factor\" d WHERE d.id = e.dk_factor AND d.code = $4)) AND ($5::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_function\" d WHERE d.id = e.dk_function AND d.code = $5)) AND ($6::text IS NULL OR e.notice ILIKE '%' || $6 || '%' OR e.code ILIKE '%' || $6 || '%') AND ($7::boolean OR e.id = ANY($8::bigint[]))",
        &[
            SqlPart::Static(StaticSql::new(Target::table_name())),
            SqlPart::Static(StaticSql::new(Target::ROW_FILTER)),
        ],
    );
    let count_sql =
        count_sql.map_err(|_| AliothError::Internal("target count SQL build failed".into()))?;

    let (scene, factor, function) = axes;
    let items: Vec<Target> = sqlx::query_as(rows_sql.sql_safe())
        .bind(scenario.clone())
        .bind(status.clone())
        .bind(scene.clone())
        .bind(factor.clone())
        .bind(function.clone())
        .bind(search.clone())
        .bind(visible.is_none())
        .bind(visible.map(|v| v.to_vec()))
        .bind(page_size)
        .bind((page - 1) * page_size)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    let total: i64 = sqlx::query_scalar(count_sql.sql_safe())
        .bind(scenario)
        .bind(status)
        .bind(scene)
        .bind(factor)
        .bind(function)
        .bind(search)
        .bind(visible.is_none())
        .bind(visible.map(|v| v.to_vec()))
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(PaginatedResponse::new(items, total, page, page_size))
}

// ── 情报来源摘要（单次读取，不由客户端 fan-out） ────────────────────────────

pub async fn intel_source_summaries(
    pool: &PgPool,
    product_id: i64,
) -> Result<serde_json::Value, AliothError> {
    let out: serde_json::Value = sqlx::query_scalar(
        r#"SELECT COALESCE(jsonb_agg(jsonb_build_object(
                 'id', ev.id::text,
                 'code', ev.code,
                 'kind', CASE WHEN ev.code LIKE 'C4D-RPT%' THEN 'recon-report' ELSE 'scenario-event' END,
                 'occurredAt', ev.timeline->'c4d'->>'occurredAt',
                 'eventType', ev.timeline->'c4d'->>'eventType',
                 'taskId', ev.timeline->'c4d'->>'taskId',
                 'observationId', ev.timeline->'c4d'->>'observationId',
                 'confidence', ev.timeline->'c4d'->'detail'->'confidence') ORDER BY ev.id), '[]'::jsonb)
             FROM isahl."zc_id_event_rr_prod-obj" s
             JOIN isahl."zc_id_even-log" ev ON ev.id = s.ref_right AND ev.deleted_at IS NULL
            WHERE s.ref_left = $1 AND s.deleted_at IS NULL AND s.code LIKE 'C4D-SRC%'"#,
    )
    .bind(product_id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(out)
}

/// C2 任务按 `intelProductId` 结构化配对（读 `meta.c4d`，不做叙事文本匹配）。
pub async fn intel_linked_missions(
    pool: &PgPool,
    product_id: i64,
) -> Result<serde_json::Value, AliothError> {
    let out: serde_json::Value = sqlx::query_scalar(
        r#"SELECT COALESCE(jsonb_agg(jsonb_build_object(
                 'id', m.id::text,
                 'code', m.code,
                 'name', m.notice,
                 'status', COALESCE((SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps JOIN isahl."zc_id_status" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = m.id AND ps.deleted_at IS NULL ORDER BY ps.id DESC LIMIT 1), m.meta->'c4d'->>'status')) ORDER BY m.id DESC), '[]'::jsonb)
             FROM isahl."zc_id_oper-action_prj" m
            WHERE m.deleted_at IS NULL
              AND m.code LIKE 'C4D-MSN%'
              AND m.meta->'c4d'->>'intelProductId' = $1"#,
    )
    .bind(product_id.to_string())
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(out)
}

/// K-5：任务最早观测回传时间（`observedAt`；无观测 ⇒ None）。
pub async fn mission_observed_at(
    pool: &PgPool,
    mission_id: i64,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, AliothError> {
    let at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        r#"SELECT MIN((meta->'c4d'->>'observedAt')::timestamptz)
             FROM isahl."zc_id_oper-observe_prj"
            WHERE deleted_at IS NULL
              AND code LIKE 'C4D-OBS%'
              AND meta->'c4d'->>'missionId' = $1"#,
    )
    .bind(mission_id.to_string())
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(at)
}

// ── 侦察 R→I 交接（回报写入后刷新任务读模型） ───────────────────────────────

pub async fn update_recon_handoff(
    pool: &PgPool,
    task_id: i64,
    report_id: i64,
    observation_id: Option<&str>,
    reported_at: Option<&str>,
) -> Result<(), AliothError> {
    let count: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_even-log" WHERE code LIKE 'C4D-RPT%' AND deleted_at IS NULL AND timeline->'c4d'->>'taskId' = $1"#,
    )
    .bind(task_id.to_string())
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let patch = serde_json::json!({
        "latestReportId": report_id.to_string(),
        "latestObservationId": observation_id, // id-json-ok
        "reportedAt": reported_at,
        "reportCount": count,
    });
    sqlx::query(
        r#"UPDATE isahl."zc_id_task-commission"
              SET timeline = jsonb_set(COALESCE(timeline, '{}'::jsonb), '{c4d}',
                                       COALESCE(timeline->'c4d', '{}'::jsonb) || $2::jsonb, true),
                  updated_at = NOW()
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-RCN%'"#,
    )
    .bind(task_id)
    .bind(patch)
    .execute(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// Observations typed list：`scenarioId` / `exchangeId` 服务端过滤 + observedAt 倒序 + RLS。
#[allow(clippy::too_many_arguments)]
/// 融合读面的上报人投影：observation id → created_by_id（未登录写入为空则缺席）。
pub async fn observation_reporters(
    pool: &PgPool,
    ids: &[i64],
) -> Result<std::collections::BTreeMap<i64, i64>, AliothError> {
    if ids.is_empty() {
        return Ok(std::collections::BTreeMap::new());
    }
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        r#"SELECT id, created_by_id FROM isahl."zc_id_oper-observe_prj"
            WHERE id = ANY($1) AND deleted_at IS NULL AND created_by_id IS NOT NULL"#,
    )
    .bind(ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(rows.into_iter().collect())
}

#[allow(clippy::too_many_arguments)]
pub async fn list_observations(
    pool: &PgPool,
    scenario: Option<String>,
    exchange_id: Option<String>,
    target_id: Option<String>,
    search: Option<String>,
    visible: Option<&[i64]>,
    page: i64,
    page_size: i64,
) -> Result<PaginatedResponse<Observation>, AliothError> {
    let rows_sql = DynamicSql::build(
        OBSERVATION_ROWS_SQL,
        &[
            SqlPart::Static(StaticSql::new(Observation::SELECT_FIELDS)),
            SqlPart::Static(StaticSql::new(Observation::table_name())),
            SqlPart::Static(StaticSql::new(Observation::ROW_FILTER)),
        ],
    );
    let rows_sql =
        rows_sql.map_err(|_| AliothError::Internal("observation list SQL build failed".into()))?;
    let count_sql = DynamicSql::build(
        OBSERVATION_COUNT_SQL,
        &[
            SqlPart::Static(StaticSql::new(Observation::table_name())),
            SqlPart::Static(StaticSql::new(Observation::ROW_FILTER)),
        ],
    );
    let count_sql = count_sql
        .map_err(|_| AliothError::Internal("observation count SQL build failed".into()))?;

    let items: Vec<Observation> = sqlx::query_as(rows_sql.sql_safe())
        .bind(scenario.clone())
        .bind(exchange_id.clone())
        .bind(search.clone())
        .bind(visible.is_none())
        .bind(visible.map(|v| v.to_vec()))
        .bind(target_id.clone())
        .bind(page_size)
        .bind((page - 1) * page_size)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    let total: i64 = sqlx::query_scalar(count_sql.sql_safe())
        .bind(scenario)
        .bind(exchange_id)
        .bind(search)
        .bind(visible.is_none())
        .bind(visible.map(|v| v.to_vec()))
        .bind(target_id)
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(PaginatedResponse::new(items, total, page, page_size))
}

// ── C4D 数据层：handlers 薄壳化（thin-shell-sql-in-layer）────────────────────
//
// handlers 只编排（校验/事件/响应），SQL 一律落在本层；以下函数与既有仓储共用
// C4D- code 分区与静态 SQL 写法。

/// 任务图形意图标注：整组替换 `meta.c4d.annotations`（动作端点单写径）。
///
/// 返回写入后的数组；任务不存在、已删除或不属于 C4D 分区时返回 `None`。
pub(crate) async fn update_mission_annotations(
    pool: &PgPool,
    mission_id: i64,
    annotations: &serde_json::Value,
    user_id: i64,
) -> Result<Option<serde_json::Value>, AliothError> {
    let row = sqlx::query(
        r#"UPDATE isahl."zc_id_oper-action_prj"
              SET meta = jsonb_set(COALESCE(meta, '{}'::jsonb), '{c4d,annotations}', $2::jsonb, true),
                  updated_by_id = $3
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-MSN%'
            RETURNING meta->'c4d'->'annotations' AS annotations"#,
    )
    .bind(mission_id)
    .bind(annotations.clone())
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    row.map(|row| {
        row.try_get::<Option<serde_json::Value>, _>("annotations")
            .map_err(AliothError::from_sqlx)
    })
    .transpose()
    .map(|value| value.flatten())
}

/// 某任务已登记的回执（按 id 升序）。
pub(crate) async fn mission_receipts(
    pool: &PgPool,
    mission_id: i64,
) -> Result<Vec<MissionReceiptRecord>, AliothError> {
    sqlx::query_as::<_, MissionReceiptRecord>(
        r#"SELECT e.id, e.code, e.timeline->'c4d'->>'receiptKind' AS receipt_kind,
                  e.timeline->'c4d'->>'missionId' AS mission_id, e.timeline->'c4d'->>'actorId' AS actor_id,
                  e.timeline->'c4d'->>'occurredAt' AS occurred_at, e.timeline->'c4d'->>'note' AS note, e.created_at
             FROM isahl."zc_id_even-log" e
             JOIN isahl."zc_id_operation_rr_event" b
               ON b.ref_right = e.id AND b.code = 'C4D-LNK' AND b.deleted_at IS NULL
            WHERE e.code = 'C4D-RCPT' AND e.deleted_at IS NULL AND b.ref_left = $1
            ORDER BY e.id"#,
    )
    .bind(mission_id)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 某侦察任务的报告列表。
pub(crate) async fn recon_reports(
    pool: &PgPool,
    task_id: i64,
) -> Result<Vec<ReconReportRecord>, AliothError> {
    sqlx::query_as(
        r#"SELECT e.id, e.code, e.notice AS name, e.timeline->'c4d'->>'taskId' AS task_id,
                  e.timeline->'c4d'->>'scenarioId' AS scenario_id, e.timeline->'c4d'->>'reportType' AS report_type,
                  e.timeline->'c4d'->>'observationId' AS observation_id, e.timeline->'c4d'->>'occurredAt' AS occurred_at,
                  e.created_at
             FROM isahl."zc_id_even-log" e
             JOIN isahl."zc_id_operation_rr_task" b
               ON b.ref_right = e.id AND b.code = 'C4D-LNK' AND b.deleted_at IS NULL
            WHERE e.code LIKE 'C4D-RPT%' AND e.deleted_at IS NULL AND b.ref_left = $1
            ORDER BY e.id"#,
    )
    .bind(task_id)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 关系/表是否存在（模型级载体可用性探针）。
pub(crate) async fn relation_exists(pool: &PgPool, qualified: &str) -> Result<bool, AliothError> {
    sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(qualified.to_string())
        .fetch_one(pool)
        .await
        .map_err(AliothError::from_sqlx)
}

/// `effectCost.unitId` 必须指向 `zc_id_unit` 的存活行（父表查询含继承叶）。
pub(crate) async fn unit_exists(pool: &PgPool, id: i64) -> Result<bool, AliothError> {
    sqlx::query_scalar(
        r#"SELECT EXISTS(
             SELECT 1 FROM isahl."zc_id_unit" WHERE id = $1 AND deleted_at IS NULL
           )"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 决策（评估）列表，可按交换过滤。
pub(crate) async fn assessments(
    pool: &PgPool,
    exchange: Option<String>,
) -> Result<Vec<AssessmentRecord>, AliothError> {
    let mut rows: Vec<AssessmentRecord> = sqlx::query_as(
        r#"SELECT id, code, notice AS name, timeline->'c4d'->>'scenarioId' AS scenario_id,
                  timeline->'c4d'->>'missionId' AS mission_id, timeline->'c4d'->>'exchangeId' AS exchange_id,
                  timeline->'c4d'->>'observationId' AS observation_id, timeline->'c4d'->>'conclusion' AS conclusion,
                  timeline->'c4d'->>'assessorId' AS assessor_id, timeline->'c4d'->>'occurredAt' AS occurred_at,
                  timeline->'c4d'->>'effectEvaluationId' AS effect_evaluation_id,
                  timeline->'c4d'->'effects' AS effects,
                  timeline->'c4d' AS payload, created_at
             FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-DEC' AND deleted_at IS NULL
              AND ($1::text IS NULL OR timeline->'c4d'->>'exchangeId' = $1)
            ORDER BY id DESC"#,
    )
    .bind(exchange)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;

    // 读径以 typed 叶为权威值：决策行 payload 仅兼容摘要，逐项回查 effect 叶。
    for row in rows.iter_mut() {
        let Some(serde_json::Value::Array(items)) = row.effects.as_mut() else {
            continue;
        };
        for item in items.iter_mut() {
            let effect = item.get("effect").and_then(|v| v.as_str());
            let id_text = item.get("id").and_then(|v| v.as_str());
            let (Some(effect), Some(id_text)) = (effect, id_text) else {
                continue;
            };
            let spec = effect_spec(effect);
            let id = id_text.parse::<i64>().ok();
            let (Some(spec), Some(id)) = (spec, id) else {
                item["resolved"] = serde_json::Value::Bool(false);
                continue;
            };
            match effect_repository::get_effect(pool, spec, id).await? {
                Some(leaf) => {
                    item["value"] =
                        serde_json::json!(leaf.mark.map(|value| value.normalize().to_string()));
                    item["unitId"] = serde_json::json!(leaf.sk_unit.map(|value| value.to_string()));
                    item["uncertainty"] = serde_json::json!(leaf
                        .uncertainty
                        .map(|value| value.normalize().to_string()));
                    item["startAt"] =
                        serde_json::json!(leaf.start_at.map(|value| value.to_rfc3339()));
                    item["endAt"] = serde_json::json!(leaf.end_at.map(|value| value.to_rfc3339()));
                    item["resolved"] = serde_json::Value::Bool(true);
                }
                None => {
                    item["resolved"] = serde_json::Value::Bool(false);
                }
            }
        }
    }
    Ok(rows)
}

/// 回环重校验结果列表，可按交换过滤。
pub(crate) async fn loop_evaluations(
    pool: &PgPool,
    exchange: Option<String>,
) -> Result<Vec<LoopEvaluationRecord>, AliothError> {
    sqlx::query_as(
        r#"SELECT id, code, timeline->'c4d'->>'scenarioId' AS scenario_id,
                  timeline->'c4d'->>'exchangeId' AS exchange_id, timeline->'c4d'->>'status' AS status,
                  timeline->'c4d' AS payload, created_at
             FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-LPE' AND deleted_at IS NULL
              AND ($1::text IS NULL OR timeline->'c4d'->>'exchangeId' = $1)
            ORDER BY id DESC"#,
    )
    .bind(exchange)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 快照计数（targets/events/missions/exceptions）。
pub(crate) async fn scenario_counts(
    pool: &PgPool,
    scenario_id: &str,
) -> Result<serde_json::Value, AliothError> {
    sqlx::query_scalar(
        r#"SELECT jsonb_build_object(
             'targets', (SELECT count(*) FROM isahl."zc_id_prod-made" WHERE deleted_at IS NULL AND code LIKE 'C4D-TGT%' AND timeline->'c4d'->>'scenarioId' = $1),
             'events', (SELECT count(*) FROM isahl."zc_id_even-log" WHERE deleted_at IS NULL AND code LIKE 'C4D-EVT%' AND timeline->'c4d'->>'scenarioId' = $1),
             'missions', (SELECT count(*) FROM isahl."zc_id_oper-action_prj" WHERE deleted_at IS NULL AND code LIKE 'C4D-MSN%' AND meta->'c4d'->>'scenarioId' = $1),
             'exceptions', (SELECT count(*) FROM isahl."zc_id_oper-action_prj" m WHERE m.deleted_at IS NULL AND m.code LIKE 'C4D-MSN%' AND m.meta->'c4d'->>'scenarioId' = $1 AND COALESCE((SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps JOIN isahl."zc_id_status" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = m.id AND ps.deleted_at IS NULL ORDER BY ps.id DESC LIMIT 1), m.meta->'c4d'->>'status') = 'scenario-exception'))"#,
    )
    .bind(scenario_id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 快照对象 id 清单（targets/events/missions/exceptions）。
pub(crate) async fn scenario_objects(
    pool: &PgPool,
    scenario_id: &str,
) -> Result<serde_json::Value, AliothError> {
    sqlx::query_scalar(
        r#"SELECT jsonb_build_object(
             'targets', (SELECT COALESCE(jsonb_agg(id::text ORDER BY id), '[]'::jsonb) FROM isahl."zc_id_prod-made" WHERE deleted_at IS NULL AND code LIKE 'C4D-TGT%' AND timeline->'c4d'->>'scenarioId' = $1),
             'events', (SELECT COALESCE(jsonb_agg(id::text ORDER BY id), '[]'::jsonb) FROM isahl."zc_id_even-log" WHERE deleted_at IS NULL AND code LIKE 'C4D-EVT%' AND timeline->'c4d'->>'scenarioId' = $1),
             'missions', (SELECT COALESCE(jsonb_agg(id::text ORDER BY id), '[]'::jsonb) FROM isahl."zc_id_oper-action_prj" WHERE deleted_at IS NULL AND code LIKE 'C4D-MSN%' AND meta->'c4d'->>'scenarioId' = $1),
             'exceptions', (SELECT COALESCE(jsonb_agg(m.id::text ORDER BY m.id), '[]'::jsonb) FROM isahl."zc_id_oper-action_prj" m WHERE m.deleted_at IS NULL AND m.code LIKE 'C4D-MSN%' AND m.meta->'c4d'->>'scenarioId' = $1 AND COALESCE((SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps JOIN isahl."zc_id_status" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = m.id AND ps.deleted_at IS NULL ORDER BY ps.id DESC LIMIT 1), m.meta->'c4d'->>'status') = 'scenario-exception'))"#,
    )
    .bind(scenario_id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 快照载荷行落定后回写 url 指针。
pub(crate) async fn set_snapshot_url(
    pool: &PgPool,
    snapshot_id: i64,
    url: &str,
) -> Result<(), AliothError> {
    sqlx::query(r#"UPDATE isahl."zc_id_stor-plc-url" SET url = $2 WHERE id = $1"#)
        .bind(snapshot_id)
        .bind(url)
        .execute(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// 某想定的快照列表（含载荷；JSONB 数组单值 ⇒ 解码为 `Value`，不是 `Vec<Value>`）。
pub(crate) async fn snapshots_for_scenario(
    pool: &PgPool,
    scenario_id: &str,
) -> Result<serde_json::Value, AliothError> {
    sqlx::query_scalar::<_, serde_json::Value>(
        r#"SELECT COALESCE(jsonb_agg(jsonb_build_object(
                 'id', s.id::text, 'code', s.code, 'name', s.notice, 'url', s.url,
                 'comments', s.comments, 'attachments', s.ak_attachment, 'createdAt', s.created_at,
                 'payloadId', p.id::text, 'payload', p.timeline->'c4d') ORDER BY s.id), '[]'::jsonb)
             FROM isahl."zc_id_stor-data" s
             JOIN isahl."zc_id_even-log" p
               ON p.code = 'C4D-SNPP' AND p.deleted_at IS NULL
              AND p.timeline->'c4d'->>'snapshotId' = s.id::text
            WHERE s.code LIKE 'C4D-SNP%' AND s.deleted_at IS NULL
              AND p.timeline->'c4d'->>'scenarioId' = $1"#,
    )
    .bind(scenario_id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 批量读取每个交换最近一次回环重校验载荷（无 N+1）。
pub(crate) async fn latest_loop_evaluations(
    pool: &PgPool,
    exchange_ids: &[String],
) -> Result<Vec<(String, serde_json::Value)>, AliothError> {
    sqlx::query_as(
        r#"SELECT DISTINCT ON (timeline->'c4d'->>'exchangeId')
                  timeline->'c4d'->>'exchangeId',
                  timeline->'c4d'
             FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-LPE' AND deleted_at IS NULL
              AND timeline->'c4d'->>'exchangeId' = ANY($1::text[])
            ORDER BY timeline->'c4d'->>'exchangeId', created_at DESC, id DESC"#,
    )
    .bind(exchange_ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 战损率定义（只读；`zc_id_rate-attrition` 的 `C4D-ATR%` 分区）。
///
/// rate 语义 = 定义本身；本服务不据此伪造每笔战损值。
pub(crate) async fn attrition_rates(pool: &PgPool) -> Result<Vec<AttritionRate>, AliothError> {
    sqlx::query_as::<_, AttritionRate>(
        r#"SELECT id, code, notice, trim_scale(multiply)::text AS multiply, trim_scale(division)::text AS division, precision_ AS precision, trim_scale(uncertainty)::text AS uncertainty, start_at, end_at
             FROM isahl."zc_id_rate-attrition"
            WHERE deleted_at IS NULL AND code LIKE 'C4D-ATR%'
            ORDER BY id"#,
    )
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 侦察回报行是否存在且属于 C4D 分区（情报来源校验）。
pub(crate) async fn recon_report_exists(pool: &PgPool, id: i64) -> Result<bool, AliothError> {
    sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_even-log" WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-RPT%')"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 侦察回报列表：`scenarioId` 过滤 + occurredAt 倒序。
pub async fn recon_reports_by_scenario(
    pool: &PgPool,
    scenario: Option<String>,
    search: Option<String>,
    page: i64,
    page_size: i64,
) -> Result<PaginatedResponse<ReconReportRecord>, AliothError> {
    let page = page.max(1);
    let items: Vec<ReconReportRecord> = sqlx::query_as(
        r#"SELECT id, code, notice AS name, timeline->'c4d'->>'taskId' AS task_id,
                  timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'reportType' AS report_type,
                  timeline->'c4d'->>'observationId' AS observation_id, timeline->'c4d'->>'occurredAt' AS occurred_at,
                  created_at
             FROM isahl."zc_id_even-log"
            WHERE code LIKE 'C4D-RPT%' AND deleted_at IS NULL
              AND ($1::text IS NULL OR timeline->'c4d'->>'scenarioId' = $1)
              AND ($2::text IS NULL OR notice ILIKE '%' || $2 || '%' OR code ILIKE '%' || $2 || '%')
            ORDER BY CASE WHEN timeline->'c4d'->>'occurredAt' ~ '^[0-9]{4}-'
                          THEN (timeline->'c4d'->>'occurredAt')::timestamptz END DESC NULLS LAST,
                     created_at DESC, id DESC
            LIMIT $3 OFFSET $4"#,
    )
    .bind(scenario.clone())
    .bind(search.clone())
    .bind(page_size)
    .bind((page - 1) * page_size)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let total: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_even-log"
            WHERE code LIKE 'C4D-RPT%' AND deleted_at IS NULL
              AND ($1::text IS NULL OR timeline->'c4d'->>'scenarioId' = $1)
              AND ($2::text IS NULL OR notice ILIKE '%' || $2 || '%' OR code ILIKE '%' || $2 || '%')"#,
    )
    .bind(scenario)
    .bind(search)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(PaginatedResponse::new(items, total, page, page_size))
}

/// Observations typed list 行查询模板：`$6` = targetId（text|null），`$7`/`$8` = 分页。
const OBSERVATION_ROWS_SQL: &str = "SELECT {} FROM {} e WHERE e.deleted_at IS NULL AND {} AND ($1::text IS NULL OR e.meta->'c4d'->>'scenarioId' = $1) AND ($2::text IS NULL OR e.meta->'c4d'->>'exchangeId' = $2) AND ($3::text IS NULL OR e.notice ILIKE '%' || $3 || '%' OR e.code ILIKE '%' || $3 || '%') AND ($4::boolean OR e.id = ANY($5::bigint[])) AND ($6::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_oper-observe_prj_rr_target\" bt WHERE bt.ref_left = e.id AND bt.deleted_at IS NULL AND bt.ref_right::text = $6) OR e.meta->'c4d'->>'targetId' = $6) ORDER BY CASE WHEN e.meta->'c4d'->>'observedAt' ~ '^[0-9]{4}-' THEN (e.meta->'c4d'->>'observedAt')::timestamptz END DESC NULLS LAST, e.created_at DESC, e.id DESC LIMIT $7 OFFSET $8";

/// Observations typed list 计数模板（谓词与行查询一致，`$6` = targetId）。
const OBSERVATION_COUNT_SQL: &str = "SELECT COUNT(*) FROM {} e WHERE e.deleted_at IS NULL AND {} AND ($1::text IS NULL OR e.meta->'c4d'->>'scenarioId' = $1) AND ($2::text IS NULL OR e.meta->'c4d'->>'exchangeId' = $2) AND ($3::text IS NULL OR e.notice ILIKE '%' || $3 || '%' OR e.code ILIKE '%' || $3 || '%') AND ($4::boolean OR e.id = ANY($5::bigint[])) AND ($6::text IS NULL OR EXISTS (SELECT 1 FROM isahl.\"zc_id_oper-observe_prj_rr_target\" bt WHERE bt.ref_left = e.id AND bt.deleted_at IS NULL AND bt.ref_right::text = $6) OR e.meta->'c4d'->>'targetId' = $6)";

/// even-log 行（事件/回报）所属想定；行不存在或不在 C4D 分区 ⇒ None。
pub(crate) async fn even_log_scenario(
    pool: &PgPool,
    id: i64,
) -> Result<Option<String>, AliothError> {
    let owner: Option<Option<String>> = sqlx::query_scalar(
        r#"SELECT timeline->'c4d'->>'scenarioId' FROM isahl."zc_id_even-log"
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-%'"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(owner.flatten())
}

// ── F10 服务端审计读径（`GET /scenarios/{id}/audit` 聚合读径的取数面）─────────────
//
// 六源统一由服务端查询与裁剪（前端不再以 SSE 帧拼接冒充审计权威）。授权语义
// 与既有 SSE stream 等义：入口 `resolve_visible_ids("scenario_events","read")`
// fail-closed 门 + 请求想定过滤；observation / scenario-event / label 另按
// Gateway PEP 注入的 `X-Visible-Ids` 行级裁剪（谓词与既有 list_* 同形态）。

/// 审计聚合每源窗口缺省与上限（聚合读径非实体分页列表，诚实披露每源截断）。
pub const AUDIT_PER_SOURCE_DEFAULT: i64 = 200;
pub const AUDIT_PER_SOURCE_MAX: i64 = 500;

/// 审计 label 映射行：`(行 id, code, 人可读名)`。
pub type AuditLabelRow = (i64, Option<String>, Option<String>);

/// 领域事件流持久行倒序窗口：C4D-DEV 按想定过滤（列形态同 `events::EVENTS_AFTER_SQL`，排序相反）。
pub(crate) async fn audit_stream_events(
    pool: &PgPool,
    scenario: &str,
    limit: i64,
) -> Result<Vec<DomainEventRecord>, AliothError> {
    sqlx::query_as::<_, DomainEventRecord>(
        r#"SELECT id, notice AS event_type, timeline->'c4d'->>'entityId' AS entity_id,
                  timeline->'c4d'->>'actorId' AS actor_id, timeline->'c4d'->>'scenarioId' AS scenario_id,
                  timeline->'c4d'->>'occurredAt' AS occurred_at, timeline->'c4d'->>'action' AS action,
                  timeline->'c4d' AS payload, created_at
             FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-DEV' AND deleted_at IS NULL AND timeline->'c4d'->>'scenarioId' = $1
            ORDER BY id DESC
            LIMIT $2"#,
    )
    .bind(scenario)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 想定任务回执倒序窗口：C4D-RCPT 按载荷 scenarioId 直查（写径已落 scenarioId，
/// 见 `create_receipt_with_status`；不经桥逐任务 fan-out）。
pub(crate) async fn audit_mission_receipts(
    pool: &PgPool,
    scenario: &str,
    limit: i64,
) -> Result<Vec<MissionReceiptRecord>, AliothError> {
    sqlx::query_as::<_, MissionReceiptRecord>(
        r#"SELECT id, code, timeline->'c4d'->>'receiptKind' AS receipt_kind,
                  timeline->'c4d'->>'missionId' AS mission_id, timeline->'c4d'->>'actorId' AS actor_id,
                  timeline->'c4d'->>'occurredAt' AS occurred_at, timeline->'c4d'->>'note' AS note, created_at
             FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-RCPT' AND deleted_at IS NULL AND timeline->'c4d'->>'scenarioId' = $1
            ORDER BY id DESC
            LIMIT $2"#,
    )
    .bind(scenario)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 想定任务 label 映射（C4D-MSN；scenario 列与 visible 谓词同 `list_missions`）。
pub(crate) async fn audit_mission_labels(
    pool: &PgPool,
    scenario: &str,
    visible: Option<&[i64]>,
) -> Result<Vec<AuditLabelRow>, AliothError> {
    sqlx::query_as::<_, AuditLabelRow>(
        r#"SELECT e.id, e.code, e.notice
             FROM isahl."zc_id_oper-action_prj" e
            WHERE e.deleted_at IS NULL AND e.code LIKE 'C4D-MSN%'
              AND e.meta->'c4d'->>'scenarioId' = $1
              AND ($2::boolean OR e.id = ANY($3::bigint[]))"#,
    )
    .bind(scenario)
    .bind(visible.is_none())
    .bind(visible.map(|v| v.to_vec()))
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 想定目标 label 映射（C4D-TGT；scenario 列与 visible 谓词同 `list_targets`）。
pub(crate) async fn audit_target_labels(
    pool: &PgPool,
    scenario: &str,
    visible: Option<&[i64]>,
) -> Result<Vec<AuditLabelRow>, AliothError> {
    sqlx::query_as::<_, AuditLabelRow>(
        r#"SELECT e.id, e.code, e.notice
             FROM isahl."zc_id_prod-material-made" e
            WHERE e.deleted_at IS NULL AND e.code LIKE 'C4D-TGT%'
              AND e.timeline->'c4d'->>'scenarioId' = $1
              AND ($2::boolean OR e.id = ANY($3::bigint[]))"#,
    )
    .bind(scenario)
    .bind(visible.is_none())
    .bind(visible.map(|v| v.to_vec()))
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)
}
