//! 主体绑定语义（模型级判定的单一实现）
//!
//! 为什么在 Framework：绑定类型 / 组织类实体表族 / 占位态 / m2o 幂等门都是**模型事实**
//! （换任一调用方必须逐字复制）；HTTP 编排与 DB 访问留在应用层。
//! 语料：`Gateway/backend/src/api/entity_binding.rs` 于 2026-11-22 下沉
//! （change `enforce-model-semantics-in-framework` S1）。

use serde_json::Value;

/// 自然人叶表（个人绑定）。
pub const PERSONAL_TABLE: &str = "zc_id_empl-natural";
/// 非银行法人叶表（企业绑定）。
pub const ENTERPRISE_TABLE: &str = "zc_id_orga-non-banking-legal";
/// 主体父表（组织直落 / 占位基表行）。
pub const SUBJECT_PARENT_TABLE: &str = "zc_id_subjects";

/// 组织类实体表（可承载 operator org / m2o 绑定）。
pub fn is_org_table(t: &str) -> bool {
    matches!(
        t,
        ENTERPRISE_TABLE | "zc_id_subj-org" | SUBJECT_PARENT_TABLE | "zc_id_entity"
    )
}

/// 绑定类型（对外呈现）：`personal` / `enterprise`。
pub fn bind_type_of(table: Option<&str>) -> Option<&'static str> {
    match table {
        Some(PERSONAL_TABLE) => Some("personal"),
        Some(ENTERPRISE_TABLE) => Some("enterprise"),
        _ => None,
    }
}

/// 运营组织 id 是否回传：组织类叶表 / 组织子表 / 主体父表直落组织行；其余（含自然人）不回传。
pub fn operator_org_visible(table: Option<&str>) -> bool {
    matches!(
        table,
        Some(ENTERPRISE_TABLE | "zc_id_subj-org" | SUBJECT_PARENT_TABLE)
    )
}

/// 占位绑定：主体父表基表行 + `settings.subject_binding` 标记（seed / bootstrap 写入）。
/// 占位 = 「我」非业务主体，允许首次登录引导升级。
pub fn is_placeholder(table: Option<&str>, settings: Option<&Value>) -> bool {
    table == Some(SUBJECT_PARENT_TABLE) && settings.and_then(|s| s.get("subject_binding")).is_some()
}

/// m2o 幂等门：已绑同类型实体才拒（个人与组织互不阻塞）。
pub fn already_bound_for(is_personal_bind: bool, bound_table: &str) -> bool {
    if is_personal_bind {
        bound_table == PERSONAL_TABLE
    } else {
        is_org_table(bound_table)
    }
}

/// `bound` 判定（三重）：实体行存在 / 仅有 employee UA 的新用户（未绑 entity 但表非空）/
/// 存量特权用户豁免。`entity_row_exists` = 主体行存在性（查询失败时调用方按 true 传，保持原判定）。
pub fn is_bound(
    entity_row_exists: bool,
    table: Option<&str>,
    entity_id: Option<i64>,
    privileged: bool,
) -> bool {
    entity_row_exists || (entity_id.is_none() && table.is_some_and(|t| !t.is_empty())) || privileged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_type_maps_personal_and_enterprise_only() {
        assert_eq!(bind_type_of(Some(PERSONAL_TABLE)), Some("personal"));
        assert_eq!(bind_type_of(Some(ENTERPRISE_TABLE)), Some("enterprise"));
        assert_eq!(bind_type_of(Some("zc_id_subjects")), None);
        assert_eq!(bind_type_of(None), None);
    }

    #[test]
    fn org_table_set_includes_parent_and_entity() {
        for t in [
            ENTERPRISE_TABLE,
            "zc_id_subj-org",
            SUBJECT_PARENT_TABLE,
            "zc_id_entity",
        ] {
            assert!(is_org_table(t), "{t} 应为组织类");
        }
        assert!(!is_org_table(PERSONAL_TABLE));
    }

    #[test]
    fn operator_org_excludes_entity_and_personal() {
        assert!(operator_org_visible(Some(ENTERPRISE_TABLE)));
        assert!(operator_org_visible(Some("zc_id_subj-org")));
        assert!(operator_org_visible(Some(SUBJECT_PARENT_TABLE)));
        assert!(!operator_org_visible(Some("zc_id_entity")));
        assert!(!operator_org_visible(Some(PERSONAL_TABLE)));
        assert!(!operator_org_visible(None));
    }

    #[test]
    fn placeholder_requires_parent_table_and_marker() {
        let marked = serde_json::json!({"subject_binding": true});
        let unmarked = serde_json::json!({});
        assert!(is_placeholder(Some(SUBJECT_PARENT_TABLE), Some(&marked)));
        assert!(!is_placeholder(Some(SUBJECT_PARENT_TABLE), Some(&unmarked)));
        assert!(!is_placeholder(Some(ENTERPRISE_TABLE), Some(&marked)));
        assert!(!is_placeholder(None, Some(&marked)));
    }

    #[test]
    fn idempotency_gate_is_per_binding_kind() {
        assert!(already_bound_for(true, PERSONAL_TABLE));
        assert!(!already_bound_for(true, ENTERPRISE_TABLE));
        assert!(already_bound_for(false, ENTERPRISE_TABLE));
        assert!(already_bound_for(false, "zc_id_subj-org"));
        assert!(!already_bound_for(false, PERSONAL_TABLE));
    }

    #[test]
    fn bound_truth_table() {
        // 实体行存在 ⇒ bound（即使 entity_id 为 null 的历史行不可达，占位逻辑仍由调用方叠加）
        assert!(is_bound(true, Some(SUBJECT_PARENT_TABLE), Some(1), false));
        // 新注册 employee：无 entity、表非空 ⇒ bound（不拦截正常登录）
        assert!(is_bound(false, Some("zc_id_subjects"), None, false));
        // 特权豁免
        assert!(is_bound(false, None, None, true));
        // 无 entity 且表空且非特权 ⇒ 未绑
        assert!(!is_bound(false, None, None, false));
        assert!(!is_bound(false, Some(""), None, false));
    }
}
