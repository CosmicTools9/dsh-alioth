//! exchange-source 领域层 — 发现探测执行（管线端点，写径 + 出向治理车道）
//!
//! 按 ConnectionEndpoint（`zc_id_prot-openapi_config`）`settings.base_url` 发起 GET 探测：
//! 经 `outbound-client`（`auth_type=none`、手工构造 config、`with_pool` 强制计量）——
//! 出向治理车道（EXTERNAL_INTEGRATION_SPEC §8），计量落 `isahl_auth.outbound_call_log`。
//! 连接/超时/非 2xx 均为合法观测结果（探测语义 = 记录可达性事实）；
//! 结果写回 DiscoveryRun `meta`（`zc_id_oper-observe_prj.meta`）。
//!
//! 执行顺序契约（change `fix-cta-architecture-deepening` design D4，MUST NOT 颠倒）：
//! 实际目标收敛（run/endpoint/`base_url`/`auth_type`）→ 严格模式授权
//! （[`require_resource_access_with_mode`]：run read+update、endpoint read）→
//! [`execute_discovery_run`] 内 `advance_operation_status`（唯一 guard 入口）→ 出向与业务写。
//! 授权拒绝、非法配置与缺失前置 MUST 早于首次状态/业务/outbound 副作用。

use common::permissions::require_resource_access_with_mode;
use common::AliothError;
use outbound_client::{OutboundClient, OutboundClientConfig};
use serde::Serialize;
use sqlx::PgPool;

use crate::repositories::{
    discovery_endpoint_settings, discovery_run_subject, discovery_update_run_meta,
};

/// NGAC 注册资源类型（复数形；= 单数 `ENTITY_NAME` + `s`，即 `crud` 通用写径派生名）。
/// `restore_runss`/`ingest_recordss` 类双 s 形禁用。
#[cfg_attr(not(test), allow(dead_code))] // 仅测试消费（父表只读 / 批次无写端点）
pub(crate) const RESOURCE_EXTERNAL_SYSTEMS: &str = "external_systems";
pub(crate) const RESOURCE_DISCOVERY_RUNS: &str = "discovery_runs";
pub(crate) const RESOURCE_CONNECTION_ENDPOINTS: &str = "connection_endpoints";

/// 探测结果 DTO（同时落 DiscoveryRun `meta`）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryResultDto {
    #[serde(with = "common::serde_zuid")]
    pub run_id: i64,
    pub ok: bool,
    pub status_code: Option<u16>,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
    pub endpoint_code: Option<String>,
    pub checked_at: String,
}

/// 出向探测配置提取（纯函数）：settings jsonb 的 `base_url`（缺 ⇒ None）。
pub fn extract_base_url(settings: &serde_json::Value) -> Option<String> {
    settings
        .get("base_url")?
        .as_str()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
}

/// 出向认证方案提取（纯函数）：`settings.auth_type`；缺键/空串 ⇒ `none`（既有行为）。
///
/// 发现探测只实现 `auth_type='none'`（无凭据空实现）；其余方案一旦声明即为**配置未就绪**，
/// 由 [`resolve_discovery_target`] 在状态与出向之前 fail-closed，MUST NOT 静默退化为未认证请求。
pub fn extract_auth_type(settings: &serde_json::Value) -> String {
    settings
        .get("auth_type")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(outbound_client::AUTH_TYPE_NONE)
        .to_string()
}

/// 出向错误文本的**有界脱敏**（design D2 敏感边界）：URL token 去 userinfo、去 query/fragment，
/// 整体截断到 [`PROBE_ERROR_MAX_CHARS`] 字符。
///
/// 原始 outbound 错误不得进入 DTO / 反馈 / AI context / 导出 / 报告；该函数是唯一出口变换，
/// 调用点 MUST NOT 直接 `e.to_string()` 落 DTO。
pub const PROBE_ERROR_MAX_CHARS: usize = 240;

/// 单个空白分隔 token 的 URL 脱敏（`scheme://user:pass@host/path?token=…` → `scheme://***@host/path`）。
fn redact_url_token(token: &str) -> String {
    let Some(scheme_end) = token.find("://") else {
        return token.to_string();
    };
    let (scheme, rest) = token.split_at(scheme_end + 3);
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let tail = &rest[authority_end..];
    // query / fragment 一律丢弃（凭据常在 `?token=` / `?sig=` 中）
    let tail = tail.split(['?', '#']).next().unwrap_or("");
    let host = match authority.rsplit_once('@') {
        Some((_, host)) => format!("***@{host}"),
        None => authority.to_string(),
    };
    format!("{scheme}{host}{tail}")
}

/// 出向错误 → 有界脱敏文本（保留前 [`PROBE_ERROR_MAX_CHARS`] 字符）。
pub fn sanitize_probe_error(raw: &str) -> String {
    let redacted = raw
        .split_whitespace()
        .map(redact_url_token)
        .collect::<Vec<_>>()
        .join(" ");
    if redacted.chars().count() <= PROBE_ERROR_MAX_CHARS {
        return redacted;
    }
    let mut bounded: String = redacted.chars().take(PROBE_ERROR_MAX_CHARS).collect();
    bounded.push('…');
    bounded
}

/// 命令 handler 的错误出口变换（design D2 敏感边界）。
///
/// 原始数据库/约束/序列化错误文本（可能回显行值）MUST NOT 进入 HTTP 反馈，
/// 一律降级为不含原文的定长说明；其余变体经 [`sanitize_probe_error`] 有界脱敏
/// （`base_url` 可能携带 userinfo/query 凭据）。掩蔽前 MUST 先落服务端日志。
pub fn bounded_command_error(err: AliothError) -> AliothError {
    match err {
        AliothError::Database(original) => {
            log::error!(
                "[exchange-source] 命令执行数据库错误（对外掩蔽，原始错误如下）：{original}"
            );
            AliothError::Database(
                "命令执行失败：数据库错误（原始错误按敏感边界不对外发布）".to_string(),
            )
        }
        AliothError::Serialization(original) => {
            log::error!(
                "[exchange-source] 命令执行序列化错误（对外掩蔽，原始错误如下）：{original}"
            );
            AliothError::Internal(
                "命令执行失败：序列化错误（原始错误按敏感边界不对外发布）".to_string(),
            )
        }
        AliothError::Internal(msg) => AliothError::Internal(sanitize_probe_error(&msg)),
        AliothError::BadRequest(msg) if msg.starts_with("约束违反") => {
            log::error!("[exchange-source] 命令执行约束违反（对外掩蔽，原始错误如下）：{msg}");
            AliothError::BadRequest(
                "请求与数据库约束冲突（原始错误按敏感边界不对外发布）".to_string(),
            )
        }
        other => other,
    }
}

/// 发现探测的实际目标（preflight 收敛结果；`_inner` 直接复用，禁止二次读取）。
#[derive(Debug, Clone)]
pub struct DiscoveryTarget {
    pub endpoint_id: i64,
    pub endpoint_code: Option<String>,
    pub base_url: String,
}

/// 扩展声明面的实体键（业务名 ∪ 物理表名）与所属应用（`Apps/{app}/extensions/*.yaml`）。
const EXT_ENTITY_KEYS: &[&str] = &["discovery_run", "zc_id_oper-observe_prj"];
const EXT_APP_CODE: &str = "cta-foundry";

/// 实际目标收敛（首个 preflight 步）：run → endpoint → `settings.base_url` → `auth_type`。
///
/// 返回的 [`DiscoveryTarget`] 即本次命令的**写集上限**（仅 run `meta` + 出向一次）；
/// 任何缺失/非法配置在此返回 4xx，早于状态、业务与网络副作用。
pub async fn resolve_discovery_target(
    pool: &PgPool,
    run_id: i64,
) -> Result<DiscoveryTarget, AliothError> {
    let Some(subject_id) = discovery_run_subject(pool, run_id).await? else {
        return Err(AliothError::NotFound(format!(
            "discovery_runs {run_id} not found"
        )));
    };
    let Some(endpoint_id) = subject_id else {
        return Err(AliothError::BadRequest(format!(
            "exchange_source.execute_discovery_run: run {run_id} 未声明 fk_subject（ConnectionEndpoint 关联）"
        )));
    };
    let Some((endpoint_code, settings)) = discovery_endpoint_settings(pool, endpoint_id).await?
    else {
        return Err(AliothError::BadRequest(format!(
            "exchange_source.execute_discovery_run: run {run_id} 的 fk_subject={endpoint_id} 无对应 ConnectionEndpoint"
        )));
    };
    let settings = settings.unwrap_or(serde_json::Value::Null);
    let base_url = extract_base_url(&settings).ok_or_else(|| {
        AliothError::BadRequest(
            "exchange_source.execute_discovery_run: ConnectionEndpoint settings.base_url 缺失"
                .to_string(),
        )
    })?;
    let auth_type = extract_auth_type(&settings);
    if auth_type != outbound_client::AUTH_TYPE_NONE {
        return Err(AliothError::BadRequest(format!(
            "exchange_source.execute_discovery_run: ConnectionEndpoint auth_type='{auth_type}' 未接入 provider/凭据——\
             发现探测仅实现 auth_type='none'，拒绝发送未认证请求"
        )));
    }
    Ok(DiscoveryTarget {
        endpoint_id,
        endpoint_code,
        base_url,
    })
}

/// 严格模式授权（第二个 preflight 步）：实际效果 = run read + endpoint read + run update。
///
/// `standalone = true`（PEP 无 PDP 客户端分支，标记来自 `RequestContext::ngac_standalone`）
/// 保持 no-PDP 放行；remote 形态下 schema 缺失、探针/求值错误一律 fail-closed。
/// 拒绝发生在[`execute_discovery_run`] 的任何状态/业务/出向副作用之前。
pub async fn authorize_discovery_effects(
    pool: &PgPool,
    user_id: i64,
    run_id: i64,
    target: &DiscoveryTarget,
    standalone: bool,
) -> Result<(), AliothError> {
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_DISCOVERY_RUNS,
        run_id,
        "read",
        standalone,
    )
    .await?;
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_CONNECTION_ENDPOINTS,
        target.endpoint_id,
        "read",
        standalone,
    )
    .await?;
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_DISCOVERY_RUNS,
        run_id,
        "update",
        standalone,
    )
    .await
}

/// 发现探测入口。
///
/// 顺序（design D4）：[`resolve_discovery_target`] → [`authorize_discovery_effects`] →
/// `advance_operation_status`（未声明该迁移 ⇒ 400，guard 只在本函数调用内）→
/// [`execute_discovery_run_inner`]（出向 + `meta` 写回）。
///
/// 状态挂接（change `add-cta-run-status-statemachines`）：进入置 `OP-RUNNING`、结束按结果置
/// `OP-SUCCEEDED`/`OP-FAILED`，写在**主状态桥**上（`ALIOTH_ONTOLOGY_SPEC` §4.2，不新增实体列）；
/// 字典未就绪或写失败 ⇒ 仅告警（best-effort），不影响探测结果。
pub async fn execute_discovery_run(
    pool: &PgPool,
    user_id: i64,
    run_id: i64,
    standalone: bool,
) -> Result<DiscoveryResultDto, AliothError> {
    let target = resolve_discovery_target(pool, run_id).await?;
    authorize_discovery_effects(pool, user_id, run_id, &target, standalone).await?;
    // 入口门禁：声明的状态机校验当前 → OP-RUNNING（未声明该迁移 ⇒ 400），并顺手置状态。
    crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        run_id,
        EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        common::status::OPERATION_RUNNING,
        "start",
    )
    .await?;
    let outcome = execute_discovery_run_inner(pool, user_id, run_id, target).await;
    let terminal = if outcome.is_ok() {
        common::status::OPERATION_SUCCEEDED
    } else {
        common::status::OPERATION_FAILED
    };
    // 出口写径 best-effort（结果已定，写失败/未声明迁移只告警）。
    let _ = crud::ext_hooks::advance_operation_status(
        pool,
        user_id,
        run_id,
        EXT_ENTITY_KEYS,
        EXT_APP_CODE,
        terminal,
        if outcome.is_ok() { "finish" } else { "fail" },
    )
    .await;
    outcome
}

/// 发现探测主体（不触碰状态；状态由 [`execute_discovery_run`] 前后夹装）。
///
/// `target` 来自 preflight 收敛——本函数 MUST NOT 重新解析 run/endpoint（写集不得超过
/// 已授权集合，design D4）。
async fn execute_discovery_run_inner(
    pool: &PgPool,
    user_id: i64,
    run_id: i64,
    target: DiscoveryTarget,
) -> Result<DiscoveryResultDto, AliothError> {
    common::telemetry::trace_span!("exchange_source::execute_discovery_run", {
        let DiscoveryTarget {
            endpoint_code,
            base_url,
            ..
        } = target;
        // 出向治理车道：auth_type=none（无凭据、无 provider 派发）+ 真实模式强制计量
        let config = OutboundClientConfig {
            provider_id: "cta-discovery".to_string(),
            auth_type: outbound_client::AUTH_TYPE_NONE.to_string(),
            base_url: base_url.clone(),
            config: serde_json::json!({}),
            secret: None,
            mock: false,
        };
        let client = OutboundClient::with_pool(config, Some(pool.clone())).map_err(|e| {
            AliothError::Internal(format!("exchange_source.execute_discovery_run: {e}"))
        })?;
        let started = std::time::Instant::now();
        let probe = client
            .send_raw(
                "GET",
                &base_url,
                &[],
                None,
                false,
                "exchange-source/discovery-probe",
            )
            .await;
        let latency_ms = started.elapsed().as_millis() as u64;

        let result = match probe {
            Ok(resp) => DiscoveryResultDto {
                run_id,
                ok: (200..400).contains(&resp.status),
                status_code: Some(resp.status),
                latency_ms: Some(latency_ms),
                error: None,
                endpoint_code: endpoint_code.clone(),
                checked_at: chrono::Utc::now().to_rfc3339(),
            },
            Err(e) => DiscoveryResultDto {
                run_id,
                ok: false,
                status_code: None,
                latency_ms: Some(latency_ms),
                // 原始出向错误 MUST NOT 出界：动作反馈与 meta 只落有界脱敏文本。
                error: Some(sanitize_probe_error(&e.to_string())),
                endpoint_code: endpoint_code.clone(),
                checked_at: chrono::Utc::now().to_rfc3339(),
            },
        };
        discovery_update_run_meta(
            pool,
            run_id,
            &serde_json::to_value(&result).map_err(|e| {
                AliothError::Internal(format!("exchange_source.execute_discovery_run: {e}"))
            })?,
            user_id,
        )
        .await?;
        Ok(result)
    })
}

// ── 导入白名单根（add-foundry-auto-file-import D1）────────────────────────────

/// 项目根路径白名单：只取 file ConnectionEndpoint 的 `settings.roots`（按项目配置），
/// 保序去重；空输入 ⇒ 空集。MUST NOT 读取进程级环境变量白名单。
pub fn resolve_import_roots(settings_roots: &[String]) -> Vec<std::path::PathBuf> {
    let mut out: Vec<std::path::PathBuf> = Vec::new();
    for root in settings_roots {
        let trimmed = root.trim();
        if !trimmed.is_empty() && !out.iter().any(|path| path.as_os_str() == trimmed) {
            out.push(std::path::PathBuf::from(trimmed));
        }
    }
    out
}

/// 最深已存在祖先 canonicalize（目标文件可不存在；symlink 在已存在段即被解析）。
fn canonicalize_best_effort(p: &std::path::Path) -> std::path::PathBuf {
    let mut cur = p.to_path_buf();
    let mut suffix: Vec<std::path::PathBuf> = Vec::new();
    loop {
        match cur.canonicalize() {
            Ok(c) => {
                let mut out = c;
                for s in suffix.iter().rev() {
                    out.push(s);
                }
                return out;
            }
            Err(_) => match (cur.parent(), cur.file_name()) {
                (Some(parent), Some(name)) => {
                    suffix.push(std::path::PathBuf::from(name));
                    cur = parent.to_path_buf();
                }
                _ => return p.to_path_buf(),
            },
        }
    }
}

/// 导入路径校验：绝对路径直判；相对路径逐根 join；canonicalize 后 MUST 落在白名单根内，
/// 否则 Forbidden（`../` 逃逸、symlink 逃逸、白名单外绝对路径同型拒绝）。
pub fn validate_import_path(
    allowed: &[std::path::PathBuf],
    requested: &str,
) -> Result<std::path::PathBuf, AliothError> {
    let req = std::path::Path::new(requested);
    // 根与请求同口径归一（macOS /var→/private/var、软链根），否则前缀比较必然错位。
    let allowed_canon: Vec<std::path::PathBuf> = allowed
        .iter()
        .map(|r| canonicalize_best_effort(r))
        .collect();
    let candidates: Vec<std::path::PathBuf> = if req.is_absolute() {
        vec![req.to_path_buf()]
    } else {
        allowed.iter().map(|r| r.join(req)).collect()
    };
    for cand in &candidates {
        let canon = canonicalize_best_effort(cand);
        if allowed_canon.iter().any(|r| canon.starts_with(r)) {
            return Ok(canon);
        }
    }
    Err(AliothError::Forbidden(format!(
        "导入路径越界（白名单外或逃逸）：{requested}"
    )))
}

// ── file-source 无状态检测（add-foundry-auto-file-import D2）──────────────────

/// 检测清单条目（camelCase 出参；只含清单面，不含样例行原文）。
#[derive(Debug, serde::Serialize)]
pub struct DetectedFileDto {
    #[serde(rename = "fileName")]
    pub file_name: String,
    #[serde(rename = "relPath")]
    pub rel_path: String,
    pub ext: String,
    #[serde(rename = "magicOk")]
    pub magic_ok: bool,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: i64,
    #[serde(rename = "mtimeUnix")]
    pub mtime_unix: i64,
    #[serde(rename = "sampleColumns")]
    pub sample_columns: Vec<String>,
    #[serde(rename = "sampleTruncated")]
    pub sample_truncated: bool,
    /// 逐文件显式提示（采样失败等可见降级；空 = 无提示）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// 递归检测深度上限（相对白名单根的目录层数；根 = 0）。
pub const MAX_DETECT_DEPTH: usize = 8;
/// 递归检测总量上限（与活规约的 200 cap 同源）。
pub const MAX_DETECT_ENTRIES: usize = 200;

/// 递归收集文件：深度上限、不跟随 symlink、按相对路径稳定排序、总量截断。
///
/// 目录深度达到上限仍继续下探 ⇒ 显式 `BadRequest`（不静默跳过）。
/// 符号链接（文件或目录）一律跳过；不解析到白名单根之外。
pub fn collect_detected_files(
    root: &std::path::Path,
    max_depth: usize,
    max_entries: usize,
) -> Result<Vec<std::path::PathBuf>, AliothError> {
    fn walk(
        root: &std::path::Path,
        dir: &std::path::Path,
        depth: usize,
        max_depth: usize,
        max_entries: usize,
        out: &mut Vec<std::path::PathBuf>,
    ) -> Result<(), AliothError> {
        let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
            .map_err(|e| AliothError::BadRequest(format!("目录读取失败：{e}")))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        entries.sort();
        for path in entries {
            if out.len() >= max_entries {
                return Ok(());
            }
            let meta = std::fs::symlink_metadata(&path).map_err(|e| {
                AliothError::BadRequest(format!("文件元数据读取失败（{}）：{e}", path.display()))
            })?;
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_file() {
                out.push(path);
            } else if file_type.is_dir() {
                if depth >= max_depth {
                    return Err(AliothError::BadRequest(format!(
                        "目录深度超过上限 {max_depth}：{}",
                        path.strip_prefix(root).unwrap_or(&path).display()
                    )));
                }
                walk(root, &path, depth + 1, max_depth, max_entries, out)?;
            }
        }
        Ok(())
    }

    let mut files = Vec::new();
    walk(root, root, 0, max_depth, max_entries, &mut files)?;
    files.sort_by_key(|p| p.strip_prefix(root).unwrap_or(p).to_path_buf());
    files.truncate(max_entries);
    Ok(files)
}

/// 无状态检测：白名单根校验（endpoint settings.roots ∪ env）后列目录/单文件，
/// 每个可识别文件抽样 ≤5 行取列名。**零写库**。
pub async fn detect_import_files(
    pool: &sqlx::PgPool,
    endpoint_id: i64,
    requested: &str,
    header_row: usize,
) -> Result<Vec<DetectedFileDto>, AliothError> {
    let settings: serde_json::Value = sqlx::query_scalar(
        r#"SELECT settings FROM isahl."zc_id_prot-openapi_config" WHERE id = $1"#,
    )
    .bind(endpoint_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| {
        AliothError::NotFound(format!("connection_endpoints {endpoint_id} not found"))
    })?;
    let settings_roots: Vec<String> = settings
        .get("roots")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let allowed = resolve_import_roots(&settings_roots);
    let validated = validate_import_path(&allowed, requested)?;

    // 相对根的展示路径（归一根前缀剥离）
    let rel = |p: &std::path::Path| -> String {
        allowed
            .iter()
            .map(|r| canonicalize_best_effort(r))
            .find_map(|r| {
                p.strip_prefix(&r)
                    .ok()
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| p.to_string_lossy().into_owned())
    };

    let files: Vec<std::path::PathBuf> = if validated.is_file() {
        vec![validated.clone()]
    } else {
        collect_detected_files(&validated, MAX_DETECT_DEPTH, MAX_DETECT_ENTRIES)?
    };

    let mut out = Vec::new();
    for path in files {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_string();
        let (size_bytes, mtime_unix) = match std::fs::metadata(&path) {
            Ok(m) => (
                m.len() as i64,
                m.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0),
            ),
            Err(_) => (0, 0),
        };
        let fmt = crate::file_sample::detect_sample_format(&path);
        let magic_ok = fmt.is_some();
        // 抽样预算：可识别格式且 ≤20MB 才抽样；失败降级为空列 + 显式 note（不阻断清单）
        let (sample_columns, sample_truncated, notes) =
            sample_columns_with_notes(&path, fmt.is_some(), size_bytes, header_row);
        out.push(DetectedFileDto {
            file_name: name.to_string(),
            rel_path: rel(&path),
            ext,
            magic_ok,
            size_bytes,
            mtime_unix,
            sample_columns,
            sample_truncated,
            notes,
        });
    }
    Ok(out)
}

/// 抽样 + 显式提示（纯函数，便于单测）：可识别格式且 ≤20MB 才抽样；
/// 采样失败 ⇒ 空列 + 「采样失败：{原因}（列信息不可用）」note（不阻断清单）。
fn sample_columns_with_notes(
    path: &std::path::Path,
    format_ok: bool,
    size_bytes: i64,
    header_row: usize,
) -> (Vec<String>, bool, Vec<String>) {
    if !(format_ok && size_bytes <= 20 * 1024 * 1024) {
        return (Vec::new(), false, Vec::new());
    }
    match crate::file_sample::sample_file(path, 5, header_row) {
        Ok(sample) => (sample.columns, sample.truncated, Vec::new()),
        Err(reason) => (
            Vec::new(),
            false,
            vec![format!("采样失败：{reason}（列信息不可用）")],
        ),
    }
}

#[cfg(test)]
mod import_root_tests {
    use super::*;
    use std::path::PathBuf;

    /// 采样失败显式 note：zip magic 伪装的损坏 xlsx ⇒ 空列 + 「采样失败」note。
    #[test]
    fn sampling_failure_produces_explicit_note() {
        let dir = std::env::temp_dir().join(format!(
            "alioth-detect-note-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("临时目录");
        let corrupt = dir.join("corrupt.xlsx");
        // zip magic（PK\x03\x04）+ 无效正文：detect 认格式、calamine 解析失败。
        std::fs::write(&corrupt, b"PK\x03\x04garbage-not-a-zip").expect("写入损坏样本");
        let fmt_ok = crate::file_sample::detect_sample_format(&corrupt).is_some();
        assert!(
            fmt_ok,
            "zip magic MUST 使格式判别通过（边界与 6270062805400 同型）"
        );
        let (columns, truncated, notes) = sample_columns_with_notes(&corrupt, fmt_ok, 32, 1);
        assert!(columns.is_empty() && !truncated, "失败 ⇒ 空列");
        assert_eq!(notes.len(), 1, "MUST 恰一条 note: {notes:?}");
        assert!(
            notes[0].starts_with("采样失败：") && notes[0].contains("列信息不可用"),
            "note 文案: {}",
            notes[0]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 可识别且可解析 ⇒ 无 note；不可识别格式 ⇒ 无 note（不属于采样失败）。
    #[test]
    fn sampling_success_and_unknown_format_carry_no_note() {
        let dir = std::env::temp_dir().join(format!(
            "alioth-detect-note2-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("临时目录");
        let csv = dir.join("ok.csv");
        std::fs::write(&csv, "a,b\n1,2\n").expect("写入样本");
        let (columns, _, notes) = sample_columns_with_notes(&csv, true, 16, 1);
        assert_eq!(columns, vec!["a", "b"]);
        assert!(notes.is_empty(), "成功 ⇒ 无 note");
        let (columns, _, notes) = sample_columns_with_notes(&csv, false, 16, 1);
        assert!(
            columns.is_empty() && notes.is_empty(),
            "不可识别格式不属于采样失败"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_import_roots_dedups_endpoint_settings() {
        let roots = resolve_import_roots(&[
            "/data/imports".to_string(),
            "/data/imports".to_string(),
            "/data/extra".to_string(),
        ]);
        assert_eq!(
            roots,
            vec![PathBuf::from("/data/imports"), PathBuf::from("/data/extra"),]
        );
    }

    #[test]
    fn resolve_import_roots_empty_inputs_yield_empty() {
        assert!(resolve_import_roots(&[]).is_empty());
    }

    #[test]
    fn validate_accepts_relative_path_under_root() {
        let tmp = tempfile::tempdir().unwrap();
        let allowed = vec![tmp.path().to_path_buf()];
        let p = validate_import_path(&allowed, "sub/dir/file.csv").unwrap();
        assert!(p.starts_with(canonicalize_best_effort(tmp.path())));
        assert!(p.ends_with("sub/dir/file.csv"));
    }

    #[test]
    fn validate_rejects_traversal_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let err =
            validate_import_path(&[tmp.path().to_path_buf()], "../../etc/passwd").unwrap_err();
        assert!(matches!(err, AliothError::Forbidden(_)));
    }

    #[test]
    fn validate_rejects_outside_absolute_path() {
        let tmp = tempfile::tempdir().unwrap();
        let err = validate_import_path(&[tmp.path().to_path_buf()], "/etc/passwd").unwrap_err();
        assert!(matches!(err, AliothError::Forbidden(_)));
    }

    #[test]
    fn validate_rejects_symlink_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("escape")).unwrap();
        let err = validate_import_path(&[tmp.path().to_path_buf()], "escape/file.csv").unwrap_err();
        assert!(matches!(err, AliothError::Forbidden(_)));
    }

    fn rel_paths(root: &std::path::Path, files: &[PathBuf]) -> Vec<String> {
        files
            .iter()
            .map(|p| {
                p.strip_prefix(root)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn collect_detected_files_recurses_and_sorts() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("a/c")).unwrap();
        std::fs::write(tmp.path().join("b.txt"), b"b").unwrap();
        std::fs::write(tmp.path().join("a/x.csv"), b"x").unwrap();
        std::fs::write(tmp.path().join("a/c/y.jsonl"), b"y").unwrap();

        let files = collect_detected_files(tmp.path(), MAX_DETECT_DEPTH, MAX_DETECT_ENTRIES)
            .expect("递归收集成功");
        assert_eq!(
            rel_paths(tmp.path(), &files),
            vec!["a/c/y.jsonl", "a/x.csv", "b.txt"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn collect_detected_files_skips_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("real.csv"), b"real").unwrap();
        std::fs::write(outside.path().join("secret.csv"), b"secret").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("real.csv"), tmp.path().join("link.csv"))
            .unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("linkdir")).unwrap();

        let files = collect_detected_files(tmp.path(), MAX_DETECT_DEPTH, MAX_DETECT_ENTRIES)
            .expect("递归收集成功");
        assert_eq!(rel_paths(tmp.path(), &files), vec!["real.csv"]);
    }

    #[test]
    fn collect_detected_files_rejects_depth_over_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let mut dir = tmp.path().to_path_buf();
        for i in 0..=MAX_DETECT_DEPTH {
            dir.push(format!("d{i}"));
        }
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("too-deep.csv"), b"x").unwrap();

        let err =
            collect_detected_files(tmp.path(), MAX_DETECT_DEPTH, MAX_DETECT_ENTRIES).unwrap_err();
        assert!(matches!(err, AliothError::BadRequest(_)), "{err:?}");
    }

    #[test]
    fn collect_detected_files_honours_entry_cap() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..5 {
            std::fs::write(tmp.path().join(format!("f{i}.csv")), b"x").unwrap();
        }
        let files = collect_detected_files(tmp.path(), MAX_DETECT_DEPTH, 3).expect("收集成功");
        assert_eq!(files.len(), 3);
        assert_eq!(
            rel_paths(tmp.path(), &files),
            vec!["f0.csv", "f1.csv", "f2.csv"]
        );
    }
}

// ── file 锚点 run（add-foundry-auto-file-import D2）──────────────────────────
// 指纹集锚点：meta 只存 {filePath, sha256, mtimeUnix, columns[], rowCount, adapterSchema}——
// 样例行原文 MUST NOT 入 isahl（敏感值不跨 DTO/AI 边界）；样例行仅出现在响应体。

pub const FILE_ADAPTER_SCHEMA: &str = "file-adapter/v1";

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileFingerprintDto {
    #[serde(rename = "filePath")]
    pub file_path: String,
    pub sha256: String,
    #[serde(rename = "mtimeUnix")]
    pub mtime_unix: i64,
    pub columns: Vec<String>,
    #[serde(rename = "rowCount")]
    pub row_count: u64,
    #[serde(rename = "adapterSchema")]
    pub adapter_schema: String,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnchorResponseDto {
    #[serde(rename = "runId")]
    #[serde(with = "common::serde_zuid")]
    pub run_id: i64,
    pub fingerprint: FileFingerprintDto,
    #[serde(rename = "sampleColumns")]
    pub sample_columns: Vec<String>,
    #[serde(rename = "sampleRows")]
    pub sample_rows: Vec<serde_json::Map<String, serde_json::Value>>,
}

/// 锚点：校验白名单 → 服务端抽样（≤5 行）→ sha256 → 建 file-discovery run（指纹集入 meta，
/// 创建者授权）。样例行仅入响应体。
pub async fn anchor_file_discovery_run(
    pool: &PgPool,
    user_id: i64,
    endpoint_id: i64,
    standalone: bool,
    requested: &str,
    header_row: usize,
) -> Result<AnchorResponseDto, AliothError> {
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_CONNECTION_ENDPOINTS,
        endpoint_id,
        "read",
        standalone,
    )
    .await?;
    let settings: serde_json::Value = sqlx::query_scalar(
        r#"SELECT settings FROM isahl."zc_id_prot-openapi_config" WHERE id = $1"#,
    )
    .bind(endpoint_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| {
        AliothError::NotFound(format!("connection_endpoints {endpoint_id} not found"))
    })?;
    let settings_roots: Vec<String> = settings
        .get("roots")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let allowed = resolve_import_roots(&settings_roots);
    let validated = validate_import_path(&allowed, requested)?;
    // 锚点只针对单个文件：目录路径 = 用户尚未在检测清单里点选文件（UI 上「选此文件」），
    // 提前给出可执行指引，不透传 OS 原始错误（`Is a directory (os error 21)`）。
    if validated.is_dir() {
        return Err(AliothError::BadRequest(
            "锚点需要具体文件：请先在上方检测清单中点击「选此文件」（目录不能建立锚点）"
                .to_string(),
        ));
    }

    let meta_info = std::fs::metadata(&validated).ok();
    let mtime_unix = meta_info
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    let mut file = std::fs::File::open(&validated)
        .map_err(|e| AliothError::BadRequest(format!("源文件打开失败：{e}")))?;
    // sha2 0.11 的 `Sha256` 不再实现 `std::io::Write`（0.10 的 std 面已移除）⇒ 显式读循环。
    use std::io::Read as _;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| AliothError::BadRequest(format!("源文件读取失败：{e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let sha256 = hex::encode(hasher.finalize());

    let sampled = crate::file_sample::sample_file(&validated, 5, header_row)?;
    let rel_path = allowed
        .iter()
        .map(|r| canonicalize_best_effort(r))
        .find_map(|r| {
            validated
                .strip_prefix(&r)
                .ok()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| validated.to_string_lossy().into_owned());

    let fingerprint = FileFingerprintDto {
        file_path: rel_path.clone(),
        sha256,
        mtime_unix,
        columns: sampled.columns.clone(),
        row_count: sampled.rows.len() as u64,
        adapter_schema: FILE_ADAPTER_SCHEMA.into(),
    };
    let meta = serde_json::json!({
        "scope": "file",
        "filePath": fingerprint.file_path,
        "sha256": fingerprint.sha256,
        "mtimeUnix": fingerprint.mtime_unix,
        "columns": fingerprint.columns,
        "rowCount": fingerprint.row_count,
        "adapterSchema": fingerprint.adapter_schema,
    });

    // dk_* 为 bigint 坐标 id：经 ontology_binding 解析（沿 execute_discovery_run 事务口径）
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve_conn(&mut tx, ("JB", "FRA", "↑_HF"))
            .await
            .map_err(AliothError::from)?;
    // `fk_subject` = 探测目标端点：`execute_discovery_run` 以该列解析端点
    // （见 `execute_discovery_run` 的 fk_subject 读取与源发现模块「执行探测」前置判定）；
    // 锚点若不写该列，批次在源发现模块会被判「关联端点缺失」而无法探测。
    let run_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-observe_prj"
               (code, notice, meta, fk_subject, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
           RETURNING id"#,
    )
    .bind(format!(
        "file-anchor-{}-{user_id}",
        chrono::Utc::now().timestamp_millis()
    ))
    .bind(format!("文件发现锚点 {rel_path}"))
    .bind(&meta)
    .bind(endpoint_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;

    // 创建者授权（ngac-creator-grant 单写模式）
    let _ = common::ngac_grants::ensure_resource_oa_tx(
        &mut tx,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("{RESOURCE_DISCOVERY_RUNS}-{run_id}"),
            resource_type: RESOURCE_DISCOVERY_RUNS,
            resource_id: run_id,
            resource_identifier: Some(rel_path.as_str()),
            // run 行已带 created_by_id 归因；OA 表对 auth_users 有 FK，测试假用户 ⇒ NULL
            created_by: None,
            policy_class_name: None,
        },
    )
    .await?;
    tx.commit().await.map_err(AliothError::from)?;

    Ok(AnchorResponseDto {
        run_id,
        fingerprint,
        sample_columns: sampled.columns,
        sample_rows: sampled.rows,
    })
}

pub mod source_artifact;
