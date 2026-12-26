//! DSL 表达式校验（DMN-assist cell 校验，fail-closed，唯一引擎 Rhai）。
//!
//! 本文件原为 LLM 装配单实现全集；装配面（build_llm_service / map_provider /
//! load_llm_service / load_llm_service_for_capability / extract_json / 未配置
//! 哨兵）已于 change `move-llm-assembly-to-llm-crate` 迁入 llm crate
//! （`llm::assist`）——三域消费方统一从彼取，MUST NOT 再经本模块取装配面。
//! 本模块仅保留审批域的 DSL 强校验（依赖 runtime_engine）。

/// 表达式强校验（fail-closed，唯一引擎 Rhai）：严格变量模式 —— 语法错、引用
/// 标识符不在已知键集、或调用**未登记自由函数**即失败（`validate_all`：语法 + 标识符 +
/// 白名单三层；白名单单一真相源 = `runtime-engine/expression/builtins.json`）。
/// 已知键 = 变量清单 ∪ 结构键（`_refs` 引用容器 / `entityId` / `ctx` 恒可见）；
/// `ctx["k"]` 索引形态天然通过（ctx 为已知键）。
pub fn validate_dsl_expression(expression: &str, context_fields: &[String]) -> (bool, Vec<String>) {
    let mut known: Vec<String> = context_fields.to_vec();
    known.push("_refs".to_string());
    known.push("entityId".to_string());
    known.push("ctx".to_string());
    match runtime_engine::RhaiExpressionEngine::new().validate_all(expression, &known) {
        Ok(()) => (true, Vec::new()),
        Err(e) => (false, vec![e]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn valid_expression_passes() {
        let (valid, errors) = validate_dsl_expression(
            "amount > 5000 && code == \"VIP\"",
            &fields(&["amount", "code"]),
        );
        assert!(valid, "合法表达式应通过: {errors:?}");
    }

    #[test]
    fn unknown_field_fail_closed() {
        let (valid, errors) = validate_dsl_expression("amount > 100", &fields(&["total"]));
        assert!(!valid, "引用未知字段必须 fail-closed");
        assert!(!errors.is_empty(), "失败必须带可读错误");
    }

    #[test]
    fn unregistered_free_function_fail_closed() {
        // LLM 产出的表达式若调用未登记函数，运行期必 `Function not found` ⇒ 写入前拦下
        let (valid, errors) =
            validate_dsl_expression("median([1, 2, 3]) > 0", &fields(&["amount"]));
        assert!(!valid, "未登记自由函数必须 fail-closed");
        assert!(
            errors.iter().any(|e| e.contains("median")),
            "错误须指名函数: {errors:?}"
        );
        // 受控白名单内函数放行（白名单单一真相源 = builtins.json）
        let (ok, errs) = validate_dsl_expression("sum([1, 2, 3]) > 0", &fields(&["amount"]));
        assert!(ok, "白名单内函数应通过: {errs:?}");
    }

    #[test]
    fn refs_member_path_accepted() {
        // `_refs` 恒为已知键（引用容器）；子键以索引语法表达（D2 契约）
        let (valid, errors) = validate_dsl_expression(
            "_refs[\"ck_category\"][\"notice\"] == \"合同类\"",
            &fields(&["amount"]),
        );
        assert!(valid, "_refs 成员路径应通过: {errors:?}");
    }

    #[test]
    fn hyphen_key_via_ctx_index() {
        // 含连字符的模型列 MUST 经 `ctx["…"]` 索引语法（裸名在 Rhai 中解析为减法）
        let (valid, errors) = validate_dsl_expression("ctx[\"act-group\"] == 1", &fields(&[]));
        assert!(valid, "ctx 索引语法应通过: {errors:?}");
        let (bare, _) = validate_dsl_expression("act-group == 1", &fields(&["act-group"]));
        assert!(!bare, "裸连字符标识符 MUST NOT 通过（D2 契约）");
    }
}
