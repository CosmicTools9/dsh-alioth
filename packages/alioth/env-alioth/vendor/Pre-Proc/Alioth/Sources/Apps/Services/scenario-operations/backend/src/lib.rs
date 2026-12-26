//! scenario-operations — 想定作战领域组合薄壳（C4KISR 闭环，零 DDL）。
//!
//! 端点 scope `/service/scenario-operations`：Scenario / Target / ScenarioEvent /
//! ReconTask / IntelProduct / Mission / Exchange / Observation 通用 CRUD（string ID、
//! `_refs` 读径、软删除、C4D- 行分区）；领域动作 = 想定当前指引（整份覆盖）、
//! 侦察回报、评估决策、服务端回环重校验、快照差异、JSON 回放导出/只读视图、
//! 持久领域事件 + 只读 SSE；军事概览（作战单元 / 指挥关系 / 评估）只读投影。
//!
//! 本服务不持有状态机：状态字段仅是既有 lifecycle 桥的只读投影，不写、不校验。

pub mod annotations;
pub mod domains;
pub mod events;
pub mod fusion;
pub mod governance;
pub mod guidance;
pub mod handlers;
pub mod intel;
pub mod loop_eval;
pub mod military;
pub mod models;
pub mod quantity;
pub mod replay;
pub mod replay_export;
pub mod repositories;
pub mod suggestions;

use actix_web::web;

pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/service/scenario-operations")
            .configure(handlers::register)
            .configure(military::register),
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn entities_use_c4d_partition_and_string_ids() {
        use crate::models::*;
        use crud::AliothDbEntity;
        assert_eq!(Scenario::ROW_FILTER, "code LIKE 'C4D-SCN%'");
        assert_eq!(Target::ROW_FILTER, "code LIKE 'C4D-TGT%'");
        assert_eq!(ScenarioEvent::ROW_FILTER, "code LIKE 'C4D-EVT%'");
        assert_eq!(Mission::ROW_FILTER, "code LIKE 'C4D-MSN%'");
        assert_eq!(Observation::ROW_FILTER, "code LIKE 'C4D-OBS%'");
        assert_eq!(ExchangeRecord::ROW_FILTER, "code LIKE 'C4D-EXC%'");
        assert_eq!(C4D_COORD, ("CA", "FBD", "↓_EX"));
        assert_ne!(C4D_COORD, ("TX", "FHC", "↓_EP"));
        // 字符串 ID wire 语义：目标 DTO 的 id 序列化为字符串。
        let json = serde_json::to_value(Target {
            id: 9_223_372_036_854_775_000,
            code: None,
            name: None,
            comments: None,
            variant: None,
            attachments: None,
            scenario_id: None,
            parent_target_id: None,
            domains: None,
            loadout: None,
            stage: None,
            status: None,
            status_resolved: false,
            occurred_at: None,
            zone_id: None,
            standard_id: None,
            scene_code: Some("CA".into()),
            factor_code: Some("FBD".into()),
            function_code: Some("↓_EX".into()),
            _refs: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .unwrap();
        assert_eq!(json["id"], "9223372036854775000");
    }
}
