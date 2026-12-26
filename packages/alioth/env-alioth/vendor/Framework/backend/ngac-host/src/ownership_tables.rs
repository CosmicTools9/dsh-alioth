//! 资源类型 → 生命周期物理表映射（属权/创建者派生点查表参解析单源）。
//!
//! 为什么需要进程级注册表：`isahl.zc_id_lifecycle` 是 PostgreSQL 继承父表（实测 1482 子表 /
//! 2628 继承边）——按 id 查询父表会展开全部子表 Append（规划 ~0.6s、执行 ~0.03–2.8s），
//! 绝不能出现在判定热路径。既有 `narrow-ngac-ownership-hot-path` 仅把 type→table 随
//! `/api/ngac/pdp/evaluate` HTTP 请求传递，覆盖不到 handler 内层门
//! （`common::permissions::require_resource_access`）、`common::ngac_org` 的 unscoped 读径与
//! SSO `pip`/`explain` 等进程内调用方；本模块让组合根在启动期把全量 `ResourceRegistry`
//! 快照发布到共享只读映射，所有调用方统一经 [`resolve_ownership_table`] 解析。
//!
//! 解析序：显式 `explicit`（请求覆盖/调用方已判定表）→ 进程注册表 → `resource_type`
//! 本身为合法 `zc_id_*` 表名（覆盖 knowledge / ai-agent 等以物理表名作 resource_type 的
//! 调用面）→ `None`（DB 函数 fail-closed 返回空集；MUST NOT 回退全继承族扫描）。

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

static OWNERSHIP_TABLES: LazyLock<RwLock<HashMap<String, String>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn map() -> &'static RwLock<HashMap<String, String>> {
    &OWNERSHIP_TABLES
}

/// 幂等 upsert 资源类型→物理表（组合根发布注册表时一次装载；不删除既有条目，
/// 允许 Gateway 组合根（ns 全量）与 SSO 独立启动（平台默认集）任意顺序合并）。
pub fn register_ownership_tables<I>(pairs: I)
where
    I: IntoIterator<Item = (String, String)>,
{
    let Ok(mut guard) = map().write() else {
        return;
    };
    for (resource_type, table) in pairs {
        if resource_type.is_empty() || table.is_empty() {
            continue;
        }
        guard.insert(resource_type, table);
    }
}

/// 进程注册表查询（`resource_type` 为下划线形，与 `ResourceRegistry` 键一致）。
pub fn ownership_table_for(resource_type: &str) -> Option<String> {
    map().read().ok()?.get(resource_type).cloned()
}

/// `^zc_id_[A-Za-z0-9_-]+$` 字符级判定（与 `lifecycle_own_res` DB 白名单同口径）。
fn is_lifecycle_table_candidate(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("zc_id_") else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 解析属权/创建者派生点查的物理表名。
///
/// 解析序：显式 `explicit` → 进程注册表 [`ownership_table_for`] → `resource_type` 本身为
/// 合法 `zc_id_*` 表名。全部不可得 ⇒ `None`（DB 函数 `lifecycle_own_res` 空集 fail-closed）。
pub fn resolve_ownership_table(resource_type: &str, explicit: Option<&str>) -> Option<String> {
    if let Some(t) = explicit.map(str::trim).filter(|t| !t.is_empty()) {
        return Some(t.to_string());
    }
    if let Some(t) = ownership_table_for(resource_type) {
        return Some(t);
    }
    if is_lifecycle_table_candidate(resource_type) {
        return Some(resource_type.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(rt: &str, table: &str) {
        register_ownership_tables([(rt.to_string(), table.to_string())]);
    }

    #[test]
    fn explicit_table_wins() {
        reg("zz-ownmap-explicit", "zc_id_subj-position");
        assert_eq!(
            resolve_ownership_table("zz-ownmap-explicit", Some("zc_id_process")).as_deref(),
            Some("zc_id_process")
        );
        assert_eq!(
            resolve_ownership_table("zz-ownmap-explicit", None).as_deref(),
            Some("zc_id_subj-position")
        );
    }

    #[test]
    fn registered_type_resolves_and_unknown_is_none() {
        reg("zz-ownmap-pos", "zc_id_subj-position");
        assert_eq!(
            resolve_ownership_table("zz-ownmap-pos", None).as_deref(),
            Some("zc_id_subj-position")
        );
        assert_eq!(resolve_ownership_table("zz-ownmap-absent", None), None);
        // 空/空白显式表参不构成有效覆盖 ⇒ 回落注册表解析
        assert_eq!(
            resolve_ownership_table("zz-ownmap-pos", Some("  ")).as_deref(),
            Some("zc_id_subj-position")
        );
    }

    #[test]
    fn resource_type_as_table_name_fallback() {
        assert_eq!(
            resolve_ownership_table("zc_id_zzmap-contract", None).as_deref(),
            Some("zc_id_zzmap-contract")
        );
        assert_eq!(resolve_ownership_table("positions", None), None);
        assert_eq!(resolve_ownership_table("zc_id_bad table", None), None);
    }
}
