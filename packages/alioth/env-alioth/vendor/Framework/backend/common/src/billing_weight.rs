//! 计费重量（billing weight）口径**唯一实现**（平台单源；change `extract-billing-weight-to-common`）。
//!
//! 逐字提取自 WZ 应收服务（change `migrate-bill-amount-to-billing-weight`，`d5a53adb4`），
//! 供应收（金额 = 计费重量 × 链根客户单价）与应付（吨位显示，change
//! `migrate-payable-tonnage-to-billing-weight`）共同消费。消费方 MUST NOT 复制本模块语义
//! （SQL 第二份口径 / 自造求值 / 自造回退链均在禁止面）。
//!
//! 口径（用户裁决 2026-10-10 / 2026-10-14）：
//! - 输入对 = 开始货量 / 入库货量（运单 TSP 七前缀族单据）+ 明细兜底（`deta-trade_order.qk_w_qty`）。
//! - 规则 = 运单链根委托合同的最新计费规则（`form-billing.expression` + `context.params`），
//!   经平台唯一表达式引擎 `runtime_engine::RhaiExpressionEngine` 求值。
//! - 回退链：无规则 / 求值失败 / 结果非数 → **min(开始货量, 入库货量)**（用户裁决 2026-10-16，
//!   与运单详情「实际运输货量」口径统一；此前回退入库货量 ⇒ 溢吨按大值结算）；缺侧归一；
//!   双侧皆空 → 明细兜底 → 0。

/// JSON 数/串 → f64（TSP 单据与明细的吨位载体混合 Number/String）。
pub fn tonnage_num(v: Option<&serde_json::Value>) -> Option<f64> {
    match v? {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// 单张运单的**计费重量**（唯一口径实现；单测锚点）。
///
/// - 缺侧归一（沿用 `waybill_detail::load_waybill_core::min_opt` 的 2026-10-08 先例）：两侧都有
///   → 原值；仅一侧有 → 两侧都取该侧；两侧皆空 → 「明细兜底」（`detail` 有值用 `detail`，仍空 → 0）。
/// - 有规则：以 `rule_context.params`（变量名数组）构造变量表（`out_qty` → 开始货量、
///   `in_qty` → 入库货量；其它名未知 → `log::warn!` 后回退），经平台唯一引擎
///   `runtime_engine::RhaiExpressionEngine` 求值；结果非数 / 求值失败 → `log::warn!` 后回退。
/// - 无规则（或无 expression）→ **min(开始货量, 入库货量)**（用户裁决 2026-10-16；缺侧已归一；
///   与运单详情「实际运输货量」2026-10-08 裁决统一）。
pub fn billing_weight(
    out: Option<f64>,
    inbound: Option<f64>,
    detail: Option<f64>,
    rule: Option<(&str, Option<&serde_json::Value>)>,
) -> f64 {
    let (out, inbound) = match (out, inbound) {
        (Some(o), Some(i)) => (o, i),
        (Some(v), None) | (None, Some(v)) => (v, v),
        // 两侧皆空 → 明细兜底（有值用之，仍空 → 0）
        (None, None) => return detail.unwrap_or(0.0),
    };
    // 回退值 = min(开始货量, 入库货量)（用户裁决 2026-10-16：结算按两侧较小值，与运单详情
    // 「实际运输货量」口径 2026-10-08 统一；此前回退入库货量 ⇒ 溢吨（签收 > 出库）按大值结算）。
    let fallback = out.min(inbound);
    let Some((expression, context)) = rule else {
        return fallback;
    };
    let Some(params) = context
        .and_then(|c| c.get("params"))
        .and_then(|p| p.as_array())
    else {
        log::warn!("计费货量规则缺 context.params，回退 min(开始货量, 入库货量)（expression={expression}）");
        return fallback;
    };
    let mut vars: std::collections::HashMap<String, serde_json::Value> =
        std::collections::HashMap::new();
    for name in params {
        let Some(name) = name.as_str() else { continue };
        match name {
            "out_qty" => {
                vars.insert(name.to_string(), serde_json::json!(out));
            }
            "in_qty" => {
                vars.insert(name.to_string(), serde_json::json!(inbound));
            }
            other => {
                log::warn!(
                    "计费货量规则参数 '{other}' 未知（仅支持 out_qty/in_qty），回退 min(开始货量, 入库货量)"
                );
                return fallback;
            }
        }
    }
    match runtime_engine::RhaiExpressionEngine::new().evaluate(expression, &vars) {
        Ok(v) => v
            .as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
            .unwrap_or_else(|| {
                log::warn!("计费货量规则求值结果非数值（{v}），回退 min(开始货量, 入库货量)");
                fallback
            }),
        Err(e) => {
            log::warn!("计费货量规则求值失败（{e}），回退 min(开始货量, 入库货量)");
            fallback
        }
    }
}

/// 由计费重量输入行求值——[`billing_weight`] 的输入行适配（口径单源；单测锚点）。
pub fn billing_weight_of_inputs(r: &BillBillingInputs) -> f64 {
    let rule = r
        .rule_expression
        .as_deref()
        .map(|e| (e, r.rule_context.as_ref()));
    billing_weight(r.out_qty, r.in_qty, r.detail_qty, rule)
}

/// 计费重量**输入行**（一运单一行；口径见 [`BILLING_WEIGHT_INPUTS_SQL`]）——Rust 侧经唯一实现
/// [`billing_weight`] 求值（**SQL 内零口径语义**）。`rule_*` = 该运单链根委托的合同计费规则。
#[derive(Debug, sqlx::FromRow)]
pub struct BillBillingInputs {
    pub waybill_id: i64,
    /// 开始货量（随车单据 TSP 七前缀族 `qk_qty` → `scal-weight.mark` 求和）
    pub out_qty: Option<f64>,
    /// 入库货量（同一单据集 `qk_balance`）
    pub in_qty: Option<f64>,
    /// 明细兜底货量（`deta-trade_order.qk_w_qty`；有主明细时排除 `DTL-LDG-*`）
    pub detail_qty: Option<f64>,
    pub rule_expression: Option<String>,
    pub rule_context: Option<serde_json::Value>,
}

/// 按运单 id 集合（`$1` = `bigint[]`）取**计费重量输入对**的**唯一 SQL**（change
/// migrate-bill-amount-to-billing-weight）：应收写径金额与读径吨位、应付读径吨位共用本输入
/// ⇒ 读/写、收/付同源。
/// - 两量口径逐字对照 `transport-operations::repositories::waybill_detail.rs::load_waybill_core`
///   （TSP 七前缀族 `TSP-PICK-`/`TSP-WGTI-`/`TSP-WGTO-`/`TSP-SEA-`/`TSP-VIDEO-DEPART-`/
///   `TSP-VIDEO-ARRIVE-`/`TSP-EMPTY-CAR-`；开始货量 = `qk_qty` → `scal-weight.mark`、
///   入库货量 = `qk_balance`、明细兜底 = `deta-trade_order.qk_w_qty` 排除 `DTL-LDG-*`）。
/// - 规则 = 该运单**链根委托**（`order_rr_demand` 递归上溯 ≤8 跳 MIR 镜像、取最深祖先；
///   无父回退自身）的合同（物理列 `fk_contract` → junction `zc_id_order_rr_contract` 回退）
///   → `zc_id_contract_rr_standard` → `zc_id_stan-operation` → `zc_id_standard_r_formula`
///   → 公式叶 `zc_id_form-billing`，取**生效**绑定的最新一条（`is_active = TRUE`；同类型至多一条
///   生效，写件 = `common::formula_binding::bind_formula_active_tx`）。
///
/// 求值在 Rust 侧（[`billing_weight`]）；**MUST NOT** 在 SQL 内写口径 CASE（表达式唯一引擎 = Rhai，
/// 门禁 `check-expression-dialect`）。**静态字面量**。
pub const BILLING_WEIGHT_INPUTS_SQL: &str = r#"
    SELECT w.id AS waybill_id,
           (SELECT SUM(sw.mark::numeric)::float8
              FROM "isahl"."zc_id_stat-tsp-voucher" v
              JOIN "isahl"."zc_id_orde-traffic_rr_tsp-voucher" bv
                ON bv.ref_right = v.id AND bv.deleted_at IS NULL
              JOIN "isahl"."zc_id_scal-weight" sw
                ON sw.id = v.qk_qty AND sw.deleted_at IS NULL
             WHERE bv.ref_left = w.id AND v.deleted_at IS NULL
               AND (v.code LIKE 'TSP-PICK-%' OR v.code LIKE 'TSP-WGTI-%' OR v.code LIKE 'TSP-WGTO-%'
                    OR v.code LIKE 'TSP-SEA-%' OR v.code LIKE 'TSP-VIDEO-DEPART-%'
                    OR v.code LIKE 'TSP-VIDEO-ARRIVE-%' OR v.code LIKE 'TSP-EMPTY-CAR-%')) AS out_qty,
           (SELECT SUM(sw.mark::numeric)::float8
              FROM "isahl"."zc_id_stat-tsp-voucher" v
              JOIN "isahl"."zc_id_orde-traffic_rr_tsp-voucher" bv
                ON bv.ref_right = v.id AND bv.deleted_at IS NULL
              JOIN "isahl"."zc_id_scal-weight" sw
                ON sw.id = v.qk_balance AND sw.deleted_at IS NULL
             WHERE bv.ref_left = w.id AND v.deleted_at IS NULL
               AND (v.code LIKE 'TSP-PICK-%' OR v.code LIKE 'TSP-WGTI-%' OR v.code LIKE 'TSP-WGTO-%'
                    OR v.code LIKE 'TSP-SEA-%' OR v.code LIKE 'TSP-VIDEO-DEPART-%'
                    OR v.code LIKE 'TSP-VIDEO-ARRIVE-%' OR v.code LIKE 'TSP-EMPTY-CAR-%')) AS in_qty,
           (SELECT SUM(sw.mark::numeric)::float8
              FROM "isahl"."zc_id_deta-trade_order" dx
              JOIN "isahl"."zc_id_scal-weight" sw
                ON sw.id = dx.qk_w_qty AND sw.deleted_at IS NULL
             WHERE dx.fk_list = w.id AND dx.deleted_at IS NULL
               AND (dx.code NOT LIKE 'DTL-LDG-%'
                    OR NOT EXISTS (SELECT 1 FROM "isahl"."zc_id_deta-trade_order" d2
                                   WHERE d2.fk_list = w.id AND d2.code NOT LIKE 'DTL-LDG-%'
                                     AND d2.deleted_at IS NULL))) AS detail_qty,
           rule.expression AS rule_expression,
           rule.context    AS rule_context
      FROM "isahl"."zc_id_stat-trade_order" w
      LEFT JOIN LATERAL (
          WITH RECURSIVE up AS (
              SELECT dm.ref_right AS parent_id, 1 AS depth
              FROM "isahl"."zc_id_order_rr_demand" dm
              WHERE dm.ref_left = w.id AND dm.deleted_at IS NULL
              UNION ALL
              SELECT dm2.ref_right, up.depth + 1
              FROM up
              JOIN "isahl"."zc_id_order_rr_demand" dm2
                ON dm2.ref_left = up.parent_id AND dm2.deleted_at IS NULL
              WHERE up.depth < 8
          )
          SELECT c.id AS root_id, c.fk_contract AS root_contract
          FROM up
          JOIN "isahl"."zc_id_orde-land" c
            ON c.id = up.parent_id AND c.deleted_at IS NULL
          WHERE NOT EXISTS (SELECT 1 FROM "isahl"."zc_id_lifecycle_rr_form" m
                            WHERE m.ref_right = c.id AND m.code LIKE 'MIR-%'
                              AND m.deleted_at IS NULL)
          ORDER BY up.depth DESC
          LIMIT 1
      ) rt ON true
      LEFT JOIN LATERAL (
          SELECT c.id
            FROM "isahl"."zc_id_contract" c
           WHERE c.deleted_at IS NULL
             AND c.id = COALESCE(
                   COALESCE(rt.root_contract, w.fk_contract),
                   (SELECT j.ref_right
                      FROM "isahl"."zc_id_order_rr_contract" j
                     WHERE j.ref_left = COALESCE(rt.root_id, w.id) AND j.deleted_at IS NULL
                     ORDER BY j.created_at, j.id
                     LIMIT 1))
      ) ct ON true
      LEFT JOIN LATERAL (
          SELECT f.expression, f.context
            FROM "isahl"."zc_id_contract_rr_standard" cs
            JOIN "isahl"."zc_id_stan-operation" s
              ON s.id = cs.ref_right AND s.deleted_at IS NULL
            JOIN "isahl"."zc_id_standard_r_formula" sf
              ON sf.ref_left = s.id AND sf.deleted_at IS NULL AND sf.is_active = TRUE
            JOIN "isahl"."zc_id_form-billing" f
              ON f.id = sf.ref_right AND f.deleted_at IS NULL
           WHERE cs.ref_left = ct.id AND cs.deleted_at IS NULL
           ORDER BY f.created_at DESC, f.id DESC
           LIMIT 1
      ) rule ON true
     WHERE w.id = ANY($1) AND w.deleted_at IS NULL
"#;

/// 按运单 id 集合取**计费重量**（`id → f64`）的**唯一实现**：SQL 只出输入对与合同规则，
/// 逐运单经唯一口径实现 [`billing_weight`] 求值（无规则/求值失败 → 入库货量；缺侧取有值侧；
/// 双侧皆空 → 明细兜底 → 0）。空集合短路。
pub async fn billing_weights_for_waybills(
    conn: &mut sqlx::PgConnection,
    ids: &[i64],
) -> Result<std::collections::HashMap<i64, f64>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let rows: Vec<BillBillingInputs> =
        sqlx::query_as::<_, BillBillingInputs>(BILLING_WEIGHT_INPUTS_SQL)
            .bind(ids)
            .fetch_all(&mut *conn)
            .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.waybill_id, billing_weight_of_inputs(&r)))
        .collect())
}

/// `billing_weight` 单测（计费货量口径：四档规则 / 无规则回退 / 缺侧 / 两侧皆空 / 求值失败）。
/// （自应收服务搬迁，断言形态不变；change extract-billing-weight-to-common）
#[cfg(test)]
mod billing_weight_tests {
    use super::billing_weight;

    #[test]
    fn inputs_row_maps_rule_and_quantities() {
        use super::{billing_weight_of_inputs, BillBillingInputs};
        // 有规则（min）：取入库货量
        let with_rule = BillBillingInputs {
            waybill_id: 1,
            out_qty: Some(35.0),
            in_qty: Some(30.2),
            detail_qty: None,
            rule_expression: Some("min(out_qty, in_qty)".to_string()),
            rule_context: Some(
                serde_json::json!({ "engine": "rhai", "params": ["out_qty", "in_qty"] }),
            ),
        };
        assert_eq!(billing_weight_of_inputs(&with_rule), 30.2);
        // 无规则 + 缺侧 → 取有值侧（入库侧缺，归一取开始货量）
        let no_rule = BillBillingInputs {
            waybill_id: 2,
            out_qty: Some(35.0),
            in_qty: None,
            detail_qty: None,
            rule_expression: None,
            rule_context: None,
        };
        assert_eq!(billing_weight_of_inputs(&no_rule), 35.0);
        // 双侧皆空 → 明细兜底
        let detail_fallback = BillBillingInputs {
            waybill_id: 3,
            out_qty: None,
            in_qty: None,
            detail_qty: Some(7.5),
            rule_expression: None,
            rule_context: None,
        };
        assert_eq!(billing_weight_of_inputs(&detail_fallback), 7.5);
    }

    fn ctx(params: &[&str]) -> serde_json::Value {
        serde_json::json!({ "engine": "rhai", "params": params })
    }

    #[test]
    fn rule_out_qty_picks_start() {
        let c = ctx(&["out_qty", "in_qty"]);
        assert_eq!(
            billing_weight(Some(35.0), Some(30.2), None, Some(("out_qty", Some(&c)))),
            35.0
        );
    }

    #[test]
    fn rule_in_qty_picks_inbound() {
        let c = ctx(&["out_qty", "in_qty"]);
        assert_eq!(
            billing_weight(Some(35.0), Some(30.2), None, Some(("in_qty", Some(&c)))),
            30.2
        );
    }

    #[test]
    fn rule_max_and_min() {
        let c = ctx(&["out_qty", "in_qty"]);
        assert_eq!(
            billing_weight(
                Some(35.0),
                Some(30.2),
                None,
                Some(("max(out_qty, in_qty)", Some(&c)))
            ),
            35.0
        );
        assert_eq!(
            billing_weight(
                Some(35.0),
                Some(30.2),
                None,
                Some(("min(out_qty, in_qty)", Some(&c)))
            ),
            30.2
        );
    }

    #[test]
    fn no_rule_falls_back_to_min() {
        // 2026-10-16 裁决：无规则 → min(开始, 入库)（与运单详情「实际运输货量」统一）
        assert_eq!(billing_weight(Some(35.0), Some(30.2), None, None), 30.2);
        // 溢吨（签收 > 出库）：取小值（此前回退入库会取 34.18）
        assert_eq!(billing_weight(Some(34.02), Some(34.18), None, None), 34.02);
    }

    #[test]
    fn missing_side_takes_the_present_one() {
        // 仅开始货量 → 两侧都取该侧（min_opt 2026-10-08 先例）
        assert_eq!(billing_weight(Some(35.0), None, None, None), 35.0);
        // 仅入库货量
        assert_eq!(billing_weight(None, Some(30.2), None, None), 30.2);
        // 有规则时同样归一（四档一致退化为该值）
        let c = ctx(&["out_qty", "in_qty"]);
        assert_eq!(
            billing_weight(
                Some(35.0),
                None,
                None,
                Some(("min(out_qty, in_qty)", Some(&c)))
            ),
            35.0
        );
    }

    #[test]
    fn both_sides_missing_falls_back_to_detail_then_zero() {
        assert_eq!(billing_weight(None, None, Some(7.5), None), 7.5);
        assert_eq!(billing_weight(None, None, None, None), 0.0);
    }

    #[test]
    fn eval_failure_falls_back_to_min() {
        let c = ctx(&["out_qty", "in_qty"]);
        // 运行期错误（未注册自由函数）→ 回退 min(开始, 入库)
        assert_eq!(
            billing_weight(
                Some(35.0),
                Some(30.2),
                None,
                Some(("nosuch_fn(out_qty)", Some(&c)))
            ),
            30.2
        );
        // 溢吨夹具：回退取小值（此前回退入库会取 34.18）
        assert_eq!(
            billing_weight(
                Some(34.02),
                Some(34.18),
                None,
                Some(("nosuch_fn(out_qty)", Some(&c)))
            ),
            34.02
        );
        // 缺 params → 回退
        let empty = serde_json::json!({});
        assert_eq!(
            billing_weight(
                Some(35.0),
                Some(30.2),
                None,
                Some(("out_qty", Some(&empty)))
            ),
            30.2
        );
        // 未知参数名 → 回退
        let other = ctx(&["whs_qty"]);
        assert_eq!(
            billing_weight(
                Some(35.0),
                Some(30.2),
                None,
                Some(("out_qty", Some(&other)))
            ),
            30.2
        );
        // 结果非数值 → 回退
        let c2 = ctx(&["out_qty", "in_qty"]);
        assert_eq!(
            billing_weight(Some(35.0), Some(30.2), None, Some(("\"x\"", Some(&c2)))),
            30.2
        );
    }
}
