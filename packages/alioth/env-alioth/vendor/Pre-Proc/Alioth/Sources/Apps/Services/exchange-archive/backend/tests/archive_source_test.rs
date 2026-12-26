//! 归档源 canonical 隔离证据（change `add-cta-investigation-evidence-loop` Task 1）。
//!
//! 契约（design D4「共享表/继承族必须在读侧显式隔离」）：
//! - 归档源只接纳 canonical 正式交易事实（静态坐标 `TX/FHC/↓_EP` + 数组 timeline）；
//!   原始源行/候选/归档/回放行（旧坐标/对象载荷）不进入快照；
//! - 旧扁平对象（非 canonical timeline 数组）⇒ 显式**数据质量错误**，禁止静默产出空快照；
//! - 还原回插保留 canonical 坐标与数组 timeline（还原后仍在 canonical 读径）。

mod support;

use serde_json::json;
use support::*;

fn archive_uri(vault: i64) -> String {
    format!("/service/exchange-archive/archive-vaults/{vault}/archive")
}

/// 非 canonical 叶行（真实载体形状）：`timeline` 任意载荷；坐标可切旧三元组。
async fn insert_leaf_row(
    pool: &sqlx::PgPool,
    id: i64,
    subject: i64,
    timeline: serde_json::Value,
    legacy_coords: bool,
) {
    let (scene, factor, function) = if legacy_coords {
        ("TX", "FHB", "↓_GN")
    } else {
        ("TX", "FHC", "↓_EP")
    };
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, timeline, fk_subject, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = $6 AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = $7 AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = $8 AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-ASRC-ROW-{id}"))
    .bind(format!("M38 归档源行 {id}"))
    .bind(timeline)
    .bind(subject)
    .bind(scene)
    .bind(factor)
    .bind(function)
    .execute(pool)
    .await
    .expect("插入归档源夹具行");
}

/// 归档源只含 canonical facts：混合行型（旧坐标/对象载荷/运行行）全部排除。
#[tokio::test]
async fn archive_source_contains_only_canonical_facts() {
    run_isolated(|pool, base| async move {
        let vault = base + 1;
        let subject = base + 2;
        let (canon_a, canon_b) = (base + 3, base + 4);
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, canon_a, subject).await;
        insert_source_event(&pool, canon_b, subject).await;

        // 同指针命中的非 canonical 行：原始源行 / 候选 / 旧扁平对象 / 归档回放运行行。
        insert_leaf_row(&pool, base + 5, subject, json!({"file": "raw-1"}), false).await;
        insert_leaf_row(&pool, base + 6, subject, json!({"candidate": "c-1"}), false).await;
        insert_leaf_row(&pool, base + 7, subject, json!({"payload": 7}), false).await;
        insert_leaf_row(
            &pool,
            base + 8,
            subject,
            json!({"kind": "archive-snapshot", "rows": []}),
            true,
        )
        .await;
        insert_leaf_row(
            &pool,
            base + 9,
            subject,
            json!({"kind": "restore-summary", "restored": 1}),
            true,
        )
        .await;
        // 旧坐标 + canonical 数组：坐标判别必须排除
        insert_leaf_row(
            &pool,
            base + 10,
            subject,
            json!([{ "at": "2026-03-06T10:05:00+08:00", "step": 1 }]),
            true,
        )
        .await;

        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(status, 200, "归档 MUST 成功: {body}");
        assert_eq!(
            body["rowsSnapshotted"],
            json!(2),
            "只有 canonical facts 进入归档源: {body}"
        );

        let snapshots = snapshot_rows(&pool, vault).await;
        assert_eq!(snapshots.len(), 1, "MUST 恰好一条快照行");
        let rows = snapshots[0]["rows"].as_array().expect("rows 数组");
        let ids: Vec<&str> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
        assert_eq!(
            ids,
            vec![canon_a.to_string(), canon_b.to_string()],
            "快照 MUST 只含 canonical facts: {rows:?}"
        );
        for row in rows {
            assert!(
                row.get("categoryId").is_none(),
                "快照行 MUST NOT 携带类别字段（类别字典不参与判别）: {row}"
            );
            assert!(
                row["timeline"].is_array(),
                "快照行 timeline MUST 为 canonical 数组: {row}"
            );
        }
    })
    .await;
}

/// 指针只命中非 canonical 行 ⇒ 显式数据质量错误（不得空成功、不得写快照）。
#[tokio::test]
async fn archive_rejects_pointer_hitting_only_non_canonical_rows() {
    run_isolated(|pool, base| async move {
        let vault = base + 21;
        let subject = base + 22;
        let legacy = base + 23;
        insert_vault_url(
            &pool,
            vault,
            &format!("zc_id_even-log|id|{legacy}"),
            Some(1),
        )
        .await;
        insert_leaf_row(&pool, legacy, subject, json!({"payload": 7}), false).await;

        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(status, 400, "旧扁平对象 MUST 数据质量错误: {body}");
        let message = body["message"].as_str().expect("错误信封 message");
        assert!(
            message.contains("数据质量"),
            "错误 MUST 明示数据质量异常: {message}"
        );
        assert!(
            snapshot_rows(&pool, vault).await.is_empty(),
            "失败路径 MUST NOT 留下快照行"
        );
    })
    .await;
}

/// canonical 类别但 timeline 非契约形状（对象/字符串 step）⇒ 显式数据质量错误。
#[tokio::test]
async fn archive_rejects_non_contract_canonical_timeline() {
    run_isolated(|pool, base| async move {
        let subject = base + 32;

        // 对象 timeline（类别正确但形状违规）
        let vault_a = base + 31;
        let row_a = base + 33;
        insert_vault_url(
            &pool,
            vault_a,
            &format!("zc_id_even-log|id|{row_a}"),
            Some(1),
        )
        .await;
        insert_leaf_row(&pool, row_a, subject, json!({"payload": 7}), false).await;
        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault_a)).await;
        assert_eq!(status, 400, "对象 timeline MUST 数据质量错误: {body}");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|m| m.contains("数据质量")),
            "{body}"
        );

        // 字符串 step（旧 demo 形态）
        let vault_b = base + 34;
        let row_b = base + 35;
        insert_vault_url(
            &pool,
            vault_b,
            &format!("zc_id_even-log|id|{row_b}"),
            Some(1),
        )
        .await;
        insert_leaf_row(
            &pool,
            row_b,
            subject,
            json!([{ "at": "2026-03-06T10:05:00+08:00", "step": "转出" }]),
            false,
        )
        .await;
        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault_b)).await;
        assert_eq!(status, 400, "字符串 step MUST 数据质量错误: {body}");
        assert!(
            snapshot_rows(&pool, vault_b).await.is_empty(),
            "失败路径 MUST NOT 留下快照行"
        );

        // label 存在但非字符串
        let vault_c = base + 36;
        let row_c = base + 37;
        insert_vault_url(
            &pool,
            vault_c,
            &format!("zc_id_even-log|id|{row_c}"),
            Some(1),
        )
        .await;
        insert_leaf_row(
            &pool,
            row_c,
            subject,
            json!([{ "at": "2026-03-06T10:05:00+08:00", "step": 1, "label": 7 }]),
            false,
        )
        .await;
        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault_c)).await;
        assert_eq!(status, 400, "非字符串 label MUST 数据质量错误: {body}");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|m| m.contains("label")),
            "错误 MUST 指明 label 缺陷: {body}"
        );
        assert!(
            snapshot_rows(&pool, vault_c).await.is_empty(),
            "失败路径 MUST NOT 留下快照行"
        );
    })
    .await;
}
