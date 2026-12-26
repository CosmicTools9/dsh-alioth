use actix_web::{web, HttpMessage, HttpRequest, HttpResponse, Result};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// App 可见性判定（add-app-visibility-ngac-isolation D2/D3）：
/// PDP `resource_type='app'` visible ids ∩ OA identifier 映射。
/// - SSO_SERVICE_URL 未配置（standalone 无 PDP 面）→ `Ok(None)`（不过滤，部署形态边界）
/// - `visible_ids: None`（admin/全局 bootstrap 豁免，NGAC_SPEC §6.2）→ `Ok(None)`（不过滤）
/// - `visible_ids: Some(ids)` → `Ok(Some(set))`（含空集 = 用户确实零授权，**成功**结果）
/// - PDP 调用失败 / 缺请求上下文 / OA 映射查询失败 → `Err(reason)`
///
/// 故障 MUST 以 `Err` 表达，由调用方映射为 5xx——MUST NOT 折成「成功空集」：后者在客户端
/// 等价于「授权集变空」，会绕过路由集保留语义（capability `gateway-route-set-identity`）。
async fn visible_app_codes(
    req: &HttpRequest,
    pool: &web::Data<sqlx::PgPool>,
) -> Result<Option<HashSet<String>>, String> {
    let sso_url = std::env::var("SSO_SERVICE_URL").unwrap_or_default();
    if sso_url.is_empty() {
        return Ok(None);
    }
    let Some(uid) = req
        .extensions()
        .get::<common::context::RequestContext>()
        .map(|c| c.user_id)
    else {
        // JWT scope 内必有；缺失是内部装配缺陷，不是「零授权」——按故障上报
        return Err("请求上下文缺 user_id（PDP 委托凭证不可用）".to_string());
    };
    // 令牌提取统一委托 `common::csrf::resolve_credential`：支持 scoped cookie
    //（`x-auth-cookie-scope`，同 host 跨 ns/端口隔离）→ Bearer → 环境 cookie。
    let token = common::csrf::extract_token(req).unwrap_or_default();
    let client = ngac_contract::HttpNgacClient::new(sso_url.trim_end_matches('/').to_string());
    let resp = client
        .list(
            &ngac_contract::PdpListRequest {
                user_id: uid,
                resource_type: "app".to_string(),
                action: "read".to_string(),
            },
            &token,
        )
        .await;
    let ids = match resp {
        Ok(r) => match r.visible_ids {
            None => return Ok(None), // admin/bootstrap 豁免：不过滤
            Some(ids) => ids,
        },
        Err(e) => return Err(format!("PDP 可见性查询失败: {e}")),
    };
    if ids.is_empty() {
        // 显式零授权：合法成功结果（不是故障）
        return Ok(Some(HashSet::new()));
    }
    let rows: Vec<(String,)> = sqlx::query_as(
        r#"SELECT resource_identifier FROM isahl_auth.ngac_object_attribute
           WHERE resource_type = 'app' AND deleted_at IS NULL AND fk_resource = ANY($1)"#,
    )
    .bind(&ids)
    .fetch_all(pool.get_ref())
    .await
    .map_err(|e| format!("App OA 映射查询失败: {e}"))?;
    Ok(Some(rows.into_iter().map(|(c,)| c).collect()))
}

/// 取 App 可见性；PDP 故障 ⇒ `Err(reason)`（小错误类型，避免 `Result` 尾大；调用方映射 503）。
async fn require_visibility(
    req: &HttpRequest,
    pool: &web::Data<sqlx::PgPool>,
) -> Result<Option<HashSet<String>>, String> {
    visible_app_codes(req, pool).await.map_err(|reason| {
        common::telemetry::warn!("App 可见性不可用（fail-closed 5xx）: {reason}");
        reason
    })
}

/// 可见性故障响应：503（MUST NOT 以 200 + 空清单表达故障）。
fn visibility_unavailable_response() -> HttpResponse {
    HttpResponse::ServiceUnavailable().json(serde_json::json!({
        "error": "APP_VISIBILITY_UNAVAILABLE",
    }))
}

/// 按 namespace 分组的路由响应
#[derive(Serialize)]
pub struct ActiveRoutesResponse {
    pub namespaces: Vec<NamespaceRoutes>,
}

#[derive(Serialize)]
pub struct NamespaceRoutes {
    pub namespace: String,
    pub modules: Vec<ModuleEntry>,
}

#[derive(Serialize)]
pub struct ModuleEntry {
    pub module_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// locale → 显示名（module.json `names`；缺省不下发）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub names: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_capabilities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_blocks: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_declarations: Option<serde_json::Value>,
}

/// GET /api/apps/overrides 的响应条目
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCapabilityOverride {
    pub app_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_capabilities: Option<HashMap<String, bool>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AppInstance {
    pub namespace: String,
    pub modules: Vec<String>,
    pub app_code: String,
    pub app_capability_overrides: Option<HashMap<String, bool>>,
    /// 应用展示名称（app.json `name`）
    pub name: Option<String>,
    /// 应用目标描述（app.json `description`，前端 HomePage 卡片消费）
    pub description: Option<String>,
    /// 状态（app.json `status`，如 developing）
    pub status: Option<String>,
    /// 版本（app.json `version`）
    pub version: Option<String>,
    /// 部署模式（app.json `deploymentMode`：single_process/multi_process/remote；null=单进程）
    pub deployment_mode: Option<String>,
    /// 外部入口 URL（app.json `endpointUrl`，multi_process/remote 模式使用）
    pub endpoint_url: Option<String>,
    /// 应用品牌（app.json `brand`：`primary` / `logo`）——原样透传，语义由前端解释；
    /// ns 级 VI 声明面见 `Pre-Proc/{ns}/branding/brand.json`（本字段是 app 级 VI）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brand: Option<serde_json::Value>,
    /// App 级 UI 默认（app.json `config.ui`，仅对象）——原样透传，语义由前端解释
    /// （`workspace-dock :: app-dock-default-declaration`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui: Option<serde_json::Value>,
}

/// GET /api/apps 响应条目（与前端 AppInfo 契约对齐）
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfoResponse {
    pub code: String,
    pub name: Option<String>,
    pub namespace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployment_mode: Option<String>,
    pub modules: Vec<String>,
    pub config: AppInfoConfig,
    /// 应用品牌（app.json `brand`，前端 app 卡片/应用视图消费）；缺省不下发
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brand: Option<serde_json::Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfoConfig {
    pub modules: Vec<String>,
    /// App 级 UI 默认（app.json `config.ui`）；缺省不下发键（前端按未声明处理）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui: Option<serde_json::Value>,
}

/// 模块显示名数据（`module.json` 的 `name` + `names`；`/api/apps/routes` 聚合面）
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ModuleManifestMeta {
    pub name: Option<String>,
    pub names: Option<BTreeMap<String, String>>,
}

/// 解析 `module.json` 展示名字段（`name` 正典 + `names` locale 映射；非字符串/空串丢弃）。
pub(crate) fn parse_module_manifest_meta(v: &serde_json::Value) -> ModuleManifestMeta {
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let names = v.get("names").and_then(|n| n.as_object()).and_then(|obj| {
        let mut map = BTreeMap::new();
        for (locale, value) in obj {
            if let Some(s) = value.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    map.insert(locale.clone(), trimmed.to_string());
                }
            }
        }
        (!map.is_empty()).then_some(map)
    });
    ModuleManifestMeta { name, names }
}

/// 解析发布面 `{DEPLOY_PATH}/module-names.json`：
/// `{"modules": { "<id>": { "name": "...", "names": { "zh-CN": "...", ... } } }}`。
pub(crate) fn parse_module_names_projection(content: &str) -> HashMap<String, ModuleManifestMeta> {
    let mut out = HashMap::new();
    let Ok(root) = serde_json::from_str::<serde_json::Value>(content) else {
        common::telemetry::warn!("module-names.json 解析失败");
        return out;
    };
    let Some(modules) = root.get("modules").and_then(|m| m.as_object()) else {
        return out;
    };
    for (id, value) in modules {
        let meta = parse_module_manifest_meta(value);
        if meta.name.is_some() || meta.names.is_some() {
            out.insert(id.clone(), meta);
        }
    }
    out
}

/// 读取 `{DEPLOY_PATH}/module-names.json` 投影（发布包无 Pre-Proc `Sources/` 树，故随包落声明投影）。
fn read_module_names_projection(deploy_path: &str) -> HashMap<String, ModuleManifestMeta> {
    let path = Path::new(deploy_path).join("module-names.json");
    match std::fs::read_to_string(&path) {
        Ok(content) => parse_module_names_projection(&content),
        Err(_) => HashMap::new(),
    }
}

/// 查找 Pre-Proc/ 目录（支持 `PREPROC_APPS_PATH` / `DEPLOY_PATH` 邻接 / CWD 自动探测）
fn resolve_pre_proc_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("PREPROC_APPS_PATH") {
        let path = PathBuf::from(&p);
        if path.is_dir() {
            return Some(path);
        }
    }

    // DEPLOY_PATH 可能是 `<root>/Deploy/{ns}`（dev）或同层发布根（release）——逐级探 Pre-Proc。
    if let Ok(p) = std::env::var("DEPLOY_PATH") {
        let base = Path::new(&p);
        for cand in [
            base.join("Pre-Proc"),
            base.join("../Pre-Proc"),
            base.join("../../Pre-Proc"),
        ] {
            if cand.is_dir() {
                return Some(cand);
            }
        }
    }

    let cwd = std::env::current_dir().ok()?;
    let candidates = [
        cwd.join("Pre-Proc"),       // from project root
        cwd.join("../Pre-Proc"),    // from Gateway/
        cwd.join("../../Pre-Proc"), // from Gateway/backend/
    ];
    candidates.into_iter().find(|p| p.is_dir())
}

/// 从单个 app JSON 对象解析 AppInstance
/// fallback_ns: 开发模式扫描时传入路径推导的 namespace（字段缺失时兜底，不一致时 warn）；
/// None = 聚合模式（apps.json 无路径上下文），字段缺失保持丢弃。
fn parse_single_app(value: &serde_json::Value, fallback_ns: Option<&str>) -> Option<AppInstance> {
    let namespace = match value["namespace"].as_str() {
        Some(field_ns) => {
            if let Some(path_ns) = fallback_ns {
                if field_ns != path_ns {
                    common::telemetry::warn!(
                        "app.json namespace '{}' 与路径 '{}' 不一致（漂移由检查脚本阻断）",
                        field_ns,
                        path_ns
                    );
                }
            }
            field_ns.to_string()
        }
        None => {
            let path_ns = fallback_ns?;
            common::telemetry::warn!("app.json 缺 namespace，按路径 '{}' 兜底", path_ns);
            path_ns.to_string()
        }
    };
    let mut modules = Vec::new();
    if let Some(config) = value["config"].as_object() {
        if let Some(mods) = config["modules"].as_array() {
            for m in mods {
                if let Some(name) = m.as_str() {
                    modules.push(name.to_string());
                }
            }
        }
    }
    let app_code = value["code"]
        .as_str()
        .map(|s| s.to_string())
        .or_else(|| {
            // 历史兼容：旧产物使用 appCode（schema 已废弃该字段）
            if let Some(old) = value["appCode"].as_str() {
                common::telemetry::warn!("app.json 使用废弃字段 appCode='{}'，应迁移为 code", old);
                Some(old.to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| namespace.clone());
    let app_capability_overrides = value
        .get("appCapabilityOverrides")
        .and_then(|v| serde_json::from_value::<HashMap<String, bool>>(v.clone()).ok());
    let name = value["name"].as_str().map(|s| s.to_string());
    let description = value["description"].as_str().map(|s| s.to_string());
    let status = value["status"].as_str().map(|s| s.to_string());
    let version = value["version"].as_str().map(|s| s.to_string());
    let deployment_mode = value["deploymentMode"].as_str().map(|s| s.to_string());
    let endpoint_url = value["endpointUrl"].as_str().map(|s| s.to_string());
    // app 级 VI（app.json `brand`）：非对象值（如字符串/null）按缺失处理，避免下游拿到非契约形状
    let brand = value.get("brand").filter(|v| v.is_object()).cloned();
    // App 级 UI 默认（app.json `config.ui`）：同 brand 口径——非对象值按缺失处理
    let ui = value["config"].get("ui").filter(|v| v.is_object()).cloned();
    Some(AppInstance {
        namespace,
        modules,
        app_code,
        app_capability_overrides,
        name,
        description,
        status,
        version,
        deployment_mode,
        endpoint_url,
        brand,
        ui,
    })
}

/// 解析聚合格式 `{ "appInstances": [...] }` 的 {DEPLOY_PATH}/apps.json（生产模式）
fn parse_apps_json(content: &str) -> Vec<AppInstance> {
    match serde_json::from_str::<serde_json::Value>(content) {
        Ok(root) => {
            let mut instances = Vec::new();
            if let Some(arr) = root["appInstances"].as_array() {
                for app in arr {
                    if let Some(instance) = parse_single_app(app, None) {
                        instances.push(instance);
                    }
                }
            }
            instances
        }
        Err(e) => {
            common::telemetry::warn!("Failed to parse apps.json: {}", e);
            vec![]
        }
    }
}

/// 从 Pre-Proc/ 目录树读取所有 app 实例
/// 从 Pre-Proc/ 目录树读取所有 app 实例
///
/// 两种模式：
/// - DEPLOY_PATH 环境变量（生产）：读取 {DEPLOY_PATH}/apps.json 聚合文件
/// - 其他（开发）：扫描 Pre-Proc/{namespace}/Apps/*/app.json 目录树自动发现
///   从 `{deploy_path}/Apps/*/app.json` 扫描聚合 App 实例（生产模式自愈源）。
///   语义对齐 dev 模式扫描：有 app.json 即为有效应用；namespace 字段缺失按 None 丢弃
///   （apps.json 聚合无路径上下文，与 parse_apps_json 契约一致）。
fn aggregate_apps_from_dir(deploy_path: &str) -> Vec<AppInstance> {
    let apps_dir = std::path::Path::new(deploy_path).join("Apps");
    let mut instances = Vec::new();
    let Ok(entries) = std::fs::read_dir(&apps_dir) else {
        return instances;
    };
    for entry in entries.flatten() {
        // 跳过特殊目录（对齐 preproc/discovery.rs 语义 + shell glob 行为）：
        // 隐藏备份（.xxx.bak）与下划线目录不参与聚合——start.sh/release 脚本
        // 的 compgen 同样不会匹配，避免自愈与 release 产物 app 集合不一致。
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name.starts_with('_') {
            continue;
        }
        let app_json = entry.path().join("app.json");
        if !app_json.exists() {
            continue;
        }
        if let Ok(content) = std::fs::read_to_string(&app_json) {
            if let Ok(root) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(app) = parse_single_app(&root, None) {
                    instances.push(app);
                }
            }
        }
    }
    instances
}

/// 扫描 `{deploy_path}/Apps/*/app.json` 返回**原始 JSON 内容**（apps.json 写回专用）。
///
/// 写回必须保持原始 app.json 结构（`config.modules` 等 parse_single_app 契约字段），
/// 与 release-to-namespace.sh / build-ns.sh / start.sh 的 `jq -n '{appInstances: [inputs]}'`
/// 输出同构。禁止用 AppInstance 序列化（顶层扁平 `modules`/`appCode`）写回——扁平格式
/// 与 parse_single_app 读取契约不匹配，自愈写回后下次启动模块列表丢失
/// （2026-08-22 验证环境事故实证，openspec fix-apps-json-self-heal-roundtrip）。
fn aggregate_raw_apps_from_dir(deploy_path: &str) -> Vec<serde_json::Value> {
    let apps_dir = std::path::Path::new(deploy_path).join("Apps");
    let mut raw = Vec::new();
    let Ok(entries) = std::fs::read_dir(&apps_dir) else {
        return raw;
    };
    for entry in entries.flatten() {
        // 跳过特殊目录（.xxx.bak 等），与 aggregate_apps_from_dir / shell glob 一致
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name.starts_with('_') {
            continue;
        }
        let app_json = entry.path().join("app.json");
        if !app_json.exists() {
            continue;
        }
        if let Ok(content) = std::fs::read_to_string(&app_json) {
            if let Ok(root) = serde_json::from_str::<serde_json::Value>(&content) {
                raw.push(root);
            }
        }
    }
    raw
}

/// `/api/apps` 的 `services` 条目：本 ns 服务声明投影（数据源 = `service.json`）。
///
/// 用途（change fix-admin-approval-service-route-resolution）：前端解析**服务路由前缀**，
/// 取代页面内硬编码 `/api/service/approval`——AVIC 的审批服务 id 是 `commitment`。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ServiceInfo {
    /// 服务 id（= 路由前缀段 `/api/service/{id}`）
    pub id: String,
    /// 逻辑能力族（`service.json` 的 `family`；缺省 null——不推断）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend_crate: Option<String>,
}

/// 解析 `service.json` 文本 → `ServiceInfo`（无 `id` = 非法声明，跳过）。
pub(crate) fn parse_service_decl(content: &str) -> Option<ServiceInfo> {
    let v: serde_json::Value = serde_json::from_str(content).ok()?;
    let id = v.get("id").and_then(|x| x.as_str())?.to_string();
    Some(ServiceInfo {
        id,
        family: v
            .get("family")
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .filter(|s| !s.is_empty()),
        name: v.get("name").and_then(|x| x.as_str()).map(str::to_string),
        backend_crate: v
            .get("backendCrate")
            .and_then(|x| x.as_str())
            .map(str::to_string),
    })
}

/// 读取本 ns 的服务声明清单。
///
/// - release（`DEPLOY_PATH`）：读 `{DEPLOY_PATH}/services.json`（打包期由
///   `scripts/gen-ns-services-json.ts` 生成；缺省 → 空清单，前端按降级处理）；
/// - dev：`NAMESPACE` 设定时扫描 `Pre-Proc/{ns}/Sources/Apps/Services/*/service.json`
///   （Apps 位唯一；扁平位已按 D-049 退役，2026-10-11）；
/// - `NAMESPACE` 未设 / 目录缺失 → 空清单（不推断、不猜测）。
pub(crate) fn read_ns_services() -> Vec<ServiceInfo> {
    if let Ok(deploy_path) = std::env::var("DEPLOY_PATH") {
        let path = std::path::Path::new(&deploy_path).join("services.json");
        let Ok(content) = std::fs::read_to_string(&path) else {
            return vec![];
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) else {
            common::telemetry::warn!("services.json 解析失败（{}）", path.display());
            return vec![];
        };
        let arr = v
            .get("services")
            .and_then(|s| s.as_array())
            .cloned()
            .or_else(|| v.as_array().cloned())
            .unwrap_or_default();
        return arr
            .iter()
            .filter_map(|item| parse_service_decl(&item.to_string()))
            .collect();
    }

    let namespace = std::env::var("NAMESPACE").unwrap_or_default();
    if namespace.is_empty() {
        return vec![];
    }
    let Some(pre_proc_dir) = resolve_pre_proc_dir() else {
        return vec![];
    };
    scan_ns_services(&pre_proc_dir.join(&namespace))
}

/// 扫描单个 ns 根目录下的服务声明（`Sources/Apps/Services` 唯一位；扁平位已按 D-049 退役）。
///
/// 同 `id` 去重（先后序即优先级，与 `instantiate-ns-host.ts` 一致）；输出按 `id` 升序（确定性）。
pub(crate) fn scan_ns_services(ns_root: &std::path::Path) -> Vec<ServiceInfo> {
    let services_dir = ns_root.join("Sources").join("Apps").join("Services");
    let Ok(entries) = std::fs::read_dir(&services_dir) else {
        return vec![];
    };
    let mut out: Vec<ServiceInfo> = Vec::new();
    for entry in entries.flatten() {
        let decl = entry.path().join("service.json");
        let Ok(content) = std::fs::read_to_string(&decl) else {
            continue;
        };
        if let Some(info) = parse_service_decl(&content) {
            if !out.iter().any(|s| s.id == info.id) {
                out.push(info);
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// 读取应用发现数据（`Pre-Proc` 目录树 / `apps.json` 文件系统扫描）。
///
/// 在阻塞线程池执行——扫描 + 逐 app.json 读取属同步 IO，直接在 actix worker 上跑会
/// 占住事件循环线程（每页加载一次 `/api/apps` + `/api/apps/routes`）。
async fn read_apps_data_offloaded() -> Result<Vec<AppInstance>> {
    web::block(read_apps_data).await.map_err(|e| {
        actix_web::error::ErrorInternalServerError(format!(
            "app discovery blocking task failed: {e}"
        ))
    })
}

pub(crate) fn read_apps_data() -> Vec<AppInstance> {
    // Phase 1: DEPLOY_PATH 模式（production/release）—— 从聚合文件读取
    if let Ok(deploy_path) = std::env::var("DEPLOY_PATH") {
        let path = std::path::Path::new(&deploy_path).join("apps.json");
        match std::fs::read_to_string(&path) {
            Ok(content) => return parse_apps_json(&content),
            Err(read_err) => {
                // 自愈（add-gateway-apps-json-self-heal，对齐 ensure_gateway_seed_self_check 哲学）：
                // apps.json 缺失/不可读 → 从 {DEPLOY_PATH}/Apps/*/app.json 扫描聚合，
                // 写回 apps.json（幂等持久化）后返回——/api/apps 与 /api/apps/routes 即刻修复，
                // 不依赖人工（2026-08-20 验证环境 rsync --delete 误删 apps.json 事故）。
                common::telemetry::warn!(
                    "read_apps_data: apps.json 不可读（{read_err}），尝试从 Apps/ 目录自愈聚合"
                );
                let instances = aggregate_apps_from_dir(&deploy_path);
                if instances.is_empty() {
                    common::telemetry::warn!(
                        "apps.json 自愈失败：{}/Apps 无有效 app.json",
                        deploy_path
                    );
                    return instances;
                }
                // 写回 MUST 为原始 app.json 嵌入（与 release 脚本 jq 同构）——
                // AppInstance 序列化（扁平 modules）与 parse_single_app 的
                // config.modules 契约不匹配，会破坏 round-trip（2026-08-22 事故）。
                let agg = serde_json::json!({ "appInstances": aggregate_raw_apps_from_dir(&deploy_path) });
                match std::fs::write(
                    &path,
                    serde_json::to_string_pretty(&agg).unwrap_or_default(),
                ) {
                    Ok(()) => common::telemetry::info!(
                        "apps.json 自愈成功：从 Apps/ 聚合 {} 个 App，已写回 {}",
                        instances.len(),
                        path.display()
                    ),
                    Err(e) => common::telemetry::warn!(
                        "apps.json 自愈聚合成功但写回失败（不影响本次返回）: {}",
                        e
                    ),
                }
                return instances;
            }
        }
    }

    // Phase 2: Dev 模式 —— 扫描 Pre-Proc/{namespace}/Apps/*/app.json
    let pre_proc_dir = match resolve_pre_proc_dir() {
        Some(d) => d,
        None => {
            common::telemetry::warn!("Pre-Proc/ directory not found");
            return vec![];
        }
    };
    common::telemetry::info!(
        "read_apps_data scanning pre_proc_dir: {}",
        pre_proc_dir.display()
    );

    let mut instances = Vec::new();
    let namespace = std::env::var("NAMESPACE").unwrap_or_default();

    // 当 NAMESPACE 设置时，只扫描该 namespace 目录；
    // 未设置时扫描全部 namespace（向后兼容）
    let ns_dirs: Vec<std::path::PathBuf> = if !namespace.is_empty() {
        let ns_dir = pre_proc_dir.join(&namespace);
        if ns_dir.is_dir() {
            vec![ns_dir]
        } else {
            vec![]
        }
    } else if let Ok(entries) = std::fs::read_dir(&pre_proc_dir) {
        entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect()
    } else {
        vec![]
    };

    for ns_dir in ns_dirs {
        let apps_dir = ns_dir.join("Apps");
        if !apps_dir.is_dir() {
            continue;
        }
        if let Ok(app_entries) = std::fs::read_dir(&apps_dir) {
            for app_entry in app_entries.flatten() {
                // 跳过特殊目录（对齐 aggregate_apps_from_dir / preproc/discovery.rs 语义）：
                // 隐藏备份（.xxx.bak）与下划线目录不参与注册——否则备份的旧版 app.json
                // 会被当成合法应用，/api/apps 出现重复应用且模块列表错乱。
                let dir_name = app_entry.file_name();
                let dir_name = dir_name.to_string_lossy();
                if dir_name.starts_with('.') || dir_name.starts_with('_') {
                    continue;
                }
                let app_json = app_entry.path().join("app.json");
                if !app_json.exists() {
                    continue;
                }

                if let Ok(content) = std::fs::read_to_string(&app_json) {
                    if let Ok(root) = serde_json::from_str::<serde_json::Value>(&content) {
                        // 路径权威兜底：ns 来自目录名（字段缺失不再丢弃 app，不一致 warn）
                        let ns_from_path = ns_dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .to_string();
                        if let Some(app) = parse_single_app(&root, Some(&ns_from_path)) {
                            instances.push(app);
                        }
                    }
                }
            }
        }
    }

    if instances.is_empty() {
        if !namespace.is_empty() {
            common::telemetry::warn!("No apps found in Pre-Proc/{}/Apps/", namespace);
        } else {
            common::telemetry::warn!("No apps found in Pre-Proc directory scan");
        }
    }

    instances
}

/// GET /api/apps/routes
///
/// 返回按 namespace 分组活跃模块：
/// ```json
/// { "namespaces": [{ "namespace": "AVIC-CAASEC", "modules": [{ "module_id": "system-dev" }] }] }
/// ```
pub async fn get_active_routes(
    req: HttpRequest,
    pool: web::Data<sqlx::PgPool>,
) -> Result<HttpResponse> {
    let visible = match require_visibility(&req, &pool).await {
        Ok(visible) => visible,
        Err(_) => return Ok(visibility_unavailable_response()),
    };
    let apps: Vec<_> = read_apps_data_offloaded()
        .await?
        .into_iter()
        .filter(|a| visible.as_ref().is_none_or(|v| v.contains(&a.app_code)))
        .collect();

    // 按 namespace 分组去重
    let mut namespace_map: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for app in &apps {
        let entry = namespace_map.entry(app.namespace.clone()).or_default();
        for m in &app.modules {
            if !entry.contains(m) {
                entry.push(m.clone());
            }
        }
    }

    // 若设置了 NAMESPACE 则按 namespace 过滤；未设置时返回所有 namespace
    if let Ok(gateway_ns) = std::env::var("NAMESPACE") {
        if !gateway_ns.is_empty() {
            namespace_map.retain(|k, _| k == &gateway_ns);
        }
    }

    let preproc_dir = resolve_pre_proc_dir();
    let deployed_modules = std::env::var("DEPLOY_PATH")
        .ok()
        .map(|p| read_module_names_projection(&p))
        .unwrap_or_default();

    let namespaces: Vec<NamespaceRoutes> = namespace_map
        .into_iter()
        .map(|(namespace, mut modules)| {
            modules.sort();
            NamespaceRoutes {
                namespace: namespace.clone(),
                modules: modules
                    .into_iter()
                    .map(|id| {
                        let ns = namespace.clone();
                        // 读取 module.json 提取 name/names 和 workspace 能力声明
                        let mut meta = ModuleManifestMeta::default();
                        let mut workspace_capabilities = None;
                        let mut workspace_blocks = None;
                        let mut workspace_declarations = None;

                        if let Some(base) = preproc_dir.as_ref() {
                            // Sources 全量镜像：Sources/Apps（Gateway 侧唯一位;扁平位已按 D-049 退役）。
                            let ns_root = base.join(&ns);
                            let sources = ns_root.join("Sources").join("Apps");
                            let path = sources.join("Modules").join(&id).join("module.json");
                            if let Ok(content) = std::fs::read_to_string(path) {
                                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) {
                                    meta = parse_module_manifest_meta(&v);
                                    workspace_capabilities = v
                                        .get("workspaceCapabilities")
                                        .and_then(|c| serde_json::from_value(c.clone()).ok());
                                    workspace_blocks = v.get("workspaceBlocks").cloned();
                                    workspace_declarations =
                                        v.get("workspaceDeclarations").cloned();
                                }
                            }
                        }
                        // 发布包无 Pre-Proc 树 ⇒ 用随包的 module-names.json 投影补齐显示名。
                        if meta.name.is_none() && meta.names.is_none() {
                            if let Some(from_projection) = deployed_modules.get(&id) {
                                meta = from_projection.clone();
                            }
                        }
                        let name = meta
                            .name
                            .clone()
                            .or_else(|| meta.names.as_ref().and_then(|m| m.get("zh-CN").cloned()));

                        ModuleEntry {
                            module_id: id,
                            name,
                            names: meta.names,
                            workspace_capabilities,
                            workspace_blocks,
                            workspace_declarations,
                        }
                    })
                    .collect(),
            }
        })
        .collect();
    let response = ActiveRoutesResponse { namespaces };
    Ok(HttpResponse::Ok().json(response))
}

/// GET /api/apps/overrides
///
/// 返回所有 app 的能力覆盖配置（来自 app.json 中的 appCapabilityOverrides）：
/// ```json
/// { "apps": [{ "appCode": "...", "workspaceCapabilities": { "approval": true, "ai": false } }] }
/// ```
pub async fn get_app_overrides(
    req: HttpRequest,
    pool: web::Data<sqlx::PgPool>,
) -> Result<HttpResponse> {
    let visible = match require_visibility(&req, &pool).await {
        Ok(visible) => visible,
        Err(_) => return Ok(visibility_unavailable_response()),
    };
    let apps = read_apps_data_offloaded()
        .await?
        .into_iter()
        .filter(|a| visible.as_ref().is_none_or(|v| v.contains(&a.app_code)));
    let overrides: Vec<AppCapabilityOverride> = apps
        .into_iter()
        .filter(|a| a.app_capability_overrides.is_some())
        .map(|a| AppCapabilityOverride {
            app_code: a.app_code,
            workspace_capabilities: a.app_capability_overrides,
        })
        .collect();
    Ok(HttpResponse::Ok().json(serde_json::json!({ "apps": overrides })))
}
/// GET /api/apps
///
/// 返回应用实例列表（standalone 构建可用——不依赖 preproc-proxy feature）。
/// 响应字段与前端 `AppInfo` 类型对齐：
/// ```json
/// { "apps": [{ "code": "...", "name": "...", "namespace": "WZ",
///              "modules": ["..."], "config": { "modules": [...] } }] }
/// ```
pub async fn list_apps(req: HttpRequest, pool: web::Data<sqlx::PgPool>) -> Result<HttpResponse> {
    let visible = match require_visibility(&req, &pool).await {
        Ok(visible) => visible,
        Err(_) => return Ok(visibility_unavailable_response()),
    };
    let apps: Vec<AppInfoResponse> = read_apps_data_offloaded()
        .await?
        .into_iter()
        .filter(|a| visible.as_ref().is_none_or(|v| v.contains(&a.app_code)))
        .map(to_info_response)
        .collect();
    // 本 ns 服务声明投影（前端解析服务路由前缀；change fix-admin-approval-service-route-resolution）
    let services = web::block(read_ns_services)
        .await
        .map_err(actix_web::error::ErrorInternalServerError)?;
    Ok(HttpResponse::Ok().json(serde_json::json!({
        "apps": apps,
        "services": services,
    })))
}

/// `AppInstance` → `/api/apps` 响应条目（契约面单点：`brand` 必须到达响应，见 tests）
fn to_info_response(a: AppInstance) -> AppInfoResponse {
    AppInfoResponse {
        code: a.app_code,
        name: a.name,
        namespace: a.namespace,
        description: a.description,
        status: a.status,
        version: a.version,
        endpoint_url: a.endpoint_url,
        deployment_mode: a.deployment_mode,
        modules: a.modules.clone(),
        config: AppInfoConfig {
            modules: a.modules,
            ui: a.ui,
        },
        brand: a.brand,
    }
}

pub fn configure_routes(cfg: &mut web::ServiceConfig) {
    cfg.route("/apps", web::get().to(list_apps));
    cfg.route("/apps/routes", web::get().to(get_active_routes));
    cfg.route("/apps/overrides", web::get().to(get_app_overrides));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_module_manifest_meta_keeps_name_and_locale_names() {
        let meta = parse_module_manifest_meta(&json!({
            "name": "GIT仓库",
            "names": {
                "zh-CN": "GIT仓库",
                "en": "Git Repositories",
                "fr-FR": "Dépôts Git",
                "empty": "   ",
                "bad": 42
            }
        }));
        assert_eq!(meta.name.as_deref(), Some("GIT仓库"));
        let names = meta.names.expect("names 应保留");
        assert_eq!(
            names.get("en").map(String::as_str),
            Some("Git Repositories")
        );
        assert_eq!(names.get("zh-CN").map(String::as_str), Some("GIT仓库"));
        assert!(!names.contains_key("empty"));
        assert!(!names.contains_key("bad"));
    }

    #[test]
    fn parse_module_names_projection_reads_modules_map() {
        let projection = parse_module_names_projection(
            r#"{
                "modules": {
                    "git-repo": {
                        "name": "GIT仓库",
                        "names": { "zh-CN": "GIT仓库", "en": "Git Repositories" }
                    },
                    "empty-module": {},
                    "names-only": { "names": { "en": "Names Only" } }
                }
            }"#,
        );
        let repo = projection.get("git-repo").expect("git-repo 应解析");
        assert_eq!(repo.name.as_deref(), Some("GIT仓库"));
        assert_eq!(
            repo.names
                .as_ref()
                .and_then(|n| n.get("en"))
                .map(String::as_str),
            Some("Git Repositories")
        );
        assert!(!projection.contains_key("empty-module"));
        assert_eq!(
            projection
                .get("names-only")
                .and_then(|m| m.names.as_ref())
                .and_then(|n| n.get("en"))
                .map(String::as_str),
            Some("Names Only")
        );
    }

    #[test]
    fn parse_missing_namespace_falls_back_to_path() {
        // 开发模式：字段缺失 → 路径兜底（不丢弃 app）
        let app = parse_single_app(&json!({ "code": "ai-x" }), Some("WZ"));
        let inst = app.expect("字段缺失 + 路径兜底应加载");
        assert_eq!(inst.namespace, "WZ");
        // code 字段优先（schema 权威）
        assert_eq!(inst.app_code, "ai-x");
    }

    #[test]
    fn parse_app_brand_passthrough() {
        // app 级 VI：brand 对象原样透传（app.json → /api/apps）
        let app = parse_single_app(
            &json!({ "code": "wz-yy-wms", "namespace": "WZ", "brand": { "primary": "262 70% 55%" } }),
            Some("WZ"),
        );
        let inst = app.expect("brand 存在应加载");
        assert_eq!(
            inst.brand
                .as_ref()
                .and_then(|b| b.get("primary"))
                .and_then(|v| v.as_str()),
            Some("262 70% 55%")
        );
    }

    #[test]
    fn parse_app_brand_absent_stays_none() {
        let app = parse_single_app(&json!({ "code": "ai-x", "namespace": "WZ" }), Some("WZ"));
        let inst = app.expect("无 brand 应加载");
        assert!(inst.brand.is_none());
    }

    #[test]
    fn parse_app_brand_non_object_is_dropped() {
        // 非契约形状（字符串/数组/null）按缺失处理：下游不得拿到非对象 brand
        let app = parse_single_app(
            &json!({ "code": "ai-x", "namespace": "WZ", "brand": "blue" }),
            Some("WZ"),
        );
        let inst = app.expect("非对象 brand 应加载但丢弃字段");
        assert!(inst.brand.is_none());
    }

    #[test]
    fn api_apps_response_carries_brand_end_to_end() {
        // 断头管道回归（2026-09-28）：app.json → AppInstance → /api/apps 响应，
        // brand 必须在契约面上出现（此前解析后被 AppInfoResponse 丢弃）
        let instance = parse_single_app(
            &json!({
                "code": "wz-yy-wms",
                "namespace": "WZ",
                "name": "易运仓储",
                "config": { "modules": ["delivery"] },
                "brand": { "primary": "262 70% 55%", "logo": "/branding/logo-wz.png" }
            }),
            Some("WZ"),
        )
        .expect("应加载");
        let value = serde_json::to_value(to_info_response(instance)).expect("序列化响应条目");
        assert_eq!(value["brand"]["primary"], json!("262 70% 55%"));
        assert_eq!(value["brand"]["logo"], json!("/branding/logo-wz.png"));
        assert_eq!(value["modules"], json!(["delivery"]));
    }

    #[test]
    fn api_apps_response_omits_brand_when_absent() {
        // 缺失 brand ⇒ 响应不含该键（前端回落默认样式的前提）
        let instance = parse_single_app(&json!({ "code": "a", "namespace": "WZ" }), Some("WZ"))
            .expect("应加载");
        let value = serde_json::to_value(to_info_response(instance)).expect("序列化");
        assert!(value.get("brand").is_none(), "无 brand 时不得下发：{value}");
    }

    #[test]
    fn parse_app_ui_passthrough() {
        // App 级 UI 默认：config.ui 对象原样透传（app.json → AppInstance）
        let app = parse_single_app(
            &json!({
                "code": "workbench",
                "namespace": "MAT",
                "config": {
                    "modules": ["daily-ops"],
                    "ui": { "aiDock": { "defaultOpen": true, "defaultExpanded": true } }
                }
            }),
            Some("MAT"),
        );
        let inst = app.expect("config.ui 存在应加载");
        let ui = inst
            .ui
            .as_ref()
            .and_then(|v| v.get("aiDock"))
            .expect("ui.aiDock 应透传");
        assert_eq!(ui.get("defaultOpen"), Some(&json!(true)));
        assert_eq!(ui.get("defaultExpanded"), Some(&json!(true)));
    }

    #[test]
    fn parse_app_ui_non_object_is_dropped() {
        // 非契约形状（字符串/数组/null）按缺失处理：下游不得拿到非对象 config.ui
        let app = parse_single_app(
            &json!({
                "code": "ai-x",
                "namespace": "WZ",
                "config": { "modules": [], "ui": "open" }
            }),
            Some("WZ"),
        );
        let inst = app.expect("非对象 ui 应加载但丢弃字段");
        assert!(inst.ui.is_none());
    }

    #[test]
    fn api_apps_response_carries_ui_end_to_end() {
        // 断头管道回归：app.json config.ui → AppInstance → /api/apps 响应必须到达（同 brand 口径）
        let instance = parse_single_app(
            &json!({
                "code": "workbench",
                "namespace": "MAT",
                "config": {
                    "modules": ["daily-ops"],
                    "ui": { "aiDock": { "defaultOpen": true, "defaultExpanded": true } }
                }
            }),
            Some("MAT"),
        )
        .expect("应加载");
        let value = serde_json::to_value(to_info_response(instance)).expect("序列化响应条目");
        assert_eq!(value["config"]["ui"]["aiDock"]["defaultOpen"], json!(true));
        assert_eq!(
            value["config"]["ui"]["aiDock"]["defaultExpanded"],
            json!(true)
        );
        assert_eq!(value["config"]["modules"], json!(["daily-ops"]));
    }

    #[test]
    fn api_apps_response_omits_ui_when_absent() {
        // 缺失 config.ui ⇒ 响应不含该键（前端回落「未声明」的前提）
        let instance = parse_single_app(
            &json!({ "code": "a", "namespace": "WZ", "config": { "modules": [] } }),
            Some("WZ"),
        )
        .expect("应加载");
        let value = serde_json::to_value(to_info_response(instance)).expect("序列化");
        assert!(
            value["config"].get("ui").is_none(),
            "无 config.ui 时不得下发：{value}"
        );
    }

    #[test]
    fn parse_app_code_legacy_app_code_compat() {
        // 历史兼容：仅 appCode 字段时采用之（warn 提示迁移）
        let app = parse_single_app(&json!({ "appCode": "legacy-app" }), Some("WZ"));
        let inst = app.expect("appCode 兼容路径应加载");
        assert_eq!(inst.app_code, "legacy-app");
    }

    #[test]
    fn parse_app_code_missing_falls_back_to_namespace() {
        // 双字段缺失 → namespace 兜底
        let app = parse_single_app(&json!({ "namespace": "WZ" }), Some("WZ"));
        let inst = app.expect("字段缺失应兜底加载");
        assert_eq!(inst.app_code, "WZ");
    }

    #[test]
    fn parse_missing_namespace_aggregate_mode_rejects() {
        // 聚合模式（apps.json 无路径上下文）：字段缺失保持丢弃
        let app = parse_single_app(&json!({ "code": "ai-x" }), None);
        assert!(app.is_none());
    }

    #[test]
    fn parse_field_matches_path() {
        let app = parse_single_app(&json!({ "namespace": "WZ" }), Some("WZ"));
        let inst = app.expect("字段与路径一致应加载");
        assert_eq!(inst.namespace, "WZ");
    }

    #[test]
    fn parse_field_mismatch_path_warns_but_loads() {
        // 字段≠路径：warn 不阻断运行时（漂移由检查脚本阻断）
        let app = parse_single_app(&json!({ "namespace": "Alioth" }), Some("WZ"));
        let inst = app.expect("字段不一致应仍加载（warn）");
        assert_eq!(inst.namespace, "Alioth"); // 字段优先，路径为兜底
    }

    // ── apps.json 自愈（add-gateway-apps-json-self-heal）──

    #[test]
    fn aggregate_apps_from_dir_loads_apps() {
        let dir = std::env::temp_dir().join(format!("ctg-heal-agg-{}", std::process::id()));
        let apps_dir = dir.join("Apps").join("ct-git");
        std::fs::create_dir_all(&apps_dir).expect("mkdir");
        std::fs::write(
            apps_dir.join("app.json"),
            json!({ "code": "ct-git", "namespace": "Cosmic-Tools", "config": { "modules": ["repositories"] } }).to_string(),
        )
        .expect("write app.json");
        let instances = aggregate_apps_from_dir(dir.to_str().unwrap());
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].app_code, "ct-git");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_apps_json_carries_brand() {
        // 生产路径（{DEPLOY_PATH}/apps.json 聚合）：brand 必须随实例进入 /api/apps 响应面
        // （2026-09-28 修复「声明 → 解析 → 丢弃」断头管道）
        let content = json!({
            "appInstances": [
                { "code": "wz-yy-wms", "namespace": "WZ", "brand": { "primary": "262 70% 55%" } },
                { "code": "wz-tms", "namespace": "WZ" }
            ]
        })
        .to_string();
        let instances = parse_apps_json(&content);
        assert_eq!(instances.len(), 2);
        let with_brand = instances
            .iter()
            .find(|a| a.app_code == "wz-yy-wms")
            .expect("含 brand 的 app 应在结果中");
        assert_eq!(
            with_brand
                .brand
                .as_ref()
                .and_then(|b| b.get("primary"))
                .and_then(|v| v.as_str()),
            Some("262 70% 55%")
        );
        let without = instances
            .iter()
            .find(|a| a.app_code == "wz-tms")
            .expect("无 brand 的 app 应在结果中");
        assert!(without.brand.is_none());
    }

    #[test]
    fn aggregate_apps_from_dir_empty_when_no_apps() {
        let dir = std::env::temp_dir().join(format!("ctg-heal-empty-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Apps")).expect("mkdir");
        let instances = aggregate_apps_from_dir(dir.to_str().unwrap());
        assert!(instances.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn self_heal_writeback_roundtrip_preserves_modules() {
        // 回归 2026-08-22 事故：自愈写回 MUST 保持原始 app.json 结构
        // （config.modules 契约），禁止 AppInstance 扁平序列化——否则
        // 下次启动 parse_apps_json 解析 modules 为空。
        let dir = std::env::temp_dir().join(format!("ctg-heal-rt-{}", std::process::id()));
        let apps_dir = dir.join("Apps").join("ct-git");
        std::fs::create_dir_all(&apps_dir).expect("mkdir");
        std::fs::write(
            apps_dir.join("app.json"),
            json!({
                "code": "ct-git",
                "namespace": "Cosmic-Tools",
                "config": { "modules": ["repositories", "pipelines", "reviews"] }
            })
            .to_string(),
        )
        .expect("write app.json");

        // 自愈读取：实例模块正确
        let instances = aggregate_apps_from_dir(dir.to_str().unwrap());
        assert_eq!(instances.len(), 1);
        assert_eq!(
            instances[0].modules,
            vec!["repositories", "pipelines", "reviews"]
        );

        // 隐藏备份目录（.xxx.bak）不参与聚合（对齐 shell glob / discovery.rs）
        let bak_dir = dir.join("Apps").join(".ct-git.bak");
        std::fs::create_dir_all(&bak_dir).expect("mkdir bak");
        std::fs::write(
            bak_dir.join("app.json"),
            json!({ "code": "ct-git-old", "namespace": "Cosmic-Tools", "config": { "modules": ["stale"] } })
                .to_string(),
        )
        .expect("write bak app.json");
        assert_eq!(aggregate_apps_from_dir(dir.to_str().unwrap()).len(), 1);
        assert_eq!(aggregate_raw_apps_from_dir(dir.to_str().unwrap()).len(), 1);

        // 写回内容 = 原始 app.json 嵌入（契约格式）
        let agg = json!({ "appInstances": aggregate_raw_apps_from_dir(dir.to_str().unwrap()) });
        assert_eq!(
            agg["appInstances"][0]["config"]["modules"][0],
            "repositories"
        );

        // 重启后读取（apps.json 存在路径）：round-trip 不丢模块
        let written = dir.join("apps.json");
        std::fs::write(&written, agg.to_string()).expect("write apps.json");
        let reparsed = parse_apps_json(&std::fs::read_to_string(&written).unwrap());
        assert_eq!(reparsed.len(), 1);
        assert_eq!(
            reparsed[0].modules,
            vec!["repositories", "pipelines", "reviews"]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── 服务声明投影（change fix-admin-approval-service-route-resolution）──────

    #[test]
    fn parse_service_decl_reads_id_family_and_metadata() {
        let info = parse_service_decl(
            r#"{ "id": "commitment", "family": "approval", "name": "审批承诺管理",
                 "backendCrate": "avic-caasec-service-commitment" }"#,
        )
        .expect("合法声明应解析");
        assert_eq!(info.id, "commitment");
        assert_eq!(info.family.as_deref(), Some("approval"));
        assert_eq!(info.name.as_deref(), Some("审批承诺管理"));
        assert_eq!(
            info.backend_crate.as_deref(),
            Some("avic-caasec-service-commitment")
        );
    }

    #[test]
    fn parse_service_decl_without_family_is_none_not_inferred() {
        // 未声明 family ⇒ None（不按 id 猜测）；前端据此走显式降级
        let info = parse_service_decl(r#"{ "id": "approval", "name": "审批服务" }"#)
            .expect("无 family 仍应解析");
        assert_eq!(info.id, "approval");
        assert!(info.family.is_none());
    }

    #[test]
    fn parse_service_decl_rejects_missing_id_and_bad_json() {
        assert!(parse_service_decl(r#"{ "name": "无 id" }"#).is_none());
        assert!(parse_service_decl("{ not json").is_none());
    }

    #[test]
    fn api_apps_response_serializes_services_camel_case() {
        let svc = ServiceInfo {
            id: "commitment".into(),
            family: Some("approval".into()),
            name: Some("审批承诺管理".into()),
            backend_crate: None,
        };
        let value = serde_json::to_value(&svc).expect("序列化服务条目");
        assert_eq!(value["id"], json!("commitment"));
        assert_eq!(value["family"], json!("approval"));
        assert_eq!(value["name"], json!("审批承诺管理"));
        assert!(value.get("backendCrate").is_none(), "缺省字段不下发");
    }

    /// `scan_ns_services`：Apps 位优先、同 id 去重、按 id 升序、缺 id 跳过（change
    /// fix-admin-approval-service-route-resolution 的取数面）。
    #[test]
    fn scan_ns_services_reads_apps_position_and_dedups() {
        let dir = std::env::temp_dir().join(format!(
            "ns-services-scan-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let apps = dir.join("Sources").join("Apps").join("Services");
        let legacy = dir.join("Sources").join("Services");
        for (base, name, body) in [
            (
                &apps,
                "commitment",
                r#"{"id":"commitment","family":"approval","name":"审批承诺管理"}"#,
            ),
            (
                &apps,
                "authority",
                r#"{"id":"authority","name":"权限服务"}"#,
            ),
            // 扁平位条目（已按 D-049 退役 ⇒ 该位不再被读取,同名条目不应出现）
            (
                &legacy,
                "flat-only",
                r#"{"id":"flat-only","name":"扁平位条目"}"#,
            ),
            // 缺 id ⇒ 跳过
            (&apps, "broken", r#"{"name":"无 id"}"#),
        ] {
            let svc_dir = base.join(name);
            std::fs::create_dir_all(&svc_dir).expect("mkdir service dir");
            std::fs::write(svc_dir.join("service.json"), body).expect("write service.json");
        }

        let found = scan_ns_services(&dir);
        assert_eq!(found.len(), 2, "缺 id 跳过 + 同 id 去重：{found:?}");
        assert_eq!(found[0].id, "authority", "按 id 升序");
        assert_eq!(found[1].id, "commitment");
        assert_eq!(
            found[1].family.as_deref(),
            Some("approval"),
            "Apps 位声明有效"
        );
        assert!(
            !found.iter().any(|s| s.id == "flat-only"),
            "扁平位条目 MUST 不被发现（D-049 退役）"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
