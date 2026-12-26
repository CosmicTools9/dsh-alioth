//! AliothDbEntity trait
//!
//! 声明实体元数据，是 QueryBuilder 和 AliothRepository 的入口约束。

use serde::Serialize;
use sqlx::FromRow;

/// 可标识 trait，用于有 ID 的实体
pub trait Identifiable {
    fn id(&self) -> i64;
}

/// 敏感列声明——DTO json_path + 物理列 + 可选标量引用表
///
/// `scalar_table` 非空时（如 `zc_id_scal-price`），`_sensitive` 值为标量解析结果
/// `{ "value": <mark::text>, "unit": <unit.notice> }`（`value` 为精确文本 JSON string，
/// 对齐 DTO 标量值形态，见 common::scalar）；为 `None` 时返回物理列裸值。
pub struct SensitiveColumn {
    /// DTO json_path（前端字段名，如 "price"）
    pub dto: &'static str,
    /// 物理列名（与 SELECT_FIELDS 一致，如 "qk_price"）
    pub column: &'static str,
    /// 标量引用表（qk_* 指向的 zc_id_scal-* 表）；非标量引用为 None
    pub scalar_table: Option<&'static str>,
}

/// Alioth 标准实体 trait
///
/// 模块为每个 CRUD 实体实现此 trait，向框架声明物理表结构和行为约定。
///
/// # 约定
/// - `table_name()`: 完整物理表名，如 `"isahl.zc_id_production"` 或 `r#"isahl."zc_id_stor-plc-warehouse""#`
/// - `SELECT_FIELDS`: 显式字段列表，禁止 `*`
/// - `SOFT_DELETE`: 为 `true` 时，QueryBuilder 自动追加 `deleted_at IS NULL`
/// - `HAS_AUDIT`: 为 `true` 时，QueryBuilder 在软删除中自动注入 `updated_by_id`
/// - `SENSITIVE_COLUMNS`: 敏感列组——声明后 SELECT 恒带 `_sensitive` jsonb 投影列
///   （NGAC 列级裁剪通道，见 reference::build_sensitive_suffix）。
///   空 = 不启用列级裁剪，SELECT 形态与历史一致（零回归）。
///   声明后 struct MUST 含 `#[sqlx(default)] _sensitive: Option<serde_json::Value>` 字段。
pub trait AliothDbEntity:
    Identifiable + for<'r> FromRow<'r, sqlx::postgres::PgRow> + Send + Sync + Unpin + Serialize
{
    /// 完整物理表名
    fn table_name() -> &'static str;

    const SELECT_FIELDS: &'static str;
    const ENTITY_NAME: &'static str;
    const SOFT_DELETE: bool = true;
    const HAS_AUDIT: bool = false;
    /// NGAC 资源类型显式声明（**空串 = 未声明**，按 [`ENTITY_NAME`](Self::ENTITY_NAME) 历史派生
    /// `ENTITY_NAME.replace('-', "_") + "s"`）。
    ///
    /// 非空 = 显式 override：直接采用声明值（`-` → `_` 归一），**不追加 `s`**——用于无法由
    /// 「实体名 + s」表达的资源（集合名词如 `causal_evidence`、`-ch` 复数如
    /// `archive_batches`）。哨兵是空串而非「与 ENTITY_NAME 相等」，因此 override 值可以
    /// 与 ENTITY_NAME 相同。消费点唯一 = `handler::ngac_resource_name`。
    const NGAC_RESOURCE_TYPE: &'static str = "";
    const SENSITIVE_COLUMNS: &'static [SensitiveColumn] = &[];
    /// Optional coordinate discriminator WHERE clause for entities sharing a DB table.
    /// When set, this raw SQL fragment (without "AND") is appended to every list/get query.
    const COORDINATE_FILTER: &'static str = "";
    /// 实体行作用域谓词（可选，静态 SQL 片段，无 "AND" 前缀）：坐标三元组**之外**的行级
    /// 判别——用于同表同坐标下还要区分「业务行 vs 系统事实行」的实体
    /// （如框架 `common::plan_execution::record_slice_flip` 落在 even-alert 的 `code='flip-<plan_id>'` 行）。
    ///
    /// 与 `COORDINATE_FILTER` 的关系：后者判「本实体占表中哪一段」（走 code→ZUID 参数化快路径），
    /// 本常量判「该段内哪些行属于本实体」（恒以**原文**拼接，不经参数化）。四读径一致生效：
    /// list/count/搜索（`build_where_sql`）、`get`、`get_refs`、NGAC 活动作用域 id 集
    /// （`activity::entity_scope_ids`）——读径口径必须同源，否则会「列表过滤、单条可读」分裂。
    ///
    /// MUST NOT 含用户输入 / 绑定占位符（`$n`）：原文拼接，含占位符会错位 `param_idx` 与
    /// `visible_ids` 绑定顺序（NGAC_SPEC 行级过滤绑定顺序条款）；门禁
    /// `scripts/check/check-entity-row-filter.ts`。默认空 = 不追加（零回归）。
    const ROW_FILTER: &'static str = "";
    /// 本体坐标声明（**写径唯一坐标来源**，change forbid-empty-coordinates）：
    /// 持有 dk 列的实体（lifecycle 叶表）写径 MUST 声明完整三元组，
    /// 缺失/残缺 → 写入被拒（`handler::resolve_dk_ctx` fail-closed；旧 warn+NULL 与
    /// 旧请求头坐标旁路已移除——coordinates 不是前端请求数据）。
    /// 无 dk 列实体不声明即不受影响。声明值为坐标 **code**（scene/factor/function
    /// 维度 code，如 "YA"/"FBA"/"↓_EE"），运行时经 ontology-binding 按 code 解析 ZUID
    /// （BACKEND_FRAMEWORK §7.3.3 2026-08-12 裁定：禁硬编码 ZUID；code 跨 dev/pre/prod
    /// 稳定；坐标语义归模型中心）。
    const DK_SCENE: Option<&'static str> = None;
    const DK_FACTOR: Option<&'static str> = None;
    const DK_FUNCTION: Option<&'static str> = None;
    fn trigger_table_name() -> &'static str {
        let name = Self::table_name();
        let name = name
            .strip_prefix("isahl.")
            .or_else(|| name.strip_prefix("isahl_auth."))
            .unwrap_or(name);
        name.trim_matches('"')
    }

    /// 关键词检索列声明（物理列名，可带表别名前缀，如 `"notice"` / `"s.code"`）。
    ///
    /// 声明（非空）后，泛型列表读径自动消费 `ListQuery.search`（`?search=`）：
    /// 对声明列做 `col::text ILIKE '%<转义>%'` 的 OR 组合（转义与谓词单源 = `crate::search`）。
    /// 默认空 = 不可检索——读径 SQL 与历史逐字一致（零回归）。
    const SEARCH_COLUMNS: &'static [&'static str] = &[];

    /// DTO 字段名 → SQL 列名映射表
    /// 当前端 filter_field 使用 DTO 字段名（如 ck_cate_biz）而 SQL 列名含连字符（"ck_cate-biz"）时使用。
    fn column_renames() -> Vec<(&'static str, &'static str)> {
        vec![]
    }
}
