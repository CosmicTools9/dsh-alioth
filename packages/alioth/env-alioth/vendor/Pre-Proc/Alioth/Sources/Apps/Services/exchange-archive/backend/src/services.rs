//! exchange-archive 领域层 — 归档快照与还原回放（管线端点，写径）
//!
//! 快照载体（change `fix-cta-architecture-deepening` design D3）：ArchiveVault
//! （`zc_id_stor-plc-repository`，叶表）的 `url` = 源指针 `table|column|value`
//! （表名白名单 + 列白名单 + 值参数化，防注入）；`qk_capacity` = 快照行数。
//! **新快照写 `zc_id_even-log.timeline`**（`kind = "archive-snapshot"`、`fk_place = vault_id`，
//! 坐标沿用 `TX/FHC/↓_EX`，资源名沿用 `restore_runs`），不再向 `isahl` 的 `comments` 写 JSON；
//! 旧 `comments` 快照只作**只读兼容**。回放摘要落 `timeline.kind = "restore-summary"`，
//! 缺 kind 的旧回放行按 `restore-summary` 处理。
//!
//! 执行顺序契约（design D4/D5）：实际目标收敛（vault / 快照源行 / 冲突行）→ 严格模式授权
//! （vault read + 实际 update、源行/冲突行 read、`ingest_records` collection create、
//! `restore_runs` collection create）→ `advance_operation_status`（唯一 guard）→
//! 单一业务事务（快照/RestoreRun + OA + vault 更新同事务，晚失败整体回滚）。
//! 运营状态恒在事务外 best-effort。

use common::ngac_grants::{ensure_resource_oa_tx, ResourceOaSpec};
use common::permissions::require_resource_access_with_mode;
use common::AliothError;
use serde::Serialize;
use sqlx::PgPool;

use crate::models::{parse_source_pointer, SnapshotRowDto, SNAPSHOT_KIND};
use crate::repositories::{
    archive_existing_ids, archive_insert_restore_run, archive_insert_snapshot_row,
    archive_insert_source_row, archive_latest_snapshot_rows, archive_source_row_count,
    archive_source_rows, archive_update_vault_capacity, archive_vault_row,
};

/// NGAC 注册资源类型（复数形；= 单数 `ENTITY_NAME` + `s`，即 `crud` 通用写径派生名）。
/// `restore_runss`/`ingest_recordss` 双 s 形禁用。
#[cfg_attr(not(test), allow(dead_code))] // 仅测试消费（父表只读 / 批次无写端点）
pub(crate) const RESOURCE_ARCHIVE_BATCHES: &str = "archive_batches";
pub(crate) const RESOURCE_ARCHIVE_VAULTS: &str = "archive_vaults";
pub(crate) const RESOURCE_INGEST_RECORDS: &str = "ingest_records";
pub(crate) const RESOURCE_RESTORE_RUNS: &str = "restore_runs";

/// 归档摘要 DTO
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveSummaryDto {
    #[serde(with = "common::serde_zuid")]
    pub vault_id: i64,
    pub rows_snapshotted: usize,
    pub payload_bytes: usize,
}

/// 还原摘要 DTO
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreSummaryDto {
    #[serde(with = "common::serde_zuid")]
    pub vault_id: i64,
    pub restored: usize,
    pub skipped_existing: usize,
    #[serde(with = "common::serde_zuid")]
    pub restore_run_id: i64,
}

/// 快照载荷上限（防单行膨胀；超限 ⇒ 400——对象存储属后续立项）。
pub const SNAPSHOT_MAX_BYTES: usize = 512 * 1024;

/// 回放摘要行的 `timeline.kind`。
pub const RESTORE_SUMMARY_KIND: &str = "restore-summary";

/// 回放行分类（纯函数）：`timeline.kind` 缺失或非快照 ⇒ `restore-summary`（旧回放行兼容）。
pub fn restore_run_kind(timeline: &serde_json::Value) -> &'static str {
    match timeline.get("kind").and_then(|v| v.as_str()) {
        Some(SNAPSHOT_KIND) => SNAPSHOT_KIND,
        _ => RESTORE_SUMMARY_KIND,
    }
}

/// 动作反馈错误文本上限（design D2：错误只发布有界、脱敏文本）。
pub const FEEDBACK_MAX_CHARS: usize = 240;

/// 单个空白分隔 token 的 URL 脱敏（`scheme://user:pass@host/path?token=…` → `scheme://***@host/path`）。
fn redact_url_token(token: &str) -> String {
    let Some(scheme_end) = token.find("://") else {
        return token.to_string();
    };
    let (scheme, rest) = token.split_at(scheme_end + 3);
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let tail = &rest[authority_end..];
    let tail = tail.split(['?', '#']).next().unwrap_or("");
    let host = match authority.rsplit_once('@') {
        Some((_, host)) => format!("***@{host}"),
        None => authority.to_string(),
    };
    format!("{scheme}{host}{tail}")
}

/// 动作反馈的有界脱敏文本：URL userinfo/query 凭据去除 + 截断到 [`FEEDBACK_MAX_CHARS`] 字符。
///
/// 源指针/库房 `url` 可能被写成携带凭据的 URL；它 MUST NOT 原样进入动作反馈。
pub fn sanitize_feedback_text(raw: &str) -> String {
    let redacted = raw
        .split_whitespace()
        .map(redact_url_token)
        .collect::<Vec<_>>()
        .join(" ");
    if redacted.chars().count() <= FEEDBACK_MAX_CHARS {
        return redacted;
    }
    let mut bounded: String = redacted.chars().take(FEEDBACK_MAX_CHARS).collect();
    bounded.push('…');
    bounded
}

/// 命令 handler 的错误出口变换（design D2 敏感边界）。
///
/// 原始数据库/约束/序列化错误文本（可能回显行值）MUST NOT 进入 HTTP 反馈，
/// 一律降级为不含原文的定长说明；其余变体经 [`sanitize_feedback_text`] 有界脱敏。
pub fn bounded_command_error(err: AliothError) -> AliothError {
    match err {
        AliothError::Database(original) => {
            log::error!(
                "[exchange-archive] 命令执行数据库错误（对外掩蔽，原始错误如下）：{original}"
            );
            AliothError::Database(
                "命令执行失败：数据库错误（原始错误按敏感边界不对外发布）".to_string(),
            )
        }
        AliothError::Serialization(original) => {
            log::error!(
                "[exchange-archive] 命令执行序列化错误（对外掩蔽，原始错误如下）：{original}"
            );
            AliothError::Internal(
                "命令执行失败：序列化错误（原始错误按敏感边界不对外发布）".to_string(),
            )
        }
        AliothError::Internal(msg) => AliothError::Internal(sanitize_feedback_text(&msg)),
        AliothError::BadRequest(msg) if msg.starts_with("约束违反") => {
            log::error!("[exchange-archive] 命令执行约束违反（对外掩蔽，原始错误如下）：{msg}");
            AliothError::BadRequest(
                "请求与数据库约束冲突（原始错误按敏感边界不对外发布）".to_string(),
            )
        }
        other => other,
    }
}

/// 扩展声明面的实体键（业务名 ∪ 物理表名）与所属应用（`Apps/{app}/extensions/*.yaml`）。
const EXT_ENTITY_KEYS: &[&str] = &["archive_vault", "zc_id_stor-plc-repository"];
const EXT_APP_CODE: &str = "cta-foundry";

/// 归档的实际目标（preflight 收敛结果；`_inner` 直接复用，禁止二次读取）。
#[derive(Debug, Clone)]
pub struct ArchiveTarget {
    pub rows: Vec<SnapshotRowDto>,
    pub payload_bytes: usize,
}

/// 还原的实际目标（preflight 收敛结果）。
#[derive(Debug, Clone)]
pub struct RestoreTarget {
    /// 待回插的快照行（写集 = 本集合）
    pub rows: Vec<SnapshotRowDto>,
    /// 已存在（会 `ON CONFLICT DO NOTHING` 跳过）的冲突行 id（preflight `read` 集）
    pub conflicting_ids: Vec<i64>,
    /// preflight 判定为**缺失**的 id 集 = 已获 `ingest_records` collection create 授权的集合。
    ///
    /// 事务内重读必须复核：实际缺失集 ⊆ 本集合（design D4「事务内重读必须复核目标一致性」），
    /// 出现新缺失行 ⇒ 事务内失败回滚，MUST NOT 借 `ON CONFLICT` 静默创建未授权行。
    pub authorized_missing_ids: Vec<i64>,
}

/// 归档目标收敛（preflight 首步）：vault → 源指针 → 源行 → 载荷上限。
pub async fn resolve_archive_target(
    pool: &PgPool,
    vault_id: i64,
) -> Result<ArchiveTarget, AliothError> {
    let Some((url, _comments, _capacity)) = archive_vault_row(pool, vault_id).await? else {
        return Err(AliothError::NotFound(format!(
            "archive_vaults {vault_id} not found"
        )));
    };
    let Some((column, value)) = url.as_deref().and_then(parse_source_pointer) else {
        let shown = url
            .as_deref()
            .map(sanitize_feedback_text)
            .unwrap_or_else(|| "<unset>".to_string());
        return Err(AliothError::BadRequest(format!(
            "exchange_archive.archive_vault: 非法源指针 \"{shown}\"（期望 table|column|value，白名单表 zc_id_even-log × 列 id/fk_subject）"
        )));
    };
    let rows = archive_source_rows(pool, column, value).await?;
    if rows.is_empty() {
        // 「指针命中但全部非 canonical」是数据质量异常，MUST NOT 静默产出空快照。
        let raw_total = archive_source_row_count(pool, column, value).await?;
        if raw_total > 0 {
            return Err(AliothError::BadRequest(format!(
                "exchange_archive.archive_vault: 源指针命中 {raw_total} 行，但均非 canonical 正式交易事实（数据质量异常，禁止空快照）"
            )));
        }
    }
    for row in &rows {
        validate_canonical_timeline(row)?;
    }
    let timeline = snapshot_timeline(vault_id, &rows)?;
    let payload_bytes = serde_json::to_string(&timeline)
        .map_err(|e| AliothError::Internal(format!("exchange_archive.archive_vault: {e}")))?
        .len();
    if payload_bytes > SNAPSHOT_MAX_BYTES {
        return Err(AliothError::BadRequest(format!(
            "exchange_archive.archive_vault: 快照载荷 {payload_bytes}B 超上限 {SNAPSHOT_MAX_BYTES}B（对象存储后续立项）"
        )));
    }
    Ok(ArchiveTarget {
        rows,
        payload_bytes,
    })
}

/// 归档源行的 canonical timeline 契约校验（形状判据复用 ingest 单源解析器）。
///
/// 旧扁平对象 / 字符串 step / 非数字 amountId ⇒ 显式数据质量错误（不是空交易、不是静默成功）。
fn validate_canonical_timeline(row: &SnapshotRowDto) -> Result<(), AliothError> {
    let Some(timeline) = row.timeline.as_ref() else {
        return Err(canonical_data_quality(row.id, "timeline 缺失"));
    };
    alioth_service_exchange_ingest::canonical_fact::parse_canonical_timeline(timeline)
        .map(|_| ())
        .map_err(|defect| canonical_data_quality(row.id, &defect.to_string()))
}

fn canonical_data_quality(id: i64, reason: &str) -> AliothError {
    AliothError::BadRequest(format!(
        "交换事实数据质量异常（id={id}）：{reason}（正式交易事实 MUST 为 canonical timeline 数组）"
    ))
}

/// 快照 `timeline` 装配（`kind` + `vaultId` + `rows` 原义）。
fn snapshot_timeline(
    vault_id: i64,
    rows: &[SnapshotRowDto],
) -> Result<serde_json::Value, AliothError> {
    Ok(serde_json::json!({
        "kind": SNAPSHOT_KIND,
        "vaultId": vault_id.to_string(),
        "rows": rows,
    }))
}

/// 归档严格授权（preflight 次步）：vault read+update、源行 read、`restore_runs` collection create。
pub async fn authorize_archive_effects(
    pool: &PgPool,
    user_id: i64,
    vault_id: i64,
    target: &ArchiveTarget,
    standalone: bool,
) -> Result<(), AliothError> {
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_ARCHIVE_VAULTS,
        vault_id,
        "read",
        standalone,
    )
    .await?;
    for row in &target.rows {
        require_resource_access_with_mode(
            pool,
            user_id,
            RESOURCE_INGEST_RECORDS,
            row.id,
            "read",
            standalone,
        )
        .await?;
    }
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_RESTORE_RUNS,
        0,
        "create",
        standalone,
    )
    .await?;
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_ARCHIVE_VAULTS,
        vault_id,
        "update",
        standalone,
    )
    .await
}

/// 还原目标收敛（preflight 首步）：vault → 源指针 → 合法快照（事件日志优先，旧 `comments` 只读兼容）
/// → 冲突行（已存在 id）。
pub async fn resolve_restore_target(
    pool: &PgPool,
    vault_id: i64,
) -> Result<RestoreTarget, AliothError> {
    let Some((url, comments, _capacity)) = archive_vault_row(pool, vault_id).await? else {
        return Err(AliothError::NotFound(format!(
            "archive_vaults {vault_id} not found"
        )));
    };
    if url.as_deref().and_then(parse_source_pointer).is_none() {
        let shown = url
            .as_deref()
            .map(sanitize_feedback_text)
            .unwrap_or_else(|| "<unset>".to_string());
        return Err(AliothError::BadRequest(format!(
            "exchange_archive.restore_vault: 非法源指针 \"{shown}\""
        )));
    }
    let rows = match archive_latest_snapshot_rows(pool, vault_id).await? {
        Some(rows) => rows,
        None => match comments.as_deref() {
            // 旧载体只读兼容：历史 `comments` JSON 快照仍可回放，新写不再产生。
            Some(payload) => serde_json::from_str::<Vec<SnapshotRowDto>>(payload).map_err(|e| {
                AliothError::BadRequest(format!(
                    "exchange_archive.restore_vault: 旧快照载荷解析失败: {e}"
                ))
            })?,
            None => {
                return Err(AliothError::BadRequest(format!(
                    "exchange_archive.restore_vault: vault {vault_id} 无合法快照（先执行 archive）"
                )))
            }
        },
    };
    let snapshot_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let conflicting_ids = archive_existing_ids(pool, &snapshot_ids).await?;
    let authorized_missing_ids: Vec<i64> = {
        let mut kind: Vec<i64> = snapshot_ids
            .iter()
            .copied()
            .filter(|id| !conflicting_ids.contains(id))
            .collect();
        kind.sort_unstable();
        kind.dedup();
        kind
    };
    Ok(RestoreTarget {
        rows,
        conflicting_ids,
        authorized_missing_ids,
    })
}

/// 还原严格授权（preflight 次步）：vault read、冲突行 read、缺失行 `ingest_records` collection
/// create、`restore_runs` collection create。缺失集为空时不要求 create（不虚增权限面）。
///
/// 授权覆盖的 create 目标集 = [`RestoreTarget::authorized_missing_ids`]；事务内重读若发现
/// 超出该集合的新缺失行，整个 run 以 `Conflict` 回滚（不创建未授权行）。
pub async fn authorize_restore_effects(
    pool: &PgPool,
    user_id: i64,
    vault_id: i64,
    target: &RestoreTarget,
    standalone: bool,
) -> Result<(), AliothError> {
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_ARCHIVE_VAULTS,
        vault_id,
        "read",
        standalone,
    )
    .await?;
    for conflict_id in &target.conflicting_ids {
        require_resource_access_with_mode(
            pool,
            user_id,
            RESOURCE_INGEST_RECORDS,
            *conflict_id,
            "read",
            standalone,
        )
        .await?;
    }
    if target.conflicting_ids.len() < target.rows.len() {
        require_resource_access_with_mode(
            pool,
            user_id,
            RESOURCE_INGEST_RECORDS,
            0,
            "create",
            standalone,
        )
        .await?;
    }
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_RESTORE_RUNS,
        0,
        "create",
        standalone,
    )
    .await
}

/// 归档快照入口。
///
/// 状态挂接（change `add-cta-run-status-statemachines`）：状态落在**主体**（vault）的主状态桥上
/// （`ALIOTH_ONTOLOGY_SPEC` §4.2，不新增实体列）；进入 `OP-RUNNING`、结束 `OP-SUCCEEDED`/`OP-FAILED`。
/// 字典未就绪或写失败 ⇒ 仅告警，不影响归档结果。
pub async fn archive_vault(
    pool: &PgPool,
    user_id: i64,
    vault_id: i64,
    standalone: bool,
) -> Result<ArchiveSummaryDto, AliothError> {
    let target = resolve_archive_target(pool, vault_id).await?;
    authorize_archive_effects(pool, user_id, vault_id, &target, standalone).await?;
    // 入口门禁：声明的状态机校验当前 → OP-RUNNING（未声明该迁移 ⇒ 400），并顺手置状态。
    crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        vault_id,
        EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        common::status::OPERATION_RUNNING,
        "start",
    )
    .await?;
    let outcome = archive_vault_inner(pool, user_id, vault_id, target).await;
    let terminal = if outcome.is_ok() {
        common::status::OPERATION_SUCCEEDED
    } else {
        common::status::OPERATION_FAILED
    };
    // 出口写径 best-effort（结果已定，写失败/未声明迁移只告警）。
    let _ = crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        vault_id,
        EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        terminal,
        if outcome.is_ok() { "finish" } else { "fail" },
    )
    .await;
    outcome
}

/// 归档快照主体：快照行（JSONB 事件日志）+ `restore_runs` OA + vault 容量事实在**同一事务**。
async fn archive_vault_inner(
    pool: &PgPool,
    user_id: i64,
    vault_id: i64,
    target: ArchiveTarget,
) -> Result<ArchiveSummaryDto, AliothError> {
    common::telemetry::trace_span!("exchange_archive::archive_vault", {
        let mut tx = pool.begin().await.map_err(AliothError::from)?;
        let timeline = snapshot_timeline(vault_id, &target.rows)?;
        let snapshot_id =
            archive_insert_snapshot_row(&mut tx, user_id, vault_id, &timeline).await?;
        register_oa_tx(
            &mut tx,
            user_id,
            RESOURCE_RESTORE_RUNS,
            snapshot_id,
            SNAPSHOT_KIND,
        )
        .await?;
        archive_update_vault_capacity(&mut tx, vault_id, target.rows.len() as i64, user_id).await?;
        tx.commit().await.map_err(AliothError::from)?;
        Ok(ArchiveSummaryDto {
            vault_id,
            rows_snapshotted: target.rows.len(),
            payload_bytes: target.payload_bytes,
        })
    })
}

/// 还原回放入口。
///
/// 状态挂接同 [`archive_vault`]：主体（vault）主状态桥夹装 `OP-RUNNING → OP-SUCCEEDED/OP-FAILED`。
pub async fn restore_vault(
    pool: &PgPool,
    user_id: i64,
    vault_id: i64,
    standalone: bool,
) -> Result<RestoreSummaryDto, AliothError> {
    let target = resolve_restore_target(pool, vault_id).await?;
    authorize_restore_effects(pool, user_id, vault_id, &target, standalone).await?;
    // 入口门禁同 [`archive_vault`]（restore 事件区分）。
    crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        vault_id,
        EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        common::status::OPERATION_RUNNING,
        "restore",
    )
    .await?;
    let outcome = restore_vault_authorized(pool, user_id, vault_id, target).await;
    let terminal = if outcome.is_ok() {
        common::status::OPERATION_SUCCEEDED
    } else {
        common::status::OPERATION_FAILED
    };
    let _ = crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        vault_id,
        EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        terminal,
        if outcome.is_ok() { "finish" } else { "fail" },
    )
    .await;
    outcome
}

/// 已 preflight + 已严格授权的执行面（公开组合边界；[`restore_vault`] 内部同源调用）。
///
/// 调用方 MUST 先用 [`resolve_restore_target`] 收敛目标、再用 [`authorize_restore_effects`]
/// 完成严格授权；本函数只执行「已知授权的写集」。它在**事务内重读**实际缺失集（design D4），
/// 实际缺失集 ⊄ [`RestoreTarget::authorized_missing_ids`] ⇒ `Conflict` 回滚——执行期间被并发
/// 删除的行 MUST NOT 借 `ON CONFLICT` 静默重建（不超出已授权写集）。
pub async fn restore_vault_authorized(
    pool: &PgPool,
    user_id: i64,
    vault_id: i64,
    target: RestoreTarget,
) -> Result<RestoreSummaryDto, AliothError> {
    common::telemetry::trace_span!("exchange_archive::restore_vault", {
        let mut tx = pool.begin().await.map_err(AliothError::from)?;
        let snapshot_ids: Vec<i64> = target.rows.iter().map(|r| r.id).collect();
        let existing_now = archive_existing_ids(&mut *tx, &snapshot_ids).await?;
        let missing_now: Vec<i64> = snapshot_ids
            .iter()
            .copied()
            .filter(|id| !existing_now.contains(id))
            .collect();
        let unauthorized: Vec<i64> = missing_now
            .iter()
            .copied()
            .filter(|id| !target.authorized_missing_ids.contains(id))
            .collect();
        if !unauthorized.is_empty() {
            // 事务未写入任何行；返回即回滚（Conflict = 409 口径）。
            return Err(AliothError::Conflict(format!(
                "exchange_archive.restore_vault: 事务内重读发现 preflight 未授权的缺失行 {unauthorized:?}\
                 （快照目标在执行期间变化，拒绝创建）"
            )));
        }
        let mut restored = 0;
        let mut skipped_existing = 0;
        for row in &target.rows {
            if archive_insert_source_row(&mut tx, row, user_id).await? {
                register_oa_tx(&mut tx, user_id, RESOURCE_INGEST_RECORDS, row.id, "restore")
                    .await?;
                restored += 1;
            } else {
                skipped_existing += 1;
            }
        }
        let timeline = serde_json::json!({
            "kind": RESTORE_SUMMARY_KIND,
            "vaultId": vault_id.to_string(),
            "restored": restored,
            "skippedExisting": skipped_existing,
        });
        let restore_run_id =
            archive_insert_restore_run(&mut tx, user_id, vault_id, &timeline).await?;
        register_oa_tx(
            &mut tx,
            user_id,
            RESOURCE_RESTORE_RUNS,
            restore_run_id,
            RESTORE_SUMMARY_KIND,
        )
        .await?;
        tx.commit().await.map_err(AliothError::from)?;
        Ok(RestoreSummaryDto {
            vault_id,
            restored,
            skipped_existing,
            restore_run_id,
        })
    })
}

/// 行级 OA 注册（事务内）：`None`（未返回 identifier）MUST 视为注册失败，不得静默计成功。
pub(crate) async fn register_oa_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: i64,
    resource_type: &str,
    resource_id: i64,
    identifier: &str,
) -> Result<i64, AliothError> {
    let spec = ResourceOaSpec {
        o_name: format!("{resource_type}-{resource_id}"),
        resource_type,
        resource_id,
        resource_identifier: Some(identifier),
        created_by: Some(user_id),
        policy_class_name: Some("default"),
    };
    ensure_resource_oa_tx(&mut *tx, &spec)
        .await?
        .ok_or_else(|| {
            AliothError::Internal(format!(
                "exchange_archive: {resource_type}:{resource_id} 行级 OA 注册未返回 identifier"
            ))
        })
}

/// 追加式保管事件资源类型（`zc_id_stus` 无关；CTA-MODEL-003 未物化时写径 fail-closed）。
pub const RESOURCE_CUSTODY_EVENTS: &str = "custody_events";

/// 证据包封存资源类型（`zc_id_audi-project`，`EP-` 码分区；Task 9）。
pub const RESOURCE_EVIDENCE_PACKAGES: &str = "evidence_packages";
