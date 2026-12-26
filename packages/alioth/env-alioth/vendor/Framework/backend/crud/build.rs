//! crud 构建脚本 — 把**版本化 FK 索引 / 关系图 / 语义投影产物**编译进 crate（方案 B，2026-09-24）
//!
//! 输入（每产物一份，均在 crate 目录；可用环境变量指定绝对路径，供模型发布链路注入）：
//! - `fk-index.tsv`（或 `ALIOTH_FK_INDEX_ARTIFACT`）：由 `scripts/generate-fk-index.ts` 生成，
//!   由 `scripts/check/check-fk-index.ts` 门禁与 DB 比对；
//! - `relation-index.tsv`（或 `ALIOTH_RELATION_INDEX_ARTIFACT`）：由 `scripts/generate-relation-index.ts` 生成，
//!   由 `scripts/check/check-relation-index.ts` 门禁与 DB 比对。关系边为**独立产物**（不扩展 fk-index——
//!   后者语义 = 级联软删除拓扑，见 change `add-ai-agent-relation-search` D2）；
//! - `semantic-index.tsv`（或 `ALIOTH_SEMANTIC_INDEX_ARTIFACT`）：由 `scripts/generate-semantic-index.ts`
//!   生成（change `add-ai-semantic-context-projection` D1）——字段级业务口径（approved+effective 语义 +
//!   术语 + 值域），是**对既有字段的 enrichment 产物**，不产关系边；文本经生成器转义，本脚本还原。
//!
//! Rust 源码不再被任何脚本改写。
//!
//! 输出：
//! - `$OUT_DIR/fk_index_generated.rs` —— `FK_INDEX_MODEL_VERSION` 常量 +
//!   `FK_FORWARD` / `FK_REVERSE` 两个静态数组，由 `src/fk_index.rs` 以 `include!` 引入；
//! - `$OUT_DIR/relation_index_generated.rs` —— `RELATION_INDEX_MODEL_VERSION` 常量 +
//!   `RELATION_EDGES` 静态数组，由 `src/relation_index.rs` 以 `include!` 引入；
//! - `$OUT_DIR/semantic_index_generated.rs` —— `SEMANTIC_INDEX_MODEL_VERSION` 常量 +
//!   `SEMANTIC_ENTRIES` 静态数组，由 `src/semantic_index.rs` 以 `include!` 引入。
//!
//! 约束：
//! - **零 build-dependencies**（手写 TSV 解析，不引入 serde_json/yaml）；
//! - **保序**：不做二次排序（确定性由生成器的码元序负责，见 `scripts/lib/str-order.ts`），
//!   但校验键严格递增——`binary_search` 依赖该不变量，产物被手工改动即 fail-loud；
//! - 缺产物即编译失败（fail-loud）：报错信息带重建命令，避免「静默空索引」——
//!   语义产物同样拒空（「全量 unavailable」不是空产物的合法表达，见 change
//!   `add-ai-semantic-context-projection` spec :: build-time-artifact-channel）。

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// 产物的一行引用：forward = (field, target_table, local_key)；
/// reverse = (source_table, field, local_key)。语义由产物列序承担（见产物头部注释）。
type Entry = (String, String, String);

struct Parsed {
    model_version: String,
    forward: Vec<(String, Vec<Entry>)>,
    reverse: Vec<(String, Vec<Entry>)>,
}

/// 关系图产物的一行边（列序见产物头部；`-` = 未声明键 ⇒ 消费者按默认 `id` 语义解释）。
struct RelEdgeRow {
    source: String,
    rel: String,
    card: String,
    kind: String,
    target: String,
    local_key: String,
    target_key: String,
    junction_table: String,
    junction_left: String,
    junction_right: String,
    local_array: String,
    data_type: String,
}

struct RelationParsed {
    model_version: String,
    edges: Vec<RelEdgeRow>,
}

fn main() {
    println!("cargo:rerun-if-env-changed=ALIOTH_FK_INDEX_ARTIFACT");
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR 缺失"));
    let artifact = match env::var("ALIOTH_FK_INDEX_ARTIFACT") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => manifest_dir.join("fk-index.tsv"),
    };
    println!("cargo:rerun-if-changed={}", artifact.display());

    let text = fs::read_to_string(&artifact).unwrap_or_else(|err| {
        panic!(
            "读取 FK 索引产物失败（{path}）：{err}\n\
             重建：bun scripts/generate-fk-index.ts --out {path}",
            path = artifact.display()
        )
    });
    let parsed = parse(&text, &artifact);

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR 缺失"));
    fs::write(out_dir.join("fk_index_generated.rs"), render(&parsed))
        .expect("写出 fk_index_generated.rs 失败");

    // ── 关系图产物（relation-index.tsv）：独立产物，同族同门禁（change add-ai-agent-relation-search D2）──
    println!("cargo:rerun-if-env-changed=ALIOTH_RELATION_INDEX_ARTIFACT");
    let relation_artifact = match env::var("ALIOTH_RELATION_INDEX_ARTIFACT") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => manifest_dir.join("relation-index.tsv"),
    };
    println!("cargo:rerun-if-changed={}", relation_artifact.display());

    let relation_text = fs::read_to_string(&relation_artifact).unwrap_or_else(|err| {
        panic!(
            "读取关系图产物失败（{path}）：{err}\n\
             重建：bun scripts/generate-relation-index.ts --out {path}",
            path = relation_artifact.display()
        )
    });
    let relations = parse_relations(&relation_text, &relation_artifact);

    fs::write(
        out_dir.join("relation_index_generated.rs"),
        render_relations(&relations),
    )
    .expect("写出 relation_index_generated.rs 失败");

    // ── 语义投影产物（semantic-index.tsv）：独立产物，enrichment 非关系边（change add-ai-semantic-context-projection D1）──
    println!("cargo:rerun-if-env-changed=ALIOTH_SEMANTIC_INDEX_ARTIFACT");
    let semantic_artifact = match env::var("ALIOTH_SEMANTIC_INDEX_ARTIFACT") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => manifest_dir.join("semantic-index.tsv"),
    };
    println!("cargo:rerun-if-changed={}", semantic_artifact.display());

    let semantic_text = fs::read_to_string(&semantic_artifact).unwrap_or_else(|err| {
        panic!(
            "读取语义投影产物失败（{path}）：{err}\n\
             重建：bun scripts/generate-semantic-index.ts --out {path}",
            path = semantic_artifact.display()
        )
    });
    let semantics = parse_semantics(&semantic_text, &semantic_artifact);

    fs::write(
        out_dir.join("semantic_index_generated.rs"),
        render_semantics(&semantics),
    )
    .expect("写出 semantic_index_generated.rs 失败");

    // ── 治理指标产物（metric-index.tsv）：enabled-only 目录，Tier 1 匹配与执行面（change add-ai-governed-metric-resolution D2）──
    println!("cargo:rerun-if-env-changed=ALIOTH_METRIC_INDEX_ARTIFACT");
    let metric_artifact = match env::var("ALIOTH_METRIC_INDEX_ARTIFACT") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => manifest_dir.join("metric-index.tsv"),
    };
    println!("cargo:rerun-if-changed={}", metric_artifact.display());

    let metric_text = fs::read_to_string(&metric_artifact).unwrap_or_else(|err| {
        panic!(
            "读取治理指标产物失败（{path}）：{err}\n\
             重建：bun scripts/generate-metric-index.ts --out {path}",
            path = metric_artifact.display()
        )
    });
    let metrics = parse_metrics(&metric_text, &metric_artifact);

    fs::write(
        out_dir.join("metric_index_generated.rs"),
        render_metrics(&metrics),
    )
    .expect("写出 metric_index_generated.rs 失败");

    // ── 本体指南产物（ontology-guidance.tsv）：EmpAgent / AppAgent 共用的结构知识（change add-empagent-ontology-guidance）──
    println!("cargo:rerun-if-env-changed=ALIOTH_ONTOLOGY_GUIDANCE_ARTIFACT");
    let guidance_artifact = match env::var("ALIOTH_ONTOLOGY_GUIDANCE_ARTIFACT") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => manifest_dir.join("ontology-guidance.tsv"),
    };
    println!("cargo:rerun-if-changed={}", guidance_artifact.display());

    let guidance_text = fs::read_to_string(&guidance_artifact).unwrap_or_else(|err| {
        panic!(
            "读取本体指南产物失败（{path}）：{err}\n\
             重建：bun scripts/generate-ontology-guidance.ts --out {path}",
            path = guidance_artifact.display()
        )
    });
    let guidance = parse_ontology_guidance(&guidance_text, &guidance_artifact);

    fs::write(
        out_dir.join("ontology_guidance_generated.rs"),
        render_ontology_guidance(&guidance),
    )
    .expect("写出 ontology_guidance_generated.rs 失败");
}

fn parse(text: &str, artifact: &Path) -> Parsed {
    let mut model_version = String::from("unknown");
    let mut forward: Vec<(String, Vec<Entry>)> = Vec::new();
    let mut reverse: Vec<(String, Vec<Entry>)> = Vec::new();

    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            if let Some(version) = rest.trim().strip_prefix("model_version:") {
                model_version = version.trim().to_string();
            }
            continue;
        }
        let cells: Vec<&str> = line.split('\t').collect();
        assert!(
            cells.len() == 5,
            "FK 索引产物第 {line_no} 行应为 5 列（kind/key/a/b/c），实际 {} 列：{line}",
            cells.len()
        );
        let groups = match cells[0] {
            "F" => &mut forward,
            "R" => &mut reverse,
            other => panic!("FK 索引产物第 {line_no} 行 kind 非法（应为 F/R）：{other}"),
        };
        let key = cells[1];
        let entry = (
            cells[2].to_string(),
            cells[3].to_string(),
            cells[4].to_string(),
        );
        match groups.last_mut() {
            Some((last_key, entries)) if last_key == key => entries.push(entry),
            Some((last_key, _)) => {
                assert!(
                    last_key.as_bytes() < key.as_bytes(),
                    "FK 索引产物分组键未按码元序递增（第 {line_no} 行 {last_key} ≮ {key}）\
                     —— binary_search_by_key 依赖有序，产物损坏即拒绝编译"
                );
                groups.push((key.to_string(), vec![entry]));
            }
            None => groups.push((key.to_string(), vec![entry])),
        }
    }

    for (label, groups) in [("FK_FORWARD", &forward), ("FK_REVERSE", &reverse)] {
        assert!(
            !groups.is_empty(),
            "{label} 为空 —— 产物 {artifact} 可能被截断或生成失败",
            artifact = artifact.display()
        );
    }

    Parsed {
        model_version,
        forward,
        reverse,
    }
}

fn render(parsed: &Parsed) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "// @generated by crud/build.rs from fk-index.tsv — DO NOT EDIT"
    )
    .unwrap();
    writeln!(
        out,
        "// 重建：bun scripts/generate-fk-index.ts --out Framework/backend/crud/fk-index.tsv"
    )
    .unwrap();
    writeln!(
        out,
        "pub const FK_INDEX_MODEL_VERSION: &str = \"{}\";",
        escape(&parsed.model_version)
    )
    .unwrap();
    render_array(&mut out, "FK_FORWARD", &parsed.forward);
    render_array(&mut out, "FK_REVERSE", &parsed.reverse);
    out
}

fn render_array(out: &mut String, name: &str, groups: &[(String, Vec<Entry>)]) {
    writeln!(out).unwrap();
    writeln!(out, "#[rustfmt::skip]").unwrap();
    writeln!(out, "#[allow(clippy::type_complexity)]").unwrap();
    writeln!(
        out,
        "pub static {name}: &[(&str, &[(&str, &str, &str)])] = &["
    )
    .unwrap();
    for (key, entries) in groups {
        let body = entries
            .iter()
            .map(|(a, b, c)| format!("(\"{}\", \"{}\", \"{}\")", escape(a), escape(b), escape(c)))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(out, "    (\"{}\", &[{body}]),", escape(key)).unwrap();
    }
    writeln!(out, "];").unwrap();
}

/// 解析关系图产物：数据行为 12 列（`E` + 11 字段），键 `(source_table, rel_name)` MUST 严格递增
/// （码元序由生成器负责；此处断言不变量——`binary_search` 依赖「有序 + 键唯一」，
/// 产物被手工改动即拒绝编译）。
fn parse_relations(text: &str, artifact: &Path) -> RelationParsed {
    let mut model_version = String::from("unknown");
    let mut edges: Vec<RelEdgeRow> = Vec::new();

    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            if let Some(version) = rest.trim().strip_prefix("model_version:") {
                model_version = version.trim().to_string();
            }
            continue;
        }
        let cells: Vec<&str> = line.split('\t').collect();
        assert!(
            cells.len() == 13,
            "关系图产物第 {line_no} 行应为 13 列（E + 12 字段），实际 {} 列：{line}",
            cells.len()
        );
        assert!(
            cells[0] == "E",
            "关系图产物第 {line_no} 行 kind 非法（应为 E）：{}",
            cells[0]
        );
        if let Some(last) = edges.last() {
            assert!(
                (last.source.as_bytes(), last.rel.as_bytes())
                    < (cells[1].as_bytes(), cells[2].as_bytes()),
                "关系图产物键未按 (source_table, rel_name) 严格递增（第 {line_no} 行 {}.{}）\
                 —— binary_search 依赖有序且键唯一，产物损坏即拒绝编译",
                cells[1],
                cells[2]
            );
        }
        edges.push(RelEdgeRow {
            source: cells[1].to_string(),
            rel: cells[2].to_string(),
            card: cells[3].to_string(),
            kind: cells[4].to_string(),
            target: cells[5].to_string(),
            local_key: cells[6].to_string(),
            target_key: cells[7].to_string(),
            junction_table: cells[8].to_string(),
            junction_left: cells[9].to_string(),
            junction_right: cells[10].to_string(),
            local_array: cells[11].to_string(),
            data_type: cells[12].to_string(),
        });
    }

    assert!(
        !edges.is_empty(),
        "RELATION_EDGES 为空 —— 产物 {artifact} 可能被截断或生成失败",
        artifact = artifact.display()
    );

    RelationParsed {
        model_version,
        edges,
    }
}

fn render_relations(parsed: &RelationParsed) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "// @generated by crud/build.rs from relation-index.tsv — DO NOT EDIT"
    )
    .unwrap();
    writeln!(
        out,
        "// 重建：bun scripts/generate-relation-index.ts --out Framework/backend/crud/relation-index.tsv"
    )
    .unwrap();
    writeln!(
        out,
        "pub const RELATION_INDEX_MODEL_VERSION: &str = \"{}\";",
        escape(&parsed.model_version)
    )
    .unwrap();
    writeln!(out).unwrap();
    writeln!(out, "#[rustfmt::skip]").unwrap();
    writeln!(out, "pub static RELATION_EDGES: &[RelEdge] = &[").unwrap();
    for e in &parsed.edges {
        writeln!(
            out,
            "    RelEdge {{ source: \"{source}\", rel: \"{rel}\", card: \"{card}\", kind: \"{kind}\", \
             target: \"{target}\", local_key: \"{local_key}\", target_key: \"{target_key}\", \
             junction_table: \"{junction_table}\", junction_left: \"{junction_left}\", \
             junction_right: \"{junction_right}\", local_array: \"{local_array}\", \
             data_type: \"{data_type}\" }},",
            source = escape(&e.source),
            rel = escape(&e.rel),
            card = escape(&e.card),
            kind = escape(&e.kind),
            target = escape(&e.target),
            local_key = escape(&e.local_key),
            target_key = escape(&e.target_key),
            junction_table = escape(&e.junction_table),
            junction_left = escape(&e.junction_left),
            junction_right = escape(&e.junction_right),
            local_array = escape(&e.local_array),
            data_type = escape(&e.data_type),
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();
    out
}

/// Rust 字面量转义（产物字段为 PG 标识符，正常不含引号；此处防御性处理；
/// 语义产物含自由文本 ⇒ 同时转义换行/制表与结构控制符，保证生成源单行内联）。
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\x1f' => out.push_str("\\u{1F}"),
            '\x1e' => out.push_str("\\u{1E}"),
            '\x1d' => out.push_str("\\u{1D}"),
            _ => out.push(c),
        }
    }
    out
}

/// 语义产物的一行（列序见产物头部；terms/enum 已按分隔符拆解，文本已还原）。
struct SemanticRow {
    collection: String,
    field: String,
    description: String,
    source_level: String,
    terms: Vec<(String, String, Vec<String>)>,
    enums: Vec<(String, String)>,
}

struct SemanticParsed {
    model_version: String,
    rows: Vec<SemanticRow>,
}

/// 还原生成器转义（`scripts/generate-semantic-index.ts` 的 esc() 逆映射）。
fn unescape(s: &str, what: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('x') => {
                let hex: String = std::iter::once(chars.next().unwrap_or_else(|| {
                    panic!("semantic-index {what} 转义截断（\\x 后缺十六进制位）：{s:?}")
                }))
                .chain(std::iter::once(chars.next().unwrap_or_else(|| {
                    panic!("semantic-index {what} 转义截断（\\x 后缺第二位）：{s:?}")
                })))
                .collect();
                let code = u8::from_str_radix(&hex, 16)
                    .unwrap_or_else(|_| panic!("semantic-index {what} 非法十六进制转义 \\x{hex}"));
                // 生成器只产生 1D/1E/1F（ASCII 控制面），as char 映射安全
                out.push(code as char);
            }
            other => panic!("semantic-index {what} 未知转义 \\{other:?}：{s:?}"),
        }
    }
    out
}

/// 解析语义投影产物：数据行为 7 列（`S` + 6 字段），键 `(collection, field)` MUST 严格递增
/// （码元序由生成器负责）。terms/enum 单元格分隔符：\x1F 条目间 / \x1E 字段间 / \x1D 同层连接。
fn parse_semantics(text: &str, artifact: &Path) -> SemanticParsed {
    let mut model_version = String::from("unknown");
    let mut rows: Vec<SemanticRow> = Vec::new();

    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            if let Some(version) = rest.trim().strip_prefix("model_version:") {
                model_version = version.trim().to_string();
            }
            continue;
        }
        let cells: Vec<&str> = line.split('\t').collect();
        assert!(
            cells.len() == 7,
            "语义投影产物第 {line_no} 行应为 7 列（S + 6 字段），实际 {} 列",
            cells.len()
        );
        assert!(
            cells[0] == "S",
            "语义投影产物第 {line_no} 行 kind 非法（应为 S）：{}",
            cells[0]
        );
        if let Some(last) = rows.last() {
            assert!(
                (last.collection.as_bytes(), last.field.as_bytes())
                    < (cells[1].as_bytes(), cells[2].as_bytes()),
                "语义投影产物键未按 (collection, field) 严格递增（第 {line_no} 行 {}.{}）\
                 —— binary_search 依赖有序且键唯一，产物损坏即拒绝编译",
                cells[1],
                cells[2]
            );
        }

        let what = format!("第 {line_no} 行 {}.{}", cells[1], cells[2]);
        let terms = if cells[5].is_empty() {
            Vec::new()
        } else {
            unescape(cells[5], &what)
                .split('\x1f')
                .map(|entry| {
                    let parts: Vec<&str> = entry.split('\x1e').collect();
                    assert!(
                        parts.len() == 3,
                        "semantic-index {what} 术语条目应为 3 段（name/definition/synonyms），实际 {} 段",
                        parts.len()
                    );
                    (
                        parts[0].to_string(),
                        parts[1].to_string(),
                        if parts[2].is_empty() {
                            Vec::new()
                        } else {
                            parts[2].split('\x1d').map(str::to_string).collect()
                        },
                    )
                })
                .collect()
        };
        let enums = if cells[6].is_empty() {
            Vec::new()
        } else {
            unescape(cells[6], &what)
                .split('\x1e')
                .map(|entry| {
                    let (code, label) = entry.split_once('\x1d').unwrap_or_else(|| {
                        panic!("semantic-index {what} 枚举条目缺 code⇄label 分隔：{entry:?}")
                    });
                    (code.to_string(), label.to_string())
                })
                .collect()
        };

        rows.push(SemanticRow {
            collection: unescape(cells[1], &what),
            field: unescape(cells[2], &what),
            description: unescape(cells[3], &what),
            source_level: unescape(cells[4], &what),
            terms,
            enums,
        });
    }

    assert!(
        !rows.is_empty(),
        "SEMANTIC_ENTRIES 为空 —— 产物 {artifact} 可能被截断或生成失败（「全量 unavailable」\
         不是空产物的合法表达；approved 语义见底即产物见底，重建产物需先经治理面审核）",
        artifact = artifact.display()
    );

    SemanticParsed {
        model_version,
        rows,
    }
}

fn render_semantics(parsed: &SemanticParsed) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "// @generated by crud/build.rs from semantic-index.tsv — DO NOT EDIT"
    )
    .unwrap();
    writeln!(
        out,
        "// 重建：bun scripts/generate-semantic-index.ts --out Framework/backend/crud/semantic-index.tsv"
    )
    .unwrap();
    writeln!(
        out,
        "pub const SEMANTIC_INDEX_MODEL_VERSION: &str = \"{}\";",
        escape(&parsed.model_version)
    )
    .unwrap();
    writeln!(out).unwrap();
    writeln!(out, "#[rustfmt::skip]").unwrap();
    writeln!(out, "pub static SEMANTIC_ENTRIES: &[SemanticEntry] = &[").unwrap();
    for r in &parsed.rows {
        let terms = if r.terms.is_empty() {
            "&[]".to_string()
        } else {
            let items = r
                .terms
                .iter()
                .map(|(name, definition, synonyms)| {
                    let syn = if synonyms.is_empty() {
                        "&[]".to_string()
                    } else {
                        format!(
                            "&[{}]",
                            synonyms
                                .iter()
                                .map(|s| format!("\"{}\"", escape(s)))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    format!(
                        "SemanticTerm {{ name: \"{}\", definition: \"{}\", synonyms: {syn} }}",
                        escape(name),
                        escape(definition)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("&[{items}]")
        };
        let enums = if r.enums.is_empty() {
            "&[]".to_string()
        } else {
            let items = r
                .enums
                .iter()
                .map(|(code, label)| {
                    format!(
                        "SemanticEnumValue {{ code: \"{}\", label: \"{}\" }}",
                        escape(code),
                        escape(label)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("&[{items}]")
        };
        writeln!(
            out,
            "    SemanticEntry {{ collection: \"{}\", field: \"{}\", description: \"{}\", \
             source_level: \"{}\", terms: {terms}, enum_values: {enums} }},",
            escape(&r.collection),
            escape(&r.field),
            escape(&r.description),
            escape(&r.source_level),
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();
    out
}

/// 治理指标产物的一行（列序见产物头部；synonyms 已按 \x1d 拆解，文本已还原）。
struct MetricRow {
    namespace: String,
    name: String,
    expression: String,
    unit: String,
    return_type: String,
    synonyms: Vec<String>,
    instructions: String,
    examples: String,
    source_refs: String,
    version: String,
}

struct MetricParsed {
    model_version: String,
    rows: Vec<MetricRow>,
}

/// 解析治理指标产物：数据行为 11 列（`M` + 10 字段），键 `(namespace, name)` MUST 严格递增
/// （码元序由生成器负责）。空产物拒绝（「全量 unmatched」不是空产物的合法表达）。
fn parse_metrics(text: &str, artifact: &Path) -> MetricParsed {
    let mut model_version = String::from("unknown");
    let mut rows: Vec<MetricRow> = Vec::new();

    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            if let Some(version) = rest.trim().strip_prefix("model_version:") {
                model_version = version.trim().to_string();
            }
            continue;
        }
        let cells: Vec<&str> = line.split('\t').collect();
        assert!(
            cells.len() == 11,
            "治理指标产物第 {line_no} 行应为 11 列（M + 10 字段），实际 {} 列",
            cells.len()
        );
        assert!(
            cells[0] == "M",
            "治理指标产物第 {line_no} 行 kind 非法（应为 M）：{}",
            cells[0]
        );
        if let Some(last) = rows.last() {
            assert!(
                (last.namespace.as_bytes(), last.name.as_bytes())
                    < (cells[1].as_bytes(), cells[2].as_bytes()),
                "治理指标产物键未按 (namespace, name) 严格递增（第 {line_no} 行 {}.{}）\
                 —— binary_search 依赖有序且键唯一，产物损坏即拒绝编译",
                cells[1],
                cells[2]
            );
        }
        let what = format!("第 {line_no} 行 {}.{}", cells[1], cells[2]);
        let synonyms = if cells[6].is_empty() {
            Vec::new()
        } else {
            unescape(cells[6], &what)
                .split('\x1d')
                .map(str::to_string)
                .collect()
        };
        rows.push(MetricRow {
            namespace: unescape(cells[1], &what),
            name: unescape(cells[2], &what),
            expression: unescape(cells[3], &what),
            unit: unescape(cells[4], &what),
            return_type: unescape(cells[5], &what),
            synonyms,
            instructions: unescape(cells[7], &what),
            examples: unescape(cells[8], &what),
            source_refs: unescape(cells[9], &what),
            version: unescape(cells[10], &what),
        });
    }

    assert!(
        !rows.is_empty(),
        "METRIC_ENTRIES 为空 —— 产物 {artifact} 可能被截断或生成失败（无已发布指标 ⇒ 先经治理面发布，\
         再重建产物；「全量 unmatched」不是空产物的合法表达）",
        artifact = artifact.display()
    );

    MetricParsed {
        model_version,
        rows,
    }
}

fn render_metrics(parsed: &MetricParsed) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "// @generated by crud/build.rs from metric-index.tsv — DO NOT EDIT"
    )
    .unwrap();
    writeln!(
        out,
        "// 重建：bun scripts/generate-metric-index.ts --out Framework/backend/crud/metric-index.tsv"
    )
    .unwrap();
    writeln!(
        out,
        "pub const METRIC_INDEX_MODEL_VERSION: &str = \"{}\";",
        escape(&parsed.model_version)
    )
    .unwrap();
    writeln!(out).unwrap();
    writeln!(out, "#[rustfmt::skip]").unwrap();
    writeln!(out, "pub static METRIC_ENTRIES: &[MetricEntry] = &[").unwrap();
    for r in &parsed.rows {
        let synonyms = if r.synonyms.is_empty() {
            "&[]".to_string()
        } else {
            format!(
                "&[{}]",
                r.synonyms
                    .iter()
                    .map(|s| format!("\"{}\"", escape(s)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        writeln!(
            out,
            "    MetricEntry {{ namespace: \"{}\", name: \"{}\", expression: \"{}\", \
             unit: \"{}\", return_type: \"{}\", synonyms: {synonyms}, \
             instructions: \"{}\", examples: \"{}\", source_refs: \"{}\", version: \"{}\" }},",
            escape(&r.namespace),
            escape(&r.name),
            escape(&r.expression),
            escape(&r.unit),
            escape(&r.return_type),
            escape(&r.instructions),
            escape(&r.examples),
            escape(&r.source_refs),
            escape(&r.version),
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();
    out
}

// =====================================================================
// 本体指南产物（change add-empagent-ontology-guidance）
// =====================================================================

/// 指南文档段（D 行；文本已还原转义）。
struct OntologyDoc {
    key: String,
    text: String,
}

/// 指南类目行（C 行）。
struct OntologyCategoryRow {
    name: String,
    table_count: i64,
    roots: Vec<String>,
}

struct OntologyGuidanceParsed {
    model_version: String,
    docs: Vec<OntologyDoc>,
    categories: Vec<OntologyCategoryRow>,
}

/// 必需段：两套围栏（EmpAgent / AppAgent）+ 门禁对齐 + 共享结构段。
const ONTOLOGY_REQUIRED_SECTIONS: [&str; 8] = [
    "coordinates",
    "inheritance",
    "naming",
    "relations",
    "identity",
    "query_empagent",
    "fence_empagent",
    "taxonomy",
];

/// 解析本体指南产物：D 3 列 / C 4 列；段键唯一；类目按 (count 降序, name 码元序)。
fn parse_ontology_guidance(text: &str, artifact: &Path) -> OntologyGuidanceParsed {
    let mut model_version = String::from("unknown");
    let mut docs: Vec<OntologyDoc> = Vec::new();
    let mut categories: Vec<OntologyCategoryRow> = Vec::new();

    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            if let Some(version) = rest.trim().strip_prefix("model_version:") {
                model_version = version.trim().to_string();
            }
            continue;
        }
        let cells: Vec<&str> = line.split('\t').collect();
        match cells.first().copied() {
            Some("D") => {
                assert!(
                    cells.len() == 3,
                    "本体指南产物第 {line_no} 行应为 3 列（D + section + text），实际 {} 列",
                    cells.len()
                );
                let what = format!("第 {line_no} 行 D.{}", cells[1]);
                let key = unescape(cells[1], &what);
                if docs.iter().any(|d| d.key == key) {
                    panic!("本体指南产物文档段重复：{key}（第 {line_no} 行）");
                }
                docs.push(OntologyDoc {
                    text: unescape(cells[2], &key),
                    key,
                });
            }
            Some("C") => {
                assert!(
                    cells.len() == 4,
                    "本体指南产物第 {line_no} 行应为 4 列（C + category + count + roots），实际 {} 列",
                    cells.len()
                );
                let what = format!("第 {line_no} 行 C.{}", cells[1]);
                let name = unescape(cells[1], &what);
                if categories.iter().any(|c| c.name == name) {
                    panic!("本体指南产物类目重复：{name}（第 {line_no} 行）");
                }
                let table_count: i64 = cells[2].parse().unwrap_or_else(|e| {
                    panic!(
                        "本体指南产物类目 {name} 的 table_count 非法（{}）：{e}",
                        cells[2]
                    )
                });
                let roots_text = unescape(cells[3], &what);
                let roots: Vec<String> = if roots_text.is_empty() {
                    Vec::new()
                } else {
                    roots_text.split('\x1f').map(str::to_string).collect()
                };
                categories.push(OntologyCategoryRow {
                    name,
                    table_count,
                    roots,
                });
            }
            Some(other) => panic!("本体指南产物第 {line_no} 行 kind 非法（应为 D/C）：{other}"),
            None => unreachable!(),
        }
    }

    assert!(
        !docs.is_empty(),
        "本体指南产物 {} 为空（body 零行）——拒绝产出空指南二进制；重建：\\
         bun scripts/generate-ontology-guidance.ts --out {}",
        artifact.display(),
        artifact.display()
    );
    for required in ONTOLOGY_REQUIRED_SECTIONS {
        assert!(
            docs.iter().any(|d| d.key == required),
            "本体指南产物 {} 缺必需段 `{required}`——产物可能被截断或生成器版本不匹配",
            artifact.display()
        );
    }
    assert!(
        !categories.is_empty(),
        "本体指南产物 {} 零类目——拒绝产出空指南二进制",
        artifact.display()
    );
    for pair in categories.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        assert!(
            a.table_count > b.table_count
                || (a.table_count == b.table_count && a.name.as_bytes() < b.name.as_bytes()),
            "本体指南产物类目序非法（应 table_count 降序 / 同数 name 码元序）：{} → {}",
            a.name,
            b.name
        );
    }

    OntologyGuidanceParsed {
        model_version,
        docs,
        categories,
    }
}

fn render_ontology_guidance(parsed: &OntologyGuidanceParsed) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "// @generated by crud/build.rs from ontology-guidance.tsv — DO NOT EDIT"
    )
    .unwrap();
    writeln!(
        out,
        "// 重建：bun scripts/generate-ontology-guidance.ts --out Framework/backend/crud/ontology-guidance.tsv"
    )
    .unwrap();
    writeln!(
        out,
        "pub const ONTOLOGY_GUIDANCE_MODEL_VERSION: &str = \"{}\";",
        escape(&parsed.model_version)
    )
    .unwrap();
    writeln!(out).unwrap();
    writeln!(out, "#[rustfmt::skip]").unwrap();
    writeln!(
        out,
        "pub static ONTOLOGY_GUIDANCE_SECTIONS: &[(&str, &str)] = &["
    )
    .unwrap();
    for doc in &parsed.docs {
        writeln!(
            out,
            "    (\"{}\", \"{}\"),",
            escape(&doc.key),
            escape(&doc.text)
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "#[rustfmt::skip]").unwrap();
    writeln!(
        out,
        "pub static ONTOLOGY_GUIDANCE_CATEGORIES: &[OntologyCategory] = &["
    )
    .unwrap();
    for category in &parsed.categories {
        let roots = if category.roots.is_empty() {
            "&[]".to_string()
        } else {
            format!(
                "&[{}]",
                category
                    .roots
                    .iter()
                    .map(|r| format!("\"{}\"", escape(r)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        writeln!(
            out,
            "    OntologyCategory {{ name: \"{}\", table_count: {}, roots: {roots} }},",
            escape(&category.name),
            category.table_count
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();
    out
}
