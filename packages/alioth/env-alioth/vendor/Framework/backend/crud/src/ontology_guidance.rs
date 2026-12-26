//! EmpAgent 交换本体指南（构建期产物投影）
//!
//! 背景：Gateway / DubheAgent 运行在 namespace 库，`isahl_meta` 按设计不存在；运行期零声明面
//! 读取，本体知识 MUST 以构建期产物到达 LLM（`ai-semantic-projection::build-time-artifact-channel`）。
//!
//! AppAgent **不消费本产物**（2026-12-03 用户裁决）：它直接经 `lookup_model_registry` /
//! `schema_introspect` 读 `isahl_meta`，计划 prompt 已注入平台 catalog；结构知识再注入 =
//! 第二份会漂移的事实源。AppAgent 的机械门禁由 `validator` / `verify_*` / `closure_audit` /
//! `publish` / `app-agent-ddl-boundary` 独立承担，不属本模块。
//!
//! 产物 = `crud/ontology-guidance.tsv`（`scripts/generate-ontology-guidance.ts` 生成，
//! `build.rs` 编译为 `ONTOLOGY_GUIDANCE_*`）。本模块只负责**静态渲染**：段内容为编译期常量，
//! 会话内字节稳定（provider 前缀缓存），不含时间/请求级动态事实。
//!
//! 围栏两半：本文件承载 prompt 侧「只 isahl / 不读 meta / 不编造」；SQL 侧硬拒绝在
//! `tools::executor`（`FORBIDDEN_SCHEMAS` + `search_path` 固定）。

use std::sync::LazyLock;

/// 类目行（`meta_collections.config.category` 的聚合投影）。
pub struct OntologyCategory {
    pub name: &'static str,
    pub table_count: i64,
    /// 类目内 depth 最小、`zc_id_` 前缀的代表表（≤3；抽象类目可为空）。
    pub roots: &'static [&'static str],
}

include!(concat!(env!("OUT_DIR"), "/ontology_guidance_generated.rs"));

/// 指南段标题（Gateway system 前言追加点；测试与文档共用）。
pub const SECTION_HEADING: &str = "## Alioth 交换本体使用指南";

/// EmpAgent system 段（`LazyLock` 缓存；零 IO、零分配复用）。
pub fn empagent_system_section() -> &'static str {
    &EMPAGENT_SECTION
}

static EMPAGENT_SECTION: LazyLock<String> = LazyLock::new(render);

fn doc(key: &str) -> &'static str {
    ONTOLOGY_GUIDANCE_SECTIONS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, text)| *text)
        .unwrap_or_else(|| panic!("本体指南缺段 `{key}`（build.rs 应已在编译期拒绝）"))
}

fn render() -> String {
    let mut out = String::with_capacity(4096);
    out.push_str(SECTION_HEADING);
    out.push_str(&format!("（model {}）\n", ONTOLOGY_GUIDANCE_MODEL_VERSION));
    out.push_str(
        "以下是你回答业务数据问题时的模型事实与使用边界；与工具返回不一致时以工具为准。\n",
    );

    out.push_str("\n### 坐标与继承\n");
    out.push_str(doc("coordinates"));
    out.push('\n');
    out.push_str(doc("inheritance"));
    out.push('\n');

    out.push_str("\n### 命名与关系\n");
    out.push_str(doc("naming"));
    out.push('\n');
    out.push_str(doc("relations"));
    out.push('\n');

    out.push_str("\n### 身份与查询\n");
    out.push_str(doc("identity"));
    out.push('\n');
    out.push_str(doc("query_empagent"));
    out.push('\n');

    out.push_str("\n### 类目\n");
    out.push_str(doc("taxonomy"));
    out.push('\n');
    for category in ONTOLOGY_GUIDANCE_CATEGORIES {
        out.push_str(&format!("- {}（{}）", category.name, category.table_count));
        if !category.roots.is_empty() {
            out.push('：');
            out.push_str(&category.roots.join("、"));
        }
        out.push('\n');
    }

    out.push_str("\n### 使用边界（MUST）\n");
    out.push_str(doc("fence_empagent"));
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_version_present() {
        assert!(
            !ONTOLOGY_GUIDANCE_MODEL_VERSION.is_empty()
                && ONTOLOGY_GUIDANCE_MODEL_VERSION != "unknown",
            "产物头部 model_version 缺失：指南必须绑定模型版本"
        );
    }

    #[test]
    fn required_sections_present() {
        for key in [
            "coordinates",
            "inheritance",
            "naming",
            "relations",
            "identity",
            "query_empagent",
            "fence_empagent",
            "taxonomy",
        ] {
            assert!(!doc(key).is_empty(), "段 `{key}` 为空");
        }
    }

    #[test]
    fn empagent_section_is_stable_and_bounded() {
        let a = empagent_system_section();
        let b = empagent_system_section();
        assert_eq!(a, b, "指南段 MUST 字节稳定（会话内前缀缓存）");
        assert!(a.starts_with(SECTION_HEADING));
        assert!(a.contains("isahl_meta"), "围栏 MUST 显式点名 isahl_meta");
        assert!(a.contains("MUST NOT 编造"), "围栏 MUST 禁止编造");
        assert!(
            a.contains("query_schema"),
            "EmpAgent 段 MUST 给只读查询顺序"
        );
        assert!(
            a.chars().count() <= 12_000,
            "EmpAgent 指南段超预算（{} 字符）",
            a.chars().count()
        );
    }

    #[test]
    fn categories_render_roots() {
        let section = empagent_system_section();
        for category in ONTOLOGY_GUIDANCE_CATEGORIES {
            assert!(
                section.contains(category.name),
                "类目 `{}` 未渲染",
                category.name
            );
            for root in category.roots {
                assert!(section.contains(root), "根表 `{root}` 未渲染");
            }
        }
    }
}
