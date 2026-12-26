//! 评估公式面集成测试（change `add-evaluation-formula-api`）。
//!
//! 覆盖：公式解析（code / standard + 生效窗口 / 歧义）、求值与拒绝面、单位域、落库读回。
//! 库面 = ns 测试库（`connect_test_db` 强制 `*_test`）。
//! `zc_id_scal-oper_effect-*` 若尚未下发到测试库，落库用例显式打印跳过原因（不静默）。

use std::collections::BTreeMap;

use alioth_service_measurement::evaluation::{
    decimal_from_json, effect_spec, expression, repository, validate_unit, EvaluationError,
};
use chrono::Utc;
use common::testing::{connect_test_db, setup_test_schema_light};
use rust_decimal::Decimal;
use sqlx::{PgPool, Row};

async fn setup_pool() -> PgPool {
    let pool = connect_test_db().await;
    setup_test_schema_light(&pool).await.unwrap();
    pool
}

async fn insert_formula(
    pool: &PgPool,
    code: &str,
    expression: &str,
    standard: Option<&str>,
    active: bool,
) {
    let context = match standard {
        Some(std) => serde_json::json!({"standard": std}),
        None => serde_json::json!({}),
    };
    // 叶表铁律：写入 MUST 落叶（`zc_id_formula` 是父表，禁止直插）；
    // `zc_id_form-pricing` 是「公式-数值」分支的叶子，读径经父表 `zc_id_formula` 仍可见。
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_form-pricing" (code, notice, expression, active, valid_at, context)
           VALUES ($1, $1, $2, $3, now() - interval '1 hour', $4)"#,
    )
    .bind(code)
    .bind(expression)
    .bind(active)
    .bind(context)
    .execute(pool)
    .await
    .expect("insert formula");
}

async fn effect_leaf_present(pool: &PgPool, table: &str) -> bool {
    let row = sqlx::query("SELECT to_regclass($1) IS NOT NULL AS present")
        .bind(table)
        .fetch_one(pool)
        .await
        .expect("to_regclass");
    row.get::<bool, _>("present")
}

#[tokio::test]
async fn resolves_formula_by_code() {
    let pool = setup_pool().await;
    let code = format!("EVT-CODE-{}", uuid_like());
    insert_formula(&pool, &code, "ammo * 0.25", Some("STD-A"), true).await;

    let formula = repository::resolve(&pool, Some(&code), None).await.unwrap();
    assert_eq!(formula.expression, "ammo * 0.25");
    assert_eq!(formula.context["standard"], "STD-A");
}

#[tokio::test]
async fn resolves_formula_by_standard_window() {
    let pool = setup_pool().await;
    let standard = format!("STD-WIN-{}", uuid_like());
    insert_formula(
        &pool,
        &format!("EVT-W1-{}", uuid_like()),
        "1 + 1",
        Some(&standard),
        true,
    )
    .await;
    // 失效窗口外的行不得命中。
    let stale = format!("EVT-W2-{}", uuid_like());
    insert_formula(&pool, &stale, "2 + 2", Some(&standard), false).await;

    let formula = repository::resolve(&pool, None, Some(&standard))
        .await
        .unwrap();
    assert_eq!(formula.expression, "1 + 1");
}

#[tokio::test]
async fn reports_ambiguous_and_missing_formulas() {
    let pool = setup_pool().await;
    let missing = repository::resolve(&pool, Some("EVT-NOT-EXIST"), None).await;
    assert_eq!(missing.unwrap_err().code(), "FORMULA_NOT_FOUND");

    // 标准窗口零命中与多命中同码（live spec :: Formula resolution by standard window）。
    let missing_std = format!("STD-NOT-EXIST-{}", uuid_like());
    let missing_standard = repository::resolve(&pool, None, Some(&missing_std)).await;
    assert_eq!(
        missing_standard.unwrap_err().code(),
        "FORMULA_RESOLUTION_AMBIGUOUS"
    );

    let standard = format!("STD-DUP-{}", uuid_like());
    insert_formula(
        &pool,
        &format!("EVT-D1-{}", uuid_like()),
        "1",
        Some(&standard),
        true,
    )
    .await;
    insert_formula(
        &pool,
        &format!("EVT-D2-{}", uuid_like()),
        "2",
        Some(&standard),
        true,
    )
    .await;
    let duplicated = repository::resolve(&pool, None, Some(&standard)).await;
    assert_eq!(
        duplicated.unwrap_err().code(),
        "FORMULA_RESOLUTION_AMBIGUOUS"
    );

    let neither = repository::resolve(&pool, None, None).await;
    assert_eq!(neither.unwrap_err().code(), "FORMULA_RESOLUTION_AMBIGUOUS");
}

#[test]
fn evaluates_inputs_and_rejects_unknown_variables() {
    let mut inputs: BTreeMap<String, rust_decimal::Decimal> = BTreeMap::new();
    inputs.insert(
        "ammo".into(),
        decimal_from_json(&serde_json::json!("12")).unwrap(),
    );
    let value = expression::evaluate("ammo * 0.25", &inputs).unwrap();
    assert_eq!(value.normalize().to_string(), "3");

    let error = expression::evaluate("ammo * missing", &inputs).unwrap_err();
    assert_eq!(error.code(), "UNKNOWN_VARIABLE");
}

#[tokio::test]
async fn unit_domain_checks_actual_table_rows() {
    let pool = setup_pool().await;
    let damage = effect_spec("damage").unwrap();
    let suppress = effect_spec("suppress").unwrap();

    let pcs: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_unit-container" WHERE code = 'pcs' AND deleted_at IS NULL LIMIT 1"#,
    )
    .fetch_optional(&pool)
    .await
    .expect("pcs 单位");
    let Some(pcs) = pcs else {
        eprintln!("SKIP unit_domain_checks_actual_table_rows: 测试库缺 zc_id_unit-container.pcs");
        return;
    };

    assert!(
        repository::unit_in_domain(&pool, "zc_id_unit-container", pcs)
            .await
            .unwrap()
    );
    assert!(
        !repository::unit_in_domain(&pool, "zc_id_unit-container", i64::MAX)
            .await
            .unwrap()
    );

    assert!(validate_unit(damage, Some(pcs), true).is_ok());
    assert_eq!(
        validate_unit(damage, Some(i64::MAX), false)
            .unwrap_err()
            .code(),
        "UNIT_OUT_OF_DOMAIN"
    );
    assert!(validate_unit(suppress, Some(pcs), true).is_err());
}

#[tokio::test]
async fn persists_and_reads_back_effect_measurement() {
    let pool = setup_pool().await;
    let spec = effect_spec("damage").unwrap();
    let table = r#"isahl."zc_id_scal-oper_effect-damage""#;
    if !effect_leaf_present(&pool, table).await {
        // 测试库尚未下发该叶（模型下发滞后）：显式记录，不伪装通过。
        eprintln!(
            "SKIP persists_and_reads_back_effect_measurement: 测试库缺 {table}（ns 测试库未同步最新模型）"
        );
        return;
    }

    let code = format!("EVT-P-{}", uuid_like());
    let value = rust_decimal::Decimal::new(3, 0);
    let id = repository::insert_effect(
        &pool,
        spec,
        &code,
        Some("测试效果"),
        value,
        None,
        Some(rust_decimal::Decimal::new(5, 2)),
        None,
        None,
        1,
    )
    .await
    .unwrap();

    let row = repository::get_effect(&pool, spec, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.mark, Some(value));
    assert_eq!(row.uncertainty, Some(rust_decimal::Decimal::new(5, 2)));
    assert!(row.start_at.is_some());
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    format!("{pid}-{nanos}")
}

/// 编译期守卫：效果错误码集合稳定（前端/测试依赖）。
#[test]
fn error_codes_are_stable() {
    assert_eq!(
        EvaluationError::FormulaNotFound("x".into()).code(),
        "FORMULA_NOT_FOUND"
    );
    assert_eq!(
        EvaluationError::UnitOutOfDomain("x".into()).code(),
        "UNIT_OUT_OF_DOMAIN"
    );
    assert_eq!(
        EvaluationError::UnknownEffect("x".into()).code(),
        "UNKNOWN_EFFECT"
    );
}

#[tokio::test]
async fn aggregates_effect_leaves_with_model_semantics() {
    let pool = setup_pool().await;
    let leaf = "isahl.\"zc_id_scal-oper_effect-damage\"";
    if !effect_leaf_present(&pool, leaf).await {
        eprintln!("skip: {leaf} 未下发到测试库（效果叶缺失）");
        return;
    }
    // 时间窗隔离：测试库在多次运行间累积行，用「每轮唯一未来窗口」保证断言集合封闭。
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let window_start = Utc::now()
        + chrono::Duration::days(2999)
        + chrono::Duration::seconds((nanos % 86_400) as i64);
    let window_end = window_start + chrono::Duration::seconds(1);
    for (mark, unc, precision, retained) in [("10", "1", 2i64, true), ("30", "3", 4i64, false)] {
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_scal-oper_effect-damage"
                 (code, mark, uncertainty, precision_, retain_signal, start_at)
               VALUES ($1, $2::numeric, $3::numeric, $4, $5, $6)"#,
        )
        .bind(format!("C4D-EVD-TEST-{}", uuid_like()))
        .bind(mark)
        .bind(unc)
        .bind(precision)
        .bind(retained)
        .bind(window_start)
        .execute(&pool)
        .await
        .expect("insert effect leaf");
    }

    let rows = repository::effect_summary(&pool, Some(window_start), Some(window_end), None)
        .await
        .expect("summary");
    let damage = rows
        .iter()
        .find(|row| row.effect == "damage")
        .expect("damage row");
    assert_eq!(damage.count, 2, "窗口内 count = 2");
    assert_eq!(damage.sum, Decimal::from(40), "sum = 40");
    assert_eq!(damage.avg, Decimal::from(20), "avg = 20");
    assert_eq!(damage.retained, 1, "retained 统计 retain_signal=true 行");
    assert_eq!(
        damage.avg_precision,
        Decimal::from(3),
        "avg(precision_) = 3"
    );
    assert_eq!(
        damage.avg_uncertainty,
        Decimal::from(2),
        "avg(uncertainty) = 2"
    );
}

/// 想定过滤：叶行无 scenario 列，归属由 `zc_id_oper-effect_evaluate.meta.c4d` 的
/// `scenarioId` + `effectIds` 反查；未关联评估行的 demo 叶只在「不限定想定」时计入。
#[tokio::test]
async fn scopes_effect_summary_by_scenario() {
    let pool = setup_pool().await;
    let leaf = "isahl.\"zc_id_scal-oper_effect-damage\"";
    let evaluate = "isahl.\"zc_id_oper-effect_evaluate\"";
    if !effect_leaf_present(&pool, leaf).await || !effect_leaf_present(&pool, evaluate).await {
        eprintln!("skip: 效果叶或 effectEvaluate 未下发到测试库");
        return;
    }

    // 每轮唯一时间窗：隔离历史行，也避开其他用例的 2100 未来窗口。
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = Utc::now()
        + chrono::Duration::days(3000)
        + chrono::Duration::seconds((nanos % 86_400) as i64);
    let until = base + chrono::Duration::seconds(1);
    let run = uuid_like();

    let mut leaf_ids = Vec::new();
    for (prefix, mark) in [
        (format!("C4D-EVD-A-{run}"), "10"),
        (format!("C4D-EVD-B-{run}"), "20"),
        (format!("C4D-EVD-SEED-{run}"), "30"),
        (format!("EVD-CANON-{run}"), "40"),
    ] {
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_scal-oper_effect-damage"
                 (code, mark, uncertainty, precision_, retain_signal, start_at)
               VALUES ($1, $2::numeric, 1, 1, false, $3)
               RETURNING id"#,
        )
        .bind(prefix)
        .bind(mark)
        .bind(base)
        .fetch_one(&pool)
        .await
        .expect("insert effect leaf");
        leaf_ids.push(id);
    }

    let mut eval_ids = Vec::new();
    for (scenario, leaf_id) in [("A", leaf_ids[0]), ("B", leaf_ids[1])] {
        let meta = serde_json::json!({
            "c4d": {
                "scenarioId": scenario,
                "effectIds": [leaf_id.to_string()],
            }
        });
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_oper-effect_evaluate"
                   (code, meta, dk_scene, dk_factor, dk_function, created_by_id)
               SELECT 'C4D-EFF', $1,
                      (SELECT id FROM isahl."zc_id_scene" WHERE code = 'CA' AND deleted_at IS NULL LIMIT 1),
                      (SELECT id FROM isahl."zc_id_factor" WHERE code = 'FBD' AND deleted_at IS NULL LIMIT 1),
                      (SELECT id FROM isahl."zc_id_function" WHERE code = '↓_EX' AND deleted_at IS NULL LIMIT 1),
                      1
               RETURNING id"#,
        )
        .bind(meta)
        .fetch_one(&pool)
        .await
        .expect("insert effect evaluate");
        eval_ids.push(id);
    }

    let scoped_a = repository::effect_summary(&pool, Some(base), Some(until), Some("A"))
        .await
        .expect("summary A");
    let scoped_b = repository::effect_summary(&pool, Some(base), Some(until), Some("B"))
        .await
        .expect("summary B");
    let unscoped = repository::effect_summary(&pool, Some(base), Some(until), None)
        .await
        .expect("summary all");

    // 先清理本轮夹具（断言失败也不污染后续窗口）。
    sqlx::query(r#"DELETE FROM isahl."zc_id_scal-oper_effect-damage" WHERE id = ANY($1)"#)
        .bind(&leaf_ids)
        .execute(&pool)
        .await
        .expect("cleanup leaves");
    sqlx::query(r#"DELETE FROM isahl."zc_id_oper-effect_evaluate" WHERE id = ANY($1)"#)
        .bind(&eval_ids)
        .execute(&pool)
        .await
        .expect("cleanup evaluate");

    let damage = |rows: &[repository::EffectSummaryRow]| {
        rows.iter()
            .find(|row| row.effect == "damage")
            .expect("damage row")
            .clone()
    };

    let a = damage(&scoped_a);
    assert_eq!(a.count, 1, "想定 A 只含被 A 评估行引用的叶行");
    assert_eq!(a.sum, Decimal::from(10), "A sum = 10");

    let b = damage(&scoped_b);
    assert_eq!(b.count, 1, "想定 B 只含被 B 评估行引用的叶行");
    assert_eq!(b.sum, Decimal::from(20), "B sum = 20");

    let all = damage(&unscoped);
    assert_eq!(
        all.count, 3,
        "不限定想定时含 2 条已归属叶 + 1 条未关联 demo 叶"
    );
    // 插入了 4 条叶，但只有 3 条 C4D- 前缀进入聚合 ⇒ canonical `EVD-` 行始终排除。
    assert_eq!(all.sum, Decimal::from(60), "全部 C4D 叶 sum = 60");
}
