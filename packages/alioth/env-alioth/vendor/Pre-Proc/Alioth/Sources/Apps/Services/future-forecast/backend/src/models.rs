//! future-forecast 实体模型 — crud 模式（AliothDbEntity + 静态本体坐标）

use crud::{AliothDbEntity, Identifiable};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// ForecastScenario → isahl.zc_id_plan
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ForecastScenario {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub cron: Option<String>,
    /// 情景截止（`qk_date-segm`；`zc_id_scal-date` 行 id）——
    /// 精度计算经标量表 JOIN 取日期真值比较；id 语义按 zuid 以字符串承载，MUST NOT 裸数值出 wire。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub deadline: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub progress: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub health: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
}

impl Identifiable for ForecastScenario {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ForecastScenario {
    fn table_name() -> &'static str {
        r#"isahl.zc_id_plan"#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, cron, "qk_date-segm" AS deadline, "qk_time-segm" AS period, qk_progress AS progress, lk_health AS health, lk_priority AS priority"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "forecast_scenario";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "forecast_scenarios";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("WF");
    const DK_FACTOR: Option<&'static str> = Some("FMA");
    const DK_FUNCTION: Option<&'static str> = Some("!.BA");
    const ROW_FILTER: &'static str = "(code IS NULL OR code NOT LIKE 'C4D-%')";
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateForecastScenarioRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub cron: Option<String>,
    /// 情景截止（`qk_date-segm`）：精度计算的基准，缺省 = 未设截止。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub deadline: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub progress: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub health: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateForecastScenarioRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub cron: Option<String>,
    /// 情景截止（`qk_date-segm`）：省略 = 保留既有值。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub deadline: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub progress: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub health: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
}

/// ForecastSignal → isahl."zc_id_oper-orient_prj"
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ForecastSignal {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[sqlx(rename = "workDuration")]
    #[serde(with = "common::serde_zuid::opt", default)]
    pub work_duration: Option<i64>,
    pub meta: Option<serde_json::Value>,
}

impl Identifiable for ForecastSignal {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ForecastSignal {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_oper-orient_prj""#
    }
    const SELECT_FIELDS: &'static str =
        r#"id, code, notice AS name, qk_period AS period, qk_effort AS "workDuration", meta"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "forecast_signal";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "forecast_signals";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("WF");
    const DK_FACTOR: Option<&'static str> = Some("FMA");
    const DK_FUNCTION: Option<&'static str> = Some("↓_GG");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateForecastSignalRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub work_duration: Option<i64>,
    pub meta: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateForecastSignalRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub work_duration: Option<i64>,
    pub meta: Option<serde_json::Value>,
}

/// ForecastLink → isahl.zc_id_plan_rr_event
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ForecastLink {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    #[sqlx(rename = "planId")]
    #[serde(with = "common::serde_zuid::opt", default)]
    pub plan_id: Option<i64>,
    #[sqlx(rename = "eventId")]
    #[serde(with = "common::serde_zuid::opt", default)]
    pub event_id: Option<i64>,
}

impl Identifiable for ForecastLink {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ForecastLink {
    fn table_name() -> &'static str {
        r#"isahl.zc_id_plan_rr_event"#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, ref_left AS "planId", ref_right AS "eventId""#;
    const ENTITY_NAME: &'static str = "forecast_link";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "forecast_links";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("WF");
    const DK_FACTOR: Option<&'static str> = Some("FHB");
    const DK_FUNCTION: Option<&'static str> = Some("↓_GN");
}

/// 链接写侧入参：wire 与读侧实体同名（`plan_id`/`event_id`，兼容 camelCase alias）；
/// 创建时两端必填且必须真实存在（仓储层 fail-closed 400）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateForecastLinkRequest {
    pub code: Option<String>,
    #[serde(alias = "planId", with = "common::serde_zuid::opt", default)]
    pub plan_id: Option<i64>,
    #[serde(alias = "eventId", with = "common::serde_zuid::opt", default)]
    pub event_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateForecastLinkRequest {
    pub code: Option<String>,
    #[serde(alias = "planId", with = "common::serde_zuid::opt", default)]
    pub plan_id: Option<i64>,
    #[serde(alias = "eventId", with = "common::serde_zuid::opt", default)]
    pub event_id: Option<i64>,
}

/// ForecastAccuracy → isahl."zc_id_leve-standard"
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ForecastAccuracy {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub value: Option<rust_decimal::Decimal>,
}

impl Identifiable for ForecastAccuracy {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ForecastAccuracy {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_leve-standard""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, lv_value AS value"#;
    const ENTITY_NAME: &'static str = "forecast_accuracy";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "forecast_accuracy";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("WG");
    const DK_FACTOR: Option<&'static str> = Some("GEB");
    const DK_FUNCTION: Option<&'static str> = Some("!_E1");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateForecastAccuracyRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub value: Option<rust_decimal::Decimal>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateForecastAccuracyRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub value: Option<rust_decimal::Decimal>,
}
