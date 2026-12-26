//! 逐消息业务对象引用（`linked_work`）与审计目标标识的**唯一**归一实现。
//!
//! 载体 = 既有 `isahl_auth.chat_message_meta.structured` 的 `linked_work` 键（**零 DDL**：
//! `isahl` 冻结、`chat_message_meta` 已有该 JSONB 且既有语义就是逐消息 durable 结构化数据）。
//! 线协议 = 请求**顶层** `linked_work`，与 `attachments` / `knowledge_refs` 同通道
//! （`gateway-chat-context :: chat-payload-single-channel`）；MUST NOT 内嵌 `context`——
//! 会话快照是整层替换语义，内嵌即历史轮次失去引用且污染「当前页面上下文」prompt 段。
//!
//! HTTP 与 WS 两路 MUST 调用本模块同一函数，MUST NOT 各写一份判定。

use serde_json::{json, Value};

/// 审计 metadata 内 `target_ids` 的上界。超出即截断并**如实标注**——审计 JSON 载荷有界
/// 是既有纪律（同族先例：容器日志摘要 ≤40 行、工具注记物理总长 ≤600 字符）。
pub const MAX_AUDIT_TARGET_IDS: usize = 20;

/// 引用键名（落库形态，单一深度）。
pub const STRUCTURED_KEY: &str = "linked_work";

/// 归一入站 `linked_work`。
///
/// - `Ok(None)`：未声明或显式 null —— **合法缺席**，与「关联已删除」可分（后者不落键）。
/// - `Ok(Some(v))`：规范形态，只含 `table` 与 `id` 两键（其余键一律剥除）。
/// - `Err(reason)`：非法形状，调用方 MUST warn 携原因并整体丢弃（不落半成品、不猜测补全）。
///
/// `id` MUST 是数字串：JSON number 形态到达时精度可能已在客户端 `JSON.parse` 处丢失
/// （`gen_next_uid` 可超 `Number.MAX_SAFE_INTEGER`），此处 MUST NOT 以「补救」名义
/// 接受数值——拒绝并把原因交给调用方才是诚实口径。
pub fn normalize_linked_work(raw: Option<&Value>) -> Result<Option<Value>, &'static str> {
    let Some(value) = raw else { return Ok(None) };
    if value.is_null() {
        return Ok(None);
    }
    let obj = value.as_object().ok_or("linked_work 必须是对象")?;
    let table = obj
        .get("table")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or("table 必须是非空字符串")?;
    let id = obj
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or("id 必须是数字串（MUST NOT 数值化）")?;
    // `id` 已是 `&str`（上文 as_str + 数字串校验）⇒ 序列化为字符串，无数值化面；
    // 模式 A 扫描面无类型信息（见 check-id-json-precision.ts 头注自愈局限），故行尾豁免。
    Ok(Some(json!({ "table": table, "id": id }))) // id-json-ok
}

/// 把引用并入既有 `structured` JSONB。
///
/// 注意 `save_meta` 的 upsert 对 `structured` 是 **`COALESCE(EXCLUDED, 既有)`**（非键级
/// 合并）——传入值即整列终态，故 `base` MUST 已携带本轮其余 structured 键。
pub fn merge_into_structured(base: Option<Value>, linked_work: Option<Value>) -> Option<Value> {
    let Some(linked_work) = linked_work else {
        return base;
    };
    let mut merged = match base {
        Some(Value::Object(map)) => Value::Object(map),
        Some(other) => other,
        None => json!({}),
    };
    if let Some(map) = merged.as_object_mut() {
        map.insert(STRUCTURED_KEY.to_string(), linked_work);
    }
    Some(merged)
}

/// 审计目标标识的出向形态：string 数组 + 真实总数 + 截断事实。
#[derive(Debug, PartialEq, Eq)]
pub struct AuditTargets {
    pub ids: Vec<String>,
    pub total: usize,
    pub truncated: bool,
}

/// 内部执行路径用 `Vec<i64>`（既有签名），出向审计 MUST 转 string 形态而非直塞数值。
pub fn format_audit_targets(ids: &[i64]) -> AuditTargets {
    AuditTargets {
        ids: ids
            .iter()
            .take(MAX_AUDIT_TARGET_IDS)
            .map(|id| id.to_string())
            .collect(),
        total: ids.len(),
        truncated: ids.len() > MAX_AUDIT_TARGET_IDS,
    }
}

/// 审计 metadata 的 `target_ids` 相关三键（`target_count` 恒为真实总数）。
pub fn target_ids_metadata(targets: &AuditTargets) -> Vec<(String, Value)> {
    let mut fields = vec![
        ("target_ids".to_string(), json!(targets.ids)),
        ("target_count".to_string(), json!(targets.total)),
    ];
    if targets.truncated {
        fields.push(("target_ids_truncated".to_string(), json!(true)));
    }
    fields
}

/// durable 引用的有界回看条数（与 `memory_scope::ACTION_LOOKBACK` 同族口径：
/// MUST NOT 无界扫历史）。
pub const REFERENCE_LOOKBACK: i64 = 50;

/// 读会话内**最近一次声明**的 durable 对象引用（审计归属面）。
///
/// 只有用户消息会写 `linked_work`（`render_message` 亦不外露 user 侧 structured），
/// 故命中即为该会话最近一次声明；读径复用既有逐消息 durable 通道
/// （`chat_message_meta.structured`），MUST NOT 回落会话级快照——快照是整层替换语义，
/// 回落即把「本轮谈论的对象」偷换成「最后一轮谈论的对象」。
pub async fn latest_declared_reference(
    pool: &sqlx::PgPool,
    session_id: i64,
) -> Result<Option<Value>, String> {
    let rows: Vec<Value> = sqlx::query_scalar(
        r#"SELECT cm.structured
             FROM isahl."zc_id_msgs-chat_ai" m
             JOIN isahl_auth.chat_message_meta cm ON cm.msg_id = m.id
            WHERE m.fk_thread = $1 AND m.deleted_at IS NULL AND cm.structured IS NOT NULL
            ORDER BY m.created_at DESC, m.id DESC
            LIMIT $2"#,
    )
    .bind(session_id)
    .bind(REFERENCE_LOOKBACK)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("read linked work reference failed: {}", e))?;
    Ok(rows.into_iter().find_map(|structured| {
        structured
            .get(STRUCTURED_KEY)
            .filter(|v| !v.is_null())
            .cloned()
    }))
}

/// 一次动作审计的归属载荷。
///
/// 收束为结构体而非逐项加参：`audit_action_execution` 原签名已含 8 个形参
/// （靠 `clippy::too_many_arguments` 豁免），再加目标集与引用会把它推成参数堆——
/// 归属事实本就成组出现，收束后调用点与判定面同形。
#[derive(Debug)]
pub struct ActionAttribution<'a> {
    pub session_id: i64,
    pub action_id: &'a str,
    pub user_id: i64,
    pub action_type: &'a str,
    pub target_ids: &'a [i64],
    pub confirmed: bool,
    /// 该会话最近一次 durable 对象引用（缺席 ⇒ None，MUST NOT 写 null 占位）。
    pub linked_work: Option<Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_reference_with_string_id() {
        // 超安全整数的 id 逐字保留（数值化即丢精度）
        let raw = json!({"table": "zc_id_oper-approve", "id": "9007199254740993"});
        let normalized = normalize_linked_work(Some(&raw))
            .expect("valid")
            .expect("present");
        assert_eq!(normalized["id"], json!("9007199254740993"));
        assert_eq!(normalized["table"], json!("zc_id_oper-approve"));
    }

    #[test]
    fn absent_reference_is_legal_absence() {
        assert_eq!(normalize_linked_work(None).unwrap(), None);
        assert_eq!(normalize_linked_work(Some(&Value::Null)).unwrap(), None);
        // 缺席 ⇒ structured 不被无谓改写
        assert_eq!(merge_into_structured(None, None), None);
    }

    #[test]
    fn rejects_malformed_reference_without_guessing() {
        for raw in [
            json!({"table": "", "id": "12"}),
            json!({"id": "12"}),
            json!({"table": "t", "id": "abc"}),
            json!({"table": "t", "id": 12}),
            json!({"table": "t"}),
            json!("zc_id_oper-approve/12"),
        ] {
            assert!(
                normalize_linked_work(Some(&raw)).is_err(),
                "非法形状 MUST 报错而非猜测：{raw}"
            );
        }
    }

    #[test]
    fn strips_keys_beyond_table_and_id() {
        let raw = json!({
            "table": "zc_id_oper-approve",
            "id": "42",
            "amount": 120000,
            "phone": "13800000000",
            "status_label": "已审批",
        });
        let normalized = normalize_linked_work(Some(&raw)).unwrap().unwrap();
        let map = normalized.as_object().expect("object");
        assert_eq!(map.len(), 2, "MUST 只含 table 与 id 两键：{normalized}");
        assert!(map.contains_key("table") && map.contains_key("id"));
    }

    #[test]
    fn formats_bounded_string_target_ids() {
        let ids: Vec<i64> = (1i64..=(MAX_AUDIT_TARGET_IDS as i64 + 5)).collect();
        let targets = format_audit_targets(&ids);
        assert_eq!(targets.ids.len(), MAX_AUDIT_TARGET_IDS);
        assert_eq!(targets.total, ids.len(), "计数 MUST 是真实总数");
        assert!(targets.truncated, "超界 MUST 如实标注");
        assert_eq!(targets.ids[0], "1");

        let small = format_audit_targets(&[7, 8]);
        assert!(!small.truncated);
        assert_eq!(small.total, 2);
        let fields = target_ids_metadata(&small);
        assert!(
            !fields.iter().any(|(k, _)| k == "target_ids_truncated"),
            "未超界 MUST NOT 写截断标记"
        );
    }

    #[test]
    fn merge_preserves_other_structured_keys() {
        let base = json!({"actions": [{"id": "a1"}]});
        let linked = normalize_linked_work(Some(&json!({"table": "t", "id": "9"})))
            .unwrap()
            .unwrap();
        let merged = merge_into_structured(Some(base), Some(linked)).unwrap();
        assert_eq!(merged["actions"][0]["id"], json!("a1"));
        assert_eq!(merged[STRUCTURED_KEY]["id"], json!("9"));
    }
}
