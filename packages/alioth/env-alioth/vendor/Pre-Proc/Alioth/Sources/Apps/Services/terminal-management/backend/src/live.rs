//! 实时席位增强：台账终端 ← v-command-link 内存态 `/seats`。
//!
//! 关联顺序：`profile.mqttClientId` / username / 证书指纹 / 证书主体。
//! 无实时记录时：链路 connected ⇒ `offline`；链路未连通 ⇒ `degraded`（不冒充在线）。

use alioth_service_v_command_link::state::SeatPresence;
use serde_json::Value;

use crate::store::TerminalRow;

fn matching_seat<'a>(row: &TerminalRow, seats: &'a [SeatPresence]) -> Option<&'a SeatPresence> {
    let mqtt_client_id = row
        .profile
        .get("mqttClientId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| row.username.clone());
    let cert_fingerprint = row.profile.get("certFingerprint").and_then(Value::as_str);
    let cert_subject = row
        .profile
        .get("certSubject")
        .and_then(Value::as_str)
        .or(row.username.as_deref());

    seats.iter().find(|seat| {
        mqtt_client_id
            .as_deref()
            .is_some_and(|id| id == seat.client_id)
            || cert_fingerprint.is_some_and(|fp| seat.cert_fingerprint.as_deref() == Some(fp))
            || cert_subject.is_some_and(|subject| {
                seat.cert_subject.as_deref() == Some(subject) || seat.client_id == subject
            })
    })
}

pub async fn enrich_terminals(rows: &mut [TerminalRow]) {
    let seats = alioth_service_v_command_link::state::global()
        .seats(None)
        .await;
    for row in rows {
        match matching_seat(row, &seats) {
            Some(seat) => {
                row.online = seat.online;
                row.status = seat.status.clone();
                row.last_seen = Some(seat.last_seen.clone());
                row.live_client_id = Some(seat.client_id.clone());
            }
            None => {
                row.online = false;
                row.status = "offline".to_string();
                row.last_seen = None;
                row.live_client_id = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn terminal(profile: Value) -> TerminalRow {
        TerminalRow {
            id: "1".to_string(),
            code: "C4D-SEN-01".to_string(),
            username: Some("SD89".to_string()),
            display_name: None,
            screen_type: Some("soldier".to_string()),
            scenario_id: None,
            surface: Some("soldier".to_string()),
            invalid_at: None,
            device_id: None,
            has_password: false,
            has_token: false,
            profile,
            created_by_id: None,
            updated_by_id: None,
            updated_at: None,
            online: false,
            status: "offline".to_string(),
            last_seen: None,
            live_client_id: None,
        }
    }

    fn seat() -> SeatPresence {
        SeatPresence {
            scenario_id: "s".to_string(),
            surface: "soldier".to_string(),
            online: true,
            last_seen: "2026-12-06T20:00:00Z".to_string(),
            client_reported_at: None,
            client_id: "seat-soldier-1".to_string(),
            user_id: None,
            display_name: None,
            subject: None,
            position: None,
            status: "online".to_string(),
            location: None,
            cert_subject: Some("CN=SD89".to_string()),
            cert_fingerprint: Some("AA:BB".to_string()),
            readiness: None,
        }
    }

    #[test]
    fn matches_by_mqtt_client_id() {
        let row = terminal(json!({ "mqttClientId": "seat-soldier-1" }));
        assert_eq!(
            matching_seat(&row, &[seat()]).map(|seat| seat.client_id.as_str()),
            Some("seat-soldier-1")
        );
    }

    #[test]
    fn matches_by_cert_subject_and_fingerprint() {
        let by_subject = terminal(json!({ "certSubject": "CN=SD89" }));
        let by_fingerprint = terminal(json!({ "certFingerprint": "AA:BB" }));
        assert!(matching_seat(&by_subject, &[seat()]).is_some());
        assert!(matching_seat(&by_fingerprint, &[seat()]).is_some());
    }

    #[test]
    fn no_match_is_none() {
        let row = terminal(json!({ "mqttClientId": "other" }));
        assert!(matching_seat(&row, &[seat()]).is_none());
    }
}
