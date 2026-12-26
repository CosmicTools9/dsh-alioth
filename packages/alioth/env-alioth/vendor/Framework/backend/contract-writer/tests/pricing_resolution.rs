//! 合同定价规则求值接缝（`resolve_price`）集成测试 —— 交办单判据 P1–P6 + 叶有效窗口。
//!
//! 真库：`common::testing::connect_test_db`（`*_test` 库）。每个用例在事务内构造夹具并**回滚**，
//! 不污染共享测试库（无需 purge，也不与并行会话的残留行冲突）。

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use serde_json::{json, Value};

use common::testing::connect_test_db;
use common::AliothError;
use contract_writer::{
    insert_contract_row_tx, resolve_price, ContractLeaf, ContractParty, ContractRowInput,
    PriceScope,
};
use sqlx::{PgConnection, PgPool};

const SCENE: &str = "TD";
const FACTOR: &str = "FJA";

fn unique_code(tag: &str) -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time")
        .as_millis();
    format!("T-PRC-{tag}-{millis}")
}

/// 公式叶 `context`（写径约定：`engine=rhai` + `params` 声明）。
fn ctx(params: &[&str]) -> Value {
    json!({ "engine": "rhai", "params": params })
}

fn vars(entries: &[(&str, Value)]) -> HashMap<String, Value> {
    entries
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

/// 最小合法合同（系统内部写：`actor = None` 跳过「我」槽位断言）。
async fn create_contract(pool: &PgPool, tag: &str) -> i64 {
    let mut conn = pool.acquire().await.expect("acquire contract conn");
    let code = unique_code(tag);
    let input = ContractRowInput {
        leaf: ContractLeaf::Sales,
        code: &code,
        notice: "定价接缝测试合同",
        comments: "",
        parties: vec![
            ContractParty {
                subject_id: None,
                name: "甲方".into(),
                period_id: None,
            },
            ContractParty {
                subject_id: None,
                name: "乙方".into(),
                period_id: None,
            },
        ],
        actor: None,
        require_view: None,
        fn_code: "↓.GG",
        scene_code: SCENE,
        factor_code: FACTOR,
        qk_date_id: None,
        qk_valid_segm_id: None,
        o_number: None,
        projection: None,
        tpl_id: None,
        lk_health: None,
        draft_status_id: None,
        user_id: 1,
    };
    insert_contract_row_tx(&mut conn, &input)
        .await
        .expect("insert contract")
}

/// 合同 ↔ 协定桥（`qk_period` = 协定生效时段；`None` = 不限时段）+ 协定状态桥。
///
/// `approved = false` 时挂 `pending`（规则行已随创建落库，用于验证未批准不参与定价）。
/// 返回 `(协定 id, 桥行 id)`——状态桥的 `ref_left` 是**桥行 id**（WZ `amendment.rs` 同源口径）。
async fn create_agreement(
    conn: &mut PgConnection,
    contract_id: i64,
    period_id: Option<i64>,
    approved: bool,
    tag: &str,
) -> (i64, i64) {
    let agreement_id: i64 = sqlx::query_scalar(
        // 类契约（ALIOTH_ONTOLOGY_SPEC §4.3.3 形态 1 / §6.12）：leaf INSERT MUST 提供坐标三元组，
        // 由 dk_function 驱动 `_f_`/`_t_` 派生；值与 WZ `amendment.rs` 同源（TX/FJA/↓_GG），经 code 解析。
        r#"INSERT INTO isahl."zc_id_agre-pricing"
             (code, notice, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, 1,
                   (SELECT id FROM isahl."zc_id_scene"    WHERE code = 'TX'   AND deleted_at IS NULL LIMIT 1),
                   (SELECT id FROM isahl."zc_id_factor"   WHERE code = 'FJA'  AND deleted_at IS NULL LIMIT 1),
                   (SELECT id FROM isahl."zc_id_function" WHERE code = '↓_GG' AND deleted_at IS NULL LIMIT 1))
           RETURNING id"#,
    )
    .bind(unique_code(tag))
    .bind("定价接缝测试协定")
    .fetch_one(&mut *conn)
    .await
    .expect("insert agreement");
    let bridge_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl.zc_id_contract_rr_agreement
             (ref_left, ref_right, code, qk_period, created_by_id)
           VALUES ($1, $2, $3, $4, 1) RETURNING id"#,
    )
    .bind(contract_id)
    .bind(agreement_id)
    .bind(format!("AMD-T-{agreement_id}"))
    .bind(period_id)
    .fetch_one(&mut *conn)
    .await
    .expect("insert agreement bridge");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status"
             (ref_left, ref_right, notice, created_by_id)
           VALUES ($1,
                   (SELECT id FROM isahl."zc_id_stus-agreement"
                     WHERE code = $2 AND deleted_at IS NULL LIMIT 1),
                   '定价接缝测试状态', 1)"#,
    )
    .bind(bridge_id)
    .bind(if approved { "approved" } else { "pending" })
    .execute(&mut *conn)
    .await
    .expect("insert agreement status bridge");
    (agreement_id, bridge_id)
}

/// 生效时段段（`zc_id_segm-date`）。
async fn create_period(conn: &mut PgConnection, start: DateTime<Utc>, end: DateTime<Utc>) -> i64 {
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_segm-date" (code, notice, date_st, date_ed, created_by_id)
           VALUES ($1, $2, $3, $4, 1) RETURNING id"#,
    )
    .bind(unique_code("SEGM"))
    .bind("定价接缝测试时段")
    .bind(start)
    .bind(end)
    .fetch_one(&mut *conn)
    .await
    .expect("insert period")
}

/// 一条规则（条款 + 计量法 + 两条同 `seq` 桥）。
///
/// `context.params` 是**唯一变量声明通道**：未声明的名字不会注入引擎（`resolve_price` 的 fail-closed 口径）。
struct RuleFixture {
    seq: i32,
    term: String,
    term_context: Option<Value>,
    calc: String,
    calc_context: Option<Value>,
    calc_valid_at: Option<DateTime<Utc>>,
}

impl RuleFixture {
    fn new(seq: i32, term: &str, term_params: &[&str], calc: &str, calc_params: &[&str]) -> Self {
        Self {
            seq,
            term: term.to_string(),
            term_context: Some(ctx(term_params)),
            calc: calc.to_string(),
            calc_context: Some(ctx(calc_params)),
            calc_valid_at: None,
        }
    }
}

async fn insert_rule(
    conn: &mut PgConnection,
    scope: PriceScope,
    owner_id: i64,
    rule: &RuleFixture,
) {
    let code_suffix = format!("{owner_id}-{}", rule.seq);
    let term_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_form-term"
             (code, notice, expression, context, active, created_by_id)
           VALUES ($1, $2, $3, $4, true, 1) RETURNING id"#,
    )
    .bind(format!("T-PRC-TERM-{code_suffix}"))
    .bind("测试条款")
    .bind(&rule.term)
    .bind(rule.term_context.as_ref())
    .fetch_one(&mut *conn)
    .await
    .expect("insert form-term");
    let calc_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_form-pricing"
             (code, notice, expression, context, active, valid_at, created_by_id)
           VALUES ($1, $2, $3, $4, true, $5, 1) RETURNING id"#,
    )
    .bind(format!("T-PRC-FMLA-{code_suffix}"))
    .bind("测试计量法")
    .bind(&rule.calc)
    .bind(rule.calc_context.as_ref())
    .bind(rule.calc_valid_at)
    .fetch_one(&mut *conn)
    .await
    .expect("insert form-pricing");

    match scope {
        PriceScope::Contract => {
            // 模型 v10.0.98：合同 → 标准实例 → standard_r_formula（term/pricing 各一条生效）。
            let std_id: i64 = sqlx::query_scalar(
                r#"INSERT INTO isahl."zc_id_stan-operation"
                     (code, notice, tpl_id, _f_, _t_, created_by_id,
                      dk_scene, dk_factor, dk_function)
                   VALUES ($1, $2, NULL, '实现', '实例', 1,
                     (SELECT id FROM isahl."zc_id_scene" WHERE code = 'JE' LIMIT 1),
                     (SELECT id FROM isahl."zc_id_factor" WHERE code = 'FBA' LIMIT 1),
                     (SELECT id FROM isahl."zc_id_function" WHERE code = '↓_AB' LIMIT 1))
                   RETURNING id"#,
            )
            .bind(format!("T-PRC-STD-{code_suffix}"))
            .bind("测试标准")
            .fetch_one(&mut *conn)
            .await
            .expect("insert standard instance");
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_contract_rr_standard"
                     (ref_left, ref_right, created_by_id)
                   VALUES ($1, $2, 1)"#,
            )
            .bind(owner_id)
            .bind(std_id)
            .execute(&mut *conn)
            .await
            .expect("insert contract standard bridge");
            for (kind, formula_id) in [("T", term_id), ("C", calc_id)] {
                sqlx::query(
                    r#"INSERT INTO isahl."zc_id_standard_r_formula"
                         (ref_left, ref_right, code, seq, is_active, created_by_id)
                       VALUES ($1, $2, $3, $4, true, 1)"#,
                )
                .bind(std_id)
                .bind(formula_id)
                .bind(format!("SF-{kind}-{code_suffix}"))
                .bind(rule.seq)
                .execute(&mut *conn)
                .await
                .expect("insert standard formula binding");
            }
        }
        PriceScope::Agreement => {
            sqlx::query(
                r#"INSERT INTO isahl.zc_id_agreement_r_term
                     (ref_left, ref_right, code, seq, created_by_id)
                   VALUES ($1, $2, $3, $4, 1)"#,
            )
            .bind(owner_id)
            .bind(term_id)
            .bind(format!("RT-{code_suffix}"))
            .bind(rule.seq)
            .execute(&mut *conn)
            .await
            .expect("insert term bridge");
            sqlx::query(
                r#"INSERT INTO isahl.zc_id_agreement_r_calc
                     (ref_left, ref_right, code, seq, created_by_id)
                   VALUES ($1, $2, $3, $4, 1)"#,
            )
            .bind(owner_id)
            .bind(calc_id)
            .bind(format!("RC-{code_suffix}"))
            .bind(rule.seq)
            .execute(&mut *conn)
            .await
            .expect("insert calc bridge");
        }
    }
}

fn assert_decimal(actual: Decimal, expected: i64) {
    assert_eq!(actual, Decimal::from(expected));
}

/// P1：合同级两条规则各自成组、不交错配对；同级按 `seq` 升序取首个命中。
#[tokio::test]
async fn p1_contract_rules_pair_by_seq() {
    let pool = connect_test_db().await;
    let mut tx = pool.begin().await.expect("begin");
    let contract_id = create_contract(&pool, "P1").await;
    let at = Utc::now();

    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(
            1,
            "qty >= 10",
            &["qty"],
            "unit_price * 9 / 10",
            &["unit_price"],
        ),
    )
    .await;
    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(2, "qty < 10", &["qty"], "unit_price + 5", &["unit_price"]),
    )
    .await;

    let hit = resolve_price(
        &mut tx,
        contract_id,
        at,
        &vars(&[("qty", json!(20)), ("unit_price", json!(100))]),
    )
    .await
    .expect("resolve")
    .expect("seq 1 hit");
    // 交错配对会得到 105（seq 2 的计量法）；按 seq 成组才是 90。
    assert_decimal(hit.value, 90);
    assert_eq!(hit.seq, 1);
    assert_eq!(hit.scope, PriceScope::Contract);
    assert!(!hit.fallback_used);

    let lowest = resolve_price(
        &mut tx,
        contract_id,
        at,
        &vars(&[("qty", json!(5)), ("unit_price", json!(100))]),
    )
    .await
    .expect("resolve")
    .expect("seq 2 hit");
    assert_decimal(lowest.value, 105);
    assert_eq!(lowest.seq, 2);

    tx.rollback().await.expect("rollback");
}

/// P2：协定级在生效时段内覆盖合同级；时段外不参与。
#[tokio::test]
async fn p2_agreement_overrides_only_inside_its_period() {
    let pool = connect_test_db().await;
    let mut tx = pool.begin().await.expect("begin");
    let contract_id = create_contract(&pool, "P2").await;
    let at = Utc::now();

    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(1, "true", &[], "unit_price", &["unit_price"]),
    )
    .await;
    let period_id = create_period(&mut tx, at - Duration::hours(1), at + Duration::hours(1)).await;
    let (agreement_id, _) =
        create_agreement(&mut tx, contract_id, Some(period_id), true, "P2").await;
    insert_rule(
        &mut tx,
        PriceScope::Agreement,
        agreement_id,
        &RuleFixture::new(1, "true", &[], "unit_price * 8 / 10", &["unit_price"]),
    )
    .await;

    let input = vars(&[("unit_price", json!(100))]);
    let inside = resolve_price(&mut tx, contract_id, at, &input)
        .await
        .expect("resolve inside")
        .expect("agreement hit");
    assert_decimal(inside.value, 80);
    assert_eq!(inside.scope, PriceScope::Agreement);
    assert!(!inside.fallback_used);

    // 时段外：协定候选消失，合同级是唯一来源（非回退）。
    let outside = resolve_price(&mut tx, contract_id, at + Duration::days(10), &input)
        .await
        .expect("resolve outside")
        .expect("contract hit");
    assert_decimal(outside.value, 100);
    assert_eq!(outside.scope, PriceScope::Contract);
    assert!(!outside.fallback_used);

    tx.rollback().await.expect("rollback");
}

/// P3：协定在效期内但条件全不命中 ⇒ 回退合同级基线并标记 `fallback_used`；无任何命中 ⇒ `Ok(None)`。
#[tokio::test]
async fn p3_falls_back_to_contract_baseline_and_returns_none() {
    let pool = connect_test_db().await;
    let mut tx = pool.begin().await.expect("begin");
    let contract_id = create_contract(&pool, "P3").await;
    let at = Utc::now();

    let period_id = create_period(&mut tx, at - Duration::days(1), at + Duration::days(1)).await;
    let (agreement_id, _) =
        create_agreement(&mut tx, contract_id, Some(period_id), true, "P3").await;
    insert_rule(
        &mut tx,
        PriceScope::Agreement,
        agreement_id,
        &RuleFixture::new(
            1,
            "qty > 1000",
            &["qty"],
            "unit_price * 5 / 10",
            &["unit_price"],
        ),
    )
    .await;
    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(1, "qty >= 0", &["qty"], "unit_price", &["unit_price"]),
    )
    .await;

    let baseline = resolve_price(
        &mut tx,
        contract_id,
        at,
        &vars(&[("qty", json!(1)), ("unit_price", json!(100))]),
    )
    .await
    .expect("resolve")
    .expect("baseline hit");
    assert_decimal(baseline.value, 100);
    assert_eq!(baseline.scope, PriceScope::Contract);
    assert!(baseline.fallback_used, "协定候选存在但未命中 ⇒ 基线回退");

    let empty_contract = create_contract(&pool, "P3-EMPTY").await;
    let none = resolve_price(&mut tx, empty_contract, at, &vars(&[("qty", json!(1))]))
        .await
        .expect("resolve empty");
    assert!(none.is_none(), "无规则 ⇒ Ok(None)，MUST NOT 臆造数值");

    tx.rollback().await.expect("rollback");
}

/// P4：坏规则（条款非布尔 / 声明变量未提供 / 缺 `context`）跳过且不采用。
#[tokio::test]
async fn p4_bad_rules_are_skipped_not_adopted() {
    let pool = connect_test_db().await;
    let mut tx = pool.begin().await.expect("begin");
    let contract_id = create_contract(&pool, "P4").await;
    let at = Utc::now();

    // seq 1：条款返回字符串（非布尔）⇒ 跳过（若被静默采用，结果会是 100）。
    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(1, "\"yes\"", &[], "unit_price", &["unit_price"]),
    )
    .await;
    // seq 2：条款声明了未提供的变量 ⇒ 跳过。
    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(
            2,
            "true",
            &["missing_var"],
            "unit_price + 1",
            &["unit_price"],
        ),
    )
    .await;
    // seq 3：无 context 声明的 legacy 条款 ⇒ fail-closed 跳过。
    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture {
            seq: 3,
            term: "true".into(),
            term_context: None,
            calc: "unit_price + 2".into(),
            calc_context: None,
            calc_valid_at: None,
        },
    )
    .await;
    // seq 4：合法规则 ⇒ 采用 107。
    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(4, "true", &[], "unit_price + 7", &["unit_price"]),
    )
    .await;

    let hit = resolve_price(
        &mut tx,
        contract_id,
        at,
        &vars(&[("unit_price", json!(100))]),
    )
    .await
    .expect("resolve")
    .expect("seq 4 hit");
    assert_decimal(hit.value, 107);
    assert_eq!(hit.seq, 4);

    tx.rollback().await.expect("rollback");
}

/// P5：同对象同 `seq` 重号 ⇒ fail-closed（MUST NOT 取首条）。
#[tokio::test]
async fn p5_duplicate_seq_fails_closed() {
    let pool = connect_test_db().await;
    let mut tx = pool.begin().await.expect("begin");
    let contract_id = create_contract(&pool, "P5").await;
    let at = Utc::now();

    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(1, "true", &[], "unit_price", &["unit_price"]),
    )
    .await;
    // 第二条同 seq 规则（不同标准，seq 重复）。
    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(1, "true", &[], "unit_price + 1", &["unit_price"]),
    )
    .await;

    let err = resolve_price(
        &mut tx,
        contract_id,
        at,
        &vars(&[("unit_price", json!(100))]),
    )
    .await
    .expect_err("duplicate seq must fail closed");
    match err {
        AliothError::Internal(message) => {
            assert!(
                message.contains("重号") && message.contains("不取首条"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected AliothError::Internal, got {other:?}"),
    }

    tx.rollback().await.expect("rollback");
}

/// P6：求值经平台唯一引擎（未登记自由函数在求值期失败 ⇒ 该规则跳过）+ 叶有效窗口过滤。
#[tokio::test]
async fn p6_unknown_function_skipped_and_validity_window_filters_rules() {
    let pool = connect_test_db().await;
    let mut tx = pool.begin().await.expect("begin");
    let contract_id = create_contract(&pool, "P6").await;
    let at = Utc::now();

    // seq 1：调用未登记自由函数（白名单外）⇒ 引擎求值报错 ⇒ 跳过。
    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(
            1,
            "unknown_platform_fn(1) > 0",
            &[],
            "unit_price",
            &["unit_price"],
        ),
    )
    .await;
    // seq 2：计量法生效时刻在未来 ⇒ 叶有效窗口过滤（其余条件都合法，未命中只能是过滤的结果）。
    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(2, "true", &[], "unit_price + 3", &["unit_price"]),
    )
    .await;
    sqlx::query(
        r#"UPDATE isahl."zc_id_form-pricing" cf
              SET valid_at = $2
            WHERE cf.id = (SELECT sc.ref_right
                             FROM isahl."zc_id_contract_rr_standard" cs
                             JOIN isahl."zc_id_stan-operation" s
                               ON s.id = cs.ref_right AND s.deleted_at IS NULL
                             JOIN isahl."zc_id_standard_r_formula" sc
                               ON sc.ref_left = s.id AND sc.deleted_at IS NULL AND sc.is_active IS TRUE
                             JOIN isahl."zc_id_form-pricing" pf
                               ON pf.id = sc.ref_right AND pf.deleted_at IS NULL
                            WHERE cs.ref_left = $1 AND cs.deleted_at IS NULL AND sc.seq = 2)"#,
    )
    .bind(contract_id)
    .bind(at + Duration::days(1))
    .execute(&mut *tx)
    .await
    .expect("set future valid_at");
    // seq 3：合法规则 ⇒ 采用 200。
    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(3, "true", &[], "unit_price * 2", &["unit_price"]),
    )
    .await;

    let hit = resolve_price(
        &mut tx,
        contract_id,
        at,
        &vars(&[("unit_price", json!(100))]),
    )
    .await
    .expect("resolve")
    .expect("seq 3 hit");
    assert_decimal(hit.value, 200);
    assert_eq!(hit.seq, 3);

    tx.rollback().await.expect("rollback");
}

/// P7（2026-11-09 补）：未批准（pending）/已驳回的协定 MUST NOT 参与定价。
///
/// 事实链（WZ 实测）：规则行在协定**创建时**即落库（`amendment.rs` 的 `write_pricing_rules_tx`），
/// 驳回不回滚；状态桥挂**桥行 id**（`amendment.rs` 的 `upsert_status_tx(amendment_id, …)`）。
/// 若只看时段，pending/rejected 变更单会改价 ⇒ 生效口径 MUST = approved ∧ 时段覆盖。
#[tokio::test]
async fn p7_unapproved_agreement_does_not_price() {
    let pool = connect_test_db().await;
    let mut tx = pool.begin().await.expect("begin");
    let contract_id = create_contract(&pool, "P7").await;
    let at = Utc::now();

    insert_rule(
        &mut tx,
        PriceScope::Contract,
        contract_id,
        &RuleFixture::new(1, "true", &[], "unit_price", &["unit_price"]),
    )
    .await;
    let period_id = create_period(&mut tx, at - Duration::days(1), at + Duration::days(1)).await;
    let (agreement_id, bridge_id) =
        create_agreement(&mut tx, contract_id, Some(period_id), false, "P7").await;
    insert_rule(
        &mut tx,
        PriceScope::Agreement,
        agreement_id,
        &RuleFixture::new(1, "true", &[], "unit_price * 5 / 10", &["unit_price"]),
    )
    .await;

    let input = vars(&[("unit_price", json!(100))]);
    let pending = resolve_price(&mut tx, contract_id, at, &input)
        .await
        .expect("resolve pending")
        .expect("baseline hit");
    assert_decimal(pending.value, 100);
    assert_eq!(pending.scope, PriceScope::Contract);
    assert!(
        !pending.fallback_used,
        "pending 协定不是有效候选 ⇒ 合同级为主来源（非回退）"
    );

    // 批准后同一份规则即时生效（状态桥 ref_left = 桥行 id）。
    sqlx::query(
        r#"UPDATE isahl."zc_id_lifecycle_r_primary-status"
              SET ref_right = (SELECT id FROM isahl."zc_id_stus-agreement"
                                WHERE code = 'approved' AND deleted_at IS NULL LIMIT 1),
                  updated_at = NOW()
            WHERE ref_left = $1 AND deleted_at IS NULL"#,
    )
    .bind(bridge_id)
    .execute(&mut *tx)
    .await
    .expect("approve agreement");

    let approved = resolve_price(&mut tx, contract_id, at, &input)
        .await
        .expect("resolve approved")
        .expect("agreement hit");
    assert_decimal(approved.value, 50);
    assert_eq!(approved.scope, PriceScope::Agreement);

    tx.rollback().await.expect("rollback");
}
