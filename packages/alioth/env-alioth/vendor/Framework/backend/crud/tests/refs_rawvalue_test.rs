//! `_refs` 零树透传（refs-rawvalue-passthrough）wire 等价性单元测试。
//!
//! 规约场景「wire 输出语义等价」的自动化判据：同一 `_refs` JSON 以
//! `RefsJson`（RawValue 透传）与 `Option<Value>`（树）分别承载于实体并序列化，
//! 输出解析后语义相等；且透传面**逐字节原样回发**（不重排、不改写）。

use crud::RefsJson;
use serde::Serialize;

#[derive(Serialize)]
struct RowPassthrough {
    id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    _refs: Option<RefsJson>,
}

#[derive(Serialize)]
struct RowTree {
    id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    _refs: Option<serde_json::Value>,
}

const RAW: &str = r#"{"email":[{"notice":"a@x","is_default":true}],"department":{"notice":"Org"}}"#;

#[test]
fn passthrough_serializes_semantically_equal_to_tree() {
    let raw = serde_json::value::RawValue::from_string(RAW.to_string()).expect("raw json");
    let passthrough = serde_json::to_string(&RowPassthrough {
        id: 7,
        _refs: Some(sqlx::types::Json(raw)),
    })
    .expect("serialize passthrough");
    let tree = serde_json::to_string(&RowTree {
        id: 7,
        _refs: Some(serde_json::from_str(RAW).expect("tree json")),
    })
    .expect("serialize tree");

    let pv: serde_json::Value = serde_json::from_str(&passthrough).expect("passthrough json");
    let tv: serde_json::Value = serde_json::from_str(&tree).expect("tree json");
    assert_eq!(pv, tv, "透传与树形态序列化 MUST 语义等价");
}

#[test]
fn passthrough_emits_raw_bytes_verbatim() {
    // 透传面不重排 key：jsonb 文本字节原样嵌入输出（区别于树形态的 BTreeMap 序）
    let raw = serde_json::value::RawValue::from_string(RAW.to_string()).expect("raw json");
    let out = serde_json::to_string(&RowPassthrough {
        id: 7,
        _refs: Some(sqlx::types::Json(raw)),
    })
    .expect("serialize passthrough");
    assert!(
        out.contains(RAW),
        "透传输出 MUST 逐字节含原始 jsonb 文本（got {out}）"
    );
}

#[test]
fn none_refs_omitted_from_wire() {
    let out = serde_json::to_string(&RowPassthrough { id: 1, _refs: None }).expect("ser");
    assert_eq!(
        out, r#"{"id":1}"#,
        "None _refs 语义与既有 skip_serializing_if 一致"
    );
}
