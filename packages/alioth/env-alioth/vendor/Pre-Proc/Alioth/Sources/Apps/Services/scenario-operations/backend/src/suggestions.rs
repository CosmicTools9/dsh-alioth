//! 资源感知建议（F3）的建议与裁定持久化：既有模型载体，零新表。
//!
//! 载体（既有模型，不写 isahl_meta、不执行 DDL）：
//! - 建议 = `isahl."zc_id_msgs-op_suggestion"`（消息-作业建议，`C4D-SUG-*` 分区；
//!   `content` 存结构化建议快照 JSON，`notice` 存人读摘要）；
//! - 裁定 = 兜底叶 `isahl."zc_id_oper-branch_decide"`（操作-分支判断，`C4D-BRD-*` 分区；
//!   `fk_operator`=裁定人，`comments`=裁定理由，`meta.c4d`=结构化裁定载荷）；
//! - 因果关联 = `isahl.zc_id_operation_rr_reason`（`ref_left`=裁定操作，`ref_right`=建议行）。
//!
//! 批准/改派在同一事务内更新任务 `meta.c4d.assignedUserId`；否决必须给理由。
//! 建议状态不另写状态桥，由最新裁定操作派生（避免 ns 级状态字典扩行）。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

use common::AliothError;

use crate::events::EventHub;
use crate::models::{Mission, CODE_BRANCH_DECIDE, CODE_SUGGESTION};
use crate::repositories;

const MAX_CANDIDATE_KEY_CHARS: usize = 160;
const MAX_CANDIDATE_LABEL_CHARS: usize = 200;
const MAX_CANDIDATE_USER_ID_CHARS: usize = 64;
const MAX_SURFACE_CHARS: usize = 40;
const MAX_REASON_CHARS: usize = 1000;
const MAX_FACTORS_BYTES: usize = 16 * 1024;

/// `POST /missions/{id}/suggestion-verdicts` 请求体。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionVerdictInput {
    /// `approve`（采纳建议）/ `reject`（否决）/ `reassign`（改派）。
    pub action: String,
    /// 候选席位键（前端 `AssetSuggestion.seatKey`）。
    pub candidate_key: String,
    pub candidate_label: Option<String>,
    /// 被分派席位绑定的 auth 用户 id（批准/改派必填；wire 恒 string）。
    pub candidate_user_id: Option<String>,
    pub surface: Option<String>,
    /// 否决理由（否决必填；批准/改派可选备注）。
    pub reason: Option<String>,
    /// 建议因子快照（原样持久化，供读回解释）。
    #[serde(default)]
    pub factors: Option<serde_json::Value>,
    pub total_score: Option<i64>,
    pub max_score: Option<i64>,
}

/// 已持久化的建议裁定（`GET /missions/{id}/suggestion-verdicts` 行）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionVerdict {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    #[serde(with = "common::serde_zuid")]
    pub suggestion_id: i64,
    pub mission_id: String,
    pub scenario_id: Option<String>,
    pub action: String,
    pub candidate_key: String,
    pub candidate_label: Option<String>,
    pub candidate_user_id: Option<String>,
    pub surface: Option<String>,
    pub reason: Option<String>,
    pub actor_id: String,
    pub total_score: Option<i64>,
    pub max_score: Option<i64>,
    pub factors: Option<serde_json::Value>,
    pub created_at: String,
}

#[derive(Debug)]
struct ValidatedVerdict {
    action: &'static str,
    candidate_key: String,
    candidate_label: Option<String>,
    candidate_user_id: Option<String>,
    surface: Option<String>,
    reason: Option<String>,
    factors: Option<serde_json::Value>,
    total_score: Option<i64>,
    max_score: Option<i64>,
}

fn trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn check_len(value: &Option<String>, max: usize, field: &str) -> Result<(), AliothError> {
    if let Some(text) = value.as_deref() {
        if text.chars().count() > max {
            return Err(AliothError::BadRequest(format!("{field} 超过 {max} 字符")));
        }
    }
    Ok(())
}

fn check_score(value: Option<i64>, field: &str) -> Result<Option<i64>, AliothError> {
    match value {
        Some(score) if score < 0 => Err(AliothError::BadRequest(format!(
            "{field} 不得为负数：{score}"
        ))),
        other => Ok(other),
    }
}

fn validate_input(input: &SuggestionVerdictInput) -> Result<ValidatedVerdict, AliothError> {
    let action = match input.action.trim() {
        "approve" => "approve",
        "reject" => "reject",
        "reassign" => "reassign",
        other => {
            return Err(AliothError::BadRequest(format!(
                "action 必须是 approve / reject / reassign：{other}"
            )))
        }
    };
    let candidate_key = trimmed(Some(&input.candidate_key))
        .ok_or_else(|| AliothError::BadRequest("candidateKey 必填".into()))?;
    check_len(
        &Some(candidate_key.clone()),
        MAX_CANDIDATE_KEY_CHARS,
        "candidateKey",
    )?;
    let candidate_label = trimmed(input.candidate_label.as_deref());
    check_len(
        &candidate_label,
        MAX_CANDIDATE_LABEL_CHARS,
        "candidateLabel",
    )?;
    let candidate_user_id = trimmed(input.candidate_user_id.as_deref());
    check_len(
        &candidate_user_id,
        MAX_CANDIDATE_USER_ID_CHARS,
        "candidateUserId",
    )?;
    if matches!(action, "approve" | "reassign") && candidate_user_id.is_none() {
        return Err(AliothError::BadRequest(
            "批准/改派必须给出 candidateUserId（被分派席位绑定的用户）".into(),
        ));
    }
    let surface = trimmed(input.surface.as_deref());
    check_len(&surface, MAX_SURFACE_CHARS, "surface")?;
    let reason = trimmed(input.reason.as_deref());
    check_len(&reason, MAX_REASON_CHARS, "reason")?;
    if action == "reject" && reason.is_none() {
        return Err(AliothError::BadRequest(
            "否决建议必须填写理由（reason）".into(),
        ));
    }
    let factors = match &input.factors {
        None | Some(serde_json::Value::Null) => None,
        Some(value @ serde_json::Value::Array(_)) => {
            let bytes = serde_json::to_vec(value).map_err(AliothError::from)?.len();
            if bytes > MAX_FACTORS_BYTES {
                return Err(AliothError::BadRequest(format!(
                    "factors 载荷超过上限（{bytes} > {MAX_FACTORS_BYTES} 字节）"
                )));
            }
            Some(value.clone())
        }
        Some(_) => return Err(AliothError::BadRequest("factors 必须是数组".into())),
    };
    let total_score = check_score(input.total_score, "totalScore")?;
    let max_score = check_score(input.max_score, "maxScore")?;
    Ok(ValidatedVerdict {
        action,
        candidate_key,
        candidate_label,
        candidate_user_id,
        surface,
        reason,
        factors,
        total_score,
        max_score,
    })
}

fn verdict_notice(action: &str) -> &'static str {
    match action {
        "approve" => "建议裁定·批准",
        "reject" => "建议裁定·否决",
        _ => "建议裁定·改派",
    }
}

fn suggestion_notice(v: &ValidatedVerdict) -> String {
    v.candidate_label
        .clone()
        .or_else(|| Some(v.candidate_key.clone()))
        .unwrap_or_else(|| "资源建议".to_string())
}

/// 写入一条建议 + 裁定 + 因果桥；批准/改派同事务更新任务分派。
#[allow(clippy::too_many_arguments)]
pub async fn record_verdict(
    pool: &PgPool,
    user_id: i64,
    mission_id: i64,
    input: SuggestionVerdictInput,
    hub: &EventHub,
) -> Result<SuggestionVerdict, AliothError> {
    let v = validate_input(&input)?;
    let mission = repositories::read_entity::<Mission>(pool, mission_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("mission {mission_id} 不存在")))?;
    let mission_text = mission.id.to_string();
    let suggestion_payload = serde_json::json!({
        "kind": "resource-suggestion",
        "missionId": &mission_text,
        "scenarioId": &mission.scenario_id,
        "candidateKey": &v.candidate_key,
        "candidateLabel": &v.candidate_label,
        "candidateUserId": &v.candidate_user_id,
        "surface": &v.surface,
        "totalScore": v.total_score,
        "maxScore": v.max_score,
        "factors": &v.factors,
    });

    let mut tx = pool.begin().await.map_err(AliothError::from_sqlx)?;
    let (s, f, fn_) = repositories::dk_tx(&mut tx).await?;

    let suggestion_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_msgs-op_suggestion"
             (code, notice, content, dk_scene, dk_factor, dk_function, created_by_id, operated_by_id)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id"#,
    )
    .bind(CODE_SUGGESTION)
    .bind(suggestion_notice(&v))
    .bind(suggestion_payload.to_string())
    .bind(s)
    .bind(f)
    .bind(fn_)
    .bind(user_id)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    sqlx::query(
        r#"UPDATE isahl."zc_id_msgs-op_suggestion" SET code = 'C4D-SUG-' || id WHERE id = $1"#,
    )
    .bind(suggestion_id)
    .execute(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;

    let verdict_payload = serde_json::json!({
        "kind": "suggestion-verdict",
        "verdict": v.action,
        "missionId": &mission_text,
        "scenarioId": &mission.scenario_id,
        "suggestionId": suggestion_id.to_string(),
        "candidateKey": &v.candidate_key,
        "candidateLabel": &v.candidate_label,
        "candidateUserId": &v.candidate_user_id,
        "surface": &v.surface,
        "reason": &v.reason,
        "totalScore": v.total_score,
        "maxScore": v.max_score,
        "factors": &v.factors,
        "actorId": user_id.to_string(),
    });
    let (verdict_id, created_at): (i64, DateTime<Utc>) = sqlx::query_as(
        r#"INSERT INTO isahl."zc_id_oper-branch_decide"
             (code, notice, comments, fk_operator, meta, dk_scene, dk_factor, dk_function, created_by_id, operated_by_id)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING id, created_at"#,
    )
    .bind(CODE_BRANCH_DECIDE)
    .bind(verdict_notice(v.action))
    .bind(&v.reason)
    .bind(Some(user_id))
    .bind(serde_json::json!({ "c4d": verdict_payload }))
    .bind(s)
    .bind(f)
    .bind(fn_)
    .bind(user_id)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    sqlx::query(
        r#"UPDATE isahl."zc_id_oper-branch_decide" SET code = 'C4D-BRD-' || id WHERE id = $1"#,
    )
    .bind(verdict_id)
    .execute(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;

    repositories::append_bridge_tx(
        &mut tx,
        "zc_id_operation_rr_reason",
        "C4D-LNK",
        verdict_id,
        suggestion_id,
        user_id,
    )
    .await?;

    if matches!(v.action, "approve" | "reassign") {
        let assigned = v
            .candidate_user_id
            .as_deref()
            .ok_or_else(|| AliothError::BadRequest("缺少 candidateUserId".into()))?;
        let affected = sqlx::query(
            r#"UPDATE isahl."zc_id_oper-action_prj"
                  SET meta = jsonb_set(COALESCE(meta, '{}'::jsonb), '{c4d,assignedUserId}', to_jsonb($2::text), true),
                      updated_at = NOW(),
                      updated_by_id = $3
                WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'C4D-MSN%'"#,
        )
        .bind(mission_id)
        .bind(assigned)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
        if affected.rows_affected() == 0 {
            return Err(AliothError::NotFound(format!(
                "mission {mission_id} 不存在或不属于 C4D 分区"
            )));
        }
    }

    tx.commit().await.map_err(AliothError::from_sqlx)?;

    hub.emit(
        pool,
        "suggestion-verdict",
        "created",
        verdict_id,
        mission.scenario_id.as_deref(),
        user_id,
        Some(&format!("suggestion-verdict:created:{verdict_id}")),
        serde_json::json!({
            "missionId": &mission_text,
            "suggestionId": suggestion_id.to_string(),
            "action": v.action,
            "candidateKey": &v.candidate_key,
            "reason": &v.reason,
        }),
    )
    .await?;

    Ok(SuggestionVerdict {
        id: verdict_id,
        suggestion_id,
        mission_id: mission_text,
        scenario_id: mission.scenario_id,
        action: v.action.to_string(),
        candidate_key: v.candidate_key,
        candidate_label: v.candidate_label,
        candidate_user_id: v.candidate_user_id,
        surface: v.surface,
        reason: v.reason,
        actor_id: user_id.to_string(),
        total_score: v.total_score,
        max_score: v.max_score,
        factors: v.factors,
        created_at: created_at.to_rfc3339(),
    })
}

fn verdict_from_row(
    row: &sqlx::postgres::PgRow,
    fallback_mission_id: &str,
) -> Option<SuggestionVerdict> {
    let id: i64 = row.try_get("id").ok()?;
    let created_at: DateTime<Utc> = row.try_get("created_at").ok()?;
    let operator: Option<i64> = row.try_get("fk_operator").ok().flatten();
    let reason_col: Option<String> = row.try_get("reason").ok().flatten();
    let payload: Option<serde_json::Value> = row.try_get("payload").ok().flatten();
    let suggestion_id_col: Option<i64> = row.try_get("suggestion_id").ok().flatten();
    let payload = payload?;
    let object = payload.as_object()?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let action = text("verdict")?;
    let candidate_key = text("candidateKey")?;
    let suggestion_id = suggestion_id_col
        .or_else(|| text("suggestionId").and_then(|raw| raw.parse::<i64>().ok()))?;
    let actor_id = operator
        .map(|value| value.to_string())
        .or_else(|| text("actorId"))?;
    let reason = reason_col
        .and_then(|value| {
            let trimmed = value.trim().to_string();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .or_else(|| text("reason"));
    let score = |key: &str| object.get(key).and_then(|value| value.as_i64());
    Some(SuggestionVerdict {
        id,
        suggestion_id,
        mission_id: text("missionId").unwrap_or_else(|| fallback_mission_id.to_string()),
        scenario_id: text("scenarioId"),
        action,
        candidate_key,
        candidate_label: text("candidateLabel"),
        candidate_user_id: text("candidateUserId"),
        surface: text("surface"),
        reason,
        actor_id,
        total_score: score("totalScore"),
        max_score: score("maxScore"),
        factors: object
            .get("factors")
            .cloned()
            .filter(|value| !value.is_null()),
        created_at: created_at.to_rfc3339(),
    })
}

const VERDICT_SELECT_MISSION: &str = r#"SELECT op.id,
              op.created_at,
              op.fk_operator,
              op.comments AS reason,
              op.meta->'c4d' AS payload,
              rr.ref_right AS suggestion_id
         FROM isahl."zc_id_oper-branch_decide" op
         LEFT JOIN isahl.zc_id_operation_rr_reason rr
                ON rr.ref_left = op.id AND rr.deleted_at IS NULL
        WHERE op.deleted_at IS NULL
          AND op.code LIKE 'C4D-BRD%'
          AND op.meta->'c4d'->>'missionId' = $1
        ORDER BY op.id DESC"#;

const VERDICT_SELECT_SCENARIO: &str = r#"SELECT op.id,
              op.created_at,
              op.fk_operator,
              op.comments AS reason,
              op.meta->'c4d' AS payload,
              rr.ref_right AS suggestion_id
         FROM isahl."zc_id_oper-branch_decide" op
         LEFT JOIN isahl.zc_id_operation_rr_reason rr
                ON rr.ref_left = op.id AND rr.deleted_at IS NULL
        WHERE op.deleted_at IS NULL
          AND op.code LIKE 'C4D-BRD%'
          AND op.meta->'c4d'->>'scenarioId' = $1
        ORDER BY op.id DESC
        LIMIT $2"#;

/// 任务维度读回（新→旧）；任务存在性由调用方校验。
pub async fn list_verdicts(
    pool: &PgPool,
    mission_id: i64,
) -> Result<Vec<SuggestionVerdict>, AliothError> {
    let mission_text = mission_id.to_string();
    let rows = sqlx::query(VERDICT_SELECT_MISSION)
        .bind(&mission_text)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(rows
        .iter()
        .filter_map(|row| verdict_from_row(row, &mission_text))
        .collect())
}

/// 想定维度读回（审计聚合源；调用方按 limit+1 取数并显式披露截断）。
pub async fn list_verdicts_by_scenario(
    pool: &PgPool,
    scenario_id: &str,
    limit: i64,
) -> Result<Vec<SuggestionVerdict>, AliothError> {
    let rows = sqlx::query(VERDICT_SELECT_SCENARIO)
        .bind(scenario_id)
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(rows
        .iter()
        .filter_map(|row| verdict_from_row(row, ""))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(action: &str) -> SuggestionVerdictInput {
        SuggestionVerdictInput {
            action: action.into(),
            candidate_key: "seat-soldier".into(),
            candidate_label: Some("Soldier A".into()),
            candidate_user_id: Some("u1".into()),
            surface: Some("soldier".into()),
            reason: None,
            factors: Some(
                serde_json::json!([{"key":"availability","score":3,"max":3,"code":"online","tone":"ok"}]),
            ),
            total_score: Some(3),
            max_score: Some(3),
        }
    }

    #[test]
    fn reject_requires_reason() {
        let error = validate_input(&input("reject")).expect_err("否决缺理由必须拒绝");
        match error {
            AliothError::BadRequest(message) => assert!(message.contains("理由"), "{message}"),
            other => panic!("unexpected error: {other:?}"),
        }
        let mut with_reason = input("reject");
        with_reason.reason = Some("  seat too far  ".into());
        let ok = validate_input(&with_reason).expect("带理由否决通过");
        assert_eq!(ok.reason.as_deref(), Some("seat too far"));
    }

    #[test]
    fn approve_and_reassign_require_bound_user() {
        let mut no_user = input("approve");
        no_user.candidate_user_id = None;
        assert!(matches!(
            validate_input(&no_user),
            Err(AliothError::BadRequest(_))
        ));
        no_user.action = "reassign".into();
        assert!(matches!(
            validate_input(&no_user),
            Err(AliothError::BadRequest(_))
        ));
    }

    #[test]
    fn rejects_unknown_action_and_non_array_factors() {
        assert!(matches!(
            validate_input(&input("delegate")),
            Err(AliothError::BadRequest(_))
        ));
        let mut bad_factors = input("approve");
        bad_factors.factors = Some(serde_json::json!({"key":"availability"}));
        assert!(matches!(
            validate_input(&bad_factors),
            Err(AliothError::BadRequest(_))
        ));
    }
}
