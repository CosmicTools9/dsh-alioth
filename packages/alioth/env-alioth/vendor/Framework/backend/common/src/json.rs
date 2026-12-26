//! JSON 值级工具（模型声明面改名等场景共用）。
//!
//! 语义边界：只替换**字符串值恰好等于 `old`** 的节点（递归对象/数组），
//! 键名与自由文本保持原样。非字符串节点（数字/布尔/null）不参与。

/// 递归把 JSON 中等于 `old` 的字符串值替换为 `new`，返回替换次数。
///
/// 调用方负责判定「是否值得扫描」（如 `strpos(config::text, old) > 0`），
/// 本函数不做子串匹配：`old` 必须与字符串值整体相等。
pub fn replace_string_values(value: &mut serde_json::Value, old: &str, new: &str) -> usize {
    match value {
        serde_json::Value::String(s) if s == old => {
            *s = new.to_string();
            1
        }
        serde_json::Value::Object(map) => map
            .values_mut()
            .map(|v| replace_string_values(v, old, new))
            .sum(),
        serde_json::Value::Array(arr) => arr
            .iter_mut()
            .map(|v| replace_string_values(v, old, new))
            .sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::replace_string_values;
    use serde_json::json;

    #[test]
    fn replaces_exact_string_values_recursively() {
        let mut value = json!({
            "inherits": ["old_table", "other"],
            "nested": { "target_table": "old_table" },
            "approx": "old_table_2",
            "count": 1,
        });
        let replaced = replace_string_values(&mut value, "old_table", "new_table");
        assert_eq!(replaced, 2);
        assert_eq!(
            value,
            json!({
                "inherits": ["new_table", "other"],
                "nested": { "target_table": "new_table" },
                "approx": "old_table_2",
                "count": 1,
            })
        );
    }

    #[test]
    fn does_not_touch_keys() {
        let mut value = json!({ "old_table": "value" });
        assert_eq!(
            replace_string_values(&mut value, "old_table", "new_table"),
            0
        );
        assert_eq!(value, json!({ "old_table": "value" }));
    }
}
