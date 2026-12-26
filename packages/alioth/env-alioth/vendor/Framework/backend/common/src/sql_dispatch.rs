//! 静态分发设施 —— 「表名/列位编译期固化」的唯一通道。
//!
//! 判据正本：`openspec/specs/proc-align`「运行时零 catalog 查询与静态 SQL」（change
//! `make-static-sql-dispatch-real`）。本模块把该判据从**词法扫描**落到**机制 + 类型契约**上：
//!
//! 1. **静态通道** —— [`StaticSql`] + [`SqlRegistry`]：键与 SQL 都在编译期固化
//!    （字面量 / `concat!`），运行期只做查表；未登记键 fail-visible（不回落、不静默拼串）。
//!    适用「键集合编译期可枚举」的分发（字典表族 / 标量表族 / 叶表族 / 作用域注册表 …）。
//! 2. **受控动态通道** —— [`DynamicSql`]：模板是**编译期常量**，运行期只填**受校验标识符**
//!    （[`Ident`]）或**设施生成的片段**（[`SqlFragment`]）。适用「运行期来源（API 入参 / URL path /
//!    模型数据 / 生成期模板）+ 编译期常量片段」的装配。
//!
//! 为什么是机制而不是门禁（2026-10-12 用户裁决「把对应的功能做实」）：
//!
//! - `sqlx` 0.9 只接受 `&'static str`；运行期拼装 MUST 显式经 `sqlx::AssertSqlSafe` —— 该逃逸口
//!   就是判据的**唯一破口**。本设施把破口收成**两处类型**：[`StaticSql::as_str`]（无逃逸）与
//!   [`DynamicSql::sql_safe`]（返回已包装类型）。调用点不再直接书写 `AssertSqlSafe`。
//! - 引号与转义（PG 双引号标识符、内嵌 `"` 以 `""` 转义）在本模块**唯一实现**；
//!   调用点 MUST NOT 自行拼引号（旧形态 = 每处手拼，靠 `check-sql-identifier-quote` 事后扫）。
//! - 新增「运行期拼装 SQL 直接进 sqlx 执行口」由 commit 档判据 `raw-sql-escape` 阻断
//!   （**暂存行域、零基线、无行锚定** ⇒ 不产生与本次改动无关的假阳性——这正是旧
//!   `dynamic-table-name` 行锚定棘轮被退役的原因）。
//!
//! 用法（静态通道）：
//!
//! ```ignore
//! const STATUS_DICT_SQL: SqlRegistry<StaticSql> = SqlRegistry {
//!     label: "未知状态字典表",
//!     entries: &[("zc_id_stus-trade", StaticSql::new(concat!("SELECT …"))), …],
//! };
//! let sql = STATUS_DICT_SQL.get(dict_table)?;           // fail-visible
//! sqlx::query_scalar(sql.as_str())                      // &'static str：无需逃逸
//! ```
//!
//! 用法（受控动态通道）：
//!
//! ```ignore
//! let table = Ident::parse(leaf)?;                      // 运行期来源：受校验
//! let pred  = fragment_join("{} ILIKE ANY($1::text[])", " OR ", &cols_ids)?;
//! let sql = DynamicSql::build(TPL, &[SqlPart::Fragment(pred), SqlPart::Ident(table)])?;
//! sqlx::query(sql.sql_safe())                           // 唯一逃逸口，本模块内包装
//! ```

use sqlx::AssertSqlSafe;

use crate::error::AliothError;

// ───────────────────────────── 静态通道 ─────────────────────────────

/// 编译期常量 SQL（`const` 可构造）。运行期零分配、零逃逸。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticSql(&'static str);

impl StaticSql {
    pub const fn new(sql: &'static str) -> Self {
        Self(sql)
    }

    /// 取 `&'static str` —— 直接喂 `sqlx::query*`（sqlx 只接受静态串 ⇒ 天然无逃逸）。
    pub const fn as_str(&self) -> &'static str {
        self.0
    }
}

impl std::fmt::Display for StaticSql {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// 键 → 值的编译期注册表：键集合、SQL 句柄都在编译期固化（`const` 构造，无堆分配）。
///
/// `T` = 句柄类型（[`StaticSql`] 或持有若干静态 SQL 的结构，如 `ScalarTableSql`）。
pub struct SqlRegistry<T: Copy + 'static> {
    /// 未命中时的错误前缀（逐字进 [`UnknownSqlKey`] 的 `Display`）。
    pub label: &'static str,
    /// 登记项（键 MUST 唯一；重复键时 `get` 取首条）。
    pub entries: &'static [(&'static str, T)],
}

impl<T: Copy> SqlRegistry<T> {
    /// 按运行期键查表（未登记 ⇒ [`UnknownSqlKey`]，**不回落、不静默**）。
    pub fn get(&self, key: &str) -> Result<T, UnknownSqlKey> {
        self.entries
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .ok_or_else(|| UnknownSqlKey {
                label: self.label,
                key: key.to_string(),
            })
    }

    /// 是否登记该键（用于「登记集合」自检，不改变 `get` 的失败语义）。
    pub fn contains(&self, key: &str) -> bool {
        self.entries.iter().any(|(k, _)| *k == key)
    }

    /// 登记键集合（顺序 = 声明顺序；自检/文档/测试用）。
    pub fn keys(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.entries.iter().map(|(k, _)| *k)
    }
}

/// 查表未命中（`label` + 运行期键；`Display` = `"{label}: {key}"`，与既有文案逐字一致）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownSqlKey {
    pub label: &'static str,
    pub key: String,
}

impl std::fmt::Display for UnknownSqlKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.label, self.key)
    }
}

impl std::error::Error for UnknownSqlKey {}

impl From<UnknownSqlKey> for AliothError {
    fn from(e: UnknownSqlKey) -> Self {
        AliothError::Internal(e.to_string())
    }
}

// ─────────────────────────── 受控动态通道 ───────────────────────────

/// 受校验标识符（表名 / 列名 / 别名）。
///
/// 校验（构造 MUST 经 [`Ident::parse`]）：非空、≤ 63 字节（PG `NAMEDATALEN - 1`）、无控制字符。
/// **不做字符集白名单**：PG 双引号标识符允许任意字符，安全由「引号 + 转义唯一实现」保证
/// （[`Ident::quoted`]）——白名单会把模型侧新增的合法形态（中文列名等）挡成运行期错误。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ident<'a>(&'a str);

impl<'a> Ident<'a> {
    /// 标识符字节上限（PG `NAMEDATALEN - 1`）。
    pub const MAX_LEN: usize = 63;

    pub fn parse(name: &'a str) -> Result<Self, InvalidIdent> {
        if name.is_empty() {
            return Err(InvalidIdent {
                name: name.to_string(),
                reason: "空标识符",
            });
        }
        if name.len() > Self::MAX_LEN {
            return Err(InvalidIdent {
                name: name.to_string(),
                reason: "标识符超过 63 字节",
            });
        }
        if name.chars().any(char::is_control) {
            return Err(InvalidIdent {
                name: name.to_string(),
                reason: "标识符含控制字符",
            });
        }
        Ok(Self(name))
    }

    pub fn as_str(&self) -> &'a str {
        self.0
    }

    /// PG 双引号字面量（内嵌 `"` 以 `""` 转义）。
    ///
    /// **全仓引号/转义的唯一实现**：调用点 MUST NOT 自行拼引号（旧形态 = 每处手拼）。
    pub fn quoted(&self) -> String {
        let mut out = String::with_capacity(self.0.len() + 2);
        out.push('"');
        for c in self.0.chars() {
            if c == '"' {
                out.push('"');
            }
            out.push(c);
        }
        out.push('"');
        out
    }
}

/// 标识符非法（构造失败面；`Display` = `"非法 SQL 标识符（{reason}）：{name}"`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidIdent {
    pub name: String,
    pub reason: &'static str,
}

impl std::fmt::Display for InvalidIdent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "非法 SQL 标识符（{}）：{}", self.reason, self.name)
    }
}

impl std::error::Error for InvalidIdent {}

impl From<InvalidIdent> for AliothError {
    fn from(e: InvalidIdent) -> Self {
        AliothError::Internal(e.to_string())
    }
}

/// 由设施生成的 SQL 片段（唯一构造口 = 本模块的 [`fragment_join`]；字段私有 ⇒ 外部无法伪造）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlFragment(String);

impl SqlFragment {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 由**设施装配的** SQL（[`DynamicSql`]）取片段 —— 用于把一个受控片段嵌进另一个模板的槽位。
    pub fn of(dynamic: &DynamicSql) -> Self {
        Self(dynamic.as_str().to_string())
    }

    /// **运行期 SQL 文本**片段（DDL 值位 / 类型位：`SET DEFAULT <父表 pg_get_expr(...)>`、
    /// `ADD COLUMN … <类型> <默认> <约束>`、`ALTER COLUMN … TYPE <类型> USING …::<类型>` 等）。
    ///
    /// 这是设施里**唯一**接受「非槽位校验文本」的入口。调用点 MUST：
    /// ① 紧邻注释写明**运行期来源**与「PG DDL 不允许绑定参数」；
    /// ② 能用 `SqlRegistry<StaticSql>`（闭集）/ [`Ident`]（标识符）/ [`SqlLiteral`] / [`SqlPart::Number`]
    ///    表达者 MUST 优先用它们（本入口只兜 DDL 值位的不可绑定面）；
    /// ③ MUST NOT 把用户输入直接送入（来源限模型元数据/闭集词表）。
    /// 审计面 = 本 doc + code review（`raw-sql-escape` 判据只拦 `format!` 直进执行口，不判本入口）。
    pub fn runtime(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

/// 以「单槽模板」重复拼接受校验标识符（例：`"{} ILIKE ANY($1::text[])"` + `" OR "`）。
///
/// `rule` MUST 恰含一个 `{}` 槽位（否则 fail-visible：多槽/无槽都是调用点错误）。
pub fn fragment_join(
    rule: &'static str,
    sep: &'static str,
    idents: &[Ident<'_>],
) -> Result<SqlFragment, SqlBuildError> {
    let slots = rule.matches("{}").count();
    if slots != 1 {
        return Err(SqlBuildError::InvalidRule { rule, slots });
    }
    if idents.is_empty() {
        return Err(SqlBuildError::EmptyIdentList { rule });
    }
    let mut out = String::new();
    for (i, ident) in idents.iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        out.push_str(&render(rule, &[Slot::Ident(*ident)])?);
    }
    Ok(SqlFragment(out))
}

/// 占位符列表片段：`$1, $2, …`（`count` MUST ≥ 1；位序由设施渲染，调用点 MUST NOT 手拼 `$n`）。
pub fn placeholders(count: usize) -> Result<SqlFragment, SqlBuildError> {
    if count == 0 {
        return Err(SqlBuildError::EmptyPlaceholders);
    }
    let mut out = String::new();
    for i in 1..=count {
        if i > 1 {
            out.push_str(", ");
        }
        out.push('$');
        out.push_str(&i.to_string());
    }
    Ok(SqlFragment(out))
}

/// 双槽模板 ×（标识符, 数值）对：`rule` MUST 恰含两个 `{}`（如 `"{} = ${}"`）——
/// 用于 `SET "col" = $N` 类**列赋值列表**（列名受校验 + 位序由设施渲染）。
pub fn fragment_join2(
    rule: &'static str,
    sep: &'static str,
    pairs: &[(Ident<'_>, i64)],
) -> Result<SqlFragment, SqlBuildError> {
    let slots = rule.matches("{}").count();
    if slots != 2 {
        return Err(SqlBuildError::InvalidRule { rule, slots });
    }
    if pairs.is_empty() {
        return Err(SqlBuildError::EmptyIdentList { rule });
    }
    let mut out = String::new();
    for (i, (ident, n)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        out.push_str(&render(rule, &[Slot::Ident(*ident), Slot::Number(*n)])?);
    }
    Ok(SqlFragment(out))
}

/// 片段**列表**拼接（变长）：逐项原样拼、`sep` 分隔 —— 用于 N 个引用投影项等「项数运行期而定」的片段列。
/// 每个部件 MUST 是设施产物（`SqlFragment`）；单项可用 `SqlFragment::of(&DynamicSql)` 组装。
pub fn fragments_join(
    sep: &'static str,
    parts: &[SqlFragment],
) -> Result<SqlFragment, SqlBuildError> {
    if parts.is_empty() {
        return Err(SqlBuildError::EmptyList {
            what: "fragments_join",
        });
    }
    Ok(SqlFragment(
        parts
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join(sep),
    ))
}

/// 字符串**字面量列表**拼接（`'a', 'b'`）—— 用于 `CREATE TYPE … AS ENUM ({values})` 等 DDL 值列表。
pub fn literals_join(
    sep: &'static str,
    values: &[SqlLiteral<'_>],
) -> Result<SqlFragment, SqlBuildError> {
    if values.is_empty() {
        return Err(SqlBuildError::EmptyList {
            what: "literals_join",
        });
    }
    Ok(SqlFragment(
        values
            .iter()
            .map(|v| v.quoted())
            .collect::<Vec<_>>()
            .join(sep),
    ))
}

/// [`DynamicSql::build`] 的槽位实参。
pub enum SqlPart<'a> {
    /// 受校验标识符（渲染为带引号的字面量）。
    Ident(Ident<'a>),
    /// 设施生成的片段（如 [`fragment_join`] 的产物）。
    Fragment(SqlFragment),
    /// **编译期常量片段**（字面量 / `concat!` 产物）——无运行期来源，故无需校验。
    Static(StaticSql),
    /// **数值字面量**（i64 ⇒ 渲染 `{n}`，类型级免注入）。用于 DDL 内无法绑定的数值位
    /// （如 `SET DEFAULT isahl.gen_next_uid(({}))::bigint` 的码值）。
    Number(i64),
    /// **字符串字面量**（单引号包裹，内嵌 `'` 双写）——用于 DDL 内无法绑定的**值位**
    /// （如 `CHECK (col != '…')`）；构造 MUST 经 [`SqlLiteral::parse`]（校验：非 NUL/无控制字符）。
    Literal(SqlLiteral<'a>),
}

/// 受校验的 SQL 字符串字面量值（值位；DDL 内无法使用绑定参数时的唯一受控通道）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SqlLiteral<'a>(&'a str);

impl<'a> SqlLiteral<'a> {
    pub fn parse(value: &'a str) -> Result<Self, InvalidIdent> {
        if value.contains('\0') || value.chars().any(char::is_control) {
            return Err(InvalidIdent {
                name: value.to_string(),
                reason: "字面量含控制字符",
            });
        }
        Ok(Self(value))
    }

    /// 渲染为 PG 字符串字面量（`'` 双写）。
    pub fn quoted(&self) -> String {
        let escaped = self.0.replace('\'', "''");
        format!("'{escaped}'")
    }
}

enum Slot<'a> {
    Ident(Ident<'a>),
    Fragment(SqlFragment),
    Static(StaticSql),
    Number(i64),
    Literal(SqlLiteral<'a>),
}

fn render(template: &'static str, parts: &[Slot<'_>]) -> Result<String, SqlBuildError> {
    let slots = template.matches("{}").count();
    if slots != parts.len() {
        return Err(SqlBuildError::SlotCount {
            template,
            expected: slots,
            found: parts.len(),
        });
    }
    let mut out = String::with_capacity(template.len() + parts.len() * 16);
    let mut rest = template;
    for part in parts {
        let (head, tail) = rest
            .split_once("{}")
            .expect("槽位数已核对：剩余模板 MUST 仍含槽位");
        out.push_str(head);
        match part {
            Slot::Ident(i) => out.push_str(&i.quoted()),
            Slot::Fragment(f) => out.push_str(f.as_str()),
            Slot::Static(s) => out.push_str(s.as_str()),
            Slot::Number(n) => out.push_str(&n.to_string()),
            Slot::Literal(l) => out.push_str(&l.quoted()),
        }
        rest = tail;
    }
    out.push_str(rest);
    Ok(out)
}

/// 运行期装配的 SQL：[`StaticSql`] 模板（编译期常量）+ 受控槽位 ⇒ 文本可审计、可复现。
#[derive(Clone, Debug)]
pub struct DynamicSql(String);

impl DynamicSql {
    /// 按模板槽位顺序装配。槽位数 MUST 等于 `parts.len()`（不等 ⇒ fail-visible：
    /// 静默错位会产出**语义错误**的 SQL，比报错危险得多）。
    pub fn build(template: &'static str, parts: &[SqlPart<'_>]) -> Result<Self, SqlBuildError> {
        let slots: Vec<Slot<'_>> = parts
            .iter()
            .map(|p| match p {
                SqlPart::Ident(i) => Slot::Ident(*i),
                SqlPart::Fragment(f) => Slot::Fragment(f.clone()),
                SqlPart::Static(s) => Slot::Static(*s),
                SqlPart::Number(n) => Slot::Number(*n),
                SqlPart::Literal(l) => Slot::Literal(*l),
            })
            .collect();
        render(template, &slots).map(Self)
    }

    /// 装配结果文本（审计/日志/测试用）。
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// **唯一逃逸口**：把装配结果包装为 `sqlx` 的 `SqlSafeStr` 载体。
    ///
    /// 调用点 MUST 经本函数（或静态通道的 [`StaticSql::as_str`]），MUST NOT 直接书写
    /// `sqlx::AssertSqlSafe`（commit 档判据 `raw-sql-escape` 阻断新增直写）。
    pub fn sql_safe(&self) -> AssertSqlSafe<&str> {
        AssertSqlSafe(self.0.as_str())
    }
}

impl std::fmt::Display for DynamicSql {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 已审核执行脚本 SQL（`model-request-landing` 专用）。
///
/// 整段文本来自**人工接受**的模型申请 `execution` 计划，不是业务代码拼装；调用点 MUST NOT
/// 直接书写 `sqlx::AssertSqlSafe`，统一经本类型。仅允许 `model_request_apply.rs` 的
/// `/land` 执行面使用；其他业务代码仍 MUST 走 `StaticSql` / `DynamicSql`。
#[derive(Clone, Debug)]
pub struct ApprovedScriptSql(String);

impl ApprovedScriptSql {
    pub fn new(sql: impl Into<String>) -> Self {
        Self(sql.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 唯一逃逸口（本设施内包装）；调用点 MUST NOT 直写 `AssertSqlSafe`。
    pub fn sql_safe(&self) -> AssertSqlSafe<&str> {
        AssertSqlSafe(self.0.as_str())
    }
}

impl std::fmt::Display for ApprovedScriptSql {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 装配失败（模板/槽位契约破裂；**全部 fail-visible**，无静默降级）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlBuildError {
    /// 模板槽位数与实参个数不等。
    SlotCount {
        template: &'static str,
        expected: usize,
        found: usize,
    },
    /// 片段模板槽位数 != 1。
    InvalidRule { rule: &'static str, slots: usize },
    /// 片段模板未收到任何标识符。
    EmptyIdentList { rule: &'static str },
    /// [`placeholders`] 收到 0（空占位符列表不是合法 SQL 片段）。
    EmptyPlaceholders,
    /// 列表拼接类入口收到空列表（`what` = 入口名）。
    EmptyList { what: &'static str },
}

impl std::fmt::Display for SqlBuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SqlBuildError::SlotCount {
                template,
                expected,
                found,
            } => write!(
                f,
                "SQL 模板槽位数不符（模板 {} 个 / 实参 {} 个）：{template}",
                expected, found
            ),
            SqlBuildError::InvalidRule { rule, slots } => {
                write!(f, "片段模板 MUST 恰含一个槽位（实测 {} 个）：{rule}", slots)
            }
            SqlBuildError::EmptyIdentList { rule } => {
                write!(f, "片段模板未收到标识符：{rule}")
            }
            SqlBuildError::EmptyPlaceholders => {
                write!(f, "占位符列表 MUST 至少 1 个（空列表不是合法 SQL 片段）")
            }
            SqlBuildError::EmptyList { what } => {
                write!(f, "{what} 收到空列表（MUST 至少 1 项）")
            }
        }
    }
}

impl std::error::Error for SqlBuildError {}

impl From<SqlBuildError> for AliothError {
    fn from(e: SqlBuildError) -> Self {
        AliothError::Internal(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REG: SqlRegistry<StaticSql> = SqlRegistry {
        label: "未知状态字典表",
        entries: &[
            (
                "zc_id_stus-trade",
                StaticSql::new("SELECT 1 FROM isahl.\"a\""),
            ),
            (
                "zc_id_stus-contract",
                StaticSql::new("SELECT 1 FROM isahl.\"b\""),
            ),
        ],
    };

    #[test]
    fn number_literal_and_list_slots_render() {
        // 数值位（DDL 内无法绑定）：`gen_next_uid((65025)::bigint)`
        let sql = DynamicSql::build(
            "ALTER TABLE isahl.{} ALTER COLUMN id SET DEFAULT isahl.gen_next_uid(({})::bigint)",
            &[
                SqlPart::Ident(Ident::parse("zc_id_x").unwrap()),
                SqlPart::Number(65025),
            ],
        )
        .unwrap();
        assert_eq!(
            sql.as_str(),
            "ALTER TABLE isahl.\"zc_id_x\" ALTER COLUMN id SET DEFAULT isahl.gen_next_uid((65025)::bigint)"
        );
        // 字符串字面量位（DDL 内无法绑定）：`CHECK (table_name != 'x')`
        assert_eq!(SqlLiteral::parse("a'b").unwrap().quoted(), "'a''b'");
        let sql2 = DynamicSql::build(
            "ADD CONSTRAINT {} CHECK (table_name != {}) NOT VALID",
            &[
                SqlPart::Ident(Ident::parse("tmp_c").unwrap()),
                SqlPart::Literal(SqlLiteral::parse("test_poison").unwrap()),
            ],
        )
        .unwrap();
        assert_eq!(
            sql2.as_str(),
            "ADD CONSTRAINT \"tmp_c\" CHECK (table_name != 'test_poison') NOT VALID"
        );
        assert!(SqlLiteral::parse("a\nb").is_err());
        // 占位符列表 + 列赋值列表
        assert_eq!(placeholders(3).unwrap().as_str(), "$1, $2, $3");
        assert!(placeholders(0).is_err());
        let cols = ["a", "b"].map(|c| Ident::parse(c).unwrap());
        let assign = fragment_join2("{} = ${}", ", ", &[(cols[0], 1), (cols[1], 2)]).unwrap();
        assert_eq!(assign.as_str(), "\"a\" = $1, \"b\" = $2");
        // 片段组合（设施装配 → 片段槽）
        let inner = DynamicSql::build("{} WHERE x = $1", &[SqlPart::Ident(cols[0])]).unwrap();
        let outer = DynamicSql::build(
            "SELECT * FROM isahl.{} WHERE {}",
            &[
                SqlPart::Ident(Ident::parse("zc_id_t").unwrap()),
                SqlPart::Fragment(SqlFragment::of(&inner)),
            ],
        )
        .unwrap();
        assert_eq!(
            outer.as_str(),
            "SELECT * FROM isahl.\"zc_id_t\" WHERE \"a\" WHERE x = $1"
        );
    }

    #[test]
    fn list_join_and_runtime_fragment() {
        // 变长片段列（N 引用投影项：单项 = Literal + Ident 组成 DynamicSql → 片段 → 列表拼接）
        let item = DynamicSql::build(
            "{} , isahl.{}",
            &[
                SqlPart::Literal(SqlLiteral::parse("lk").unwrap()),
                SqlPart::Ident(Ident::parse("zc_id_ord-land").unwrap()),
            ],
        )
        .unwrap();
        let joined =
            fragments_join(", ", &[SqlFragment::of(&item), SqlFragment::of(&item)]).unwrap();
        assert_eq!(
            joined.as_str(),
            "'lk' , isahl.\"zc_id_ord-land\", 'lk' , isahl.\"zc_id_ord-land\""
        );
        assert!(fragments_join(", ", &[]).is_err());
        // 字面量列表（ENUM 值列表）
        let vals = ["draft", "in_review"].map(|v| SqlLiteral::parse(v).unwrap());
        assert_eq!(
            literals_join(", ", &vals).unwrap().as_str(),
            "'draft', 'in_review'"
        );
        assert!(literals_join(", ", &[]).is_err());
        // 运行期文本片段（DDL 值位唯一入口）
        let rt = SqlFragment::runtime("EXISTS (SELECT 1)".to_string());
        assert_eq!(rt.as_str(), "EXISTS (SELECT 1)");
    }

    #[test]
    fn static_registry_hit_and_miss() {
        assert_eq!(
            REG.get("zc_id_stus-trade").unwrap().as_str(),
            "SELECT 1 FROM isahl.\"a\""
        );
        assert!(REG.contains("zc_id_stus-contract"));
        assert_eq!(REG.keys().count(), 2);
        let err = REG.get("zc_id_stus-nope").unwrap_err();
        assert_eq!(err.to_string(), "未知状态字典表: zc_id_stus-nope");
        assert!(matches!(
            AliothError::from(err),
            AliothError::Internal(ref m) if m == "未知状态字典表: zc_id_stus-nope"
        ));
    }

    #[test]
    fn ident_validation_closes_injection_surface() {
        assert!(Ident::parse("zc_id_stus-trade").is_ok());
        assert!(Ident::parse("notice").is_ok());
        assert!(Ident::parse("").is_err());
        assert!(Ident::parse(&"x".repeat(Ident::MAX_LEN + 1)).is_err());
        assert!(Ident::parse("a\nb").is_err());
        assert!(Ident::parse("a\0b").is_err());
    }

    #[test]
    fn ident_quoting_escapes_embedded_quote() {
        assert_eq!(
            Ident::parse("zc_id_stus-trade").unwrap().quoted(),
            "\"zc_id_stus-trade\""
        );
        // 内嵌 `"` 双写：`a"b` → `"a""b"`（PG 规则）
        assert_eq!(Ident::parse("a\"b").unwrap().quoted(), "\"a\"\"b\"");
    }

    #[test]
    fn fragment_join_quotes_and_joins() {
        let cols = ["notice", "comments"].map(|c| Ident::parse(c).unwrap());
        let f = fragment_join("{} ILIKE ANY($1::text[])", " OR ", &cols).unwrap();
        assert_eq!(
            f.as_str(),
            "\"notice\" ILIKE ANY($1::text[]) OR \"comments\" ILIKE ANY($1::text[])"
        );
        assert!(fragment_join("{} {}", " OR ", &cols).is_err());
        assert!(fragment_join("{}", " OR ", &[]).is_err());
    }

    #[test]
    fn dynamic_sql_builds_and_pins_text() {
        let table = Ident::parse("zc_id_stan-air-faa-article").unwrap();
        let lc = Ident::parse("_t_").unwrap();
        let sql = DynamicSql::build(
            "SELECT * FROM isahl.{} WHERE {}::text = $1 LIMIT $2",
            &[SqlPart::Ident(table), SqlPart::Ident(lc)],
        )
        .unwrap();
        assert_eq!(
            sql.as_str(),
            "SELECT * FROM isahl.\"zc_id_stan-air-faa-article\" WHERE \"_t_\"::text = $1 LIMIT $2"
        );
        // 槽位数不符 ⇒ fail-visible（不静默错位）
        assert!(matches!(
            DynamicSql::build("SELECT {}", &[]),
            Err(SqlBuildError::SlotCount {
                expected: 1,
                found: 0,
                ..
            })
        ));
        assert!(matches!(
            DynamicSql::build("SELECT 1", &[SqlPart::Ident(table)]),
            Err(SqlBuildError::SlotCount {
                expected: 0,
                found: 1,
                ..
            })
        ));
    }

    #[test]
    fn dynamic_sql_sql_safe_carries_text() {
        let sql = DynamicSql::build("SELECT 1", &[]).unwrap();
        let safe = sql.sql_safe();
        assert_eq!(safe.0, "SELECT 1");
    }
}
