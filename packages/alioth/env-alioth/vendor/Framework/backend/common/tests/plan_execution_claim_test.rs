//! plan_execution 调度认领 / 回填 / 保守回收公共 API 集成测试（真实 DB）

use common::plan_execution::{
    claim_plan_execution, complete_plan_execution, ensure_plan_execution_claim_index,
    mark_interrupted_plan_execution, plan_execution_claim_code, PlanExecutionError,
    PlanExecutionOutcome,
};
use sqlx::PgPool;

async fn test_pool() -> PgPool {
    common::testing::connect_test_db().await
}

type RowSnapshot = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn snapshot_row(pool: &PgPool, execution_id: i64) -> RowSnapshot {
    sqlx::query_as(
        r#"SELECT meta->'scheduler'->>'status', comments, notice, meta::text
           FROM isahl."zc_id_oper-planing" WHERE id = $1"#,
    )
    .bind(execution_id)
    .fetch_one(pool)
    .await
    .expect("snapshot row")
}

#[tokio::test]
async fn claim_complete_and_interrupted_reclamation_contract() {
    let pool = test_pool().await;
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("JE", "FMA", "↓_CH"))
            .await
            .expect("resolve plan coords");
    let plan_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_plan-personal"
           (notice, code, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES ('claim-api-test', $1, 1, $2, $3, $4) RETURNING id"#,
    )
    .bind(format!("t-claim-api-{}", std::process::id()))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(&pool)
    .await
    .expect("insert plan");

    ensure_plan_execution_claim_index(&pool)
        .await
        .expect("ensure claim index");
    let minute = chrono::Utc::now().timestamp() / 60;
    let plan_code = format!("t-claim-api-plan-{}", std::process::id());

    let claim = claim_plan_execution(&pool, plan_id, &plan_code, minute, common::SYSTEM_USER_ID)
        .await
        .expect("claim")
        .expect("claimed");
    assert_eq!(claim.code, plan_execution_claim_code(plan_id, minute));

    // 同分钟第二次认领冲突（唯一索引）
    let conflict = claim_plan_execution(&pool, plan_id, &plan_code, minute, common::SYSTEM_USER_ID)
        .await
        .expect("second claim");
    assert!(conflict.is_none(), "同分钟认领必须冲突");

    let status: Option<String> = sqlx::query_scalar(
        r#"SELECT meta->'scheduler'->>'status' FROM isahl."zc_id_oper-planing" WHERE id = $1"#,
    )
    .bind(claim.execution_id)
    .fetch_one(&pool)
    .await
    .expect("status");
    assert_eq!(status.as_deref(), Some("started"));

    // 保守回收：started → interrupted_unknown，重复调用幂等返回 false
    assert!(
        mark_interrupted_plan_execution(&pool, plan_id, &plan_code, minute)
            .await
            .expect("mark interrupted")
    );
    let (status, comments): (Option<String>, Option<String>) = sqlx::query_as(
        r#"SELECT meta->'scheduler'->>'status', comments
           FROM isahl."zc_id_oper-planing" WHERE id = $1"#,
    )
    .bind(claim.execution_id)
    .fetch_one(&pool)
    .await
    .expect("interrupted row");
    assert_eq!(status.as_deref(), Some("interrupted_unknown"));
    assert!(comments.unwrap_or_default().contains("结果未知"));
    assert!(
        !mark_interrupted_plan_execution(&pool, plan_id, &plan_code, minute)
            .await
            .expect("mark again")
    );

    // 迟到回填：interrupted_unknown 不是 started，succeeded/failed/no_handler 均被拒且内容不变
    let before_late = snapshot_row(&pool, claim.execution_id).await;
    let late_outcomes: [PlanExecutionOutcome<'static>; 3] = [
        PlanExecutionOutcome::Succeeded {
            summary: "late stale success",
            processed: 1,
        },
        PlanExecutionOutcome::Failed {
            error: "late stale failure",
        },
        PlanExecutionOutcome::NoHandler,
    ];
    for outcome in late_outcomes {
        let err = complete_plan_execution(&pool, &claim, outcome)
            .await
            .expect_err("late complete after interrupted_unknown MUST be rejected");
        match err {
            PlanExecutionError::ExecutionRecordConflict {
                execution_id,
                status,
            } => {
                assert_eq!(execution_id, claim.execution_id);
                assert_eq!(status, "interrupted_unknown");
            }
            other => panic!("expected ExecutionRecordConflict, got {other:?}"),
        }
    }
    let after_late = snapshot_row(&pool, claim.execution_id).await;
    assert_eq!(
        after_late, before_late,
        "rejected late complete MUST NOT change status/comments/notice/meta"
    );

    // 终态（failed）不被回收改写；complete 回填同一条记录
    let next_minute = minute + 1;
    let claim2 = claim_plan_execution(
        &pool,
        plan_id,
        &plan_code,
        next_minute,
        common::SYSTEM_USER_ID,
    )
    .await
    .expect("claim2")
    .expect("claimed2");
    complete_plan_execution(
        &pool,
        &claim2,
        PlanExecutionOutcome::Failed {
            error: "claim-api-boom",
        },
    )
    .await
    .expect("complete failed");
    assert!(
        !mark_interrupted_plan_execution(&pool, plan_id, &plan_code, next_minute)
            .await
            .expect("terminal untouched")
    );
    let (status, error_text, comments): (Option<String>, Option<String>, Option<String>) =
        sqlx::query_as(
            r#"SELECT meta->'scheduler'->>'status', meta->'scheduler'->>'error', comments
               FROM isahl."zc_id_oper-planing" WHERE id = $1"#,
        )
        .bind(claim2.execution_id)
        .fetch_one(&pool)
        .await
        .expect("failed row");
    assert_eq!(status.as_deref(), Some("failed"));
    assert_eq!(error_text.as_deref(), Some("claim-api-boom"));
    assert!(comments.unwrap_or_default().contains("执行失败"));

    // cleanup
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_oper-planing"
           WHERE fk_subject = $1 AND code LIKE ('plan-exec-' || $1::text || '-%')"#,
    )
    .bind(plan_id)
    .execute(&pool)
    .await
    .expect("cleanup oper-planing");
    sqlx::query(r#"DELETE FROM isahl."zc_id_plan-personal" WHERE id = $1"#)
        .bind(plan_id)
        .execute(&pool)
        .await
        .expect("cleanup plan");
}
