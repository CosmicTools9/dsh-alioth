//! exchange-spacetime — CTA 交换链路服务后端（父表只读 CRUD + 时空序还原 + 交易链端点；零 DDL）
//!
//! 端点（scope `/service/exchange-spacetime`）：父表实体只读 GET；`exchange-events`
//! 子路径 `GET /timeline` = 时空序还原（读侧计算）；`GET /exchange-events/transaction-chain`
//! = 只读交易链装配（Task 5；边类型严格 fact|candidate|confirmed + 来源回跳 + 修正失效读面）。

pub mod handlers;
pub mod location_backfill;
pub mod models;
pub mod repositories;
pub mod services;
pub mod transaction_chain;

use actix_web::web;

/// NGAC 资源类型（组合根 `gateway-host` 注册名；PEP 谓词按该名取 `visible_resource_ids`）。
pub const TYPE_EXCHANGE_EVENTS: &str = "exchange_events";
pub const TYPE_EXCHANGE_PLACES: &str = "exchange_places";
pub const TYPE_STATEMENTS: &str = "statements";

pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/service/exchange-spacetime").configure(handlers::register));
}

#[cfg(test)]
mod tests {
    use crate::models::*;
    use crud::AliothDbEntity;

    #[test]
    fn exchange_event_maps_to_declared_table_and_coords() {
        assert_eq!(ExchangeEvent::table_name(), r#"isahl.zc_id_event"#);
        assert_eq!(ExchangeEvent::ENTITY_NAME, "exchange_event");
        assert_eq!(ExchangeEvent::DK_SCENE, Some("TX"));
        assert_eq!(ExchangeEvent::DK_FACTOR, Some("FHC"));
        assert_eq!(ExchangeEvent::DK_FUNCTION, Some("↓_EP"));
        assert!(ExchangeEvent::SELECT_FIELDS.contains(r#"notice"#));
        assert!(ExchangeEvent::SELECT_FIELDS.contains(r#"qk_date"#));
        assert!(ExchangeEvent::SELECT_FIELDS.contains(r#"fk_place"#));
        assert!(ExchangeEvent::SELECT_FIELDS.contains(r#"fk_subject"#));
        assert!(ExchangeEvent::SELECT_FIELDS.contains(r#"ak_source"#));
    }

    #[test]
    fn exchange_place_maps_to_declared_table_and_coords() {
        assert_eq!(ExchangePlace::table_name(), r#"isahl.zc_id_place"#);
        assert_eq!(ExchangePlace::ENTITY_NAME, "exchange_place");
        assert_eq!(ExchangePlace::DK_SCENE, Some("TX"));
        assert_eq!(ExchangePlace::DK_FACTOR, Some("PFB"));
        assert_eq!(ExchangePlace::DK_FUNCTION, Some("↓_FH"));
        assert!(ExchangePlace::SELECT_FIELDS.contains(r#"notice"#));
        assert!(ExchangePlace::SELECT_FIELDS.contains(r#"fk_parent"#));
        assert!(ExchangePlace::SELECT_FIELDS.contains(r#"ck_timezone"#));
    }
}

#[cfg(test)]
mod timeline_tests {
    use crate::services::assemble_timeline;
    use serde_json::json;

    #[test]
    fn assembles_by_place_anchor_and_date_order() {
        let places = vec![(1, Some("P1".into()), Some("仓A".into()))];
        let events = vec![
            (11, Some("e2".into()), None, Some(200), Some(1), None),
            (
                10,
                Some("e1".into()),
                None,
                Some(100),
                Some(1),
                Some(json!({"k":1})),
            ),
            (12, Some("e3".into()), None, None, None, None),
        ];
        let dto = assemble_timeline(places, events);
        assert_eq!(dto.places.len(), 1);
        assert_eq!(dto.places[0].events.len(), 2);
        // date 升序：e1(100) 先于 e2(200)
        assert_eq!(dto.places[0].events[0].code.as_deref(), Some("e1"));
        assert_eq!(dto.places[0].events[1].code.as_deref(), Some("e2"));
        // 无锚事件单列 unplaced
        assert_eq!(dto.unplaced.len(), 1);
        assert_eq!(dto.unplaced[0].code.as_deref(), Some("e3"));
    }

    #[test]
    fn none_dates_sort_stably_at_bucket_tail() {
        let places = vec![(7, None, None)];
        let events = vec![
            (21, Some("b".into()), None, Some(5), Some(7), None),
            (20, Some("a".into()), None, None, Some(7), None),
            (22, Some("c".into()), None, Some(1), Some(7), None),
        ];
        let dto = assemble_timeline(places, events);
        let codes: Vec<_> = dto.places[0]
            .events
            .iter()
            .filter_map(|e| e.code.clone())
            .collect();
        // None date 排段尾：c(1) → b(5) → a(无日期)
        assert_eq!(codes, vec!["c", "b", "a"]);
    }

    /// 通用写径 NGAC 资源类型一致性：显式 `NGAC_RESOURCE_TYPE` MUST 等于既有复数注册名。
    #[test]
    fn entity_resource_types_match_registered_names() {
        use crate::models::*;
        use crud::AliothDbEntity;
        assert_eq!(
            ExchangeEvent::NGAC_RESOURCE_TYPE,
            crate::TYPE_EXCHANGE_EVENTS
        );
        assert_eq!(
            ExchangePlace::NGAC_RESOURCE_TYPE,
            crate::TYPE_EXCHANGE_PLACES
        );
    }
}
