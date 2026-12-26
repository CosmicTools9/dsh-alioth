//! 联训想定模拟行隔离负控（change `add-command-center-c4kisr-closure` Task 2.8）。
//!
//! 契约：`zc_id_even-log`（RestoreRun）与 `zc_id_stor-ctn-fold`（ArchiveBatch 叶表）中的
//! `C4D-` code 行 MUST NOT 出现在归档服务的列表/计数/单条读径。夹具带独立 dk 三元组 + scenarioId。
//! （想定快照现落 `zc_id_stor-plc-url`；批次夹具仍落批次叶，使 `C4D-` 静态过滤保持为有效负控。）

mod support;

use common::data::ListQuery;
use crud::AliothRepository;
use sqlx::PgPool;

use alioth_service_exchange_archive::repositories::{ArchiveBatchRepository, RestoreRunRepository};
use support::run_isolated;

fn list_query() -> ListQuery {
    ListQuery {
        page: 1,
        page_size: 200,
        ..Default::default()
    }
}

/// `C4D-` 回放运行行（`zc_id_even-log`；独立坐标 TX/FHA/↓_FA，非 canonical ↓_EP）。
async fn insert_c4d_restore_run(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, timeline, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '模拟回放行',
                   '{"kind":"restore-summary","vaultId":"1","scenarioId":"SCN-C4D-NEG"}'::jsonb, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FA' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("C4D-RUN-{id}"))
    .execute(pool)
    .await
    .expect("插入 C4D 回放行");
}

/// `C4D-` 归档批次行（批次叶 `zc_id_stor-ctn-fold`；独立坐标 JA/GFA/↓_KA）。
async fn insert_c4d_archive_batch(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stor-ctn-fold"
               (id, code, notice, url, qk_capacity, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '模拟归档批次', $3, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'GFA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_KA' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("C4D-ARC-{id}"))
    .bind(format!("archive|scenario|SCN-C4D-NEG|{id}"))
    .execute(pool)
    .await
    .expect("插入 C4D 归档批次");
}

#[tokio::test]
async fn simulated_rows_absent_from_archive_lists_and_gets() {
    run_isolated(|pool, base| async move {
        let restore_runs = RestoreRunRepository::new(pool.clone());
        let batches = ArchiveBatchRepository::new(pool.clone());

        let runs_total_before = restore_runs.list(&list_query()).await.unwrap().total;
        let batches_total_before = batches.list(&list_query()).await.unwrap().total;

        let (run_id, batch_id) = (base + 1, base + 2);
        insert_c4d_restore_run(&pool, run_id).await;
        insert_c4d_archive_batch(&pool, batch_id).await;

        let runs = restore_runs.list(&list_query()).await.unwrap();
        assert_eq!(
            runs_total_before, runs.total,
            "C4D- 回放行 MUST NOT 改变 RestoreRun 列表 total"
        );
        assert!(
            runs.items.iter().all(|row| row.id != run_id),
            "C4D- 回放行 MUST NOT 出现在 RestoreRun 列表"
        );
        assert!(
            restore_runs.get(run_id).await.unwrap().is_none(),
            "C4D- 回放行 MUST NOT 可单条读取"
        );

        let page = batches.list(&list_query()).await.unwrap();
        assert_eq!(
            batches_total_before, page.total,
            "C4D- 批次行 MUST NOT 改变 ArchiveBatch 列表 total"
        );
        assert!(
            page.items.iter().all(|row| row.id != batch_id),
            "C4D- 批次行 MUST NOT 出现在 ArchiveBatch 列表"
        );
        assert!(
            batches.get(batch_id).await.unwrap().is_none(),
            "C4D- 批次行 MUST NOT 可单条读取"
        );
    })
    .await;
}
