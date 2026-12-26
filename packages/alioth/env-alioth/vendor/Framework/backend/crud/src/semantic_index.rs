//! crud::semantic_index — 字段级业务语义投影索引（编译期固化，产物驱动）
//!
//! 数据来源链（与 `relation_index.rs` 同族；change `add-ai-semantic-context-projection` D1）：
//!   DB（`isahl_meta.meta_field_semantics` 的 approved+effective 行 ⇄ `meta_business_terms`
//!   ⇄ `meta_fields.config->enum_values`）
//!     → `scripts/generate-semantic-index.ts`（生成器；approved-only 过滤在生成器内强制）
//!     → `Framework/backend/crud/semantic-index.tsv`（**版本化产物**，入库，头部带 `model_version`）
//!     → `crud/build.rs`（编译期解析；零 build-dependencies；转义还原）
//!     → `$OUT_DIR/semantic_index_generated.rs`（`SEMANTIC_ENTRIES` / `SEMANTIC_INDEX_MODEL_VERSION`）
//!     → 本文件 `include!`（见下方「生成物段」）
//!
//! 语义边界（change `add-business-metadata-provenance-review` 契约的投影侧）：
//! pending/rejected/被替换行**永不出现在产物里**；无 effective 行 ⇒ 消费方 MUST 报
//! `unavailable`，MUST NOT 回读 `meta_fields.description` 兜底、MUST NOT 生成补齐文本。
//! 本索引是**对既有字段的 enrichment**，不是第二份关系面——关系拓扑唯一来源仍是
//! `relation_index::RELATION_EDGES`。
//!
//! 消费：ai-agent `query_schema` 工具的 per-field 语义块（app 运行时零 `isahl_meta` 查询）。

/// 业务术语（编译期从 semantic-index.tsv 注入；与 `meta_business_terms` 单源对齐）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticTerm {
    pub name: &'static str,
    pub definition: &'static str,
    pub synonyms: &'static [&'static str],
}

/// 值域条目：`code` = 合法存储值（MUST 保真，丢 code 即静默错答源）；`label` = 显示名
/// （模型侧纯 code 数组形态下 `label == code`，不虚构显示名）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticEnumValue {
    pub code: &'static str,
    pub label: &'static str,
}

/// 字段语义条目（编译期从 semantic-index.tsv 注入；按 `(collection, field)` 码元序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticEntry {
    /// 表名（= `meta_collections.table_name` = `meta_field_semantics.collection_name`）。
    pub collection: &'static str,
    /// 列名（= `meta_fields.name` = `meta_field_semantics.field_name`）。
    pub field: &'static str,
    /// approved+effective 的业务口径描述。
    pub description: &'static str,
    /// 来源等级：`deterministic` / `catalog_existing` / `ai_generated` / `ai_inferred` /
    /// `steward_edited` / `steward_specified`。
    pub source_level: &'static str,
    /// 关联业务术语（按 name 码元序）。
    pub terms: &'static [SemanticTerm],
    /// 值域（保留模型声明序——枚举序是声明语义的一部分）。
    pub enum_values: &'static [SemanticEnumValue],
}

// ── 生成物段（编译期由 build.rs 从 semantic-index.tsv 注入；MUST NOT 在本文件内联数组）──
// SEMANTIC_ENTRIES: 全量条目，按 (collection, field) 码元序
// SEMANTIC_INDEX_MODEL_VERSION: 产物绑定的模型发布版本（如 "v10.0.48"）
include!(concat!(env!("OUT_DIR"), "/semantic_index_generated.rs"));

// ── 手写稳定代码（非生成物）──────────────────────────────────────────────
// 生成物只提供上方数组与版本常量；查询函数与测试由本段手工维护。

/// Look up one field's governed semantics (approved + effective only, by construction).
pub fn lookup_semantic(collection: &str, field: &str) -> Option<&'static SemanticEntry> {
    // Rust `str` 序 = UTF-8 字节序，产物序 = JS 码元序（UTF-16）——两者对 ASCII 一致；
    // 产物键为 PG 标识符（ASCII 面），生成器已按该口径约束（与 relation_index 同论证）。
    SEMANTIC_ENTRIES
        .binary_search_by(|e| {
            e.collection
                .cmp(collection)
                .then_with(|| e.field.cmp(field))
        })
        .ok()
        .map(|idx| &SEMANTIC_ENTRIES[idx])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SEMANTIC_ENTRIES 必须按 (collection, field) 严格递增（binary_search 依赖）且非空
    /// （build.rs 已对空产物 fail-loud，此处双保险）。
    #[test]
    fn semantic_entries_keys_sorted() {
        assert!(
            !SEMANTIC_ENTRIES.is_empty(),
            "SEMANTIC_ENTRIES 为空：产物 semantic-index.tsv 缺失/截断（build.rs 应已 fail-loud）"
        );
        for w in SEMANTIC_ENTRIES.windows(2) {
            assert!(
                (w[0].collection, w[0].field) < (w[1].collection, w[1].field),
                "SEMANTIC_ENTRIES 未按 (collection, field) 严格递增：({}, {}) ≮ ({}, {})",
                w[0].collection,
                w[0].field,
                w[1].collection,
                w[1].field
            );
        }
    }

    /// 产物版本常量必须非空（语义产物绑定模型发布版本的载体）。
    #[test]
    fn semantic_index_model_version_present() {
        assert!(
            !SEMANTIC_INDEX_MODEL_VERSION.is_empty(),
            "SEMANTIC_INDEX_MODEL_VERSION 为空：产物 semantic-index.tsv 头部 `# model_version:` 缺失"
        );
    }

    /// 查询面往返：首条目 MUST 可精确命中；未知键 MUST 返回 None。
    #[test]
    fn semantic_lookup_roundtrip() {
        let first = &SEMANTIC_ENTRIES[0];
        assert_eq!(lookup_semantic(first.collection, first.field), Some(first));
        assert_eq!(
            lookup_semantic(first.collection, "\u{0}no-such-field"),
            None
        );
        assert_eq!(lookup_semantic("\u{0}no-such-table", first.field), None);
    }

    /// approved-only 投影的产物侧不变量：来源等级在治理值域内、描述非空（空缺语义不建行）、
    /// 枚举 code 非空（丢 code 即静默错答源）。
    #[test]
    fn semantic_entries_within_governed_domain() {
        for e in SEMANTIC_ENTRIES {
            assert!(
                matches!(
                    e.source_level,
                    "deterministic"
                        | "catalog_existing"
                        | "ai_generated"
                        | "ai_inferred"
                        | "steward_edited"
                        | "steward_specified"
                ),
                "非法 source_level: {}.{} = {}",
                e.collection,
                e.field,
                e.source_level
            );
            assert!(
                !e.description.is_empty(),
                "描述为空：{}.{}（空缺语义不建行，产物不应含空描述）",
                e.collection,
                e.field
            );
            for v in e.enum_values {
                assert!(
                    !v.code.is_empty(),
                    "枚举 code 为空：{}.{}（code 必保真）",
                    e.collection,
                    e.field
                );
            }
            for t in e.terms {
                assert!(
                    !t.name.is_empty(),
                    "术语名为空：{}.{}",
                    e.collection,
                    e.field
                );
            }
        }
    }
}
