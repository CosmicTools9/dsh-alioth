//! 库存统计 HTTP 路由（通用；/balances 只读列表端点）

use actix_web::{web, HttpRequest, HttpResponse};
use common::AliothError as ApiError;
use sqlx::PgPool;
use std::sync::Arc;

use crate::models::{BalanceListQuery, NameResolver};
use crate::position::PositionFreshness;
use crate::service::InventoryService;

/// `configure_routes` 的 scope-local 默认句柄容器（与组合根 App 级注入的
/// `web::Data<PositionFreshness>` 区分类型，避免默认值遮蔽生产长生命周期句柄）。
#[derive(Clone)]
struct ConfiguredFreshness(PositionFreshness);

/// 注册通用库存统计路由（挂载点由 namespace 壳决定，如 /service/inventory-balance）
///
/// 每次配置只创建一个默认 `PositionFreshness`，同一配置下所有请求共享（不是每请求新建）。
/// 生产组合根可在 App 级注入 `web::Data<PositionFreshness>`，请求时优先采用该句柄，
/// 从而与 scheduler 周期刷新共享同一新鲜度状态。
pub fn configure_routes(cfg: &mut web::ServiceConfig) {
    cfg.app_data(web::Data::new(ConfiguredFreshness(PositionFreshness::new(
        "default",
    ))));
    cfg.service(web::scope("").route("/balances", web::get().to(list_balances)));
}

/// 显式注入共享新鲜度句柄（保持 `configure_routes` 旧签名兼容；ns 壳/组合根按需选用）。
pub fn configure_routes_with_freshness(cfg: &mut web::ServiceConfig, freshness: PositionFreshness) {
    cfg.app_data(web::Data::new(freshness));
    cfg.service(web::scope("").route("/balances", web::get().to(list_balances)));
}

/// GET /balances?page=&page_size=&sort=&production_id=&storage_id=
///
/// 只读统计端点（无写路径）：库存 = 货在储元中的时空切片数量统计。
async fn list_balances(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    resolver: web::Data<Arc<dyn NameResolver>>,
    query: web::Query<BalanceListQuery>,
) -> Result<HttpResponse, ApiError> {
    let freshness = match req.app_data::<web::Data<PositionFreshness>>() {
        Some(data) => data.get_ref().clone(),
        None => req
            .app_data::<web::Data<ConfiguredFreshness>>()
            .map(|data| data.get_ref().0.clone())
            .ok_or_else(|| ApiError::Internal("inventory freshness 未配置".into()))?,
    };
    let pool = pool.get_ref().clone();
    let svc = InventoryService::with_freshness(pool, resolver.get_ref().clone(), freshness);
    let page = svc
        .list(&query.base, query.production_id, query.storage_id)
        .await?;
    Ok(HttpResponse::Ok().json(page))
}
