//! SQL 文本中的客户端变量占位扫描（平台**单源**）。
//!
//! 用途：判定一份种子/迁移 SQL 是否依赖客户端变量注入（`-v name=value`）。
//! 消费方：
//! 1. Gateway 启动重放 `Gateway/backend/src/seed/ns_seed.rs`——含占位的文件**跳过**进程内
//!    `raw_sql` 重放（无客户端变量可注入），归脚本链（`seed-{ns}-all.sh` / `Deploy/{ns}/scripts/start.sh`）；
//! 2. Meta 种子中心逐文件应用 `Meta/backend/src/model_publish/seeds.rs`——含占位的文件先解析变量实值
//!    再注入，未知变量 fail-fast。
//!
//! **判定口径 = 客户端自身的替换规则，唯一正本 = PostgreSQL `src/fe_utils/psqlscan.l`**：
//! 替换规则（`:{variable_char}+`、`:'{variable_char}+'`、`:"{variable_char}+"`、`:\{\?{variable_char}+\}`）
//! 全部只挂在 `INITIAL` 状态 ⇒ 引号态 / 注释态 / 美元引用态内**不发生替换**（本模块逐一建模）：
//! `xq`/`xe`/`xus`（单引号字面量，含前缀 `E`/`N`）、`xb`/`xh`（`B'…'`/`X'…'`）、`xd`/`xui`
//! （双引号标识符，含 `U&"…"`）、`xdolq`（`$tag$…$tag$`）、`xc`（`/* … */`，可嵌套）、
//! `--` 行注释（lexer 的 `{whitespace}` 面）。另：`"\\"[;:]` ⇒ `\:` / `\;` 是**受保护的冒号**，不算占位。
//!
//! **判定面 MUST 为单源（本模块）**：朴素子串匹配（`content.contains(":'")`）无词法上下文
//! ⇒ 把字符串字面量里的 `'app:' || v.code`（实测 `Pre-Proc/WZ/seed/seed-wz-app-visibility.sql:29`）
//! 判成占位 ⇒ 该文件每次启动被跳过 ⇒ 自愈链断裂（App OA 在重建库上必丢）。
//!
//! 已声明边界（**不**建模、且**不影响判定**）：
//! - 跨行字符串续接（`{quotecontinue}`：闭合引号 + 含换行的空白 + `'` 视为同一字面量）——续接窗口内
//!   只可能是空白/注释，不含 `:` ⇒ 与逐字面量扫描给出同一判定；
//! - 反斜杠转义按 `standard_conforming_strings = on`（服务端默认）建模：普通 `'…'` 中 `\` 为普通字符，
//!   仅 `E'…'` / `U&'…'` 前缀串内 `\` 具有转义语义。

/// 扫描 SQL 文本中的客户端变量占位（`:'name'` / `:"name"` / `:name` / `:{?name}` 四形态），
/// 去重**保序**返回变量名。
pub fn scan_vars(content: &str) -> Vec<String> {
    /// 词法状态（对齐 psqlscan.l 的 exclusive states）
    #[derive(Clone, Copy)]
    enum St {
        /// `INITIAL`
        Code,
        /// `--` 行注释
        LineComment,
        /// `xc`：`/* … */`，深度计数（PostgreSQL 块注释可嵌套）
        BlockComment(u32),
        /// `xq`/`xe`/`xus`：单引号字面量；`escape` = 反斜杠具转义语义（`E'…'` / `U&'…'`）
        Quoted { escape: bool },
        /// `xd`/`xui`：双引号标识符
        Ident,
        /// `xdolq`：`$tag$ … $tag$`（`start`/`len` 指向开定界符）
        DollarQuoted { start: usize, len: usize },
    }

    let b = content.as_bytes();
    let mut vars: Vec<String> = Vec::new();
    let mut st = St::Code;
    let mut i = 0usize;

    while i < b.len() {
        match st {
            St::LineComment => {
                if b[i] == b'\n' {
                    st = St::Code;
                }
                i += 1;
            }
            St::BlockComment(depth) => {
                if starts(b, i, b"/*") {
                    st = St::BlockComment(depth + 1);
                    i += 2;
                } else if starts(b, i, b"*/") {
                    st = if depth <= 1 {
                        St::Code
                    } else {
                        St::BlockComment(depth - 1)
                    };
                    i += 2;
                } else {
                    i += 1;
                }
            }
            St::Quoted { escape } => {
                if b[i] == b'\'' {
                    if starts(b, i, b"''") {
                        i += 2;
                    } else {
                        st = St::Code;
                        i += 1;
                    }
                } else if escape && b[i] == b'\\' {
                    i = (i + 2).min(b.len());
                } else {
                    i += 1;
                }
            }
            St::Ident => {
                if b[i] == b'"' {
                    if starts(b, i, b"\"\"") {
                        i += 2;
                    } else {
                        st = St::Code;
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            St::DollarQuoted { start, len } => {
                if b[i] == b'$' && i + len <= b.len() && b[i..i + len] == b[start..start + len] {
                    st = St::Code;
                    i += len;
                } else {
                    i += 1;
                }
            }
            St::Code => {
                if starts(b, i, b"--") {
                    st = St::LineComment;
                    i += 2;
                    continue;
                }
                if starts(b, i, b"/*") {
                    st = St::BlockComment(1);
                    i += 2;
                    continue;
                }
                // `"\\"[;:]`：受保护的冒号/分号（客户端按字面发出，不做替换）
                if b[i] == b'\\' && i + 1 < b.len() && (b[i + 1] == b':' || b[i + 1] == b';') {
                    i += 2;
                    continue;
                }
                if b[i] == b'\'' {
                    st = St::Quoted { escape: false };
                    i += 1;
                    continue;
                }
                if b[i] == b'"' {
                    st = St::Ident;
                    i += 1;
                    continue;
                }
                // 前缀串（前缀字符不得是标识符字符——flex 最长匹配会把 `…e'` 的 `e` 归入标识符）
                let prev_is_ident = i > 0 && is_ident_char(b[i - 1]);
                if i + 1 < b.len() && b[i + 1] == b'\'' && !prev_is_ident {
                    match b[i] {
                        b'e' | b'E' => {
                            st = St::Quoted { escape: true };
                            i += 2;
                            continue;
                        }
                        b'b' | b'B' | b'x' | b'X' | b'n' | b'N' => {
                            st = St::Quoted { escape: false };
                            i += 2;
                            continue;
                        }
                        _ => {}
                    }
                }
                if i + 2 < b.len()
                    && (b[i] == b'u' || b[i] == b'U')
                    && b[i + 1] == b'&'
                    && !prev_is_ident
                {
                    if b[i + 2] == b'\'' {
                        st = St::Quoted { escape: true };
                        i += 3;
                        continue;
                    }
                    if b[i + 2] == b'"' {
                        st = St::Ident;
                        i += 3;
                        continue;
                    }
                }
                if b[i] == b'$' {
                    if let Some(len) = dollar_delim_len(b, i) {
                        st = St::DollarQuoted { start: i, len };
                        i += len;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                if b[i] == b':' {
                    // `{typecast}` = `::` 是**单个词法单元**（flex 最长匹配）⇒ 两个冒号一并消费，
                    // 否则第二个冒号会把类型名（`:int`、`:jsonb`…）误判为占位。
                    if starts(b, i, b"::") {
                        i += 2;
                        continue;
                    }
                    if let Some(next) = scan_placeholder(content, b, i, &mut vars) {
                        i = next;
                        continue;
                    }
                }
                i += 1;
            }
        }
    }
    vars
}

/// `INITIAL` 状态下 `:` 起头的四种占位形态。命中则压入 `vars` 并返回下一扫描位置。
fn scan_placeholder(content: &str, b: &[u8], i: usize, vars: &mut Vec<String>) -> Option<usize> {
    let push = |vars: &mut Vec<String>, name: &str| {
        if !name.is_empty() && !vars.iter().any(|v| v == name) {
            vars.push(name.to_string());
        }
    };
    // `:'name'` / `:"name"`：**必须闭合**（客户端对未闭合形态 `yyless(1)` 退回字面量处理 ⇒ 非占位）
    if i + 1 < b.len() && (b[i + 1] == b'\'' || b[i + 1] == b'"') {
        let closer = b[i + 1];
        let mut j = i + 2;
        while j < b.len() && is_var_char(b[j]) {
            j += 1;
        }
        if j > i + 2 && j < b.len() && b[j] == closer {
            push(vars, &content[i + 2..j]);
            return Some(j + 1);
        }
        return None;
    }
    // `:{?name}`
    if starts(b, i, b":{?") {
        let mut j = i + 3;
        while j < b.len() && is_var_char(b[j]) {
            j += 1;
        }
        if j > i + 3 && j < b.len() && b[j] == b'}' {
            push(vars, &content[i + 3..j]);
            return Some(j + 1);
        }
        return None;
    }
    // `:name`
    let mut j = i + 1;
    while j < b.len() && is_var_char(b[j]) {
        j += 1;
    }
    if j > i + 1 {
        push(vars, &content[i + 1..j]);
        return Some(j);
    }
    None
}

fn starts(b: &[u8], i: usize, pat: &[u8]) -> bool {
    i + pat.len() <= b.len() && &b[i..i + pat.len()] == pat
}

/// `{variable_char}` = `[A-Za-z\200-\377_0-9]`（字节级，对齐 psqlscan.l）
fn is_var_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

/// `{ident_start}{ident_cont}` 的字符集（`ident_cont` 含 `$`）——用于前缀串的最长匹配判定
fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// `{dolqdelim}` = `\$({dolq_start}{dolq_cont}*)?\$`：命中返回定界符长度（含两端 `$`）
fn dollar_delim_len(b: &[u8], i: usize) -> Option<usize> {
    if b[i] != b'$' {
        return None;
    }
    let mut j = i + 1;
    if j < b.len() && (b[j].is_ascii_alphabetic() || b[j] == b'_' || b[j] >= 0x80) {
        j += 1;
        while j < b.len() && (is_var_char(b[j])) {
            j += 1;
        }
    }
    if j < b.len() && b[j] == b'$' {
        Some(j - i + 1)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::scan_vars;

    fn vars(content: &str) -> Vec<String> {
        scan_vars(content)
    }

    /// 回归（已登记缺陷）：字符串字面量 `'app:' || v.code` 不是占位
    /// （实测来源 `Pre-Proc/WZ/seed/seed-wz-app-visibility.sql:29`）
    #[test]
    fn string_literal_colon_quote_is_not_placeholder() {
        let sql = "SELECT 'app:' || v.code, pc.id FROM isahl.zc_id_prog-ctx v;";
        assert!(vars(sql).is_empty());
        // 同行内真占位仍应报出（不因误报修复而整体失明）
        let mixed = "SELECT 'app:' || :code, :'owner_id'::bigint FROM t;";
        assert_eq!(
            vars(mixed),
            vec!["code".to_string(), "owner_id".to_string()]
        );
    }

    /// 四种形态均识别 + 去重保序
    #[test]
    fn all_four_forms_dedupe_keep_order() {
        let sql = "UPDATE t SET a = :'isahl_id'::bigint, b = :threshold, c = :\"col\", d = :{?opt}, e = :'isahl_id';";
        assert_eq!(
            vars(sql),
            vec![
                "isahl_id".to_string(),
                "threshold".to_string(),
                "col".to_string(),
                "opt".to_string()
            ]
        );
    }

    /// `::` 转型不算变量
    #[test]
    fn casts_are_not_variables() {
        assert!(vars("SELECT 1::int, 'r'::\"char\", x::text FROM t;").is_empty());
    }

    /// 注释（行 / 块，含嵌套）与字符串内不算——含 2026-09-07 实证误报面
    /// （注释「覆盖 NS:Alioth」、`split_part(a.notice, ':', 1)`、`'http://x:8080'`）
    #[test]
    fn comments_and_strings_are_not_placeholders() {
        let sql = "-- 目标: 覆盖 NS:Alioth (App: ai-xxx)\n\
                   /* :'blocked' /* 嵌套 :inner */ 仍注释 */\n\
                   SELECT split_part(a.notice, ':', 1), 'http://x:8080' FROM t WHERE y = :'real_var';";
        assert_eq!(vars(sql), vec!["real_var".to_string()]);
    }

    /// 双引号标识符内不算；`''` / `""` 转义不破坏扫描状态
    #[test]
    fn identifiers_and_escapes() {
        assert!(vars("SELECT \"odd:name\" FROM t;").is_empty());
        let sql = "SELECT 'it''s :ok', \"we\"\"ird :no\" FROM t WHERE z = :yes;";
        assert_eq!(vars(sql), vec!["yes".to_string()]);
    }

    /// `xdolq`：美元引用体内不发生替换（此前为「保守仍报出」的残留误报面）
    #[test]
    fn dollar_quoted_bodies_are_opaque() {
        let sql = "DO $fn$ BEGIN PERFORM ':blocked', :'also_blocked'; END $fn$; SELECT :real;";
        assert_eq!(vars(sql), vec!["real".to_string()]);
        let anon = "DO $$ BEGIN RAISE NOTICE 'x:''y'; END $$; SELECT :after_tagged;";
        assert_eq!(vars(anon), vec!["after_tagged".to_string()]);
        // 定界符必须完全相同：内层 `$x$` 不会关掉 `$y$`
        let nested = "SELECT $y$ inner $x$ :'still_inside' $y$ , :outside;";
        assert_eq!(vars(nested), vec!["outside".to_string()]);
    }

    /// `xe`：`E'…'` 内反斜杠转义引号不结束字面量（普通 `'…'` 按 std_strings=on 不转义）
    #[test]
    fn escape_strings_honor_backslash() {
        assert!(vars(r"SELECT E'a\':b' FROM t;").is_empty());
        assert!(vars(r"SELECT e'\\:x' FROM t;").is_empty());
        // 前缀字符属标识符时不算前缀（flex 最长匹配）：`abce'…'` 是标识符 + 普通字面量
        assert_eq!(vars(r"SELECT abce':x' FROM t;"), Vec::<String>::new());
        // 非转义字面量按 std_strings=on：`'\'` 即闭合，其后的 `:` 是代码
        assert_eq!(
            vars(r"SELECT '\' :after FROM t;"),
            vec!["after".to_string()]
        );
    }

    /// `B'…'` / `X'…'` / `N'…'` 内不算；`xui`/`xus` 的 `U&"…"` / `U&'…'` 亦不算
    #[test]
    fn prefixed_literals_and_unicode_identifiers() {
        assert!(vars("SELECT B'01:x', X'AB:x', N'p:q' FROM t;").is_empty());
        assert!(vars("SELECT U&\"\\0041:x\" FROM t;").is_empty());
        assert!(vars("SELECT U&'\\0041:x' FROM t;").is_empty());
    }

    /// `"\\"[;:]`：`\:` / `\;` 是受保护的字面冒号，不产生占位
    #[test]
    fn escaped_colon_is_protected() {
        assert!(vars("SELECT \\:notvar, \\; FROM t;").is_empty());
        assert_eq!(
            vars("SELECT true \\: literal, :real FROM t;"),
            vec!["real".to_string()]
        );
    }

    /// 未闭合的引号形态不是占位（客户端 `yyless(1)` 退回字面量处理）
    #[test]
    fn unterminated_quoted_forms_are_not_placeholders() {
        assert!(vars("SELECT :'unterminated FROM t;").is_empty());
        assert!(vars("SELECT :\"unterminated FROM t;").is_empty());
        assert!(vars("SELECT :{?unterminated FROM t;").is_empty());
        // 空名 `:''`：变量字符集要求至少 1 位
        assert!(vars("SELECT :'' FROM t;").is_empty());
    }
}
