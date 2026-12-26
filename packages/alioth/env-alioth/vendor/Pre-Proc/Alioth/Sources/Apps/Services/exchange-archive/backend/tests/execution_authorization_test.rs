//! Archive 命令执行授权前置（change `fix-cta-architecture-deepening`，M38 Task 3 切片三）。
//!
//! 契约（`specs/cta-exchange-foundry/spec.md`）：注册路由
//! `POST /service/exchange-archive/archive-vaults/{id}/archive` 在缺失实际
//! vault read+update / 源行 read / `restore_runs` collection create 时拒绝，且快照行、
//! vault 容量事实、OA、`OP-*` 主状态桥均无变化。

mod support;

use serde_json::json;

use support::*;

fn archive_uri(vault: i64) -> String {
    format!("/service/exchange-archive/archive-vaults/{vault}/archive")
}

#[tokio::test]
async fn denial_rejects_before_snapshot_or_status() {
    run_isolated(|pool, base| async move {
        let vault = base + 1;
        let subject = base + 2;
        let event_a = base + 3;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, event_a, subject).await;
        let before = vault_state(&pool, vault).await;

        let (status, body) =
            post_json(&pool, ctx_for(base + 900, false), &archive_uri(vault)).await;
        assert!(
            !(200..300).contains(&status),
            "无实际 vault/源行权限 MUST 拒绝（实际 {status}: {body}）"
        );
        assert!(
            snapshot_rows(&pool, vault).await.is_empty(),
            "拒绝不得不写快照行"
        );
        assert_eq!(
            vault_state(&pool, vault).await,
            before,
            "拒绝不得改 vault 容量事实"
        );
        assert_eq!(bridge_rows(&pool, vault).await, 0, "拒绝不得写主状态桥");
    })
    .await;
}

#[tokio::test]
async fn standalone_mode_archives_without_pdp() {
    run_isolated(|pool, base| async move {
        let vault = base + 11;
        let subject = base + 12;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, base + 13, subject).await;
        insert_source_event(&pool, base + 14, subject).await;

        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(status, 200, "standalone MUST 放行: {body}");
        assert_eq!(body["rowsSnapshotted"], json!(2), "{body}");
        assert_eq!(
            snapshot_rows(&pool, vault).await.len(),
            1,
            "MUST 落一条快照行"
        );
    })
    .await;
}

#[tokio::test]
async fn admin_happy_path_authorizes_through_evaluator() {
    run_isolated(|pool, base| async move {
        let vault = base + 21;
        let subject = base + 22;
        let user = attach_admin(&pool, base + 902).await;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, base + 23, subject).await;

        let (status, body) = post_json(&pool, ctx_for(user, false), &archive_uri(vault)).await;
        assert_eq!(status, 200, "admin MUST 通过 evaluator 放行: {body}");
        assert_eq!(body["rowsSnapshotted"], json!(1), "{body}");
    })
    .await;
}

#[tokio::test]
async fn explicit_prohibition_denies_admin_before_side_effects() {
    run_isolated(|pool, base| async move {
        let vault = base + 31;
        let subject = base + 32;
        let user = attach_admin(&pool, base + 903).await;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, base + 33, subject).await;
        prohibit(&pool, "archive_vaults", vault, &["update"]).await;
        let before = vault_state(&pool, vault).await;

        let (status, body) = post_json(&pool, ctx_for(user, false), &archive_uri(vault)).await;
        assert_eq!(
            status, 403,
            "显式 prohibition MUST 拒绝 admin（实际 {status}: {body}）"
        );
        assert!(
            snapshot_rows(&pool, vault).await.is_empty(),
            "拒绝不得不写快照"
        );
        assert_eq!(vault_state(&pool, vault).await, before);
    })
    .await;
}

/// 非法源指针在状态写之前返回配置错误（无快照、无状态桥）。
#[tokio::test]
async fn invalid_source_pointer_fails_before_status() {
    run_isolated(|pool, base| async move {
        let vault = base + 41;
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_stor-plc-repository"
                   (id, code, notice, url, created_by_id, updated_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, $4, 1, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'JA' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'CDA' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FH' AND deleted_at IS NULL))"#,
        )
        .bind(vault)
        .bind(format!("M38-ARC-BAD-{vault}"))
        .bind("M38 非法指针库")
        .bind("zc_id_stor-data|id|1")
        .execute(&pool)
        .await
        .expect("插入非法指针 vault 夹具");

        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(status, 400, "非法源指针 MUST 400（实际 {status}: {body}）");
        assert_eq!(bridge_rows(&pool, vault).await, 0, "配置错误不得写状态桥");
    })
    .await;
}
