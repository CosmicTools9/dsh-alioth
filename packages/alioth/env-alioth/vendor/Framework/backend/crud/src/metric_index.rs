//! crud::metric_index — 治理指标目录索引（编译期固化，产物驱动）
//!
//! 数据来源链（与 `semantic_index.rs` 同族；change `add-ai-governed-metric-resolution` D2）：
//!   DB（`isahl_meta.meta_metrics` 的 enabled 行）
//!     → `scripts/generate-metric-index.ts`（生成器；enabled-only 过滤在生成器内强制）
//!     → `Framework/backend/crud/metric-index.tsv`（**版本化产物**，入库，头部带 `model_version`）
//!     → `crud/build.rs`（编译期解析；零 build-dependencies；转义还原）
//!     → `$OUT_DIR/metric_index_generated.rs`（`METRIC_ENTRIES` / `METRIC_INDEX_MODEL_VERSION`）
//!     → 本文件 `include!`（见下方「生成物段」）
//!
//! 消费：ai-agent `query_metric` 工具的 Tier 1 匹配与执行面（app 运行时零 `isahl_meta` 查询）。
//! **表达式执行的安全责任不在本模块**——ai-agent 侧对表达式逐环复用 QuerySqlTool 安全链
//! （AST 单 SELECT / 白名单 / 黑名单 / 行级 NGAC / LIMIT 守卫），产物只承载数据。

/// 治理指标条目（编译期从 metric-index.tsv 注入；按 `(namespace, name)` 码元序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetricEntry {
    /// 命名空间（空串 = 平台级）。
    pub namespace: &'static str,
    /// 指标名（Tier 1 匹配主键；中文整串包含匹配）。
    pub name: &'static str,
    /// PostgreSQL 表达式（单条 SELECT；执行前 MUST 经 ai-agent 侧 AST 安全链复检）。
    pub expression: &'static str,
    /// 计量单位（如「单」「元」；空串 = 无量纲）。
    pub unit: &'static str,
    /// 返回类型（v1 恒 numeric）。
    pub return_type: &'static str,
    /// 同义词（Tier 1 匹配面；按码元序）。
    pub synonyms: &'static [&'static str],
    /// 使用说明（steward 面写入的口径指引）。
    pub instructions: &'static str,
    /// 示例（命中/应 decline 的示例问题）。
    pub examples: &'static str,
    /// 依据引用（披露面；不参与执行）。
    pub source_refs: &'static str,
    /// 指标版本（随治理面 version 字段）。
    pub version: &'static str,
}

// ── 生成物段（编译期由 build.rs 从 metric-index.tsv 注入；MUST NOT 在本文件内联数组）──
// METRIC_ENTRIES: 全量已发布指标，按 (namespace, name) 码元序
// METRIC_INDEX_MODEL_VERSION: 产物绑定的模型发布版本
include!(concat!(env!("OUT_DIR"), "/metric_index_generated.rs"));

// ── 手写稳定代码（非生成物）──────────────────────────────────────────────

/// Look up one published metric by (namespace, name).
pub fn lookup_metric(namespace: &str, name: &str) -> Option<&'static MetricEntry> {
    // Rust `str` 序 = UTF-8 字节序，产物序 = JS 码元序——ASCII 命名空间面一致；
    // 中文名走全量迭代匹配（见 ai-agent 侧），本查询面主要服务确定性测试。
    METRIC_ENTRIES
        .binary_search_by(|e| e.namespace.cmp(namespace).then_with(|| e.name.cmp(name)))
        .ok()
        .map(|idx| &METRIC_ENTRIES[idx])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// METRIC_ENTRIES 必须按 (namespace, name) 严格递增且非空（build.rs 已 fail-loud，双保险）。
    #[test]
    fn metric_entries_keys_sorted() {
        assert!(
            !METRIC_ENTRIES.is_empty(),
            "METRIC_ENTRIES 为空：产物 metric-index.tsv 缺失/截断（build.rs 应已 fail-loud）"
        );
        for w in METRIC_ENTRIES.windows(2) {
            assert!(
                (w[0].namespace, w[0].name) < (w[1].namespace, w[1].name),
                "METRIC_ENTRIES 未按 (namespace, name) 严格递增：({}, {}) ≮ ({}, {})",
                w[0].namespace,
                w[0].name,
                w[1].namespace,
                w[1].name
            );
        }
    }

    /// 产物版本常量必须非空。
    #[test]
    fn metric_index_model_version_present() {
        assert!(
            !METRIC_INDEX_MODEL_VERSION.is_empty(),
            "METRIC_INDEX_MODEL_VERSION 为空：产物 metric-index.tsv 头部 `# model_version:` 缺失"
        );
    }

    /// 查询面往返：首条目精确命中；未知键 None。
    #[test]
    fn metric_lookup_roundtrip() {
        let first = &METRIC_ENTRIES[0];
        assert_eq!(lookup_metric(first.namespace, first.name), Some(first));
        assert_eq!(lookup_metric(first.namespace, "\u{0}no-such-metric"), None);
    }

    /// 值域不变量：名与表达式非空、同义词无空串、版本非空（enabled-only 由生成器保证）。
    #[test]
    fn metric_entries_within_domain() {
        for m in METRIC_ENTRIES {
            assert!(!m.name.is_empty(), "指标名为空（ns={}）", m.namespace);
            assert!(
                !m.expression.is_empty(),
                "指标 {} 表达式为空（空产物语义由生成器拒绝）",
                m.name
            );
            assert!(!m.version.is_empty(), "指标 {} 版本为空", m.name);
            for s in m.synonyms {
                assert!(!s.is_empty(), "指标 {} 含空同义词", m.name);
            }
        }
    }
}
