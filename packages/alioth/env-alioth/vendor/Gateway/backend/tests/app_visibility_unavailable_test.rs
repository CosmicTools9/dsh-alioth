//! App 可见性故障信号集成测试（capability `gateway-route-set-identity`）。
//!
//! 约束：PDP 可见性故障 MUST 以 5xx 上报，MUST NOT 返回 200 + 空模块清单——后者在客户端
//! 等价于「授权集变空」，会绕过路由集保留语义（整棵模块子树重挂载）。
//!
//! 本用例走「PDP 委托凭证不可用」（缺 `RequestContext`）这一故障分支：它在触达 PDP 与 DB
//! 之前返回 `Err`，因此无需真实 SSO/数据库，循环快且确定。真实 PDP 调用失败走同一
//! `Err` → 503 映射。
use actix_web::{test, web, App};
use sqlx::postgres::PgPoolOptions;

#[tokio::test]
async fn visibility_failure_yields_503_not_empty_success() {
    // 独立测试进程（单文件单用例）：env 只影响本进程。
    // 非空 SSO_SERVICE_URL ⇒ 进入可见性判定面（空值 = standalone 不过滤，不是本用例）。
    std::env::set_var("SSO_SERVICE_URL", "http://127.0.0.1:1");

    // 懒连接池：故障分支在触达 DB 前返回，不建立真实连接。
    let pool = PgPoolOptions::new()
        .connect_lazy("postgres://127.0.0.1:1/not-used")
        .expect("lazy pool");

    let app = test::init_service(App::new().app_data(web::Data::new(pool)).service(
        web::resource("/apps/routes").route(web::get().to(alioth_gateway::apps::get_active_routes)),
    ))
    .await;

    let response = test::call_service(
        &app,
        test::TestRequest::get().uri("/apps/routes").to_request(),
    )
    .await;

    assert_eq!(
        response.status(),
        503,
        "PDP 委托凭证不可用必须返回 5xx（MUST NOT 折成 200 + 空模块清单）"
    );

    std::env::remove_var("SSO_SERVICE_URL");
}
