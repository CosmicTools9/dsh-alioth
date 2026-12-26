//! 追加式保管链 HTTP 面（Task 8；模型未就绪 ⇒ 写径 fail-closed、读径显式不可用）。

use actix_web::{web, HttpRequest};
use common::context::RequestContextExt;
use common::error::AliothError;
use crud::handler::extract_user_id;
use sqlx::PgPool;

use crate::custody::{CustodyAppendRequest, CustodyEventDto, CustodyPage, CustodyStore};

/// GET /service/exchange-archive/custody-events?evidenceId=
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustodyQuery {
    pub evidence_id: Option<String>,
}

pub async fn list(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    query: web::Query<CustodyQuery>,
) -> Result<web::Json<CustodyPage>, AliothError> {
    let user_id =
        extract_user_id(&req).ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))?;
    let evidence_id = query
        .evidence_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            raw.parse::<i64>().map_err(|_| {
                AliothError::BadRequest(format!("非法 evidenceId：{raw}（需为数值 id 字符串）"))
            })
        })
        .transpose()?;
    Ok(web::Json(
        CustodyStore::new(pool.get_ref())
            .list(user_id, evidence_id)
            .await?,
    ))
}

pub async fn append(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<CustodyAppendRequest>,
) -> Result<web::Json<CustodyEventDto>, AliothError> {
    let user_id =
        extract_user_id(&req).ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))?;
    let standalone = req
        .context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    Ok(web::Json(
        CustodyStore::new(pool.get_ref())
            .append(user_id, standalone, body.into_inner())
            .await?,
    ))
}
