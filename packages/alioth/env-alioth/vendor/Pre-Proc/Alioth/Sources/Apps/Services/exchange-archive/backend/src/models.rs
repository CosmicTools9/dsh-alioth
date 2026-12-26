//! exchange-archive 实体模型 — crud 模式（AliothDbEntity + 静态本体坐标）
//!
//! 列表 DTO 采用 allowlist（change `fix-cta-architecture-deepening` design D2/D3）：
//! - `ArchiveBatch.path`（落 `url` 列，可能含 userinfo/query 凭据）不进入 DTO；`qk_capacity` 保持**原义计数**
//!   （不换算 TB/健康度）。
//! - `ArchiveVault.url` 是源指针 `table|column|value`：只在合法指针形状下进入 `path`，
//!   否则置空并由 `hasValidPointer` 明示；`hasRestorableSnapshot` = 合法指针且 `qk_capacity > 0`。
//! - `RestoreRun.timeline` 的整段载荷（含快照 `rows` 完整 wire 行）不进入 DTO，
//!   只发布 `kind/vaultId/rowsCount/restored/skippedExisting` 允许键。
//! - `qk_date` 是引用 ID（字符串承载），MUST NOT 被当作时间格式化；审计列不进入 DTO。

use crud::{AliothDbEntity, Identifiable};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// 快照载荷行（`timeline.rows` / 旧 `comments` JSON 数组元素）。
/// 归 models 层（BACKEND_FRAMEWORK §4：数据形状 = 分层叶）——repositories 读径与 services 编排共用。
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotRowDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub date: Option<i64>,
    pub timeline: Option<serde_json::Value>,
}

/// 新快照行的 `timeline.kind`。
pub const SNAPSHOT_KIND: &str = "archive-snapshot";

/// 源指针解析（纯函数）：`table|column|value`——表白名单（当前仅 `zc_id_even-log`）+
/// 列白名单（id/fk_subject）+ i64 值。返回 `(静态列名, 值)`；不合法 ⇒ None。
pub fn parse_source_pointer(pointer: &str) -> Option<(&'static str, i64)> {
    let mut parts = pointer.trim().splitn(3, '|');
    let raw_table = parts.next()?.trim();
    let raw_column = parts.next()?.trim();
    let raw_value = parts.next()?.trim();
    if raw_table != "zc_id_even-log" {
        return None;
    }
    let column = match raw_column {
        "id" => "id",
        "fk_subject" => "fk_subject",
        _ => return None,
    };
    let value: i64 = raw_value.parse().ok()?;
    Some((column, value))
}

/// ArchiveBatch → isahl."zc_id_stor-ctn-fold"（容器-文件夹叶；父表 `zc_id_stor-data`
/// 只作继承声明——父表读径会并入库房/URL/路径等兄弟叶的行）
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ArchiveBatch {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    /// 目标配置引用 ID（字符串承载）。
    #[sqlx(rename = "configId")]
    #[serde(
        rename = "configId",
        alias = "config_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub config_id: Option<i64>,
    /// `qk_capacity` 原义计数（不是 TB 容量，也不是健康度）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub capacity: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
}

impl Identifiable for ArchiveBatch {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ArchiveBatch {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_stor-ctn-fold""#
    }
    /// allowlist 投影：`path`（落 `url` 列）原文（凭据风险）与审计列不进入 DTO。
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, fk_config AS "configId", qk_capacity AS capacity, ak_attachment AS attachments"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "archive_batches";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "archive_batches";
    /// 联训想定模拟行（`C4D-` code 前缀）静态排除（Task 2.8）。想定快照现落
    /// `zc_id_stor-plc-url`，本叶不应出现 `C4D-` 行；过滤保留为共享表边界的纵深防御。
    const ROW_FILTER: &'static str = r#"(code IS NULL OR code NOT LIKE 'C4D-%')"#;
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("JA");
    const DK_FACTOR: Option<&'static str> = Some("GFA");
    const DK_FUNCTION: Option<&'static str> = Some("↓_KA");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateArchiveBatchRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    /// 归档落点地址（载荷字段 `path`，落继承列 `url`——与 `ArchiveVault` 同一绑定；只写不读）。
    pub path: Option<String>,
    #[serde(
        rename = "configId",
        alias = "config_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub config_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub capacity: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateArchiveBatchRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    /// 归档落点地址（载荷字段 `path`，落继承列 `url`——与 `ArchiveVault` 同一绑定；只写不读）。
    pub path: Option<String>,
    #[serde(
        rename = "configId",
        alias = "config_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub config_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub capacity: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
}

/// ArchiveVault → isahl."zc_id_stor-plc-repository"
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ArchiveVault {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    /// 源指针（`url` 列，合法 `table|column|value` 形状才发布；否则 None ⇒ unavailable）。
    pub path: Option<String>,
    #[sqlx(rename = "timezoneId")]
    #[serde(
        rename = "timezoneId",
        alias = "timezone_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub timezone_id: Option<i64>,
    /// `qk_capacity` 原义 = 快照行数（design D3），不是 TB 容量。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub capacity: Option<i64>,
    /// 源指针是否可执行（`ArchiveVault::apply_derived` 由 `parse_source_pointer` 单源判定）。
    #[sqlx(default)]
    #[serde(rename = "hasValidPointer")]
    pub has_valid_pointer: bool,
    /// 是否存在可还原的合法快照事实（合法指针 + 已记录快照行数 > 0）。
    #[sqlx(default)]
    #[serde(rename = "hasRestorableSnapshot")]
    pub has_restorable_snapshot: bool,
}

impl ArchiveVault {
    /// 派生门控事实（唯一实现：指针合法性与可还原性都在服务端判定，前端不猜）。
    ///
    /// 非法/缺失指针 ⇒ `path` 置空（不发布任意文本，避免凭据类 URL 混入 DTO）。
    pub fn apply_derived(&mut self) {
        let valid = self
            .path
            .as_deref()
            .and_then(parse_source_pointer)
            .is_some();
        self.has_valid_pointer = valid;
        if !valid {
            self.path = None;
        }
        self.has_restorable_snapshot = valid && self.capacity.unwrap_or(0) > 0;
    }
}

impl Identifiable for ArchiveVault {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ArchiveVault {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_stor-plc-repository""#
    }
    /// allowlist 投影：`url` 作为候选源指针读取（DTO 输出前经 `apply_derived` 校验/脱敏），
    /// 审计列不进入 DTO。
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, url AS path, ck_timezone AS "timezoneId", qk_capacity AS capacity"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "archive_vault";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "archive_vaults";
    /// 联训想定模拟行（`C4D-` code 前缀）隔离（Task 2.8；共享叶表统一边界）。
    const ROW_FILTER: &'static str = r#"(code IS NULL OR code NOT LIKE 'C4D-%')"#;
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("JA");
    const DK_FACTOR: Option<&'static str> = Some("CDA");
    const DK_FUNCTION: Option<&'static str> = Some("↓_FH");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateArchiveVaultRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub path: Option<String>,
    #[serde(
        rename = "timezoneId",
        alias = "timezone_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub timezone_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub capacity: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateArchiveVaultRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub path: Option<String>,
    #[serde(
        rename = "timezoneId",
        alias = "timezone_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub timezone_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub capacity: Option<i64>,
}

/// RestoreRun → isahl."zc_id_even-log"
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct RestoreRun {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    /// `qk_date` 引用 ID（字符串承载）；不是时间戳。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub date: Option<i64>,
    #[sqlx(rename = "placeId")]
    #[serde(rename = "placeId", with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    /// `timeline.kind`：`archive-snapshot` | `restore-summary`（缺 kind 的旧回放行按
    /// `restore-summary` 处理，与 `restore_run_kind` 同源语义）。
    pub kind: String,
    /// 关联库房 ID（`timeline.vaultId`；非数字 ⇒ None）。
    #[sqlx(rename = "vaultId")]
    #[serde(rename = "vaultId", with = "common::serde_zuid::opt", default)]
    pub vault_id: Option<i64>,
    /// 快照行数（仅 `archive-snapshot`；不发布 `rows` 原文）。
    #[sqlx(rename = "rowsCount")]
    #[serde(rename = "rowsCount")]
    pub rows_count: Option<i64>,
    /// 回放还原数（仅 `restore-summary` 原义）。
    pub restored: Option<i64>,
    /// 回放跳过数（已存在冲突行；仅 `restore-summary` 原义）。
    #[sqlx(rename = "skippedExisting")]
    #[serde(rename = "skippedExisting")]
    pub skipped_existing: Option<i64>,
}

impl Identifiable for RestoreRun {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for RestoreRun {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-log""#
    }
    /// allowlist 投影：`timeline` 整段载荷（快照 `rows` 完整 wire 行/敏感 canary）不进入 DTO；
    /// 只取 kind 分类与允许的计数/关联键（非数字按 NULL 处理，不猜值）。
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, qk_date AS date, fk_place AS "placeId", CASE WHEN timeline->>'kind' = 'archive-snapshot' THEN 'archive-snapshot' ELSE 'restore-summary' END AS kind, COALESCE((CASE WHEN COALESCE(timeline->>'vaultId', '') ~ '^[0-9]+$' THEN (timeline->>'vaultId')::bigint END), fk_place) AS "vaultId", CASE WHEN jsonb_typeof(timeline->'rows') = 'array' AND timeline->>'kind' = 'archive-snapshot' THEN jsonb_array_length(timeline->'rows')::bigint END AS "rowsCount", CASE WHEN COALESCE(timeline->>'restored', '') ~ '^[0-9]+$' THEN (timeline->>'restored')::bigint END AS restored, CASE WHEN COALESCE(timeline->>'skippedExisting', '') ~ '^[0-9]+$' THEN (timeline->>'skippedExisting')::bigint END AS "skippedExisting""#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "restore_run";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "restore_runs";
    /// 联训想定模拟行（`C4D-` code 前缀）同表混入（`zc_id_even-log` 承载想定事件/回执）⇒
    /// 通用清单/单条读径静态排除（Task 2.8）。
    const ROW_FILTER: &'static str = r#"(code IS NULL OR code NOT LIKE 'C4D-%')"#;
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("TX");
    const DK_FACTOR: Option<&'static str> = Some("FHC");
    const DK_FUNCTION: Option<&'static str> = Some("↓_EX");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateRestoreRunRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub date: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    pub timeline: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateRestoreRunRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub date: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    pub timeline: Option<serde_json::Value>,
}
