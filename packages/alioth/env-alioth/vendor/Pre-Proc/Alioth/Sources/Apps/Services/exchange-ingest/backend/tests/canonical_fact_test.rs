//! Canonical 交易写径证据（change add-cta-investigation-evidence-loop Task 1）。
//!
//! 契约（design D4/D5）：
//! - 正式交易事实**只**经 `materialize_exchange_fact` 写入：事件行 + 标量真值（日期/金额）
//!   + 模型有效关系（账户/票据桥）同事务；坐标固定 `TX/FHC/↓_EP`；
//! - timeline = 数组，`step` 为数值、`amountId` 为字符串（ID string 契约）、`label` 可选；
//! - 重放同一输入幂等（同 id、零重复行）；内容变化追加新版本；
//! - canonical 判别 = 静态坐标 `TX/FHC/↓_EP` + 数组 timeline（父表/叶表同谓词；类别字典不参与，
//!   `cate-log` 属模型级契约表，ns 不新增语义行）。
//!
//! 夹具：run 段 id + 固定演示段字典行（`EXCHANGE_FACT` cat 行 2533274790395904161）——
//! 字典行只由 ns 种子供给，测试仅在测试库缺行时补同 id，不产生运行期字典写径。

mod support;

use alioth_service_exchange_ingest::canonical_fact::{
    materialize_exchange_fact, parse_canonical_timeline, CanonicalFactInput, CanonicalStepInput,
    TimelineDefect, CANONICAL_EXCHANGE_ROW_FILTER,
};
use rust_decimal::Decimal;
use serde_json::json;
use support::run_isolated;

/// canonical 坐标：测试库真实解析 `TX/FHC/↓_EP`（禁假 id；维度行缺失即红）。
async fn coords(pool: &sqlx::PgPool) -> (Option<i64>, Option<i64>, Option<i64>) {
    let mut tx = pool.begin().await.expect("坐标解析事务");
    let resolved = ontology_binding::resolve_conn(&mut tx, ("TX", "FHC", "↓_EP"))
        .await
        .expect("坐标解析 MUST 成功");
    tx.commit().await.expect("坐标解析提交");
    assert!(
        resolved.0.is_some() && resolved.1.is_some() && resolved.2.is_some(),
        "测试库 MUST 具备 TX/FHC/↓_EP 维度行（canonical 坐标前提）"
    );
    resolved
}

fn input(code: &str, amount: Decimal) -> CanonicalFactInput {
    CanonicalFactInput {
        code: code.to_string(),
        name: format!("{code} 首笔转出"),
        comments: Some("canonical 写径夹具".to_string()),
        occurred_on: "2026-03-06".to_string(),
        leaf: "bank".to_string(),
        place_id: None,
        subject_id: None,
        account_id: None,
        bill_id: None,
        steps: vec![CanonicalStepInput {
            at: "2026-03-06T10:05:00+08:00".to_string(),
            step: 1,
            label: Some("转出".to_string()),
            amount: Some(amount),
            direction: Some("out".to_string()),
        }],
    }
}

const CLEANUP_SQL: &[&str] = &[r#"DELETE FROM isahl."zc_id_stat-smt-voucher" WHERE code LIKE $1"#];

async fn cleanup(pool: &sqlx::PgPool, code: &str) {
    common::testing::cleanup_run_plan(pool, code, CLEANUP_SQL, &[], &[])
        .await
        .expect("清理 statement 夹具");
}

/// 事实行回读形状（code, 三维坐标, 日期, 主体, income）——类型别名避免 clippy::type_complexity。
type FactRow = (
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

/// 写径：statement 叶 + 日期/金额标量 + 固定坐标。
#[tokio::test]
#[allow(clippy::type_complexity)]
async fn materializes_statement_with_scalars_and_canonical_coords() {
    run_isolated(|pool, base| async move {
        let code = format!("T1-CANON-{base}-A");
        let subject = base + 62;
        let mut fact = input(&code, Decimal::new(24000000, 0));
        fact.subject_id = Some(subject);
        let fact_id = materialize_exchange_fact(&pool, fact, coords(&pool).await, 1)
            .await
            .expect("canonical 写入 MUST 成功");

        let (code_db, dk_scene, dk_factor, dk_function, qk_date, fk_subject, qk_outgo): FactRow =
            sqlx::query_as(
                r#"SELECT code, dk_scene, dk_factor, dk_function, qk_date, fk_subject, qk_outgo
                     FROM isahl."zc_id_stat-smt-voucher" WHERE id = $1"#,
            )
            .bind(fact_id)
            .fetch_one(&pool)
            .await
            .expect("回读事实行");

        assert_eq!(code_db.as_deref(), Some(code.as_str()));
        assert_eq!(
            (dk_scene, dk_factor, dk_function),
            coords(&pool).await,
            "坐标 MUST 为调用方传入的 TX/FHC/↓_EP 解析结果"
        );
        assert_eq!(
            fk_subject,
            Some(subject),
            "fk_subject MUST 等于输入 subject_id"
        );
        let date_value: Option<chrono::DateTime<chrono::Utc>> =
            sqlx::query_scalar(r#"SELECT date FROM isahl."zc_id_scal-date" WHERE id = $1"#)
                .bind(qk_date.expect("qk_date MUST 非空"))
                .fetch_optional(&pool)
                .await
                .expect("回查日期标量");
        assert_eq!(
            date_value.map(|d| d.date_naive().to_string()),
            Some("2026-03-06".to_string()),
            "qk_date MUST 指向 occurred_on 的日期标量真值"
        );
        let mark: Option<Decimal> =
            sqlx::query_scalar(r#"SELECT mark FROM isahl."zc_id_scal-common" WHERE id = $1"#)
                .bind(qk_outgo.expect("qk_outgo MUST 非空"))
                .fetch_one(&pool)
                .await
                .expect("金额标量 MUST 存在");
        assert_eq!(
            mark,
            Some(Decimal::new(24000000, 0)),
            "金额 MUST 为标量真值"
        );

        cleanup(&pool, &code).await;
    })
    .await;
}

/// 重放同一输入：同 id、零重复行、桥不重复；内容变化追加新版本（旧行保留）。
#[tokio::test]
async fn replay_is_idempotent_and_content_change_appends_version() {
    run_isolated(|pool, base| async move {
        let code = format!("T1-CANON-{base}-B");
        let mut first = input(&code, Decimal::new(24000000, 0));
        first.subject_id = Some(base + 10);
        first.account_id = Some(base + 11);

        let id_a = materialize_exchange_fact(&pool, first.clone(), coords(&pool).await, 1)
            .await
            .expect("首次写入");
        let id_b = materialize_exchange_fact(&pool, first.clone(), coords(&pool).await, 1)
            .await
            .expect("重放写入");
        assert_eq!(id_a, id_b, "重放 MUST 返回同一事实 id");

        let rows: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_stat-smt-voucher" WHERE code = $1"#,
        )
        .bind(&code)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(rows, 1, "重放 MUST NOT 追加重复事实行");

        let account_bridges: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl.zc_id_subjects_rr_account WHERE ref_left = $1 AND ref_right = $2"#,
        )
        .bind(base + 10)
        .bind(base + 11)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(account_bridges, 1, "账户桥 MUST 幂等（一桥一行）");

        let mut changed = first.clone();
        changed.steps[0].amount = Some(Decimal::new(15000000, 0));
        let id_c = materialize_exchange_fact(&pool, changed, coords(&pool).await, 1)
            .await
            .expect("修正金额写入");
        assert_ne!(id_a, id_c, "内容变化 MUST 追加新版本");
        let versions: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_stat-smt-voucher" WHERE code = $1"#,
        )
        .bind(&code)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(versions, 2, "旧版本 MUST 保留（不改写原始行）");

        // 账户桥同样只一行（新版不重复桥）
        let account_bridges: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl.zc_id_subjects_rr_account WHERE ref_left = $1 AND ref_right = $2"#,
        )
        .bind(base + 10)
        .bind(base + 11)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(account_bridges, 1, "追加版本 MUST NOT 复制账户桥");

        sqlx::query(r#"DELETE FROM isahl.zc_id_subjects_rr_account WHERE ref_left = $1 AND ref_right = $2"#)
            .bind(base + 10)
            .bind(base + 11)
            .execute(&pool)
            .await
            .unwrap();
        cleanup(&pool, &code).await;
    })
    .await;
}

/// 非法输入 fail-closed：账户缺主体、空 steps、非法日期、非法 at。
#[tokio::test]
async fn rejects_incomplete_canonical_input() {
    run_isolated(|pool, base| async move {
        let code = format!("T1-CANON-{base}-C");

        let mut account_only = input(&code, Decimal::ONE);
        account_only.account_id = Some(base + 20);
        let err = materialize_exchange_fact(&pool, account_only, coords(&pool).await, 1)
            .await
            .expect_err("账户缺主体 MUST 拒绝");
        assert!(matches!(err, common::AliothError::BadRequest(_)), "{err:?}");

        let mut empty = input(&code, Decimal::ONE);
        empty.steps.clear();
        let err = materialize_exchange_fact(&pool, empty, coords(&pool).await, 1)
            .await
            .expect_err("空 steps MUST 拒绝");
        assert!(matches!(err, common::AliothError::BadRequest(_)), "{err:?}");

        let mut bad_date = input(&code, Decimal::ONE);
        bad_date.occurred_on = "2026-13-40".to_string();
        let err = materialize_exchange_fact(&pool, bad_date, coords(&pool).await, 1)
            .await
            .expect_err("非法日期 MUST 拒绝");
        assert!(matches!(err, common::AliothError::BadRequest(_)), "{err:?}");

        let mut bad_at = input(&code, Decimal::ONE);
        bad_at.steps[0].at = "2026-03-06 10:05".to_string();
        let err = materialize_exchange_fact(&pool, bad_at, coords(&pool).await, 1)
            .await
            .expect_err("非 RFC3339 at MUST 拒绝");
        assert!(matches!(err, common::AliothError::BadRequest(_)), "{err:?}");

        let rows: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_stat-smt-voucher" WHERE code = $1"#,
        )
        .bind(&code)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(rows, 0, "拒绝路径 MUST 零写入");
    })
    .await;
}

/// 读侧形状校验：旧扁平对象/字符串 step/非数字 amountId = 可见数据质量缺陷。
#[test]
fn canonical_timeline_parser_rejects_legacy_shapes() {
    // 旧扁平对象（restore/archive/source 载荷）——不是 canonical timeline 数组
    assert_eq!(
        parse_canonical_timeline(&json!({"payload": 7})).unwrap_err(),
        TimelineDefect::NotArray
    );
    assert_eq!(
        parse_canonical_timeline(&json!("legacy")).unwrap_err(),
        TimelineDefect::NotArray
    );
    // 字符串 step（旧 demo 形态）
    let string_step = json!([{"at": "2026-03-06T10:05:00+08:00", "step": "转出"}]);
    assert_eq!(
        parse_canonical_timeline(&string_step).unwrap_err(),
        TimelineDefect::NonNumericStep { index: 0 }
    );
    // 非法 at
    let bad_at = json!([{"at": "2026-03-06 10:05", "step": 1}]);
    assert_eq!(
        parse_canonical_timeline(&bad_at).unwrap_err(),
        TimelineDefect::InvalidAt { index: 0 }
    );
    // label 存在但非字符串（旧载荷/脏 wire）
    let bad_label = json!([{"at": "2026-03-06T10:05:00+08:00", "step": 1, "label": 7}]);
    assert_eq!(
        parse_canonical_timeline(&bad_label).unwrap_err(),
        TimelineDefect::InvalidLabel { index: 0 }
    );
    // 显式 null label 视作省略（可选键）
    let null_label = json!([{"at": "2026-03-06T10:05:00+08:00", "step": 1, "label": null}]);
    assert_eq!(
        parse_canonical_timeline(&null_label).unwrap()[0].label,
        None
    );

    // 非字符串 amountId
    let bad_amount = json!([{"at": "2026-03-06T10:05:00+08:00", "step": 1, "amountId": 7}]);
    assert_eq!(
        parse_canonical_timeline(&bad_amount).unwrap_err(),
        TimelineDefect::InvalidAmountId { index: 0 }
    );

    let ok = json!([
        {"at": "2026-03-06T10:05:00+08:00", "step": 1, "label": "转出", "amountId": "2533274790395904152"},
        {"at": "2026-03-09T16:20:00+08:00", "step": 2}
    ]);
    let steps = parse_canonical_timeline(&ok).expect("canonical 形状 MUST 通过");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].step, 1);
    assert_eq!(steps[0].amount_id, Some(2_533_274_790_395_904_152));
    assert_eq!(steps[1].label, None);
}

/// 谓词文本：静态坐标 + 数组 timeline，父表/叶表共用，且不含类别字典依赖。
#[test]
fn canonical_predicate_matches_declared_shape() {
    assert!(
        !CANONICAL_EXCHANGE_ROW_FILTER.contains("ck_category"),
        "类别字典不参与 canonical 判别"
    );
    assert!(!CANONICAL_EXCHANGE_ROW_FILTER.contains("cate-log"));
    assert!(CANONICAL_EXCHANGE_ROW_FILTER.contains("dk_scene"));
    assert!(CANONICAL_EXCHANGE_ROW_FILTER.contains("jsonb_typeof(timeline) = 'array'"));
    assert!(CANONICAL_EXCHANGE_ROW_FILTER.contains("↓_EP"));
}

/// 坐标缺失/不全 ⇒ 拒绝且**零事件、零标量**写入（不可见行 MUST NOT 落库）。
#[tokio::test]
async fn rejects_missing_coordinates_with_zero_writes() {
    run_isolated(|pool, base| async move {
        let code = format!("T1-CANON-{base}-D");
        let mut fact = input(&code, Decimal::new(98_765_432, 2));
        fact.occurred_on = "2099-12-31".to_string();
        fact.steps[0].at = "2099-12-31T00:00:00+00:00".to_string();

        for partial in [
            (None, Some(base), Some(base)),
            (Some(base), None, Some(base)),
            (Some(base), Some(base), None),
            (None, None, None),
        ] {
            let err = materialize_exchange_fact(&pool, fact.clone(), partial, 1)
                .await
                .expect_err("坐标不全 MUST 拒绝");
            assert!(
                matches!(err, common::AliothError::BadRequest(_)),
                "坐标缺失 MUST 为 BadRequest: {err:?}"
            );
        }

        let events: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_stat-smt-voucher" WHERE code = $1"#,
        )
                .bind(&code)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(events, 0, "坐标缺失 MUST 零事件写入");
        let dates: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_scal-date" WHERE date = '2099-12-31T00:00:00+00'::timestamptz"#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(dates, 0, "坐标缺失 MUST 零日期标量写入");
        let amounts: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_scal-common" WHERE mark = 987654.32"#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(amounts, 0, "坐标缺失 MUST 零金额标量写入");
    })
    .await;
}

/// 同 code 更新的**非 canonical** 行不得影响重放判定（谓词先于 ORDER BY/LIMIT）。
#[tokio::test]
async fn replay_ignores_newer_non_canonical_rows_with_same_code() {
    run_isolated(|pool, base| async move {
        let code = format!("T1-CANON-{base}-E");
        let fact = input(&code, Decimal::new(24000000, 0));
        let id_a = materialize_exchange_fact(&pool, fact.clone(), coords(&pool).await, 1)
            .await
            .expect("首次写入");

        // 更新且非 canonical 的同 code 行，插在**生产查询实际读取的叶表**——id 更大、
        // 坐标缺失；未过滤查询会误选它（下方以等价未过滤查询证明）。
        let non_canonical = base + 70;
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_stat-smt-bank"
                   (id, code, notice, created_by_id, updated_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, '非 canonical 同 code 行', 1, 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHB' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_GN' AND deleted_at IS NULL))"#,
        )
        .bind(non_canonical)
        .bind(&code)
        .execute(&pool)
        .await
        .expect("插入更新的非 canonical 叶行");

        // 反证：未过滤的旧形态查询（仅 code + 软删）会选中较新的非 canonical 行。
        let unfiltered: i64 = sqlx::query_scalar(
            r#"SELECT id FROM isahl."zc_id_stat-smt-voucher"
                WHERE code = $1 AND deleted_at IS NULL
                ORDER BY id DESC LIMIT 1"#,
        )
        .bind(&code)
        .fetch_one(&pool)
        .await
        .expect("未过滤查询");
        assert_eq!(
            unfiltered, non_canonical,
            "未过滤查询 MUST 误选较新的非 canonical 叶行（证明过滤分支不可省）"
        );

        let id_b = materialize_exchange_fact(&pool, fact, coords(&pool).await, 1)
            .await
            .expect("重放");
        assert_eq!(id_a, id_b, "重放 MUST 命中真正的 canonical 版本，而非更新的非 canonical 行");

        let canonical_rows: i64 = sqlx::query_scalar(concat!(
            r#"SELECT COUNT(*) FROM isahl."zc_id_stat-smt-voucher" WHERE code = $1 AND deleted_at IS NULL AND "#,
            alioth_service_exchange_ingest::canonical_statement_row_filter!(),
        ))
        .bind(&code)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(canonical_rows, 1, "重放 MUST NOT 追加第二个 canonical 事实");
        let total: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl."zc_id_stat-smt-voucher" WHERE code = $1"#,
        )
        .bind(&code)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(total, 2, "叶表 = 1 canonical + 1 非 canonical 夹具（无新增行）");

        cleanup(&pool, &code).await;
    })
    .await;
}

/// 桥在重放路径同样幂等生效：首次无桥 → 重放补桥；改桥追加新关系（不删旧桥）。
#[tokio::test]
async fn replay_ensures_and_appends_bridges() {
    run_isolated(|pool, base| async move {
        let code = format!("T1-CANON-{base}-F");
        let subject = base + 80;
        let (account_a, account_b) = (base + 81, base + 82);
        let mut fact = input(&code, Decimal::new(1000, 0));
        fact.subject_id = Some(subject);

        let id_a = materialize_exchange_fact(&pool, fact.clone(), coords(&pool).await, 1)
            .await
            .expect("首次写入（无桥）");
        let bridges = |pool: sqlx::PgPool, left: i64, right: i64| async move {
            sqlx::query_scalar::<_, i64>(
                r#"SELECT COUNT(*) FROM isahl.zc_id_subjects_rr_account WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#,
            )
            .bind(left)
            .bind(right)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        assert_eq!(bridges(pool.clone(), subject, account_a).await, 0, "首次无桥");

        let mut with_bridge = fact.clone();
        with_bridge.account_id = Some(account_a);
        let id_b = materialize_exchange_fact(&pool, with_bridge.clone(), coords(&pool).await, 1)
            .await
            .expect("重放补桥");
        assert_ne!(id_a, id_b, "账户锚变化 MUST 追加新事实版本");
        assert_eq!(bridges(pool.clone(), subject, account_a).await, 1, "重放 MUST 补账户桥");

        // 改账户：fk_object 变化 ⇒ 追加新事实版本；旧/新账户桥各一行。
        let mut changed = with_bridge.clone();
        changed.account_id = Some(account_b);
        let id_c = materialize_exchange_fact(&pool, changed, coords(&pool).await, 1)
            .await
            .expect("改桥重放");
        assert_ne!(id_a, id_c, "账户变化 MUST 追加新事实版本");
        assert_eq!(bridges(pool.clone(), subject, account_a).await, 1, "旧账户桥保留");
        assert_eq!(bridges(pool.clone(), subject, account_b).await, 1, "新账户桥追加");
        sqlx::query(r#"DELETE FROM isahl.zc_id_subjects_rr_account WHERE ref_left = $1 AND ref_right = ANY($2)"#)
            .bind(subject)
            .bind(vec![account_a, account_b])
            .execute(&pool)
            .await
            .unwrap();
        cleanup(&pool, &code).await;
    })
    .await;
}

/// 父表入口已从白名单移除：`voucher`（父表 smt-voucher）必须被拒为未知叶名，
/// 不得再静默落父表（叶表铁律 §8.5）。
#[tokio::test]
async fn materialize_rejects_removed_parent_leaf() {
    run_isolated(|pool, base| async move {
        let mut bad = input(&format!("T1-CANON-{base}-LEAF"), Decimal::new(1, 0));
        bad.leaf = "voucher".to_string();
        let err = materialize_exchange_fact(&pool, bad, coords(&pool).await, 1)
            .await
            .expect_err("父表入口 MUST 被拒绝（叶表铁律）");
        assert!(
            err.to_string().contains("未知叶名"),
            "错误必须指出白名单拒绝：{err}"
        );
    })
    .await;
}
