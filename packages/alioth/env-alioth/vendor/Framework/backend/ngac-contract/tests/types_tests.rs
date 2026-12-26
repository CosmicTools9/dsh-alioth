use ngac_contract::*;

#[test]
fn test_pdp_check_request_serde() {
    let req = PdpCheckRequest {
        user_id: 42,
        resource: "isahl.zc_id_production".to_string(),
        action: "read".to_string(),
    };
    let json = serde_json::to_string(&req).unwrap();
    let back: PdpCheckRequest = serde_json::from_str(&json).unwrap();
    assert_eq!(back.user_id, 42);
    assert_eq!(back.resource, "isahl.zc_id_production");
}

#[test]
fn test_pdp_check_response_serde() {
    let resp = PdpCheckResponse {
        permitted: true,
        reason: "Owner access".to_string(),
        obligations: vec!["audit-log".to_string()],
    };
    let json = serde_json::to_string(&resp).unwrap();
    let back: PdpCheckResponse = serde_json::from_str(&json).unwrap();
    assert!(back.permitted);
    assert_eq!(back.obligations, vec!["audit-log".to_string()]);
}

#[test]
fn test_pdp_check_batch_serde() {
    let batch = PdpCheckBatchRequest {
        user_id: 42,
        checks: vec![
            CheckItem {
                resource: "a".to_string(),
                action: "read".to_string(),
            },
            CheckItem {
                resource: "b".to_string(),
                action: "write".to_string(),
            },
        ],
    };
    let json = serde_json::to_string(&batch).unwrap();
    let back: PdpCheckBatchRequest = serde_json::from_str(&json).unwrap();
    assert_eq!(back.checks.len(), 2);
}

#[test]
fn test_pdp_check_batch_response_serde() {
    let resp = PdpCheckBatchResponse {
        results: vec![PdpCheckResponse {
            permitted: true,
            reason: "ok".to_string(),
            obligations: Vec::new(),
        }],
    };
    let json = serde_json::to_string(&resp).unwrap();
    let back: PdpCheckBatchResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(back.results.len(), 1);
}

#[test]
fn test_pdp_evaluate_serde_uses_shared_decision_action() {
    let req = PdpEvaluateRequest {
        user_id: 42,
        decision: CheckItem {
            resource: "engineers:0".into(),
            action: "read".into(),
        },
        list_types: vec!["engineers".into(), "departments".into()],
        columns: true,
        resource_tables: [("engineers".to_string(), "zc_id_identity".to_string())]
            .into_iter()
            .collect(),
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains("\"user_id\":\"42\""));
    assert!(json.contains("zc_id_identity"));
    let back: PdpEvaluateRequest = serde_json::from_str(&json).unwrap();
    assert_eq!(back.decision.action, "read");
    assert_eq!(back.list_types.len(), 2);
    assert!(back.columns);
    assert_eq!(
        back.resource_tables.get("engineers").map(String::as_str),
        Some("zc_id_identity")
    );
}

#[test]
fn test_pdp_evaluate_serde_legacy_payload_without_resource_tables() {
    // 旧 Gateway 载荷（缺 resource_tables 字段）⇒ 空映射（serde default，行为回退不变）。
    let legacy = r#"{"user_id":"42","decision":{"resource":"engineers:0","action":"read"},"list_types":["engineers"],"columns":false}"#;
    let back: PdpEvaluateRequest = serde_json::from_str(legacy).unwrap();
    assert!(back.resource_tables.is_empty());
}

#[test]
fn test_ngac_error_display() {
    let err = NgacError::HttpError("connection refused".to_string());
    assert!(err.to_string().contains("connection refused"));

    let err = NgacError::ServiceUnavailable("SSO down".to_string());
    assert!(err.to_string().contains("SSO down"));

    let err = NgacError::InvalidResponse("bad json".to_string());
    assert!(err.to_string().contains("bad json"));
}

#[test]
fn test_http_ngac_client_construction() {
    let client = HttpNgacClient::new("http://localhost:9002");
    // just verify it doesn't panic and is Debug
    let _ = format!("{:?}", client);
}
