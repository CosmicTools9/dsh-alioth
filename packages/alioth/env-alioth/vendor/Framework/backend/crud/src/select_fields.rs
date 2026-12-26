//! `SELECT_FIELDS` 投影名解析——列表读径字段校验的声明面来源之一。
//!
//! [`crate::entity::AliothDbEntity::SELECT_FIELDS`] 是逗号分隔的投影列表（单表直拼
//! `SELECT <SELECT_FIELDS> FROM <table> AS e`），形态含：物理列（`id` / `e.notice` /
//! `"ck_cate-biz"`）、`AS` 别名（`notice AS name`）、子查询或函数投影（`(SELECT …) AS fk_approve`）、
//! `concat!` 宏展开与跨行续行。本模块只提取**可被查询方当作字段名引用的投影名**：
//! `AS` 之后的别名，或无别名时的简单列名（去表别名前缀、去双引号）；非简单表达式不登记。
//!
//! 用途 = [`crate::query_builder::QueryBuilder`] 的列表字段校验（change
//! `fix-crud-list-field-validation`）：过滤 / 排序字段的合法集合 = 物理列 ∪ 本投影名 ∪
//! `column_renames()` 键 ∪ `SEARCH_COLUMNS`。解析结果只影响「不是物理列」的名字 ⇒
//! 解析误差不会误伤任何已可工作的字段。
//!
//! 手写扫描（括号深度 + 双引号感知），不使用正则（`NO_REGEX_FOR_PARSING.md`）。

/// 解析 `SELECT_FIELDS`，返回可引用的投影名（保持声明顺序，去重）。
pub fn projections(select_fields: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in split_top_level(select_fields) {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let name = match top_level_as_pos(item) {
            // 顶层 ` AS ` 之后 = 别名（可带双引号）
            Some(pos) => simple_name(item[pos + " AS ".len()..].trim()),
            None => simple_name(item),
        };
        if let Some(name) = name {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// 按深度 0、双引号之外的逗号切分顶层投影项。
fn split_top_level(s: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_quote = false;
    for ch in s.chars() {
        match ch {
            '"' => {
                in_quote = !in_quote;
                cur.push(ch);
            }
            '(' if !in_quote => {
                depth += 1;
                cur.push(ch);
            }
            ')' if !in_quote => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            ',' if !in_quote && depth == 0 => items.push(std::mem::take(&mut cur)),
            _ => cur.push(ch),
        }
    }
    items.push(cur);
    items
}

/// 顶层（深度 0、双引号之外）最后一个 ` AS ` 的起始空白偏移；无则 `None`。
fn top_level_as_pos(item: &str) -> Option<usize> {
    let bytes = item.as_bytes();
    let mut depth = 0usize;
    let mut in_quote = false;
    let mut hit = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if in_quote {
            if c == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' => in_quote = true,
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b' ' | b'\t' | b'\n' | b'\r' if depth == 0 && i > 0 => {
                if let Some(kw) = bytes.get(i + 1..i + 3) {
                    let is_as = kw == b"AS" || kw == b"as" || kw == b"As" || kw == b"aS";
                    if is_as && bytes.get(i + 3) == Some(&b' ') {
                        hit = Some(i);
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    hit
}

/// 简单列名：`ident` / `alias.ident`，标识符可带双引号（内部 `""` 为转义）；返回去装饰的名。
/// 表达式 / 函数 / 子查询 / 尾随内容 ⇒ `None`。
fn simple_name(s: &str) -> Option<String> {
    let s = s.trim();
    let (head, rest) = take_identifier(s)?;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let (column, tail) = take_identifier(after_dot.trim_start())?;
        return tail.trim().is_empty().then_some(column);
    }
    rest.trim().is_empty().then_some(head)
}

/// 取开头一个标识符（带双引号或裸），返回（去引号的名, 余下文本）。
fn take_identifier(s: &str) -> Option<(String, &str)> {
    if let Some(after) = s.strip_prefix('"') {
        let bytes = after.as_bytes();
        let mut out = String::new();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                if bytes.get(i + 1) == Some(&b'"') {
                    out.push('"');
                    i += 2;
                    continue;
                }
                return Some((out, &after[i + 1..]));
            }
            let ch = after[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
        // 未闭合的双引号
        return None;
    }
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(s.len());
    let first = s.chars().next()?;
    if end == 0 || !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    Some((s[..end].to_string(), &s[end..]))
}

#[cfg(test)]
mod tests {
    use super::projections;

    fn names(src: &str) -> Vec<String> {
        projections(src)
    }

    #[test]
    fn plain_columns_in_declared_order() {
        assert_eq!(names("id, notice, code"), ["id", "notice", "code"]);
        assert_eq!(
            names("created_at, updated_at, id"),
            ["created_at", "updated_at", "id"]
        );
    }

    #[test]
    fn table_alias_prefix_and_quoted_hyphen_columns_are_undecorated() {
        assert_eq!(
            names(r#"e.id, e.notice, "ck_cate-wh", "ck_cate-biz", e."_f_""#),
            ["id", "notice", "ck_cate-wh", "ck_cate-biz", "_f_"]
        );
        // `subject.rs` 形态（普通字符串里的 `\"` 编译后即 `"`）：审计列 + 带引号的 `_f_` / `_t_`
        let subject = "created_at, updated_at, id, created_by_id, notice, t_color_, deleted_at, code, \"_f_\", \"_t_\", dk_scene";
        assert_eq!(
            names(subject),
            [
                "created_at",
                "updated_at",
                "id",
                "created_by_id",
                "notice",
                "t_color_",
                "deleted_at",
                "code",
                "_f_",
                "_t_",
                "dk_scene"
            ]
        );
    }

    #[test]
    fn as_alias_wins_over_source_column() {
        assert_eq!(names("id, notice AS name, code"), ["id", "name", "code"]);
        assert_eq!(names("id, notice as name"), ["id", "name"]);
        assert_eq!(
            names(r#"mark AS value, "ck_cate-biz" AS category"#),
            ["value", "category"]
        );
    }

    #[test]
    fn subquery_alias_is_registered_but_its_inner_columns_are_not() {
        let src = "id, code, (SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe \
                   JOIN isahl.\"zc_id_even-approve\" ea ON ea.id = oe.ref_right \
                   WHERE oe.ref_left = e.id ORDER BY oe.created_at LIMIT 1) AS fk_approve, created_at";
        assert_eq!(names(src), ["id", "code", "fk_approve", "created_at"]);
    }

    #[test]
    fn bare_expressions_are_not_registered() {
        // 无别名的函数 / 括号表达式：不登记（其内部列名不是可引用的投影名）
        assert_eq!(names("id, to_jsonb(e), COUNT(*)"), ["id"]);
        // `CAST(x AS text)` 的 `AS` 在括号内 ⇒ 不是别名
        assert_eq!(names("id, CAST(qk_date AS text)"), ["id"]);
        // 有别名的函数项 ⇒ 只登记别名
        assert_eq!(names("id, COALESCE(a, b) AS c"), ["id", "c"]);
    }

    #[test]
    fn identifier_containing_as_is_not_mistaken_for_alias() {
        assert_eq!(names("qk_as_of, has_asset"), ["qk_as_of", "has_asset"]);
    }

    #[test]
    fn multiline_and_concat_expanded_shapes_parse() {
        // `identity-org/src/models.rs:874` 形态（原始字符串 + 子查询 + 带引号连字符列）
        let src = r#"id, code, notice, comments, fk_operator, fk_subject, (SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe JOIN isahl."zc_id_even-approve" ea ON ea.id = oe.ref_right AND ea.deleted_at IS NULL WHERE oe.ref_left = e.id AND oe.deleted_at IS NULL ORDER BY oe.created_at LIMIT 1) AS fk_approve, qk_arrived, qk_work_duration, "ck_cate-wh", "ck_cate-biz", created_at, updated_at, deleted_at"#;
        let got = names(src);
        assert_eq!(got.len(), 14, "got {got:?}");
        assert_eq!(&got[..4], ["id", "code", "notice", "comments"]);
        assert!(got.iter().any(|n| n == "fk_approve") && got.iter().any(|n| n == "ck_cate-wh"));
        // `models.rs:2411` 形态：表别名前缀 + 跨行
        let multi = "e.id, e.notice, e.code, e.comments, e.ck_category, e.created_at,\n       e.updated_at, e.deleted_at";
        assert_eq!(
            names(multi),
            [
                "id",
                "notice",
                "code",
                "comments",
                "ck_category",
                "created_at",
                "updated_at",
                "deleted_at"
            ]
        );
    }

    #[test]
    fn duplicates_collapse_keeping_first_position_and_input_order() {
        assert_eq!(
            names("id, notice, id, notice AS name, notice"),
            ["id", "notice", "name"]
        );
    }

    #[test]
    fn quoted_identifier_with_escaped_quote_and_empty_input() {
        assert_eq!(names(r#""a""b", id"#), ["a\"b", "id"]);
        assert!(names("").is_empty());
        assert!(names("   ").is_empty());
        // 未闭合双引号 ⇒ 其后的逗号都在引号内、整串不可信 ⇒ 不登记（该名不会被判合法 ⇒ 走 400）
        assert!(names(r#""broken, id"#).is_empty());
    }
}
