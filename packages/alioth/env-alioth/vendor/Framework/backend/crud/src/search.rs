//! 关键词检索谓词单源。
//!
//! 声明面 = [`AliothDbEntity::SEARCH_COLUMNS`]；值预处理与转义 = `common::search`。
//! 本模块只负责把「列 + 关键词」组装成一段安全的 SQL 谓词——SQL 面实现只此一处，
//! 其他读径（含服务自建仓储）MUST 复用，MUST NOT 内联拼接 `'%' || $1 || '%'`
//! 或自行内联转义。

use crate::entity::AliothDbEntity;
use common::search::{fold_search_term, like_pattern};

/// 构造检索谓词：`(<列归一> ILIKE '<pat>' ESCAPE '\' OR …)`。
///
/// 列归一 = `lower(regexp_replace(<col>::text, '[-_\s　]+', '', 'g'))`（剥离空白/连字符/
/// 下划线，含全角空格）；词归一 = [`fold_search_term`]（小写 + 同款剥离 + 全角→半角）。
/// 两侧同规则 ⇒ `cta demo` / `ＣＴＡ－ＤＥＭＯ` 均命中 `CTA-DEMO-SYS-01`；CJK 不受影响。
/// `columns` 为空或关键词归一后为空 ⇒ `None`（调用方不追加谓词，行为与历史一致）。
/// 列名来自实体 `&'static [&'static str]` 声明（编译期常量）⇒ 不作转义；
/// 关键词经 `like_pattern` 转义（`\` `%` `_`），另将 `'` 转义为 `''`（本处是字面量 SQL）。
pub fn search_predicate(columns: &[&str], raw: &str) -> Option<String> {
    let query = fold_search_term(raw);
    if columns.is_empty() || query.is_empty() {
        return None;
    }
    let pattern = like_pattern(&query).replace('\'', "''");
    let conditions: Vec<String> = columns
        .iter()
        .map(|col| {
            format!(
                "lower(regexp_replace({col}::text, '[-_\\s　]+', '', 'g')) ILIKE '{pattern}' ESCAPE '\\'"
            )
        })
        .collect();
    Some(format!("({})", conditions.join(" OR ")))
}

/// 实体声明（`E::SEARCH_COLUMNS`）驱动的检索谓词。
pub fn entity_search_predicate<E: AliothDbEntity>(raw: &str) -> Option<String> {
    search_predicate(E::SEARCH_COLUMNS, raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_inputs_yield_none() {
        assert!(search_predicate(&["notice"], "   ").is_none());
        assert!(search_predicate(&[], "abc").is_none());
    }

    #[test]
    fn predicate_normalizes_columns_and_folds_term() {
        let p = search_predicate(&["notice", "code"], "CTA demo").unwrap();
        assert!(p.contains("lower(regexp_replace(notice::text"), "got {p}");
        assert!(p.contains(" OR lower(regexp_replace(code::text"), "got {p}");
        assert!(p.contains("'%ctademo%'"), "got {p}");
    }

    #[test]
    fn wildcards_still_escape_after_folding() {
        let p = search_predicate(&["notice"], "100%").unwrap();
        assert!(p.contains("'%100\\%%'"), "got {p}");
    }

    #[test]
    fn fullwidth_and_quote_fold_and_escape() {
        // 全角Ａ→半角 a；引号 '' 转义保留
        let p = search_predicate(&["notice"], "Ａo'brien_1").unwrap();
        assert!(p.contains("'%ao''brien1%'"), "got {p}");
    }

    #[test]
    fn regex_wrapper_stripped_after_fold() {
        // 顺序 = 折叠（fold_search_term）→ 剥离包裹（like_pattern 内 strip_regex_wrapper）→ 转义：
        // "/a b/" 折叠成 "/ab/" 后仍是合法包裹，剥离得 ab。
        let p = search_predicate(&["notice"], "/a b/").unwrap();
        assert!(p.contains("'%ab%'"), "got {p}");
    }
}
