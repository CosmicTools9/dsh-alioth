//! exchange-source 集成测试支撑：run 级唯一夹具、隔离执行、注册路由调用与 NGAC 夹具。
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
/// 同进程串行闸：list 端点是全局面，id 段隔离对 `items[0]`/全表断言不设防
/// （2026-10-31 实测：6 测并行 ⇒ 2-4 个非确定失败，单跑全绿）。
/// tokio 锁：guard 跨 await 持有，std Mutex 会触发 `clippy::await_holding_lock`。
static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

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
    // 串行 + 起始清理：本 run 对相关表独占（起始清一次，兜底历史中断残留）。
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
            r#"DELETE FROM isahl."zc_id_oper-observe_prj" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl."zc_id_prot-openapi_config" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_prohibition WHERE o_name LIKE 'm38-src-proh-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'm38-src-admin-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE fk_resource >= $1 AND fk_resource < $2"#,
            true,
        ),
        (
            r#"DROP TRIGGER IF EXISTS m38_fail_source_meta ON isahl."zc_id_oper-observe_prj""#,
            false,
        ),
        (
            r#"DROP FUNCTION IF EXISTS isahl.m38_fail_source_meta()"#,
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
}

pub fn ctx_for(user_id: i64, standalone: bool) -> RequestContext {
    let mut ctx = RequestContext::with_username(user_id, "m38-src@test.local", "m38-src");
    ctx.ngac_standalone = standalone;
    ctx
}

/// `POST /service/exchange-source/discovery-runs/{id}/execute`（真实注册路由 + 注入上下文）。
pub async fn post_execute(pool: &PgPool, ctx: RequestContext, run_id: i64) -> (u16, Value) {
    let uri = format!("/service/exchange-source/discovery-runs/{run_id}/execute");
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_source::register_service_routes),
    )
    .await;
    let resp = test::call_service(&app, test::TestRequest::post().uri(&uri).to_request()).await;
    let status = resp.status().as_u16();
    let bytes = test::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// 本机一次性 HTTP 应答源（线程内 `TcpListener`；不依赖 actix 服务端运行时）。
pub fn spawn_probe_server(status: u16) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind 探针假源");
    let addr = listener.local_addr().expect("探针假源地址");
    std::thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let body = "";
            let resp = format!(
                "HTTP/1.1 {status} M38\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    format!("http://{addr}/")
}

pub async fn insert_endpoint(pool: &PgPool, id: i64, settings: Value) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prot-openapi_config"
               (id, code, notice, settings, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'GEA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_HF' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-SRC-ENDPOINT-{id}"))
    .bind(format!("M38 探针端点 {id}"))
    .bind(settings)
    .execute(pool)
    .await
    .expect("插入 ConnectionEndpoint 夹具");
}

pub async fn insert_run(pool: &PgPool, id: i64, endpoint_id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_oper-observe_prj"
               (id, code, notice, fk_subject, meta, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FRA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_HF' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-SRC-RUN-{id}"))
    .bind(format!("M38 发现运行 {id}"))
    .bind(endpoint_id)
    .bind(json!({"scope": "m38-preflight"}))
    .execute(pool)
    .await
    .expect("插入 DiscoveryRun 夹具");
}

pub async fn run_meta(pool: &PgPool, run_id: i64) -> Value {
    sqlx::query_scalar(r#"SELECT meta FROM isahl."zc_id_oper-observe_prj" WHERE id = $1"#)
        .bind(run_id)
        .fetch_one(pool)
        .await
        .expect("回查 run meta")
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

pub async fn probe_call_rows(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl_auth.outbound_call_log
            WHERE provider = 'cta-discovery' AND interface = 'exchange-source/discovery-probe'"#,
    )
    .fetch_one(pool)
    .await
    .expect("回查出向计量")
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

/// 注入晚失败：run `meta` 写入（状态/业务副作用之后）直接 raise，并在数据库错误文本中
/// **回显端点 `settings.base_url`**（模拟真实约束/SQL 错误携带凭据类 URL）。
///
/// 动作反馈 MUST 只发布有界脱敏文本：该 `base_url` 的 userinfo/query canary 不得出现在
/// HTTP 错误体。
pub async fn install_meta_failure_echoing_base_url(pool: &PgPool) {
    sqlx::query(
        r#"CREATE OR REPLACE FUNCTION isahl.m38_fail_source_meta() RETURNS trigger LANGUAGE plpgsql AS $f$
           DECLARE v text;
           BEGIN
             IF NEW.meta IS DISTINCT FROM OLD.meta THEN
               SELECT settings ->> 'base_url' INTO v
                 FROM isahl."zc_id_prot-openapi_config" WHERE id = NEW.fk_subject;
               RAISE EXCEPTION 'm38 注入晚失败：meta 写入被拒（base_url=%）', v;
             END IF;
             RETURN NEW;
           END $f$"#,
    )
    .execute(pool)
    .await
    .expect("安装回显 base_url 的晚失败函数");
    sqlx::query(
        r#"CREATE TRIGGER m38_fail_source_meta BEFORE UPDATE ON isahl."zc_id_oper-observe_prj"
           FOR EACH ROW EXECUTE FUNCTION isahl.m38_fail_source_meta()"#,
    )
    .execute(pool)
    .await
    .expect("安装回显 base_url 的晚失败触发器");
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
    .bind(format!("m38-src-admin-{user}"))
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
            o_name: format!("m38-src-{resource_type}-{resource_id}"),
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
    .bind(format!("m38-src-proh-{resource_type}-{resource_id}"))
    .bind(ua)
    .bind(oa)
    .bind(&right_ids)
    .execute(pool)
    .await
    .expect("插入显式 prohibition");
}
