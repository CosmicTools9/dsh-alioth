//! 联训想定模拟行隔离负控（change `add-command-center-c4kisr-closure` Task 2.8）。
//!
//! 契约：`zc_id_oper-action_prj`（IngestJob）与 `zc_id_even-log`（canonical 事实 / 想定事件）
//! 中的 `C4D-` code 行 MUST NOT 出现在转换服务列表/计数（IngestRecord 已迁
//! `ext_cta_extract.file_load`），也不得被直接 id 探测命中。

mod support;

use common::data::ListQuery;
use crud::AliothRepository;
use sqlx::PgPool;

use alioth_service_exchange_ingest::repositories::{
    canonical_latest_fact_by_code, ingest_job_exists, ingest_job_meta, IngestJobRepository,
    IngestRecordRepository,
};
use support::run_isolated;

fn list_query() -> ListQuery {
    ListQuery {
        page: 1,
        page_size: 200,
        ..Default::default()
    }
}

/// `C4D-` 作业行（`zc_id_oper-action_prj`；独立坐标 JB/CDB/↓_EP）。
async fn insert_c4d_job(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_oper-action_prj"
               (id, code, notice, meta, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '模拟作业', '{"scenarioId":"SCN-C4D-NEG"}'::jsonb, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'CDB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("C4D-JOB-{id}"))
    .execute(pool)
    .await
    .expect("插入 C4D 作业行");
}

/// `C4D-` 记录行——**canonical 坐标 + 数组 timeline**（若仅靠坐标判别会漏出 ⇒ 负控对抗性最强）。
async fn insert_c4d_canonical_record(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, timeline, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '模拟事实',
                   '[{"at":"2026-01-01T00:00:00Z","step":1,"label":"SCN-C4D-NEG"}]'::jsonb, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("C4D-FACT-{id}"))
    .execute(pool)
    .await
    .expect("插入 C4D canonical 记录行");
}

#[tokio::test]
async fn simulated_rows_absent_from_ingest_lists_and_guarded_paths() {
    run_isolated(|pool, base| async move {
        let jobs = IngestJobRepository::new(pool.clone());
        let records = IngestRecordRepository::new(pool.clone());

        let jobs_total_before = jobs.list(&list_query()).await.unwrap().total;
        let records_total_before = records.list(&list_query()).await.unwrap().total;

        let (job_id, record_id) = (base + 1, base + 2);
        insert_c4d_job(&pool, job_id).await;
        insert_c4d_canonical_record(&pool, record_id).await;

        let job_page = jobs.list(&list_query()).await.unwrap();
        assert_eq!(
            jobs_total_before, job_page.total,
            "C4D- 作业行 MUST NOT 改变 IngestJob 列表 total"
        );
        assert!(
            job_page.items.iter().all(|row| row.id != job_id),
            "C4D- 作业行 MUST NOT 出现在 IngestJob 列表"
        );

        let record_page = records.list(&list_query()).await.unwrap();
        assert_eq!(
            records_total_before, record_page.total,
            "C4D- 记录行 MUST NOT 改变 IngestRecord 列表 total"
        );
        assert!(
            record_page.items.iter().all(|row| row.id != record_id),
            "C4D- 记录行 MUST NOT 出现在 IngestRecord 列表（含 canonical 坐标行）"
        );

        // 直接 id 守卫（`POST /ingest-jobs/{id}/run` 的读取面）。
        assert!(
            !ingest_job_exists(&pool, job_id).await.unwrap(),
            "C4D- 作业行 MUST NOT 通过存在性守卫"
        );
        assert!(
            ingest_job_meta(&pool, job_id).await.unwrap().is_none(),
            "C4D- 作业行 MUST NOT 可读 meta"
        );
        assert!(
            canonical_latest_fact_by_code(&pool, &format!("C4D-FACT-{record_id}"))
                .await
                .unwrap()
                .is_none(),
            "C4D- 事实码 MUST NOT 命中 canonical 最新事实读径"
        );
    })
    .await;
}
