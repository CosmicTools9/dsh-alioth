//! causal-analysis — CTA 交换链路服务后端（CRUD + 因果图派生 + 候选因果边推导；零 DDL）
//!
//! 端点（scope `/service/causal-analysis`）：CRUD 路由 + `GET /causal-links/graph`
//! 因果图派生（置信度为派生 DTO 属性）+ `GET /causal-links/derive-candidates`
//! 候选因果边推导（时序/同地点/金额分拆拟合加权，reasons 可陈述，零写入）
//! + `GET /causal-links/derive-rules` 推导规则目录（只读，单源 = 常量投影）。

pub mod handlers;
pub mod models;
pub mod repositories;
pub mod services;

use actix_web::web;

/// NGAC 资源类型（组合根 `gateway-host` 注册名）。
pub const TYPE_CAUSAL_LINKS: &str = "causal_links";
pub const TYPE_EXCHANGE_EVENTS: &str = "exchange_events";
pub const TYPE_STATEMENTS: &str = "statements";
pub const TYPE_EXCHANGE_PLACES: &str = "exchange_places";

pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/service/causal-analysis").configure(handlers::register));
}

#[cfg(test)]
mod tests {
    use crate::models::*;
    use crud::AliothDbEntity;

    #[test]
    fn causal_link_maps_to_declared_table_and_coords() {
        assert_eq!(CausalLink::table_name(), r#"isahl.zc_id_event_rr_reason"#);
        assert_eq!(CausalLink::ENTITY_NAME, "causal_link");
        assert_eq!(CausalLink::DK_SCENE, Some("TD"));
        assert_eq!(CausalLink::DK_FACTOR, Some("FHC"));
        assert_eq!(CausalLink::DK_FUNCTION, Some("!_EP"));
        assert!(CausalLink::SELECT_FIELDS.contains(r#"notice"#));
        assert!(CausalLink::SELECT_FIELDS.contains(r#"ref_left"#));
        assert!(CausalLink::SELECT_FIELDS.contains(r#"ref_right"#));
        assert!(CausalLink::SELECT_FIELDS.contains(r#"qk_period"#));
    }

    #[test]
    fn causal_evidence_maps_to_declared_table_and_coords() {
        assert_eq!(
            CausalEvidence::table_name(),
            r#"isahl.zc_id_operation_rr_event"#
        );
        assert_eq!(CausalEvidence::ENTITY_NAME, "causal_evidence");
        assert_eq!(CausalEvidence::DK_SCENE, Some("TD"));
        assert_eq!(CausalEvidence::DK_FACTOR, Some("FRA"));
        assert_eq!(CausalEvidence::DK_FUNCTION, Some("↓_GN"));
        assert!(CausalEvidence::SELECT_FIELDS.contains(r#"notice"#));
        assert!(CausalEvidence::SELECT_FIELDS.contains(r#"ref_left"#));
        assert!(CausalEvidence::SELECT_FIELDS.contains(r#"ref_right"#));
        assert!(CausalEvidence::SELECT_FIELDS.contains(r#"qk_period"#));
    }
}

#[cfg(test)]
mod graph_tests {
    use crate::services::{build_graph, derive_confidence};

    #[test]
    fn confidence_blends_period_weight_and_evidence() {
        // 无周期 ⇒ 基线 0.5；无证据 ⇒ (1+0)/2 = 0.5 ⇒ 0.25
        assert!((derive_confidence(None, 0.0) - 0.25).abs() < 1e-9);
        // 周期 100 + 证据 3 ⇒ 1.0 × 2 = 2 → min(1, 2/2) = 1.0
        assert!((derive_confidence(Some(100), 3.0) - 1.0).abs() < 1e-9);
        // 周期 40 + 证据 1 ⇒ 0.4 × 1 = 0.4
        assert!((derive_confidence(Some(40), 1.0) - 0.4).abs() < 1e-9);
        // 周期超界 (200) 按满分 100 截断
        assert!((derive_confidence(Some(200), 1.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn builds_nodes_edges_and_skips_incomplete_links() {
        let links = vec![
            (1, Some(10), Some(20), Some(60)), // 有效边
            (2, Some(20), Some(30), None),     // 有效边（无周期）
            (3, None, Some(30), Some(50)),     // 端点缺失 ⇒ 不计入
        ];
        let evidence = vec![
            (Some(99), Some(10)),
            (Some(98), Some(10)),
            (Some(97), Some(30)),
        ];
        let g = build_graph(links, evidence);
        assert_eq!(g.edges.len(), 2);
        assert_eq!(g.nodes.len(), 3); // 10, 20, 30
                                      // 边 1 证据 = (touch(10)=2 + touch(20)=0)/2 = 1.0；置信 = 0.6×(2)/2 = 0.6
        let e1 = &g.edges[0];
        assert_eq!(e1.link_id, 1);
        assert!((e1.confidence - 0.6).abs() < 1e-9);
        // 度数：10→1, 20→2, 30→1
        let n20 = g.nodes.iter().find(|n| n.id == 20).unwrap();
        assert_eq!(n20.degree, 2);
    }

    #[test]
    fn apply_node_labels_enriches_and_tolerates_missing_rows() {
        let links = vec![
            (1, Some(10), Some(20), Some(60)),
            (2, Some(20), Some(30), None),
        ];
        let g_links = build_graph(links, vec![]);
        let mut graph = g_links;
        // 事件 10 有标签+场所；事件 20 有标签无场所；事件 30 无行（缺省容忍）
        let events = vec![
            (10, Some("订单异常".to_string()), Some(500)),
            (20, Some("资金回流".to_string()), None),
        ];
        let places = vec![(500, Some("深圳机房".to_string()))];
        crate::services::apply_node_labels(&mut graph, events, places);
        let n10 = graph.nodes.iter().find(|n| n.id == 10).unwrap();
        assert_eq!(n10.label.as_deref(), Some("订单异常"));
        assert_eq!(n10.place_id, Some(500));
        assert_eq!(n10.place_label.as_deref(), Some("深圳机房"));
        let n20 = graph.nodes.iter().find(|n| n.id == 20).unwrap();
        assert_eq!(n20.label.as_deref(), Some("资金回流"));
        assert_eq!(n20.place_id, None);
        assert_eq!(n20.place_label, None);
        let n30 = graph.nodes.iter().find(|n| n.id == 30).unwrap();
        assert_eq!(n30.label, None);
    }
}

#[cfg(test)]
mod derive_tests {
    use crate::models::{AmountRow, DeriveEventRow};
    use crate::services::{
        apply_candidate_labels, collect_amount_ids, derive_candidates, DEFAULT_MIN_CONFIDENCE,
    };
    use rust_decimal::Decimal;
    use serde_json::{json, Value};

    /// timeline 条目（`at` RFC3339 + 可选 `amountId`，amountId 以 string 承载）。
    fn tl(entries: &[(&str, Option<&str>)]) -> Value {
        Value::Array(
            entries
                .iter()
                .map(|(at, amount)| {
                    let mut m = serde_json::Map::new();
                    m.insert("at".to_string(), json!(at));
                    if let Some(aid) = amount {
                        m.insert("amountId".to_string(), json!(aid));
                    }
                    Value::Object(m)
                })
                .collect(),
        )
    }

    fn ev(id: i64, place: Option<i64>, timeline: Value) -> DeriveEventRow {
        (id, Some(format!("事件{id}")), place, Some(timeline))
    }

    fn amount(id: i64, mark: i64) -> AmountRow {
        (id, Some(Decimal::from(mark)))
    }

    fn find(
        dto: &crate::services::CausalDerivationDto,
        source: i64,
        target: i64,
    ) -> Option<&crate::services::CausalCandidateDto> {
        dto.candidates
            .iter()
            .find(|c| c.source == source && c.target == target)
    }

    #[test]
    fn full_hit_scores_one_and_lists_three_reasons() {
        // A 时间跨度 [01-01T00:00, 01-01T02:00] 地点 7 金额 1000；B 01-02 地点 7 金额 250
        let events = vec![
            ev(
                10,
                Some(7),
                tl(&[
                    ("2026-01-01T00:00:00Z", Some("100")),
                    ("2026-01-01T02:00:00Z", None),
                ]),
            ),
            ev(20, Some(7), tl(&[("2026-01-02T00:00:00Z", Some("101"))])),
        ];
        let amounts = vec![amount(100, 1000), amount(101, 250)];
        let dto = derive_candidates(events, amounts, vec![], DEFAULT_MIN_CONFIDENCE, 50);
        let a_to_b = find(&dto, 10, 20).expect("A→B 三分支全命中");
        assert!((a_to_b.confidence - 1.0).abs() < 1e-9);
        assert_eq!(
            a_to_b.reasons,
            vec!["temporal", "same-place", "amount-fit 0.25"]
        );
        // 反向 20→10：时序不成立、金额 b(1000) > a(250) 不拟合 ⇒ 仅同地 0.3 < 默认阈值
        assert!(find(&dto, 20, 10).is_none());
        assert_eq!(dto.skipped_undated, 0);
        assert_eq!(dto.event_count, 2);
        assert_eq!(dto.nodes.len(), 2);
    }

    #[test]
    fn weights_are_additive_per_hit_branch() {
        // 仅时序命中（地点不同、无金额）⇒ 0.4
        let events = vec![
            ev(1, Some(7), tl(&[("2026-01-01T00:00:00Z", None)])),
            ev(2, Some(8), tl(&[("2026-01-02T00:00:00Z", None)])),
        ];
        let dto = derive_candidates(events, vec![], vec![], 0.0, 50);
        let forward = find(&dto, 1, 2).expect("时序命中");
        assert!((forward.confidence - 0.4).abs() < 1e-9);
        assert_eq!(forward.reasons, vec!["temporal"]);
        let reverse = find(&dto, 2, 1).expect("阈值 0 时零命中对也入选");
        assert!((reverse.confidence - 0.0).abs() < 1e-9);
        assert!(reverse.reasons.is_empty());
    }

    #[test]
    fn same_place_and_amount_fit_score_without_temporal_order() {
        // B 更早（时序不成立），但同地点 + 金额分拆 0.5 ⇒ 0.3 + 0.3 = 0.6（阈值 0.4 保留）
        let events = vec![
            ev(1, Some(7), tl(&[("2026-01-02T00:00:00Z", Some("100"))])),
            ev(2, Some(7), tl(&[("2026-01-01T00:00:00Z", Some("101"))])),
        ];
        let amounts = vec![amount(100, 400), amount(101, 200)];
        let dto = derive_candidates(events, amounts, vec![], 0.4, 50);
        let c = find(&dto, 1, 2).expect("同地 + 金额拟合");
        assert!((c.confidence - 0.6).abs() < 1e-9);
        assert_eq!(c.reasons, vec!["same-place", "amount-fit 0.50"]);
    }

    #[test]
    fn existing_edges_are_excluded() {
        let events = vec![
            ev(10, Some(7), tl(&[("2026-01-01T00:00:00Z", None)])),
            ev(20, Some(7), tl(&[("2026-01-02T00:00:00Z", None)])),
        ];
        // (10, 20) 已在 zc_id_event_rr_reason；端点缺失的行不影响判据
        let dto = derive_candidates(
            events,
            vec![],
            vec![(Some(10), Some(20)), (None, Some(20))],
            DEFAULT_MIN_CONFIDENCE,
            50,
        );
        assert!(find(&dto, 10, 20).is_none());
        assert!(find(&dto, 20, 10).is_none()); // 反向仅同地 0.3 < 阈值
        assert!(dto.candidates.is_empty());
    }

    #[test]
    fn undated_events_are_excluded_and_counted() {
        let events = vec![
            ev(1, Some(7), tl(&[("2026-01-01T00:00:00Z", None)])),
            ev(2, Some(7), tl(&[("2026-01-02T00:00:00Z", None)])),
            (3, None, None, None),                               // 无 timeline
            (4, None, None, Some(tl(&[("not-a-date", None)]))),  // at 非法
            (5, None, None, Some(json!([{ "amountId": "9" }]))), // 条目缺 at
        ];
        let dto = derive_candidates(events, vec![], vec![], DEFAULT_MIN_CONFIDENCE, 50);
        assert_eq!(dto.skipped_undated, 3);
        assert_eq!(dto.event_count, 5);
        assert_eq!(dto.candidates.len(), 1); // 仅 1→2（0.7）；反向仅同地 0.3
        assert_eq!(find(&dto, 1, 2).unwrap().confidence, 0.7);
    }

    #[test]
    fn amount_fit_requires_partial_transfer_within_bounds() {
        let events = vec![
            ev(10, Some(7), tl(&[("2026-01-01T00:00:00Z", Some("100"))])),
            ev(20, Some(7), tl(&[("2026-01-02T00:00:00Z", Some("101"))])),
            ev(30, Some(7), tl(&[("2026-01-03T00:00:00Z", Some("102"))])),
            ev(40, Some(7), tl(&[("2026-01-04T00:00:00Z", Some("103"))])),
        ];
        // 100 = 500, 101 = 800 (> a ⇒ 不拟合), 102 = 500 (== a ⇒ 拟合 1.0), 103 = 0 (零额忽略)
        let amounts = vec![
            amount(100, 500),
            amount(101, 800),
            amount(102, 500),
            amount(103, 0),
        ];
        let dto = derive_candidates(events, amounts, vec![], DEFAULT_MIN_CONFIDENCE, 50);
        let overshoot = find(&dto, 10, 20).expect("b>a 仍由时序+同地入选");
        assert_eq!(overshoot.reasons, vec!["temporal", "same-place"]);
        assert!((overshoot.confidence - 0.7).abs() < 1e-9);
        let equal = find(&dto, 10, 30).expect("b==a 拟合 1.0");
        assert_eq!(
            equal.reasons,
            vec!["temporal", "same-place", "amount-fit 1.00"]
        );
        assert!((equal.confidence - 1.0).abs() < 1e-9);
        let zero = find(&dto, 10, 40).expect("零额条目忽略");
        assert_eq!(zero.reasons, vec!["temporal", "same-place"]);
    }

    #[test]
    fn temporal_precedence_is_strict_and_uses_full_span() {
        // 同时间戳 ⇒ 时序不成立
        let events = vec![
            ev(1, None, tl(&[("2026-01-01T00:00:00Z", None)])),
            ev(2, None, tl(&[("2026-01-01T00:00:00Z", None)])),
        ];
        let dto = derive_candidates(events, vec![], vec![], 0.0, 50);
        assert!(dto
            .candidates
            .iter()
            .all(|c| !c.reasons.contains(&"temporal".to_string())));
        // A 的跨度覆盖 B 的起点 ⇒ 时序不成立（比较 A.last 与 B.first）
        let spanning = vec![
            ev(
                3,
                None,
                tl(&[
                    ("2026-01-01T00:00:00Z", None),
                    ("2026-01-05T00:00:00Z", None),
                ]),
            ),
            ev(4, None, tl(&[("2026-01-03T00:00:00Z", None)])),
        ];
        let dto = derive_candidates(spanning, vec![], vec![], 0.0, 50);
        assert!(find(&dto, 3, 4).unwrap().reasons.is_empty());
    }

    #[test]
    fn threshold_is_inclusive_and_limit_truncates_highest_first() {
        let events = vec![
            ev(1, Some(7), tl(&[("2026-01-01T00:00:00Z", Some("100"))])),
            ev(2, Some(7), tl(&[("2026-01-02T00:00:00Z", Some("101"))])),
            ev(3, Some(7), tl(&[("2026-01-03T00:00:00Z", Some("102"))])),
        ];
        // 100=1000, 101=500, 102=5000 ⇒ 1→2 全命中 1.0；1→3 / 2→3 仅时序+同地 0.7
        let amounts = vec![amount(100, 1000), amount(101, 500), amount(102, 5000)];
        let dto = derive_candidates(events, amounts, vec![], 0.7, 2);
        assert_eq!(dto.candidates.len(), 2);
        assert_eq!((dto.candidates[0].source, dto.candidates[0].target), (1, 2));
        assert!((dto.candidates[0].confidence - 1.0).abs() < 1e-9);
        assert_eq!((dto.candidates[1].source, dto.candidates[1].target), (1, 3));
        assert_eq!(dto.candidates[1].confidence, 0.7); // 阈值含边界
    }

    #[test]
    fn collects_amount_ids_dedup_and_accepts_numeric_form() {
        let events = vec![
            ev(
                1,
                None,
                json!([
                    { "at": "2026-01-01T00:00:00Z", "amountId": "42" },
                    { "amountId": "7" }
                ]),
            ),
            ev(2, None, json!([{ "amountId": 42 }])),
            ev(3, None, json!([{ "at": "2026-01-01T00:00:00Z" }])),
            (4, None, None, None),
        ];
        assert_eq!(collect_amount_ids(&events), vec![7, 42]);
    }

    #[test]
    fn accepts_object_shaped_timeline_as_single_entry() {
        let events = vec![
            (
                1,
                None,
                Some(7),
                Some(json!({ "at": "2026-01-01T00:00:00Z", "amountId": "5" })),
            ),
            (
                2,
                None,
                Some(7),
                Some(json!({ "at": "2026-01-02T00:00:00Z", "amountId": "6" })),
            ),
        ];
        let amounts = vec![amount(5, 900), amount(6, 300)];
        let dto = derive_candidates(events, amounts, vec![], DEFAULT_MIN_CONFIDENCE, 50);
        let c = find(&dto, 1, 2).expect("对象形态 timeline 按单条目解析");
        assert!((c.confidence - 1.0).abs() < 1e-9);
    }

    #[test]
    fn candidate_nodes_take_labels_and_place_names() {
        let events = vec![
            ev(10, Some(7), tl(&[("2026-01-01T00:00:00Z", None)])),
            ev(20, Some(7), tl(&[("2026-01-02T00:00:00Z", None)])),
        ];
        let mut dto = derive_candidates(events, vec![], vec![], DEFAULT_MIN_CONFIDENCE, 50);
        let labels = vec![
            (10, Some("转账".to_string()), Some(7)),
            (20, Some("提现".to_string()), Some(7)),
        ];
        let places = vec![(7, Some("深圳机房".to_string()))];
        apply_candidate_labels(&mut dto.nodes, labels, places);
        let n10 = dto.nodes.iter().find(|n| n.id == 10).unwrap();
        assert_eq!(n10.label.as_deref(), Some("转账"));
        assert_eq!(n10.place_id, Some(7));
        assert_eq!(n10.place_label.as_deref(), Some("深圳机房"));
        assert_eq!(
            dto.nodes
                .iter()
                .find(|n| n.id == 20)
                .unwrap()
                .label
                .as_deref(),
            Some("提现")
        );
    }

    #[test]
    fn serializes_zuid_as_string_and_reports_contract_keys() {
        let events = vec![
            ev(10, Some(7), tl(&[("2026-01-01T00:00:00Z", Some("100"))])),
            ev(20, Some(7), tl(&[("2026-01-02T00:00:00Z", Some("101"))])),
            (30, None, None, None),
        ];
        let amounts = vec![amount(100, 1000), amount(101, 250)];
        let dto = derive_candidates(events, amounts, vec![], DEFAULT_MIN_CONFIDENCE, 50);
        let v = serde_json::to_value(&dto).unwrap();
        assert_eq!(v["skippedUndated"], json!(1));
        assert_eq!(v["eventCount"], json!(3));
        assert_eq!(v["candidates"][0]["source"], json!("10"));
        assert_eq!(v["candidates"][0]["target"], json!("20"));
        assert_eq!(v["candidates"][0]["confidence"], json!(1.0));
        assert_eq!(v["nodes"][0]["id"], json!("10"));
    }
}

#[cfg(test)]
mod derive_rules_tests {
    use crate::services::{
        derive_rules, DEFAULT_DERIVE_LIMIT, DEFAULT_MIN_CONFIDENCE, MAX_DERIVE_EVENTS,
        MAX_DERIVE_LIMIT, W_AMOUNT_FIT, W_SAME_PLACE, W_TEMPORAL,
    };

    #[test]
    fn rule_catalog_projects_backend_constants() {
        let dto = derive_rules();
        let codes: Vec<&str> = dto.rules.iter().map(|r| r.code).collect();
        assert_eq!(codes, ["temporal", "same-place", "amount-fit"]);
        let weights: Vec<f64> = dto.rules.iter().map(|r| r.weight).collect();
        assert_eq!(weights, [W_TEMPORAL, W_SAME_PLACE, W_AMOUNT_FIT]);
        assert_eq!(weights, [0.4, 0.3, 0.3]);
        assert!(dto.rules.iter().all(|r| r.enabled));
        assert!(dto
            .rules
            .iter()
            .all(|r| !r.name.is_empty() && !r.condition.is_empty()));
        assert_eq!(dto.thresholds.min_confidence, DEFAULT_MIN_CONFIDENCE);
        assert_eq!(dto.thresholds.default_limit, DEFAULT_DERIVE_LIMIT);
        assert_eq!(dto.thresholds.max_limit, MAX_DERIVE_LIMIT);
        assert_eq!(dto.thresholds.max_events, MAX_DERIVE_EVENTS);
    }

    #[test]
    fn rule_catalog_serializes_camel_case() {
        let value = serde_json::to_value(derive_rules()).expect("serialize");
        assert_eq!(value["rules"][0]["code"], "temporal");
        assert!(value["rules"][0].get("weight").is_some());
        assert!(value["thresholds"].get("minConfidence").is_some());
        assert!(value["thresholds"].get("defaultLimit").is_some());
        // snake_case 键不得泄漏到线协议
        assert!(value["thresholds"].get("min_confidence").is_none());
    }

    #[test]
    fn rule_codes_match_reason_token_prefixes() {
        // 候选 reasons 由 score_pair 产出：`temporal` / `same-place` / `amount-fit {fit}`
        // —— 规则 code 必须与 token 前缀一致（前端互链契约）。
        let dto = derive_rules();
        let tokens = ["temporal", "same-place", "amount-fit 0.83"];
        for token in tokens {
            let prefix = token.split(' ').next().expect("non-empty token");
            assert!(
                dto.rules.iter().any(|r| r.code == prefix),
                "no rule matches reason token {token}"
            );
        }
    }

    /// 通用写径 NGAC 资源类型一致性：显式 `NGAC_RESOURCE_TYPE` MUST 等于既有注册名。
    /// `causal_evidence` 是集合名词，显式 override（空串哨兵语义下 override 值可与 ENTITY_NAME 相同）。
    #[test]
    fn entity_resource_types_match_registered_names() {
        use crate::models::*;
        use crud::AliothDbEntity;
        assert_eq!(CausalLink::NGAC_RESOURCE_TYPE, crate::TYPE_CAUSAL_LINKS);
        assert_eq!(CausalEvidence::NGAC_RESOURCE_TYPE, "causal_evidence");
    }
}
