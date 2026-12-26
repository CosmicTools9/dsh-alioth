//! NGAC_SPEC §7.2 挂载契约（REQUIRED）——端点族 MUST 注册在 `admin::configure` 内的
//! `/api/admin` scope；MUST NOT 落根路径、MUST NOT 双前缀 `{/api/admin}`。
//!
//! 背景（2026-10-17 ?04 复核，`NGAC_SPEC.md:1264`）：该条文原无机械面，仅有一条 2026-10-10 的
//! 探针实测记录（`/api/admin/ngac/org-policy/classes` 曾 404、根路径曾可达）。本测试把该探针
//! **固化**为回归断言：装配方式与生产同构（只 `.configure(admin::configure)`，见
//! `SSO/backend/src/lib.rs::configure_protected_routes` 的注释），因此：
//!   · 若端点族被移出 `admin::configure`（落根路径）⇒ 断言 ① 变红；
//!   · 若外层再包一层 `/api/admin`（双前缀）⇒ 断言 ① 变红（实际路径变成 `/api/admin/api/admin/...`）；
//!   · 断言 ②/③ 反向确认「根路径」「双前缀路径」均**不可达**。
//! 判据只判**路由解析**（404 vs 非 404），不判授权（401/403 均视为「已挂载」）。

use actix_web::{test, web, App};

use ::common::testing::connect_test_db;
use gateway_sso::auth::jwt::{configure_token_validation, encode_access_token, Claims};

mod common;

use common::test_auth_state;

/// 带**有效 admin token** 的请求才能区分「路由不存在（404）」与「认证守卫拒绝（401）」——
/// 实测：无 token 时双前缀路径返回 401（认证先于路由），状态码不足以判定挂载面。
async fn admin_token(admin: i64, email: &str) -> String {
    let state = test_auth_state();
    configure_token_validation(
        "http://localhost:9002".to_string(),
        "http://localhost:9002".to_string(),
    );
    encode_access_token(
        &Claims::new(&admin.to_string(), email, false),
        &state.jwt_private_key,
    )
    .expect("encode token")
}

#[tokio::test]
async fn ngac_admin_family_mounts_under_single_api_admin_scope() {
    let pool = connect_test_db().await;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool))
            .app_data(web::Data::new(test_auth_state()))
            // 生产同构：`lib.rs::configure_protected_routes` 直接 `.configure(admin::configure)`；
            // NGAC 家族已注册在 `admin::configure` 内部的 `/api/admin` scope（`admin/mod.rs:18`）。
            // 本测试 MUST NOT 再包一层 `/api/admin`——那正是被禁止的「双前缀」形态。
            .configure(gateway_sso::admin::configure),
    )
    .await;

    let token = admin_token(1, "mount-probe@test").await;

    // ① 正确挂载面：`/api/admin/ngac/org-policy/classes` 必须**解析到处理器**（非 404）
    let req = test::TestRequest::get()
        .uri("/api/admin/ngac/org-policy/classes")
        .insert_header(("Authorization", format!("Bearer {token}")))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_ne!(
        resp.status().as_u16(),
        404,
        "NGAC org-policy 端点族未挂在 `/api/admin` scope 下（§7.2 违反）：{}",
        resp.status()
    );

    // ② 根路径 MUST NOT 可达（禁止落 `admin::configure` 之外 / 根路径）
    let req = test::TestRequest::get()
        .uri("/ngac/org-policy/classes")
        .insert_header(("Authorization", format!("Bearer {token}")))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(
        resp.status().as_u16(),
        404,
        "根路径 `/ngac/org-policy/classes` 不应可达（§7.2：MUST NOT 落根路径）：{}",
        resp.status()
    );

    // ③ 双前缀 MUST NOT 可达（禁止 `{/api/admin}` 叠加）
    let req = test::TestRequest::get()
        .uri("/api/admin/api/admin/ngac/org-policy/classes")
        .insert_header(("Authorization", format!("Bearer {token}")))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(
        resp.status().as_u16(),
        404,
        "双前缀路径不应可达（§7.2：MUST NOT 双前缀）：{}",
        resp.status()
    );
}
