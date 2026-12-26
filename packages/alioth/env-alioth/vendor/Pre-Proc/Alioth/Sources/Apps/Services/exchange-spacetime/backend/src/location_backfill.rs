//! 批量补定位（`EPI-P1-04`；change `add-batch-location-backfill`）。
//!
//! 设计约束（proposal/design 同目录）：
//! - 运行载体 = `isahl."zc_id_oper-action_prj"`（`LB-` 码前缀，`meta` JSONB 保存批次与逐行结果），
//!   零 DDL；`id` 显式 `gen_next_uid(666)`（模型注册表码）。
//! - 只处理 canonical 交易事件且 `fk_place IS NULL`；回写只补空，影响 0 行 ⇒ `conflict`。
//! - 来源 = 代码白名单（`subject-nearest` / `place-frequency`）；逐行记录来源与置信度；
//!   阈值 ∈ [0.5, 1.0]；低置信/失败进入 `pending-review`。
//! - 先授权实际读写集：写径 `location_backfills` 资源类型；事件/场所候选按各自可见集求交，
//!   隐藏行既不参与候选也不进入计数。
//! - 读取运行行：创建者或 `location_backfills` 可见集成员；否则统一 404（不泄露存在性）。

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use common::error::AliothError;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

use alioth_service_exchange_ingest::{canonical_exchange_row_filter, simulated_row_exclusion};

/// NGAC 资源类型（组合根注册名）。
pub const RESOURCE_LOCATION_BACKFILLS: &str = "location_backfills";
/// 单批上限（需求 `EPI-P1-04`）。
pub const MAX_BATCH: usize = 1_000;
/// 缺省扫描上限。
pub const DEFAULT_LIMIT: usize = 200;
/// 缺省高置信回写阈值。
pub const DEFAULT_THRESHOLD: f64 = 0.8;
/// 阈值下限（不得更宽）。
pub const MIN_THRESHOLD: f64 = 0.5;
/// 运行行码前缀（资源类型 pinned filter 同源）。
pub const RUN_PREFIX: &str = "LB-";
/// `zc_id_oper-action_prj` 的模型注册表码（`meta_collections.config.table_code`）。
const RUN_TABLE_CODE: i64 = 666;
/// 候选装载上限（防单请求全表扫描）。
const CANDIDATE_CAP: i64 = 5_000;

fn bad(code: &str, detail: impl std::fmt::Display) -> AliothError {
    AliothError::BadRequest(format!("{code}: {detail}"))
}

fn not_found(id: i64) -> AliothError {
    AliothError::NotFound(format!("location backfill {id} 不存在或不可见"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    SubjectNearest,
    PlaceFrequency,
}

impl Source {
    fn parse(raw: &str) -> Result<Self, AliothError> {
        match raw.trim() {
            "subject-nearest" => Ok(Self::SubjectNearest),
            "place-frequency" => Ok(Self::PlaceFrequency),
            other => Err(bad("UNKNOWN_SOURCE", other)),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::SubjectNearest => "subject-nearest",
            Self::PlaceFrequency => "place-frequency",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackfillRequest {
    /// 显式事件 id（字符串；≤ 1,000）。缺省 = 按 `limit` 扫描缺场所事件。
    #[serde(default)]
    pub event_ids: Option<Vec<String>>,
    /// 扫描上限（缺省 200，上限 1,000）。
    #[serde(default)]
    pub limit: Option<usize>,
    /// 来源策略：`subject-nearest` | `place-frequency`。
    pub source: String,
    /// 高置信回写阈值（缺省 0.8，范围 [0.5, 1.0]）。
    #[serde(default)]
    pub threshold: Option<f64>,
    /// 预演：只计算并落批次行，不回写事件。
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewRequest {
    pub decisions: Vec<ReviewDecision>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDecision {
    pub event_id: String,
    pub approve: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BackfillSummary {
    pub selected: usize,
    pub applied: usize,
    pub pending_review: usize,
    pub failed: usize,
    pub skipped: usize,
    pub conflict: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackfillRowDto {
    pub event_id: String,
    pub code: Option<String>,
    pub place_id: Option<String>,
    pub place_name: Option<String>,
    pub source: String,
    pub confidence: f64,
    pub status: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewAudit {
    pub at: String,
    pub actor: String,
    pub action: String,
    pub event_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Criteria {
    pub event_ids: Vec<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RunMeta {
    pub source: String,
    pub threshold: f64,
    pub dry_run: bool,
    pub criteria: Criteria,
    pub summary: BackfillSummary,
    pub rows: Vec<BackfillRowDto>,
    pub retryable: Vec<String>,
    #[serde(default)]
    pub review_audit: Vec<ReviewAudit>,
    #[serde(default)]
    pub review_audit_truncated: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackfillRunDto {
    pub id: String,
    pub code: String,
    pub created_at: String,
    pub source: String,
    pub threshold: f64,
    pub dry_run: bool,
    pub summary: BackfillSummary,
    pub rows: Vec<BackfillRowDto>,
    pub retryable: Vec<String>,
    pub review_audit: Vec<ReviewAudit>,
    pub review_audit_truncated: bool,
}

struct MissingEventRow {
    id: i64,
    code: Option<String>,
    subject: Option<i64>,
    mark: Option<String>,
}

/// (event_id, code, candidate place, confidence)；置信度 None = 无候选。
type ResolvedCandidate = (i64, Option<String>, Option<i64>, Option<f64>);

struct PlacedEventRow {
    subject: Option<i64>,
    place: i64,
    mark: Option<String>,
}

struct RunRow {
    id: i64,
    code: String,
    meta: serde_json::Value,
    operated_by: Option<i64>,
    created_at: DateTime<Utc>,
}

fn parse_id(raw: &str, what: &str) -> Result<i64, AliothError> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| bad("INVALID_ID", format!("{what}={raw}")))
}

/// `zc_id_scal-date.mark` 文本 → 自 1970-01-01 的天数（无法解析 ⇒ None，不猜测）。
fn mark_to_days(mark: &str) -> Option<i64> {
    let digits = mark.trim();
    let date = NaiveDate::parse_from_str(digits, "%Y%m%d").ok()?;
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1)?;
    Some(date.signed_duration_since(epoch).num_days())
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

async fn authorize_write(pool: &PgPool, user_id: i64) -> Result<(), AliothError> {
    let scope =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_LOCATION_BACKFILLS, "update")
            .await?;
    if scope.permitted {
        Ok(())
    } else {
        Err(AliothError::Forbidden(format!(
            "无权写入 {RESOURCE_LOCATION_BACKFILLS}（{}）",
            scope.reason
        )))
    }
}

async fn event_scope(
    pool: &PgPool,
    user_id: i64,
) -> Result<common::ngac_org::VisibleScope, AliothError> {
    common::ngac_org::resolve_visible_ids(pool, user_id, "exchange_events", "read").await
}

async fn place_visible(pool: &PgPool, user_id: i64) -> Result<Option<Vec<i64>>, AliothError> {
    let scope =
        common::ngac_org::resolve_visible_ids(pool, user_id, "exchange_places", "read").await?;
    if !scope.permitted {
        return Err(AliothError::Forbidden(
            "无权读取 exchange_places".to_string(),
        ));
    }
    Ok(scope.visible_ids)
}

async fn select_missing_events(
    pool: &PgPool,
    visible: &Option<Vec<i64>>,
    requested: Option<&[i64]>,
    limit: i64,
) -> Result<Vec<MissingEventRow>, AliothError> {
    let rows = sqlx::query(concat!(
        r#"SELECT e.id,
                  e.code,
                  e.fk_subject,
                  trim_scale(d.mark)::text AS date
             FROM isahl.zc_id_event e
             LEFT JOIN isahl."zc_id_scal-date" d ON d.id = e.qk_date
            WHERE e.deleted_at IS NULL
              AND e.fk_place IS NULL
              AND "#,
        canonical_exchange_row_filter!(),
        " AND ",
        simulated_row_exclusion!("e.code"),
        r#"
              AND ($1::bigint[] IS NULL OR e.id = ANY($1))
              AND ($2::bigint[] IS NULL OR e.id = ANY($2))
            ORDER BY e.qk_date NULLS LAST, e.id
            LIMIT $3"#
    ))
    .bind(visible.as_deref())
    .bind(requested.map(|ids| ids.to_vec()))
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(rows
        .iter()
        .map(|row| MissingEventRow {
            id: row.get("id"),
            code: row.get("code"),
            subject: row.get("fk_subject"),
            mark: row.get("date"),
        })
        .collect())
}

async fn select_placed_events(
    pool: &PgPool,
    visible: &Option<Vec<i64>>,
    subjects: &[i64],
) -> Result<Vec<PlacedEventRow>, AliothError> {
    if subjects.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(concat!(
        r#"SELECT e.fk_subject,
                  e.fk_place,
                  trim_scale(d.mark)::text AS date
             FROM isahl.zc_id_event e
             LEFT JOIN isahl."zc_id_scal-date" d ON d.id = e.qk_date
            WHERE e.deleted_at IS NULL
              AND e.fk_place IS NOT NULL
              AND e.fk_subject = ANY($1)
              AND "#,
        canonical_exchange_row_filter!(),
        " AND ",
        simulated_row_exclusion!("e.code"),
        r#"
              AND ($2::bigint[] IS NULL OR e.id = ANY($2))
            LIMIT $3"#
    ))
    .bind(subjects)
    .bind(visible.as_deref())
    .bind(CANDIDATE_CAP)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(rows
        .iter()
        .map(|row| PlacedEventRow {
            subject: row.get("fk_subject"),
            place: row.get("fk_place"),
            mark: row.get("date"),
        })
        .collect())
}

async fn place_names(
    pool: &PgPool,
    ids: &BTreeSet<i64>,
    visible: &Option<Vec<i64>>,
) -> Result<BTreeMap<i64, (Option<String>, Option<String>)>, AliothError> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let list: Vec<i64> = ids.iter().copied().collect();
    let rows = sqlx::query(concat!(
        r#"SELECT id, code, notice
             FROM isahl."zc_id_place"
            WHERE deleted_at IS NULL AND "#,
        simulated_row_exclusion!(),
        r#"
              AND id = ANY($1)
              AND ($2::bigint[] IS NULL OR id = ANY($2))"#
    ))
    .bind(&list)
    .bind(visible.as_deref())
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(rows
        .iter()
        .map(|row| {
            (
                row.get::<i64, _>("id"),
                (
                    row.get::<Option<String>, _>("code"),
                    row.get::<Option<String>, _>("notice"),
                ),
            )
        })
        .collect())
}

/// 候选解析：返回 (place_id, confidence) 与快照统计（确定性，无随机）。
fn resolve_candidate(
    event_days: Option<i64>,
    subject: Option<i64>,
    source: Source,
    placed: &[PlacedEventRow],
) -> Option<(i64, f64)> {
    let subject = subject?;
    match source {
        Source::SubjectNearest => {
            let days = event_days?;
            let mut best: Option<(i64, i64)> = None; // (distance, place)
            for row in placed.iter().filter(|row| row.subject == Some(subject)) {
                let Some(days_row) = row.mark.as_deref().and_then(mark_to_days) else {
                    continue;
                };
                let distance = (days_row - days).abs();
                match best {
                    Some((d, _)) if distance >= d => {}
                    _ => best = Some((distance, row.place)),
                }
            }
            let (distance, place) = best?;
            Some((place, (1.0 - distance as f64 / 30.0).max(0.0)))
        }
        Source::PlaceFrequency => {
            let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
            for row in placed.iter().filter(|row| row.subject == Some(subject)) {
                *counts.entry(row.place).or_default() += 1;
            }
            let (place, count) = counts
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))?;
            Some((place, count as f64 / (count as f64 + 1.0)))
        }
    }
}

fn summarize(rows: &[BackfillRowDto]) -> BackfillSummary {
    let count = |status: &str| rows.iter().filter(|row| row.status == status).count();
    BackfillSummary {
        selected: rows.len(),
        applied: count("applied"),
        pending_review: count("pending-review"),
        failed: count("failed"),
        skipped: count("skipped"),
        conflict: count("conflict"),
    }
}

fn retryable(rows: &[BackfillRowDto]) -> Vec<String> {
    rows.iter()
        .filter(|row| row.status == "failed" || row.status == "conflict")
        .map(|row| row.event_id.clone())
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn insert_run(
    pool: &PgPool,
    user_id: i64,
    meta: &RunMeta,
) -> Result<(i64, DateTime<Utc>, String), AliothError> {
    let code = format!(
        "{RUN_PREFIX}{}",
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let summary = format!(
        "批量补定位：{} 条目 / 来源 {} / 回写 {}",
        meta.summary.selected, meta.source, meta.summary.applied
    );
    let value = serde_json::to_value(meta)
        .map_err(|e| AliothError::Internal(format!("序列化运行 meta 失败：{e}")))?;
    // 叶表坐标契约（§6.12）：oper-action_prj 是 lifecycle 叶表，INSERT MUST 带 dk_* 三坐标；
    // 坐标取 spacetime-map 块声明（TX/PFB/↓_FH），值经 ontology_binding 解析。
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    const BACKFILL_RUN_COORD: (&str, &str, &str) = ("TX", "PFB", "↓_FH");
    let (Some(dk_scene), Some(dk_factor), Some(dk_function)) =
        ontology_binding::resolve_conn(&mut tx, BACKFILL_RUN_COORD)
            .await
            .map_err(AliothError::from_sqlx)?
    else {
        return Err(AliothError::ServiceUnavailable(
            "补定位运行坐标未解析（TX/PFB/↓_FH）⇒ fail-closed，不写无坐标运行行".into(),
        ));
    };
    let row = sqlx::query(
        r#"INSERT INTO isahl."zc_id_oper-action_prj"
                (id, code, notice, comments, meta,
                 dk_scene, dk_factor, dk_function,
                 operated_by_id, created_by_id, updated_by_id, created_at, updated_at)
           VALUES (gen_next_uid($1), $2, $3, $4, $5, $6, $7, $8, $9, $9, $9, now(), now())
           RETURNING id, created_at"#,
    )
    .bind(RUN_TABLE_CODE)
    .bind(&code)
    .bind(meta.source.as_str())
    .bind(summary)
    .bind(value)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    tx.commit().await.map_err(AliothError::from)?;
    Ok((row.get("id"), row.get("created_at"), code))
}

async fn update_run_meta(
    pool: &PgPool,
    user_id: i64,
    run_id: i64,
    meta: &RunMeta,
) -> Result<(), AliothError> {
    let value = serde_json::to_value(meta)
        .map_err(|e| AliothError::Internal(format!("序列化运行 meta 失败：{e}")))?;
    let summary = format!(
        "批量补定位：{} 条目 / 来源 {} / 回写 {} / 待复核 {} / 失败 {}",
        meta.summary.selected,
        meta.source,
        meta.summary.applied,
        meta.summary.pending_review,
        meta.summary.failed
    );
    sqlx::query(
        r#"UPDATE isahl."zc_id_oper-action_prj"
              SET meta = $2, comments = $3, updated_at = now(), updated_by_id = $4
            WHERE id = $1 AND code >= 'LB-' AND code < 'LC' AND deleted_at IS NULL"#,
    )
    .bind(run_id)
    .bind(value)
    .bind(summary)
    .bind(user_id)
    .execute(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

async fn load_run(pool: &PgPool, run_id: i64) -> Result<Option<RunRow>, AliothError> {
    let row = sqlx::query(
        r#"SELECT id, code, meta, operated_by_id, created_at
             FROM isahl."zc_id_oper-action_prj"
            WHERE id = $1 AND code >= 'LB-' AND code < 'LC' AND deleted_at IS NULL"#,
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(row.map(|row| RunRow {
        id: row.get("id"),
        code: row.get("code"),
        meta: row.get("meta"),
        operated_by: row.get("operated_by_id"),
        created_at: row.get("created_at"),
    }))
}

fn decode_meta(row: &RunRow) -> Result<RunMeta, AliothError> {
    serde_json::from_value(row.meta.clone())
        .map_err(|e| AliothError::Internal(format!("运行 meta 损坏（id={}）：{e}", row.id)))
}

fn run_dto(row: &RunRow, meta: RunMeta) -> BackfillRunDto {
    BackfillRunDto {
        id: row.id.to_string(),
        code: row.code.clone(),
        created_at: row.created_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        source: meta.source,
        threshold: meta.threshold,
        dry_run: meta.dry_run,
        summary: meta.summary,
        rows: meta.rows,
        retryable: meta.retryable,
        review_audit: meta.review_audit,
        review_audit_truncated: meta.review_audit_truncated,
    }
}

async fn read_authorized(pool: &PgPool, user_id: i64, run_id: i64) -> Result<RunRow, AliothError> {
    let row = load_run(pool, run_id)
        .await?
        .ok_or_else(|| not_found(run_id))?;
    if row.operated_by == Some(user_id) {
        return Ok(row);
    }
    let scope =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_LOCATION_BACKFILLS, "read")
            .await?;
    let permitted = scope.permitted
        && scope
            .visible_ids
            .as_ref()
            .map(|ids| ids.contains(&run_id))
            .unwrap_or(true);
    if permitted {
        Ok(row)
    } else {
        Err(not_found(run_id))
    }
}

/// 回写单行：只补空。返回 `Ok(true)` = 写入成功，`Ok(false)` = 已被他人补上（conflict）。
async fn apply_place(
    pool: &PgPool,
    user_id: i64,
    event_id: i64,
    place_id: i64,
) -> Result<bool, AliothError> {
    let affected = sqlx::query(
        r#"UPDATE isahl.zc_id_event
              SET fk_place = $1, updated_at = now(), updated_by_id = $2
            WHERE id = $3 AND deleted_at IS NULL AND fk_place IS NULL"#,
    )
    .bind(place_id)
    .bind(user_id)
    .bind(event_id)
    .execute(pool)
    .await
    .map_err(AliothError::from_sqlx)?
    .rows_affected();
    Ok(affected == 1)
}

async fn apply_rows(
    pool: &PgPool,
    user_id: i64,
    rows: &mut [BackfillRowDto],
    source: Source,
    threshold: f64,
) {
    for row in rows.iter_mut() {
        if row.status != "pending-review" || row.confidence < threshold {
            continue;
        }
        let (Ok(event_id), Some(place)) = (row.event_id.parse::<i64>(), row.place_id.as_deref())
        else {
            continue;
        };
        let Ok(place_id) = place.parse::<i64>() else {
            continue;
        };
        match apply_place(pool, user_id, event_id, place_id).await {
            Ok(true) => {
                row.status = "applied".to_string();
                row.reason = None;
            }
            Ok(false) => {
                row.status = "conflict".to_string();
                row.reason = Some("place-already-set".to_string());
            }
            Err(err) => {
                log::warn!(
                    "location backfill writeback failed (event={event_id}, source={}): {err}",
                    source.as_str()
                );
                row.status = "failed".to_string();
                row.reason = Some("writeback-failed".to_string());
            }
        }
    }
}

pub async fn create_run(
    pool: &PgPool,
    user_id: i64,
    req: BackfillRequest,
) -> Result<BackfillRunDto, AliothError> {
    let source = Source::parse(&req.source)?;
    let threshold = req.threshold.unwrap_or(DEFAULT_THRESHOLD);
    if !(MIN_THRESHOLD..=1.0).contains(&threshold) {
        return Err(bad(
            "THRESHOLD_OUT_OF_RANGE",
            format!("threshold={threshold}（允许 0.5–1.0）"),
        ));
    }
    if let Some(ids) = req.event_ids.as_ref() {
        if ids.len() > MAX_BATCH {
            return Err(bad(
                "BATCH_LIMIT_EXCEEDED",
                format!("{} > {MAX_BATCH}", ids.len()),
            ));
        }
    }
    let limit = req.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_BATCH);
    let requested: Option<Vec<i64>> = match req.event_ids.as_ref() {
        Some(ids) => Some(
            ids.iter()
                .map(|raw| parse_id(raw, "eventIds"))
                .collect::<Result<Vec<_>, _>>()?,
        ),
        None => None,
    };

    authorize_write(pool, user_id).await?;
    let scope = event_scope(pool, user_id).await?;
    if !scope.permitted {
        return Err(AliothError::Forbidden(format!(
            "无权读取 exchange_events（{}）",
            scope.reason
        )));
    }
    let place_scope = place_visible(pool, user_id).await?;

    let selected = select_missing_events(
        pool,
        &scope.visible_ids,
        requested.as_deref(),
        if requested.is_some() {
            MAX_BATCH as i64
        } else {
            limit as i64
        },
    )
    .await?;

    let selected_ids: BTreeSet<i64> = selected.iter().map(|row| row.id).collect();
    let mut rows: Vec<BackfillRowDto> = Vec::new();
    if let Some(ids) = requested.as_ref() {
        for id in ids {
            if !selected_ids.contains(id) {
                rows.push(BackfillRowDto {
                    event_id: id.to_string(),
                    code: None,
                    place_id: None,
                    place_name: None,
                    source: source.as_str().to_string(),
                    confidence: 0.0,
                    status: "skipped".to_string(),
                    reason: Some("unavailable-or-not-missing".to_string()),
                });
            }
        }
    }

    let subjects: Vec<i64> = selected
        .iter()
        .filter_map(|row| row.subject)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let placed = select_placed_events(pool, &scope.visible_ids, &subjects).await?;

    let mut resolved: Vec<ResolvedCandidate> = Vec::new();
    let mut place_ids: BTreeSet<i64> = BTreeSet::new();
    for event in &selected {
        let candidate = resolve_candidate(
            event.mark.as_deref().and_then(mark_to_days),
            event.subject,
            source,
            &placed,
        );
        if let Some((place, confidence)) = candidate {
            place_ids.insert(place);
            resolved.push((event.id, event.code.clone(), Some(place), Some(confidence)));
        } else {
            resolved.push((event.id, event.code.clone(), None, None));
        }
    }
    let names = place_names(pool, &place_ids, &place_scope).await?;

    for (event_id, code, place, confidence) in resolved {
        let (place_id, place_name, confidence, status, reason) = match place {
            Some(place) if names.contains_key(&place) => {
                let (place_code, place_name) = names.get(&place).cloned().unwrap_or((None, None));
                let confidence = confidence.unwrap_or(0.0);
                (
                    Some(place.to_string()),
                    place_name.or(place_code),
                    confidence,
                    "pending-review",
                    None,
                )
            }
            _ => (None, None, 0.0, "failed", Some("no-candidate".to_string())),
        };
        rows.push(BackfillRowDto {
            event_id: event_id.to_string(),
            code,
            place_id,
            place_name,
            source: source.as_str().to_string(),
            confidence,
            status: status.to_string(),
            reason,
        });
    }

    let dry_run = req.dry_run.unwrap_or(false);
    let mut meta = RunMeta {
        source: source.as_str().to_string(),
        threshold,
        dry_run,
        criteria: Criteria {
            event_ids: req.event_ids.clone().unwrap_or_default(),
            limit: if req.event_ids.is_some() {
                None
            } else {
                Some(limit)
            },
        },
        summary: summarize(&rows),
        retryable: retryable(&rows),
        rows,
        review_audit: Vec::new(),
        review_audit_truncated: false,
    };
    // 审计顺序：先落批次行，再执行回写。回写中途失败时批次仍可追溯（绝不出现无审计的事件改动）。
    let (run_id, created_at, code) = insert_run(pool, user_id, &meta).await?;
    if !dry_run {
        apply_rows(pool, user_id, &mut meta.rows, source, threshold).await;
        meta.summary = summarize(&meta.rows);
        meta.retryable = retryable(&meta.rows);
        update_run_meta(pool, user_id, run_id, &meta).await?;
    }
    Ok(BackfillRunDto {
        id: run_id.to_string(),
        code,
        created_at: created_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        source: meta.source,
        threshold: meta.threshold,
        dry_run: meta.dry_run,
        summary: meta.summary,
        rows: meta.rows,
        retryable: meta.retryable,
        review_audit: meta.review_audit,
        review_audit_truncated: false,
    })
}

pub async fn get_run(
    pool: &PgPool,
    user_id: i64,
    run_id: i64,
) -> Result<BackfillRunDto, AliothError> {
    let row = read_authorized(pool, user_id, run_id).await?;
    let meta = decode_meta(&row)?;
    Ok(run_dto(&row, meta))
}

pub async fn review_run(
    pool: &PgPool,
    user_id: i64,
    run_id: i64,
    req: ReviewRequest,
) -> Result<BackfillRunDto, AliothError> {
    authorize_write(pool, user_id).await?;
    let row = read_authorized(pool, user_id, run_id).await?;
    let mut meta = decode_meta(&row)?;

    // 先整单校验，再落副作用：任一决策非法 ⇒ 400，且不改任何事件、不写 meta（避免半批生效）。
    let mut planned: Vec<(usize, i64, bool, Option<i64>)> = Vec::with_capacity(req.decisions.len());
    let mut seen: BTreeSet<i64> = BTreeSet::new();
    for decision in &req.decisions {
        let event_id = parse_id(&decision.event_id, "eventId")?;
        if !seen.insert(event_id) {
            return Err(bad("DUPLICATE_DECISION", format!("eventId={event_id}")));
        }
        let index = meta
            .rows
            .iter()
            .position(|row| row.event_id == event_id.to_string())
            .ok_or_else(|| bad("UNKNOWN_ROW", format!("eventId={event_id}")))?;
        if meta.rows[index].status != "pending-review" {
            return Err(bad(
                "NOT_REVIEWABLE",
                format!("eventId={event_id} status={}", meta.rows[index].status),
            ));
        }
        let place = if decision.approve {
            Some(
                meta.rows[index]
                    .place_id
                    .as_deref()
                    .and_then(|raw| raw.parse::<i64>().ok())
                    .ok_or_else(|| bad("NO_CANDIDATE_PLACE", format!("eventId={event_id}")))?,
            )
        } else {
            None
        };
        planned.push((index, event_id, decision.approve, place));
    }

    for (index, event_id, approve, place) in planned {
        if let Some(place) = place {
            match apply_place(pool, user_id, event_id, place).await {
                Ok(true) => {
                    meta.rows[index].status = "applied".to_string();
                    meta.rows[index].reason = None;
                }
                Ok(false) => {
                    meta.rows[index].status = "conflict".to_string();
                    meta.rows[index].reason = Some("place-already-set".to_string());
                }
                Err(err) => {
                    log::warn!(
                        "location backfill review writeback failed (event={event_id}): {err}"
                    );
                    meta.rows[index].status = "failed".to_string();
                    meta.rows[index].reason = Some("writeback-failed".to_string());
                }
            }
        } else {
            meta.rows[index].status = "rejected".to_string();
            meta.rows[index].reason = Some("review-rejected".to_string());
        }
        if meta.review_audit.len() < 50 {
            meta.review_audit.push(ReviewAudit {
                at: now_iso(),
                actor: user_id.to_string(),
                action: if approve { "approve" } else { "reject" }.to_string(),
                event_id: Some(event_id.to_string()),
            });
        } else {
            meta.review_audit_truncated = true;
        }
    }

    meta.summary = summarize(&meta.rows);
    meta.retryable = retryable(&meta.rows);
    update_run_meta(pool, user_id, run_id, &meta).await?;
    let refreshed = load_run(pool, run_id)
        .await?
        .ok_or_else(|| not_found(run_id))?;
    Ok(run_dto(&refreshed, meta))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_parsing_is_strict() {
        assert_eq!(mark_to_days("19700101"), Some(0));
        assert!(mark_to_days("2026-01-01").is_none());
        assert!(mark_to_days("").is_none());
    }

    #[test]
    fn source_whitelist_rejects_unknown() {
        assert!(Source::parse("subject-nearest").is_ok());
        assert!(Source::parse("place-frequency").is_ok());
        let err = Source::parse("sql").unwrap_err().to_string();
        assert!(err.contains("UNKNOWN_SOURCE: sql"), "{err}");
    }

    #[test]
    fn subject_nearest_decays_and_prefers_same_subject() {
        let placed = vec![
            PlacedEventRow {
                subject: Some(7),
                place: 11,
                mark: Some("20260101".into()),
            },
            PlacedEventRow {
                subject: Some(8),
                place: 99,
                mark: Some("20260101".into()),
            },
        ];
        let days = mark_to_days("20260116").unwrap();
        let (place, confidence) =
            resolve_candidate(Some(days), Some(7), Source::SubjectNearest, &placed).unwrap();
        assert_eq!(place, 11);
        assert!((confidence - 0.5).abs() < 1e-9);
    }

    #[test]
    fn frequency_prefers_more_observations() {
        let placed = vec![
            PlacedEventRow {
                subject: Some(1),
                place: 5,
                mark: None,
            },
            PlacedEventRow {
                subject: Some(1),
                place: 6,
                mark: None,
            },
            PlacedEventRow {
                subject: Some(1),
                place: 5,
                mark: None,
            },
        ];
        let (place, confidence) =
            resolve_candidate(None, Some(1), Source::PlaceFrequency, &placed).unwrap();
        assert_eq!(place, 5);
        assert!((confidence - 2.0 / 3.0).abs() < 1e-9);
    }
}
