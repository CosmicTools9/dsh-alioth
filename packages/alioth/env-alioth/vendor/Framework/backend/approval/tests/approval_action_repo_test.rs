//! ApprovalAction 仓储回归测试（2026-11-08：三处手写 SQL 的 SELECT 列必须与表结构一致）。
//!
//! 背景：`zc_id_deta-opinion` 无 `fk_subject` 列（实际 `fk_biller`），但仓储 get/create/update
//! 曾残留 `fk_subject AS fk_biller` ⇒ 运行期 `字段 "fk_subject" 不存在` 500
//! （`GET|PUT|DELETE /approval-actions/{id}` 与 `POST /approval-instances/{id}/remind`）。
//! 本测试钉死 create → get → update 回读链（任一 SQL 列名再漂移即红）。
//!
//! ```bash
//! DATABASE_URL=postgresql://isahl@localhost:5432/aliothstudio_test \
//!   cargo test -p approval --test approval_action_repo_test -- --test-threads=1
//! ```

use ::common::testing::connect_test_db;
use approval::models::{CreateApprovalActionRequest, UpdateApprovalActionRequest};
use approval::repositories::ApprovalActionRepository;
use crud::AliothRepository;

fn tag() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("approval-action-probe-{}-{}", std::process::id(), nanos)
}

#[tokio::test]
async fn approval_action_repo_roundtrip_reads_fk_biller() {
    let pool = connect_test_db().await;
    let repo = ApprovalActionRepository::new(pool.clone());
    let code = tag();

    let created = repo
        .create(
            CreateApprovalActionRequest {
                summary: format!("{code}-create"),
                code: Some(code.clone()),
                fk_list: None,
            },
            1,
        )
        .await
        .expect("create MUST 成功（SQL 列名必须与 zc_id_deta-opinion 表结构一致）");

    let fetched = repo
        .get(created.id)
        .await
        .expect("get MUST 成功")
        .expect("create 后 get MUST 命中");
    assert_eq!(fetched.summary, format!("{code}-create"));

    let updated = repo
        .update(
            created.id,
            UpdateApprovalActionRequest {
                summary: Some(format!("{code}-updated")),
                code: Some(code.clone()),
            },
            1,
        )
        .await
        .expect("update MUST 成功")
        .expect("update MUST 返回行");
    assert_eq!(updated.summary, format!("{code}-updated"));

    // 清理零残留（硬删；仓储 delete 为软删）
    sqlx::query(r#"DELETE FROM isahl."zc_id_deta-opinion" WHERE id = $1"#)
        .bind(created.id)
        .execute(&pool)
        .await
        .expect("清理探针行");
}
