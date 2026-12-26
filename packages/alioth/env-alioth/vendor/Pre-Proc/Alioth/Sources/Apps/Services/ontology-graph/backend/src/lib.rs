//! ontology-graph — CTA 本体快照只读 Service（isahl_static 派生面读径）。
//!
//! 端点（scope `/service/ontology-graph`）：`GET /snapshot` 读
//! `isahl_static.v_cta_ontology_snapshot` + `v_cta_ontology_stats`，返回
//! `{snapshot, stats}`；视图缺失/查询失败 ⇒ 503（不返回空快照冒充成功）。
//!
//! 边界：只读；不注册 CRUD/NGAC 写资源；不写 `isahl_static`（唯一写径 = 部署期统计链）。

use actix_web::{web, HttpResponse};
use common::AliothError;
use serde::Serialize;
use sqlx::PgPool;

const SNAPSHOT_SQL: &str = "SELECT snapshot::text, row_to_json(s)::text \
     FROM isahl_static.v_cta_ontology_snapshot \
     CROSS JOIN isahl_static.v_cta_ontology_stats s";

#[derive(Debug, Serialize)]
pub struct SnapshotResponse {
    pub snapshot: serde_json::Value,
    pub stats: serde_json::Value,
}

fn from_row(row: Option<(String, String)>) -> Result<SnapshotResponse, AliothError> {
    let (snapshot_text, stats_text) = row.ok_or_else(|| {
        AliothError::ServiceUnavailable(
            "isahl_static.v_cta_ontology_snapshot 无可用行（统计链未导入？）".to_string(),
        )
    })?;
    Ok(SnapshotResponse {
        snapshot: serde_json::from_str(&snapshot_text)?,
        stats: serde_json::from_str(&stats_text)?,
    })
}

async fn snapshot(pool: web::Data<PgPool>) -> Result<HttpResponse, AliothError> {
    let row = sqlx::query_as::<_, (String, String)>(SNAPSHOT_SQL)
        .fetch_optional(pool.get_ref())
        .await
        .map_err(|e| {
            AliothError::ServiceUnavailable(format!(
                "isahl_static.v_cta_ontology_* 不可读（视图缺失或查询失败）：{e}"
            ))
        })?;
    Ok(HttpResponse::Ok().json(from_row(row)?))
}

pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/service/ontology-graph").route("/snapshot", web::get().to(snapshot)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_row_is_service_unavailable() {
        match from_row(None) {
            Err(AliothError::ServiceUnavailable(message)) => {
                assert!(message.contains("v_cta_ontology_snapshot"));
            }
            other => panic!("expected ServiceUnavailable, got {other:?}"),
        }
    }

    #[test]
    fn valid_row_parses_snapshot_and_stats() {
        let response = from_row(Some((
            r#"{"version":1,"apps":[],"modules":[],"services":[],"blocks":[],"entities":[],"edges":[],"sameTableGroups":[]}"#.to_string(),
            r#"{"node_count":0}"#.to_string(),
        )))
        .expect("valid row");
        assert_eq!(response.snapshot["version"], 1);
        assert_eq!(response.stats["node_count"], 0);
    }
}
