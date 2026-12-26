//! future-forecast 领域层 — 预测精度计算（读侧计算，零写入）
//!
//! 触达 = `zc_id_plan_rr_event`（ref_left = scenario id）→ 事件集；准时 =
//! 事件日期真值 <= 情景截止真值（均经 `zc_id_scal-date` JOIN 取 `mark`/`date`，
//! 缺失事件日期 ⇒ 该事件计 undated，不入准时率分母；缺失截止 ⇒ 准时数 0）；
//! 定级 = `zc_id_leve-standard` 的 `lv_value` 阈值带（≥ 阈值取最高档，无匹配 ⇒ ungraded）。

use common::AliothError;
use serde::Serialize;
use sqlx::PgPool;

use crate::repositories::{
    causal_link_count_for_events, forecast_linked_events, forecast_scenario_deadline,
    forecast_standard_rows,
};

/// 预测精度 DTO（accuracy 为派生属性 0..=1；grade 为 leve-standard 定级）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForecastAccuracyDto {
    #[serde(with = "common::serde_zuid")]
    pub scenario_id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    /// 情景截止 = `zc_id_scal-date` 行 id（与写侧 `deadline` 同形，字符串承载）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub deadline: Option<i64>,
    pub linked_events: usize,
    pub undated_events: usize,
    pub on_time_events: usize,
    pub accuracy: f64,
    pub grade: Option<String>,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub grade_standard_id: Option<i64>,
    /// 引用本情景已联事件集的因果链行数（读 zc_id_event_rr_reason，兑现 causal-analysis 声明依赖）。
    #[serde(default)]
    pub causal_link_count: i64,
}

/// 纯计算：按截止真值与阈值带定级（standards 已按 lv_value 降序传入）。
/// `deadline` 是 `zc_id_scal-date` 行 id（DTO 字符串承载）；`deadline_mark` 是 JOIN 得到的
/// 截止日期真值 yyyymmdd（比较基准，缺失 ⇒ 准时数 0）；`event_dates` 同为事件日期真值。
pub fn compute_accuracy(
    scenario_id: i64,
    code: Option<String>,
    name: Option<String>,
    deadline: Option<i64>,
    deadline_mark: Option<i64>,
    event_dates: Vec<Option<i64>>,
    standards: Vec<(i64, Option<String>, rust_decimal::Decimal)>,
) -> ForecastAccuracyDto {
    let linked_events = event_dates.len();
    let undated = event_dates.iter().filter(|d| d.is_none()).count();
    let on_time = match deadline_mark {
        Some(dl) => event_dates
            .iter()
            .filter(|d| d.map(|v| v <= dl).unwrap_or(false))
            .count(),
        None => 0,
    };
    let dated_total = linked_events - undated;
    let accuracy = if dated_total == 0 {
        0.0
    } else {
        on_time as f64 / dated_total as f64
    };
    // 定级：accuracy% ≥ lv_value 的最高档（standards 降序 ⇒ 首个命中即最高档；
    // 全部阈值均高于 accuracy ⇒ ungraded）
    let pct = rust_decimal::Decimal::from_f64_retain(accuracy * 100.0)
        .unwrap_or(rust_decimal::Decimal::ZERO);
    let (grade_standard_id, grade) = match standards.iter().find(|(_, _, lv)| *lv <= pct) {
        Some((id, g, _)) => (Some(*id), g.clone()),
        None => (None, None),
    };
    ForecastAccuracyDto {
        scenario_id,
        code,
        name,
        deadline,
        linked_events,
        undated_events: undated,
        on_time_events: on_time,
        accuracy,
        grade,
        grade_standard_id,
        causal_link_count: 0, // 纯函数不读库；scenario_accuracy 装配时覆写
    }
}

/// 纯函数：链接触达事件 `(id, 日期真值)` → 可见聚合输入（id 集, 日期真值集）。
///
/// 谓词三态语义见 `common::visibility::RlsPredicate`：`Unrestricted` 全量、
/// `Empty` 恒零行（聚合全零）、`In(ids)` 仅这些行（保持输入相对序）。
pub fn visible_event_inputs(
    events: Vec<(i64, Option<i64>)>,
    event_pred: &common::visibility::RlsPredicate,
) -> (Vec<i64>, Vec<Option<i64>>) {
    let visible = common::visibility::retain_visible(events, event_pred, |(id, _)| *id);
    let ids = visible.iter().map(|(id, _)| *id).collect();
    let dates = visible.iter().map(|(_, date)| *date).collect();
    (ids, dates)
}

/// 预测精度入口（读侧，无写径）。
///
/// 行级可见性（change `fix-cta-forecast-accuracy-visibility`）：聚合输入 = 情景链接触达事件
/// 集，先按 `exchange_events` 三态谓词过滤再计算——`Empty` ⇒ 全零聚合（200），
/// `In(ids)` ⇒ 仅可见事件参与，`Unrestricted` ⇒ 与改动前逐字一致。本函数 MUST NOT
/// 自行发起权限决策（PDP fail-close 归 Gateway PEP）。
pub async fn scenario_accuracy(
    pool: &PgPool,
    scenario_id: i64,
    event_pred: &common::visibility::RlsPredicate,
) -> Result<Option<ForecastAccuracyDto>, AliothError> {
    common::telemetry::trace_span!("future_forecast::scenario_accuracy", {
        let Some((code, name, deadline, deadline_mark)) =
            forecast_scenario_deadline(pool, scenario_id).await?
        else {
            return Ok(None);
        };
        let linked = forecast_linked_events(pool, scenario_id).await?;
        // 可见性过滤先于一切聚合（事件 id 为行 id，与 NGAC OA 同域）。
        let (event_ids, event_dates) = visible_event_inputs(linked, event_pred);
        let standards = forecast_standard_rows(pool).await?;
        let causal_link_count = causal_link_count_for_events(pool, &event_ids).await?;
        let mut dto = compute_accuracy(
            scenario_id,
            code,
            name,
            deadline,
            deadline_mark,
            event_dates,
            standards,
        );
        dto.causal_link_count = causal_link_count;
        Ok(Some(dto))
    })
}
