//! exchange-archive 集成测试支撑：run 级唯一夹具、隔离执行、注册路由调用与 NGAC 夹具。
//!
//! 纪律（Global Constraints）：`#[tokio::test]` + `actix_web::test` + `connect_test_db`；
//! 数据 run 级唯一、只清本 run、成功/失败均清理且失败报红；禁止 TRUNCATE / `#[sqlx::test]`。
#![allow(dead_code)] // 各测试文件按需取用子集

use actix_web::dev::Service as _;
use actix_web::{test, web, App, HttpMessage};
use common::context::RequestContext;
use common::ngac_grants::{ensure_resource_oa, ResourceOaSpec};
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::future::Future;
use std::sync::atomic::{AtomicI64, Ordering};

pub const SEGMENT: i64 = 20_000;
static SEQ: AtomicI64 = AtomicI64::new(0);

pub fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    9_000_000_000_000_000_000 + micros * 100_000 + seq * SEGMENT
}

pub async fn run_isolated<F, Fut>(body: F)
where
    F: FnOnce(PgPool, i64) -> Fut + 'static,
    Fut: Future<Output = ()> + 'static,
{
    let pool = connect_test_db().await;
    let base = run_base();
    let body_pool = pool.clone();
    let local = tokio::task::LocalSet::new();
    let outcome = local
        .run_until(async move {
            tokio::task::spawn_local(async move { body(body_pool, base).await }).await
        })
        .await;
    purge_run(&pool, base).await;
    pool.close().await;
    if let Err(err) = outcome {
        if err.is_panic() {
            std::panic::resume_unwind(err.into_panic());
        }
    }
}

async fn purge_run(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for (sql, bounded) in [
        (
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left >= $1 AND ref_left < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_even-log" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_stor-plc-repository" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_stor-ctn-fold" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_prohibition WHERE o_name LIKE 'm38-arc-proh-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'm38-arc-admin-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE fk_resource >= $1 AND fk_resource < $2"#,
            true,
        ),
        (
            r#"DROP TRIGGER IF EXISTS m38_fail_snapshot ON isahl."zc_id_even-log""#,
            false,
        ),
        (
            r#"DROP FUNCTION IF EXISTS isahl.m38_fail_snapshot()"#,
            false,
        ),
        (
            r#"DROP TRIGGER IF EXISTS m38_fail_snapshot_echo ON isahl."zc_id_even-log""#,
            false,
        ),
        (
            r#"DROP FUNCTION IF EXISTS isahl.m38_fail_snapshot_echo()"#,
            false,
        ),
        (
            r#"DROP TRIGGER IF EXISTS m38_fail_restore_run ON isahl."zc_id_even-log""#,
            false,
        ),
        (
            r#"DROP FUNCTION IF EXISTS isahl.m38_fail_restore_run()"#,
            false,
        ),
    ] {
        let mut step = ::common::testing::CleanupStep::new(sql);
        if bounded {
            step = step.id(base).id(hi);
        }
        ::common::testing::cleanup_steps(pool, &[step])
            .await
            .expect("清理本 run 夹具 MUST 成功（失败即红，不得静默残留）");
    }
    // 写径夹具（POST 创建的批次行）：行 id 来自 gen_next_zuid，不在 run id 段内，
    // 按 run 唯一编码前缀清理（行级 OA 先于业务行）。
    let write_prefix = batch_write_prefix(base);
    ::common::testing::cleanup_steps(
        pool,
        &[
            ::common::testing::CleanupStep::new(
                r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE resource_type = 'archive_batches' AND fk_resource IN (SELECT id FROM isahl."zc_id_stor-ctn-fold" WHERE code LIKE $1 || '%')"#,
            )
            .key(&write_prefix),
            ::common::testing::CleanupStep::new(
                r#"DELETE FROM isahl."zc_id_stor-ctn-fold" WHERE code LIKE $1 || '%'"#,
            )
            .key(&write_prefix),
        ],
    )
    .await
    .expect("清理本 run 写径夹具 MUST 成功（失败即红，不得静默残留）");
}

/// 写径用例创建的批次行编码前缀（run 级唯一；`purge_run` 按此清理）。
pub fn batch_write_prefix(base: i64) -> String {
    format!("M38-ARC-W-{base}-")
}

pub fn ctx_for(user_id: i64, standalone: bool) -> RequestContext {
    let mut ctx = RequestContext::with_username(user_id, "m38-arc@test.local", "m38-arc");
    ctx.ngac_standalone = standalone;
    ctx
}

/// 既有主体（`isahl_auth.auth_users` 首行）作为执行者：行级 OA 的 `created_by_id` 有外键，
/// 生产请求恒为真实主体，故正向/成功路径夹具 MUST 使用既有主体 id。
pub async fn principal(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT id FROM isahl_auth.auth_users ORDER BY id LIMIT 1")
        .fetch_one(pool)
        .await
        .expect("NGAC 主体表 MUST 有既有用户（正向夹具不得 skip）")
}

/// 既有主体 + 指定交付形态的请求上下文。
pub async fn ctx_real(pool: &PgPool, standalone: bool) -> RequestContext {
    ctx_for(principal(pool).await, standalone)
}

pub async fn post_json(pool: &PgPool, ctx: RequestContext, uri: &str) -> (u16, Value) {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_archive::register_service_routes),
    )
    .await;
    let resp = test::call_service(&app, test::TestRequest::post().uri(uri).to_request()).await;
    let status = resp.status().as_u16();
    let bytes = test::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// 真实注册路由调用（`GET`，只读列表）：返回 JSON 体（列表/错误信封由断言解释）。
pub async fn get_json(pool: &PgPool, uri: &str) -> Value {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .configure(alioth_service_exchange_archive::register_service_routes),
    )
    .await;
    let bytes =
        test::call_and_read_body(&app, test::TestRequest::get().uri(uri).to_request()).await;
    serde_json::from_slice(&bytes).expect("GET 路由 MUST 返回 JSON")
}

/// 真实注册路由调用（带请求上下文，可选 JSON 请求体；写径用）：返回 (状态码, JSON 体)。
pub async fn call_json(
    pool: &PgPool,
    ctx: RequestContext,
    method: actix_web::http::Method,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_archive::register_service_routes),
    )
    .await;
    let mut request = test::TestRequest::default().method(method).uri(uri);
    if let Some(body) = body {
        request = request.set_json(body);
    }
    let resp = test::call_service(&app, request.to_request()).await;
    let status = resp.status().as_u16();
    let bytes = test::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub async fn admin_ua_id(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        r#"SELECT id FROM isahl_auth.ngac_user_attribute
            WHERE o_name = 'admin' AND deleted_at IS NULL ORDER BY id LIMIT 1"#,
    )
    .fetch_one(pool)
    .await
    .expect("NGAC 种子 MUST 提供 admin UA（正向夹具不得 skip）")
}

pub async fn attach_admin(pool: &PgPool, _run_user: i64) -> i64 {
    let user: i64 = sqlx::query_scalar("SELECT id FROM isahl_auth.auth_users ORDER BY id LIMIT 1")
        .fetch_one(pool)
        .await
        .expect("NGAC 主体表 MUST 有既有用户（正向夹具不得 skip）");
    let ua = admin_ua_id(pool).await;
    // 幂等：种子可能已把首个用户挂到 admin UA（唯一键 fk_user + fk_user_attribute），
    // 已挂接则不重复插入，否则稳定撞唯一约束。
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, $3, NOW(), 1
           WHERE NOT EXISTS (
               SELECT 1 FROM isahl_auth.ngac_user_rr_attribute
               WHERE fk_user = $2 AND fk_user_attribute = $3)"#,
    )
    .bind(format!("m38-arc-admin-{user}"))
    .bind(user)
    .bind(ua)
    .execute(pool)
    .await
    .expect("挂接 admin UA（evaluator 遍历后兜底的正向前提）");
    user
}

pub async fn prohibit(pool: &PgPool, resource_type: &str, resource_id: i64, rights: &[&str]) {
    let oa = ensure_resource_oa(
        pool,
        &ResourceOaSpec {
            o_name: format!("m38-arc-{resource_type}-{resource_id}"),
            resource_type,
            resource_id,
            resource_identifier: Some(resource_type),
            created_by: Some(1),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("注册目标行 OA")
    .expect("行 OA 注册 MUST 返回 id");
    let ua = admin_ua_id(pool).await;
    let right_names: Vec<String> = rights.iter().map(|r| (*r).to_string()).collect();
    let right_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_access_right WHERE o_name = ANY($1) ORDER BY id",
    )
    .bind(&right_names)
    .fetch_all(pool)
    .await
    .expect("解析权利 id（NGAC 种子）");
    assert_eq!(
        right_ids.len(),
        rights.len(),
        "权利集 MUST 全部存在（正向夹具不得 skip）"
    );
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_prohibition
               (id, o_name, fk_user_attribute, fk_object_attribute, ak_access_rights, is_active,
                created_at, updated_at, created_by_id)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, TRUE, NOW(), NOW(), 1)"#,
    )
    .bind(format!("m38-arc-proh-{resource_type}-{resource_id}"))
    .bind(ua)
    .bind(oa)
    .bind(&right_ids)
    .execute(pool)
    .await
    .expect("插入显式 prohibition");
}

pub async fn bridge_rows(pool: &PgPool, entity_id: i64) -> i64 {
    sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1"#,
    )
    .bind(entity_id)
    .fetch_one(pool)
    .await
    .expect("回查主状态桥")
}

/// vault 夹具：`url` = 源指针（`zc_id_even-log|fk_subject|<subject>`）。
pub async fn insert_vault(pool: &PgPool, id: i64, subject: i64, comments: Option<&str>) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stor-plc-repository"
               (id, code, notice, url, comments, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'CDA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FH' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-ARC-VAULT-{id}"))
    .bind(format!("M38 归档库 {id}"))
    .bind(format!("zc_id_even-log|fk_subject|{subject}"))
    .bind(comments)
    .execute(pool)
    .await
    .expect("插入 ArchiveVault 夹具");
}

/// 源事件行夹具（`fk_subject` 指到给定主体）。
pub async fn insert_source_event(pool: &PgPool, id: i64, subject: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, timeline, fk_subject, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-ARC-EVENT-{id}"))
    .bind(format!("M38 源事件 {id}"))
    .bind(json!([{
        "at": "2026-03-06T10:05:00+08:00",
        "step": 1,
        "label": format!("源事件 {id}"),
    }]))
    .bind(subject)
    .execute(pool)
    .await
    .expect("插入源事件夹具");
}

pub async fn vault_state(pool: &PgPool, id: i64) -> (Option<String>, Option<i64>, String) {
    sqlx::query_as::<_, (Option<String>, Option<i64>, String)>(
        r#"SELECT comments, qk_capacity, updated_at::text FROM isahl."zc_id_stor-plc-repository" WHERE id = $1"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("回查 vault 状态")
}

pub async fn snapshot_rows(pool: &PgPool, vault_id: i64) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        r#"SELECT timeline FROM isahl."zc_id_even-log"
            WHERE fk_place = $1 AND timeline ->> 'kind' = 'archive-snapshot'
            ORDER BY id"#,
    )
    .bind(vault_id)
    .fetch_all(pool)
    .await
    .expect("回查快照行")
}

pub async fn restore_runs(pool: &PgPool, vault_id: i64) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        r#"SELECT timeline FROM isahl."zc_id_even-log"
            WHERE fk_place = $1 AND timeline ->> 'kind' = 'restore-summary'
            ORDER BY id"#,
    )
    .bind(vault_id)
    .fetch_all(pool)
    .await
    .expect("回查回放行")
}

pub async fn oa_exists(pool: &PgPool, resource_type: &str, resource_id: i64) -> bool {
    sqlx::query_scalar::<_, bool>(
        r#"SELECT EXISTS(SELECT 1 FROM isahl_auth.ngac_object_attribute
                          WHERE resource_type = $1 AND fk_resource = $2 AND deleted_at IS NULL)"#,
    )
    .bind(resource_type)
    .bind(resource_id)
    .fetch_one(pool)
    .await
    .expect("回查行级 OA")
}

pub async fn count_rows(pool: &PgPool, sql: &'static str, id: i64) -> i64 {
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("计数夹具行")
}

/// 归档批次夹具（叶 `zc_id_stor-ctn-fold`，坐标 JA/GFA/↓_KA；`url` 可携带凭据 canary，
/// 只读列表不得发布）。
pub async fn insert_batch(pool: &PgPool, id: i64, url: &str, capacity: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stor-ctn-fold"
               (id, code, notice, url, qk_capacity, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'GFA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_KA' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-ARC-BATCH-{id}"))
    .bind(format!("M38 归档批次 {id}"))
    .bind(url)
    .bind(capacity)
    .execute(pool)
    .await
    .expect("插入 ArchiveBatch 夹具");
}

/// 库房夹具（任意 `url` 与容量事实）：用于指针合法性/可还原性门控与凭据 canary。
pub async fn insert_vault_url(pool: &PgPool, id: i64, url: &str, capacity: Option<i64>) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stor-plc-repository"
               (id, code, notice, url, qk_capacity, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'CDA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FH' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-ARC-VAULT-{id}"))
    .bind(format!("M38 归档库 {id}"))
    .bind(url)
    .bind(capacity)
    .execute(pool)
    .await
    .expect("插入 ArchiveVault 夹具（任意 url）");
}

/// RestoreRun 夹具：`timeline` 原义（含 `kind` 分类与敏感 payload）、`fk_place` = 库房。
pub async fn insert_restore_run(pool: &PgPool, id: i64, vault_id: i64, timeline: Value) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, qk_date, timeline, fk_place, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, $6, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EX' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-ARC-RUN-{id}"))
    .bind(format!("M38 回放记录 {id}"))
    .bind(id + 300_000)
    .bind(timeline)
    .bind(vault_id)
    .execute(pool)
    .await
    .expect("插入 RestoreRun 夹具");
}

/// 源事件夹具（自定义 `timeline` 载荷；归档快照会原义搬迁该载荷）。
pub async fn insert_source_event_payload(pool: &PgPool, id: i64, subject: i64, timeline: Value) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, timeline, fk_subject, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-ARC-EVENT-{id}"))
    .bind(format!("M38 源事件 {id}"))
    .bind(timeline)
    .bind(subject)
    .execute(pool)
    .await
    .expect("插入源事件夹具（自定义 payload）");
}

/// 注入晚失败（快照阶段）：`kind='archive-snapshot'` 的插入 raise。
pub async fn install_snapshot_failure(pool: &PgPool) {
    sqlx::query(
        r#"CREATE OR REPLACE FUNCTION isahl.m38_fail_snapshot() RETURNS trigger LANGUAGE plpgsql AS $f$
           BEGIN
             IF NEW.timeline ->> 'kind' = 'archive-snapshot' THEN
               RAISE EXCEPTION 'm38 注入晚失败：快照写入被拒';
             END IF;
             RETURN NEW;
           END $f$"#,
    )
    .execute(pool)
    .await
    .expect("安装快照失败触发器函数");
    sqlx::query(
        r#"CREATE TRIGGER m38_fail_snapshot BEFORE INSERT ON isahl."zc_id_even-log"
           FOR EACH ROW EXECUTE FUNCTION isahl.m38_fail_snapshot()"#,
    )
    .execute(pool)
    .await
    .expect("安装快照失败触发器");
}

/// 注入晚失败并在数据库错误文本中**回显快照载荷**（模拟真实约束/SQL 错误携带敏感值）。
///
/// 动作反馈 MUST 只发布有界脱敏文本：载荷中的 canary 不得出现在 HTTP 错误体。
pub async fn install_snapshot_failure_echoing_payload(pool: &PgPool) {
    sqlx::query(
        r#"CREATE OR REPLACE FUNCTION isahl.m38_fail_snapshot_echo() RETURNS trigger LANGUAGE plpgsql AS $f$
           BEGIN
             IF NEW.timeline ->> 'kind' = 'archive-snapshot' THEN
               RAISE EXCEPTION 'm38 注入晚失败：快照写入被拒（payload=%）', NEW.timeline::text;
             END IF;
             RETURN NEW;
           END $f$"#,
    )
    .execute(pool)
    .await
    .expect("安装回显载荷的快照失败触发器函数");
    sqlx::query(
        r#"CREATE TRIGGER m38_fail_snapshot_echo BEFORE INSERT ON isahl."zc_id_even-log"
           FOR EACH ROW EXECUTE FUNCTION isahl.m38_fail_snapshot_echo()"#,
    )
    .execute(pool)
    .await
    .expect("安装回显载荷的快照失败触发器");
}

/// 注入晚失败（回放摘要阶段）：`kind='restore-summary'` 的插入 raise（源行插入已发生）。
pub async fn install_restore_run_failure(pool: &PgPool) {
    sqlx::query(
        r#"CREATE OR REPLACE FUNCTION isahl.m38_fail_restore_run() RETURNS trigger LANGUAGE plpgsql AS $f$
           BEGIN
             IF NEW.timeline ->> 'kind' = 'restore-summary' THEN
               RAISE EXCEPTION 'm38 注入晚失败：RestoreRun 写入被拒';
             END IF;
             RETURN NEW;
           END $f$"#,
    )
    .execute(pool)
    .await
    .expect("安装回放失败触发器函数");
    sqlx::query(
        r#"CREATE TRIGGER m38_fail_restore_run BEFORE INSERT ON isahl."zc_id_even-log"
           FOR EACH ROW EXECUTE FUNCTION isahl.m38_fail_restore_run()"#,
    )
    .execute(pool)
    .await
    .expect("安装回放失败触发器");
}
