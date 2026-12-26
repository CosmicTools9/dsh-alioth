//! future-forecast — CTA 交换链路服务后端（CRUD + 预测精度计算端点；零 DDL）
//!
//! 端点（scope `/service/future-forecast`）：CRUD 路由 +
//! `GET /forecast-scenarios/{id}/accuracy` 精度计算（读侧）。

pub mod handlers;
pub mod models;
pub mod repositories;
pub mod services;

use actix_web::web;

pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/service/future-forecast").configure(handlers::register));
}

#[cfg(test)]
mod tests {
    use crate::models::*;
    use crud::AliothDbEntity;

    #[test]
    fn forecast_scenario_maps_to_declared_table_and_coords() {
        assert_eq!(ForecastScenario::table_name(), r#"isahl.zc_id_plan"#);
        assert_eq!(ForecastScenario::ENTITY_NAME, "forecast_scenario");
        assert_eq!(ForecastScenario::DK_SCENE, Some("WF"));
        assert_eq!(ForecastScenario::DK_FACTOR, Some("FMA"));
        assert_eq!(ForecastScenario::DK_FUNCTION, Some("!.BA"));
        assert!(ForecastScenario::SELECT_FIELDS.contains(r#"notice"#));
        assert!(ForecastScenario::SELECT_FIELDS.contains(r#""qk_time-segm""#));
        assert!(ForecastScenario::SELECT_FIELDS.contains(r#"qk_progress"#));
        assert!(ForecastScenario::SELECT_FIELDS.contains(r#"lk_health"#));
        assert!(ForecastScenario::SELECT_FIELDS.contains(r#"lk_priority"#));
    }

    #[test]
    fn forecast_signal_maps_to_declared_table_and_coords() {
        assert_eq!(
            ForecastSignal::table_name(),
            r#"isahl."zc_id_oper-orient_prj""#
        );
        assert_eq!(ForecastSignal::ENTITY_NAME, "forecast_signal");
        assert_eq!(ForecastSignal::DK_SCENE, Some("WF"));
        assert_eq!(ForecastSignal::DK_FACTOR, Some("FMA"));
        assert_eq!(ForecastSignal::DK_FUNCTION, Some("↓_GG"));
        assert!(ForecastSignal::SELECT_FIELDS.contains(r#"notice"#));
        assert!(ForecastSignal::SELECT_FIELDS.contains(r#"qk_period"#));
        assert!(ForecastSignal::SELECT_FIELDS.contains(r#"qk_effort"#));
    }

    #[test]
    fn forecast_link_maps_to_declared_table_and_coords() {
        assert_eq!(ForecastLink::table_name(), r#"isahl.zc_id_plan_rr_event"#);
        assert_eq!(ForecastLink::ENTITY_NAME, "forecast_link");
        assert_eq!(ForecastLink::DK_SCENE, Some("WF"));
        assert_eq!(ForecastLink::DK_FACTOR, Some("FHB"));
        assert_eq!(ForecastLink::DK_FUNCTION, Some("↓_GN"));
        assert!(ForecastLink::SELECT_FIELDS.contains(r#"ref_left"#));
        assert!(ForecastLink::SELECT_FIELDS.contains(r#"ref_right"#));
    }

    #[test]
    fn forecast_accuracy_maps_to_declared_table_and_coords() {
        assert_eq!(
            ForecastAccuracy::table_name(),
            r#"isahl."zc_id_leve-standard""#
        );
        assert_eq!(ForecastAccuracy::ENTITY_NAME, "forecast_accuracy");
        assert_eq!(ForecastAccuracy::DK_SCENE, Some("WG"));
        assert_eq!(ForecastAccuracy::DK_FACTOR, Some("GEB"));
        assert_eq!(ForecastAccuracy::DK_FUNCTION, Some("!_E1"));
        assert!(ForecastAccuracy::SELECT_FIELDS.contains(r#"notice"#));
        assert!(ForecastAccuracy::SELECT_FIELDS.contains(r#"lv_value"#));
    }

    /// 通用写径 NGAC 资源类型一致性：显式 `NGAC_RESOURCE_TYPE` MUST 等于既有注册名。
    /// `forecast_accuracy` 是集合名词，显式 override。
    #[test]
    fn entity_resource_types_match_registered_names() {
        use crate::models::*;
        use crud::AliothDbEntity;
        assert_eq!(ForecastScenario::NGAC_RESOURCE_TYPE, "forecast_scenarios");
        assert_eq!(ForecastSignal::NGAC_RESOURCE_TYPE, "forecast_signals");
        assert_eq!(ForecastLink::NGAC_RESOURCE_TYPE, "forecast_links");
        assert_eq!(ForecastAccuracy::NGAC_RESOURCE_TYPE, "forecast_accuracy");
    }
}

#[cfg(test)]
mod accuracy_visibility_tests {
    use crate::services::{compute_accuracy, visible_event_inputs};
    use common::visibility::RlsPredicate;
    use rust_decimal::Decimal;

    fn std(id: i64, code: &str, lv: i64) -> (i64, Option<String>, Decimal) {
        (id, Some(code.to_string()), Decimal::from(lv))
    }

    /// 情景链接触达事件：(id, 日期真值)。截止真值 100；90/100 准时，120 不准时，None 为 undated。
    fn linked() -> Vec<(i64, Option<i64>)> {
        vec![(11, Some(90)), (12, Some(100)), (13, Some(120)), (14, None)]
    }

    fn aggregates(dates: Vec<Option<i64>>) -> (usize, usize, usize, f64) {
        let dto = compute_accuracy(
            1,
            Some("S1".into()),
            None,
            Some(100),
            Some(100),
            dates,
            vec![std(9, "A", 90), std(8, "B", 60)],
        );
        (
            dto.linked_events,
            dto.undated_events,
            dto.on_time_events,
            dto.accuracy,
        )
    }

    #[test]
    fn unrestricted_keeps_pre_change_aggregates() {
        let (ids, dates) = visible_event_inputs(linked(), &RlsPredicate::Unrestricted);
        assert_eq!(ids, vec![11, 12, 13, 14]);
        let (linked, undated, on_time, accuracy) = aggregates(dates);
        assert_eq!((linked, undated, on_time), (4, 1, 2));
        assert!((accuracy - (2.0 / 3.0)).abs() < 1e-9, "改动前口径");
    }

    #[test]
    fn in_subset_restricts_every_aggregate() {
        // 只有 12（准时）与 14（无日期）可见。
        let (ids, dates) = visible_event_inputs(linked(), &RlsPredicate::In(vec![12, 14]));
        assert_eq!(ids, vec![12, 14]);
        let (linked, undated, on_time, accuracy) = aggregates(dates);
        assert_eq!((linked, undated, on_time), (2, 1, 1));
        assert!((accuracy - 1.0).abs() < 1e-9, "分母只含可见已定日事件");
    }

    #[test]
    fn empty_predicate_yields_zero_aggregates_not_panic() {
        let (ids, dates) = visible_event_inputs(linked(), &RlsPredicate::Empty);
        assert!(ids.is_empty(), "无权事件 MUST NOT 进入因果计数输入");
        let (linked, undated, on_time, accuracy) = aggregates(dates);
        assert_eq!((linked, undated, on_time), (0, 0, 0));
        assert_eq!(accuracy, 0.0, "空可见集 ⇒ 0 精度（不泄露不可见事件）");
    }
}

#[cfg(test)]
mod accuracy_tests {
    use crate::services::compute_accuracy;
    use rust_decimal::Decimal;

    fn std(id: i64, code: &str, lv: i64) -> (i64, Option<String>, Decimal) {
        (id, Some(code.to_string()), Decimal::from(lv))
    }

    #[test]
    fn accuracy_counts_on_time_over_dated() {
        let dto = compute_accuracy(
            1,
            Some("S1".into()),
            None,
            Some(100),
            Some(100),
            vec![Some(90), Some(100), Some(120), None],
            vec![std(9, "A", 90), std(8, "B", 60)],
        );
        assert_eq!(dto.linked_events, 4);
        assert_eq!(dto.undated_events, 1);
        assert_eq!(dto.on_time_events, 2);
        assert!((dto.accuracy - (2.0 / 3.0)).abs() < 1e-9);
        // accuracy ≈ 66.7% ≥ 60 档 ⇒ B（90 档未达）
        assert_eq!(dto.grade.as_deref(), Some("B"));
        assert_eq!(dto.grade_standard_id, Some(8));
    }

    #[test]
    fn below_all_thresholds_is_ungraded() {
        let dto = compute_accuracy(
            2,
            None,
            None,
            Some(50),
            Some(50),
            vec![Some(80)],
            vec![std(9, "A", 90), std(8, "B", 60)],
        );
        assert_eq!(dto.grade, None);
        assert_eq!(dto.grade_standard_id, None);
    }

    #[test]
    fn missing_deadline_zero_accuracy() {
        let dto = compute_accuracy(
            3,
            None,
            None,
            None,
            None,
            vec![Some(10), Some(20)],
            vec![std(9, "A", 90)],
        );
        assert_eq!(dto.on_time_events, 0);
        assert_eq!(dto.undated_events, 0); // 有日期但无截止 ⇒ 不算 undated，accuracy=0
        assert_eq!(dto.accuracy, 0.0);
        assert_eq!(dto.grade, None);
    }
}
