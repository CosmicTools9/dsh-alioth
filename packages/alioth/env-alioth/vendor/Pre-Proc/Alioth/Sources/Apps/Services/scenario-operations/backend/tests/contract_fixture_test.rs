//! 契约夹具比对（contract-fixtures 单源）：以真实序列化输出对 `observation-with-attachments.json`
//! 逐键比对，钉住观测响应的 wire 形状——id 与附件 id 为 JSON 字符串（2^53+1 量级，数值化会在
//! JS 消费端失真）。纯序列化测试，不连库、不需要 SERIAL 锁。

use alioth_service_scenario_operations::models::Observation;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../../Apps/alioth-v-command/contract-fixtures/observation-with-attachments.json"
));

fn fixture_time(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .expect("夹具时间合法")
        .with_timezone(&Utc)
}

#[test]
fn observation_serialization_matches_contract_fixture() {
    let observation = Observation {
        id: 9_007_199_254_741_001,
        code: Some("C4D-OBS-9007199254741001".into()),
        name: Some("东侧道路发现装甲目标".into()),
        comments: Some("距离约 2km · 威胁等级高".into()),
        operator: Some(9_007_199_254_741_002),
        subject: None,
        period: None,
        scenario_id: Some("9007199254741003".into()),
        exchange_id: Some("C4D-EXH-9007199254741004".into()),
        mission_id: Some("9007199254741005".into()),
        target_id: Some("C4D-TGT-9007199254741006".into()),
        sensor_id: None,
        sensor_code: None,
        observed: Some(json!([{ "type": "target", "value": 3.0, "unit": "pcs" }])),
        observed_at: Some("2026-12-20T08:00:00Z".into()),
        quality: None,
        track: None,
        interruption: None,
        // 附件在落库面即 string 数组（与 wire 同形，见仓储 meta 写入）；id 为 2^53+1 量级。
        attachments: Some(json!(["9007199254740993", "9007199254740995"])),
        voice: None,
        created_at: fixture_time("2026-12-20T08:00:00Z"),
        updated_at: fixture_time("2026-12-20T08:00:00Z"),
        _refs: None,
    };
    let wire = serde_json::to_value(&observation).expect("观测序列化");
    let fixture: Value = serde_json::from_str(FIXTURE).expect("夹具 JSON");
    let keys = fixture.as_object().expect("夹具为对象");
    assert!(!keys.is_empty(), "夹具不得为空对象");
    // 比对口径：夹具的每个键必须出现在输出中且 Value 相等（类型敏感："1" 与 1 不等）；
    // 输出多出的键不算失败。
    for (key, expected) in keys {
        assert_eq!(
            wire.get(key),
            Some(expected),
            "键 {key} 与夹具不一致：wire = {}",
            wire.get(key)
                .map(|value| value.to_string())
                .unwrap_or_else(|| "<缺键>".into())
        );
    }
    // 附件 id 必须 wire 为字符串：2^53+1 量级数值化会在 JS 端截断。
    let attachments = wire["attachments"].as_array().expect("attachments 数组");
    assert_eq!(attachments.len(), 2);
    assert!(
        attachments.iter().all(Value::is_string),
        "附件 id wire 必须为字符串数组：{attachments:?}"
    );
    assert_eq!(
        wire["id"].as_str(),
        Some("9007199254741001"),
        "观测 id wire 必须为字符串"
    );
}
