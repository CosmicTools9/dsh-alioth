//! exchange-ingest 集成测试支撑：run 级唯一夹具、隔离执行、注册路由调用与 NGAC 夹具。
//!
//! 纪律（Global Constraints）：`#[tokio::test]` + `actix_web::test` + `connect_test_db`；
//! 数据 run 级唯一、只清本 run、成功/失败均清理且失败报红；禁止 TRUNCATE / `#[sqlx::test]`。
#![allow(dead_code)] // 各测试文件按需取用子集

use actix_web::dev::Service as _;
use actix_web::{test, web, App, HttpMessage};
use common::context::RequestContext;
use common::ngac_grants::{ensure_resource_oa, ResourceOaSpec};
use common::testing::connect_test_db;
use serde_json::Value;
use sqlx::PgPool;
use std::future::Future;
use std::sync::atomic::{AtomicI64, Ordering};

pub const SEGMENT: i64 = 20_000;
static SEQ: AtomicI64 = AtomicI64::new(0);
/// 同进程串行闸（全局 trigger 安装/清理跨测试互踩；runner 串行口径一致）。
static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

pub fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    9_000_000_000_000_000_000 + micros * 100_000 + seq * SEGMENT
}

/// 连接测试库 → 跑用例 → **无论成败**清理本 run → 重抛 panic（失败报红且不残留夹具）。
pub async fn run_isolated<F, Fut>(body: F)
where
    F: FnOnce(PgPool, i64) -> Fut + 'static,
    Fut: Future<Output = ()> + 'static,
{
    let pool = connect_test_db().await;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
        .await
        .expect("ext_cta_extract schema 自愈");
    let base = run_base();
    let _serial = SERIAL.lock().await;
    purge_run(&pool, base).await;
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
            r#"DELETE FROM ext_cta_extract.file_load WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_even-log" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_oper-action_prj" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_form-mapping" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            // file 装载夹具：锚点 run（发现运行）与连接端点（settings.roots 来源）
            r#"DELETE FROM isahl."zc_id_oper-observe_prj" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_prot-openapi_config" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_prohibition WHERE o_name LIKE 'm38-ing-proh-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'm38-ing-admin-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE fk_resource >= $1 AND fk_resource < $2"#,
            true,
        ),
        (
            r#"DROP TRIGGER IF EXISTS m38_fail_job_meta ON isahl."zc_id_oper-action_prj""#,
            false,
        ),
        (
            r#"DROP FUNCTION IF EXISTS isahl.m38_fail_job_meta()"#,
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
    // 写径夹具（POST 创建的任务 / 规则行）：行 id 来自 gen_next_zuid，不在 run id 段内，
    // 按 run 唯一编码前缀清理（行级 OA 先于业务行）。
    let write_prefix = write_code_prefix(base);
    ::common::testing::cleanup_steps(
        pool,
        &[
            ::common::testing::CleanupStep::new(
                r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE resource_type = 'ingest_jobs' AND fk_resource IN (SELECT id FROM isahl."zc_id_oper-action_prj" WHERE code LIKE $1 || '%')"#,
            )
            .key(&write_prefix),
            ::common::testing::CleanupStep::new(
                r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE fk_resource IN (SELECT id FROM isahl."zc_id_form-mapping" WHERE code LIKE $1 || '%')"#,
            )
            .key(&write_prefix),
            ::common::testing::CleanupStep::new(
                r#"DELETE FROM isahl."zc_id_form-mapping" WHERE code LIKE $1 || '%'"#,
            )
            .key(&write_prefix),
            ::common::testing::CleanupStep::new(
                r#"DELETE FROM isahl."zc_id_oper-action_prj" WHERE code LIKE $1 || '%'"#,
            )
            .key(&write_prefix),
        ],
    )
    .await
    .expect("清理本 run 写径夹具 MUST 成功（失败即红，不得静默残留）");
}

/// 写径用例创建的任务 / 规则行编码前缀（run 级唯一；`purge_run` 按此清理）。
pub fn write_code_prefix(base: i64) -> String {
    format!("M38-ING-W-{base}-")
}

pub fn ctx_for(user_id: i64, standalone: bool) -> RequestContext {
    let mut ctx = RequestContext::with_username(user_id, "m38-ing@test.local", "m38-ing");
    ctx.ngac_standalone = standalone;
    ctx
}

/// 既有主体（`isahl_auth.auth_users` 首行）+ 指定交付形态的请求上下文。
pub async fn ctx_real(pool: &PgPool, standalone: bool) -> RequestContext {
    let user: i64 = sqlx::query_scalar("SELECT id FROM isahl_auth.auth_users ORDER BY id LIMIT 1")
        .fetch_one(pool)
        .await
        .expect("NGAC 主体表 MUST 有既有用户（正向夹具不得 skip）");
    ctx_for(user, standalone)
}

/// 真实注册路由调用（带请求上下文，可选 JSON 请求体；写径用）：返回 (状态码, JSON 体或 Null)。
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
            .configure(alioth_service_exchange_ingest::register_service_routes),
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

/// 真实注册路由调用（`POST`）：注入 `RequestContext`，返回 (状态码, JSON 体或 Null)。
pub async fn post_json(pool: &PgPool, ctx: RequestContext, uri: &str) -> (u16, Value) {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_ingest::register_service_routes),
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
            .configure(alioth_service_exchange_ingest::register_service_routes),
    )
    .await;
    let bytes =
        test::call_and_read_body(&app, test::TestRequest::get().uri(uri).to_request()).await;
    serde_json::from_slice(&bytes).expect("GET 路由 MUST 返回 JSON")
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

/// 挂接 admin UA 并返回**有效主体 id**（`fk_user` 外键指向 `isahl_auth.auth_users`）。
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
    .bind(format!("m38-ing-admin-{user}"))
    .bind(user)
    .bind(ua)
    .execute(pool)
    .await
    .expect("挂接 admin UA（evaluator 遍历后兜底的正向前提）");
    user
}

/// 显式 prohibition：UA(admin) × 目标行 OA × 权利集 ⇒ deny-overrides。
pub async fn prohibit(pool: &PgPool, resource_type: &str, resource_id: i64, rights: &[&str]) {
    let oa = ensure_resource_oa(
        pool,
        &ResourceOaSpec {
            o_name: format!("m38-ing-{resource_type}-{resource_id}"),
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
        "权利集 {rights:?} MUST 全部存在于 ngac_access_right（正向夹具不得 skip）"
    );
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_prohibition
               (id, o_name, fk_user_attribute, fk_object_attribute, ak_access_rights, is_active,
                created_at, updated_at, created_by_id)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, TRUE, NOW(), NOW(), 1)"#,
    )
    .bind(format!("m38-ing-proh-{resource_type}-{resource_id}"))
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

/// 注入晚失败：job 摘要 `meta` 写入（含 `recordsTransformed` 键）直接 raise（真实 DB 故障面）。
pub async fn install_job_meta_failure(pool: &PgPool) {
    sqlx::query(
        r#"CREATE OR REPLACE FUNCTION isahl.m38_fail_job_meta() RETURNS trigger LANGUAGE plpgsql AS $f$
           BEGIN
             IF NEW.meta IS NOT NULL AND NEW.meta ? 'recordsTransformed' THEN
               RAISE EXCEPTION 'm38 注入晚失败：job 摘要写入被拒';
             END IF;
             RETURN NEW;
           END $f$"#,
    )
    .execute(pool)
    .await
    .expect("安装晚失败触发器函数");
    sqlx::query(
        r#"CREATE TRIGGER m38_fail_job_meta BEFORE UPDATE ON isahl."zc_id_oper-action_prj"
           FOR EACH ROW EXECUTE FUNCTION isahl.m38_fail_job_meta()"#,
    )
    .execute(pool)
    .await
    .expect("安装晚失败触发器");
}

/// 注入晚失败并**在数据库错误文本中回显行值**（模拟真实约束/SQL 错误携带敏感值）。
///
/// 动作反馈 MUST 只发布有界脱敏文本：该 canary 不得出现在 HTTP 错误体。
pub async fn install_job_meta_failure_echoing_code(pool: &PgPool) {
    sqlx::query(
        r#"CREATE OR REPLACE FUNCTION isahl.m38_fail_job_meta() RETURNS trigger LANGUAGE plpgsql AS $f$
           BEGIN
             IF NEW.meta IS NOT NULL AND NEW.meta ? 'recordsTransformed' THEN
               RAISE EXCEPTION 'duplicate key value violates unique constraint "m38_job_meta" DETAIL: Key (code)=(%) already exists', NEW.code;
             END IF;
             RETURN NEW;
           END $f$"#,
    )
    .execute(pool)
    .await
    .expect("安装回显行值的晚失败函数");
    sqlx::query(
        r#"CREATE TRIGGER m38_fail_job_meta BEFORE UPDATE ON isahl."zc_id_oper-action_prj"
           FOR EACH ROW EXECUTE FUNCTION isahl.m38_fail_job_meta()"#,
    )
    .execute(pool)
    .await
    .expect("安装回显行值的晚失败触发器");
}
