//! crud::relation_index — 声明式关系图索引（编译期固化，产物驱动）
//!
//! 数据来源链（与 `fk_index.rs` 同族；change `add-ai-agent-relation-search` D2）：
//!   DB（`isahl_meta.meta_fields` 的 `config->'reference_config'`）
//!     → `scripts/generate-relation-index.ts`（生成器）
//!     → `Framework/backend/crud/relation-index.tsv`（**版本化产物**，入库，头部带 `model_version`）
//!     → `crud/build.rs`（编译期解析；零 build-dependencies）
//!     → `$OUT_DIR/relation_index_generated.rs`（`RELATION_EDGES` / `RELATION_INDEX_MODEL_VERSION`）
//!     → 本文件 `include!`（见下方「生成物段」）
//!
//! 为什么是**独立产物**（而非扩展 fk-index）：`fk-index.tsv` 语义 = 级联软删除拓扑（只收带
//! 物理 `local_key` 的引用配置，junction-only 显式跳过，`cascade.rs` / `query_builder.rs` 消费）；
//! 关系边语义（含 Junction / ArrayFk 与基数）混入会污染级联消费者。两产物同族同门禁、零回归。
//!
//! 门禁：`scripts/check/check-relation-index.ts`（push 阶段；比对产物 ⇄ DB 重算结果 + 模型版本绑定）。
//! 消费：ai-agent 工具的 `relation_catalog` / `query_relations`（LLM 只选路径，join/基数/junction
//! 由本声明图决定——app 运行时零 `isahl_meta` 查询）。

/// 声明式关系边（编译期从 `relation-index.tsv` 注入；`"-"` = 未声明键 ⇒ 按默认 `id` 语义解释）。
///
/// join 谓词（按 `kind` 分派）：
/// - `Forward`：`source.local_key = target.target_key`（`"-"` ⇒ `target.id`）
/// - `Reverse`：`source.id = target.target_key`
/// - `Junction`：`source.id = junction.junction_left AND junction.junction_right = target.id`
/// - `ArrayFk`：`target.id = ANY(source.local_array)`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelEdge {
    /// 源表（`meta_fields.fk_collection`）。
    pub source: &'static str,
    /// 关系名（`meta_fields.name`；同一源表内唯一）。
    pub rel: &'static str,
    /// 基数：`ToOne` / `ToMany`。
    pub card: &'static str,
    /// 形态：`Forward` / `Reverse` / `Junction` / `ArrayFk`。
    pub kind: &'static str,
    /// 目标表（`reference_config.target_table`）。
    pub target: &'static str,
    /// `Forward` 的源侧键；其余形态 `"-"`。
    pub local_key: &'static str,
    /// `Reverse` 的目标侧键；其余形态 `"-"`。
    pub target_key: &'static str,
    /// `Junction` 的桥接表；其余形态 `"-"`。
    pub junction_table: &'static str,
    /// `Junction` 的源侧桥接键（未声明 `"-"`）。
    pub junction_left: &'static str,
    /// `Junction` 的目标侧桥接键（未声明 `"-"`）。
    pub junction_right: &'static str,
    /// `ArrayFk` 的源侧数组列；其余形态 `"-"`。
    pub local_array: &'static str,
    /// 声明的基数形态（`meta_fields.data_type`）：`o2o` = 目标行**独占**（不得共享），
    /// `m2o`/`h1`/`hm`/… = 可共享或非单值引用。共享语义 MUST 读本字段，MUST NOT 由 `card` 推断
    /// （`m2o` 与 `o2o` 的 `card` 同为 `ToOne`）。
    pub data_type: &'static str,
}

// ── 生成物段（编译期由 build.rs 从 relation-index.tsv 注入；MUST NOT 在本文件内联数组）──
// RELATION_EDGES: 全量边，按 (source_table, rel_name) 码元序
// RELATION_INDEX_MODEL_VERSION: 产物绑定的模型发布版本（如 "v10.0.40"）
include!(concat!(env!("OUT_DIR"), "/relation_index_generated.rs"));

// ── 手写稳定代码（非生成物）──────────────────────────────────────────────
// 生成物只提供上方数组与版本常量；查询函数与测试由本段手工维护。

/// Look up all declared relations of a source table (ordered by `rel`).
pub fn lookup_relations(source_table: &str) -> &'static [RelEdge] {
    // RELATION_EDGES 按 (source, rel) 码元序且键唯一（build.rs 断言严格递增）⇒ 同源表条目连续
    let start = RELATION_EDGES.partition_point(|e| e.source < source_table);
    let end = RELATION_EDGES.partition_point(|e| e.source <= source_table);
    &RELATION_EDGES[start..end]
}

/// Look up one declared relation of a source table.
pub fn lookup_relation(source_table: &str, rel: &str) -> Option<&'static RelEdge> {
    // Rust `str` 序 = UTF-8 字节序，产物序 = JS 码元序（UTF-16）——两者对 ASCII 一致；
    // 产物字段为 PG 标识符（ASCII 面），生成器已按该口径约束。
    RELATION_EDGES
        .binary_search_by(|e| e.source.cmp(source_table).then_with(|| e.rel.cmp(rel)))
        .ok()
        .map(|idx| &RELATION_EDGES[idx])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RELATION_EDGES 必须按 (source, rel) 严格递增（binary_search / partition_point 依赖）。
    #[test]
    fn relation_edges_keys_sorted() {
        assert!(
            !RELATION_EDGES.is_empty(),
            "RELATION_EDGES 为空：产物 relation-index.tsv 缺失/截断（build.rs 应已 fail-loud）"
        );
        for w in RELATION_EDGES.windows(2) {
            assert!(
                (w[0].source, w[0].rel) < (w[1].source, w[1].rel),
                "RELATION_EDGES 未按 (source, rel) 严格递增：({}, {}) ≮ ({}, {})",
                w[0].source,
                w[0].rel,
                w[1].source,
                w[1].rel
            );
        }
    }

    /// 产物版本常量必须非空（绑定模型发布版本的载体；空值即产物头部缺失）。
    #[test]
    fn relation_index_model_version_present() {
        assert!(
            !RELATION_INDEX_MODEL_VERSION.is_empty(),
            "RELATION_INDEX_MODEL_VERSION 为空：产物 relation-index.tsv 头部 `# model_version:` 缺失"
        );
    }

    /// 查询面往返：产物首条边 MUST 可被精确查/按源表查命中；未知键 MUST 返回 None / 空切片。
    #[test]
    fn relation_lookup_roundtrip() {
        let first = &RELATION_EDGES[0];
        assert_eq!(lookup_relation(first.source, first.rel), Some(first));
        assert!(
            lookup_relations(first.source).contains(first),
            "按源表 {:?} 查询应含首条边 {:?}",
            first.source,
            first.rel
        );
        assert_eq!(lookup_relation(first.source, "\u{0}no-such-rel"), None);
        assert!(lookup_relations("\u{0}no-such-table").is_empty());
    }

    /// 形态/基数取值域（消费方按 kind 分派 join 生成，非法值即静默错误路径）。
    #[test]
    fn relation_edge_kinds_and_cards_within_domain() {
        for e in RELATION_EDGES {
            assert!(
                matches!(e.kind, "Forward" | "Reverse" | "Junction" | "ArrayFk"),
                "非法 kind: {}.{} = {}",
                e.source,
                e.rel,
                e.kind
            );
            assert!(
                matches!(e.card, "ToOne" | "ToMany"),
                "非法 card: {}.{} = {}",
                e.source,
                e.rel,
                e.card
            );
        }
    }
}
