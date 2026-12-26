//! # Framework File Manager
//!
//! 共享文件存储基础设施（落地活库 schema，2026-08-13 修复）：
//! - `StorageBackend` trait + `LocalBackend`（磁盘）+ `S3Backend`（S3 兼容：AWS/OSS/MinIO，feature `s3`）
//! - `FileService`：上传/下载/删除/列表，对齐 `isahl.zc_id_file-{document,image,avatar,package,ver_ctrl}`
//!   + URL 存储链（file_rr_url → stor-plc-url → info-url）+ `qk_size → zc_id_scal-data` 标量
//! - `FileManager`：多后端容器（scheme 路由）——下载按链上 `info-url.scheme` 动态选后端
//! - 存储空间按 namespace 物理分隔：存储键 `{ns}/{table_kind}/{file_id}/{filename}`
//!
//! 配置单一真相源为 `isahl.zc_id_prot-oss_config`（settings jsonb，含 provider/
//! endpoint/region/bucket/force_path_style 等），装配入口在 Gateway
//! `FilesState::from_live_db`——本 crate 不提供环境变量配置路径。
//! 无任何配置行时 Gateway 兜底 local（`./data/local-files`）。

use std::sync::Arc;

use crate::backend::StorageBackend;

pub mod backend;
pub mod error;
pub mod models;
pub mod repository;
pub mod service;

pub use error::FileError;
/// 本地存储缺省根（单一来源，change `align-portal-attachment-root`）。
///
/// 平台解析序 = `zc_id_stor-plc-path.url` → `settings.base_path` → 本常量；前两者需 DB
/// 配置行（`isahl.zc_id_prot-oss_config`）。本常量是**相对**路径 ⇒ 解析基为进程 CWD，
/// 而启动器把 Gateway 的 CWD 钉在 `{PROJECT_ROOT}/Deploy/{ns}`（`scripts/gateway/start.sh`）。
/// 门户（OpenActivity）缺省根 MUST 取本常量，否则两侧落盘/读盘分叉（线上实测缺陷）。
pub const DEFAULT_LOCAL_ROOT: &str = "./data/local-files";

/// 部署包锚（环境变量名）：值 = 部署包根（如 `Deploy/{ns}`）。
///
/// 语义 = **部署包定位**，与 `Gateway/backend/src/apps.rs` 同源消费（该处即「支持多种 CWD +
/// `DEPLOY_PATH` 优先」）——**不是**存储配置开关（活规约 `config-single-source` 禁的是
/// `FILE_STORAGE_BACKEND` / `S3_*` / `LOCAL_FILE_STORAGE_ROOT`）。
pub const DEPLOY_PATH_ENV: &str = "DEPLOY_PATH";

/// 本地存储根解析（**单一实现**）：门户（OpenActivity）与平台（Gateway）MUST 同源调用，
/// MUST NOT 各自解析根，MUST NOT 让结果依赖进程 CWD。
///
/// 解析序：① 显式值（平台：`zc_id_stor-plc-path.url` → `settings.base_path`；门户：
/// `OA_DOCUMENT_ATTACHMENT_ROOT`）——绝对值原样，相对值以**部署包锚**为基；
/// ② 无显式值 → `{DEPLOY_PATH}/data/local-files`；③ 锚缺失 → [`DEFAULT_LOCAL_ROOT`]（相对 CWD）。
///
/// 为什么需要锚：缺省字面是**相对**路径（原语义 = 相对进程 CWD），而各形态 CWD 不同
/// （部署形态启动器把 Gateway CWD 钉在 `Deploy/{ns}`，门户由 systemd / 包内脚本另行设定）
/// ⇒ 两端分叉：元数据与授权链正常、字节在解析出的根上找不到（`LocalBackend::get` key not
/// found ⇒ `GET /api/files/{id}` 404 `File(id=0)`）。
pub fn resolve_local_root_with(
    explicit: Option<&str>,
    deploy_path: Option<&str>,
) -> std::path::PathBuf {
    let anchor = deploy_path
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from);
    // 相对值一律以锚为基（锚缺失 ⇒ 保持相对 = 旧语义，dev 形态行为不变）
    let anchored = |rel: &str| match anchor.clone() {
        Some(base) => base.join(rel.trim_start_matches("./")),
        None => std::path::PathBuf::from(rel),
    };
    match explicit.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if std::path::Path::new(v).is_absolute() => std::path::PathBuf::from(v),
        Some(v) => anchored(v),
        None => anchored(DEFAULT_LOCAL_ROOT),
    }
}

/// 见 [`resolve_local_root_with`]；锚取环境变量 [`DEPLOY_PATH_ENV`]。
pub fn resolve_local_root(explicit: Option<&str>) -> std::path::PathBuf {
    resolve_local_root_with(explicit, std::env::var(DEPLOY_PATH_ENV).ok().as_deref())
}

pub use models::{DownloadResult, FileRecord, FileTableKind, UpdateRequest, UploadRequest};
pub use repository::{FileRepository, SqlxFileRepository};
pub use service::{storage_key, BackendResolver, FileService};

/// 多后端容器：`(scheme, backend)` 映射 + 默认上传后端。
pub struct FileManager {
    backends: Vec<(String, Arc<dyn StorageBackend>)>,
    default_scheme: String,
}

impl FileManager {
    /// 仅本地后端（默认）。
    pub fn local_only(
        base_path: impl Into<std::path::PathBuf>,
        base_url: impl Into<String>,
    ) -> Self {
        Self::new(
            models::SCHEME_LOCAL.to_string(),
            vec![(
                models::SCHEME_LOCAL.to_string(),
                Arc::new(backend::LocalBackend::new(base_path, base_url)),
            )],
        )
    }

    /// 显式构造：`default_scheme` 必须存在于 `backends`。
    pub fn new(default_scheme: String, backends: Vec<(String, Arc<dyn StorageBackend>)>) -> Self {
        debug_assert!(
            backends.iter().any(|(s, _)| s == &default_scheme),
            "default_scheme {default_scheme} not registered"
        );
        Self {
            backends,
            default_scheme,
        }
    }

    /// 按 scheme 取后端；未知 scheme → 诚实错误（配置缺失）。
    pub fn backend_for_scheme(&self, scheme: &str) -> Result<Arc<dyn StorageBackend>, FileError> {
        self.backends
            .iter()
            .find(|(s, _)| s == scheme)
            .map(|(_, b)| b.clone())
            .ok_or_else(|| {
                FileError::Config(format!(
                    "storage backend '{scheme}' not configured (scheme 路由失败，检查 zc_id_prot-oss_config storage 配置)"
                ))
            })
    }

    pub fn default_backend(&self) -> Arc<dyn StorageBackend> {
        self.backend_for_scheme(&self.default_scheme)
            .expect("default scheme registered at construction")
    }

    pub fn default_scheme(&self) -> &str {
        &self.default_scheme
    }
}

impl BackendResolver for FileManager {
    fn backend_for_scheme(&self, scheme: &str) -> Result<Arc<dyn StorageBackend>, FileError> {
        FileManager::backend_for_scheme(self, scheme)
    }

    fn default_backend(&self) -> Arc<dyn StorageBackend> {
        FileManager::default_backend(self)
    }

    fn default_scheme(&self) -> &str {
        FileManager::default_scheme(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn anchor_resolves_relative_default_under_deploy_path() {
        assert_eq!(
            resolve_local_root_with(None, Some("/srv/pack/WZ")),
            PathBuf::from("/srv/pack/WZ/data/local-files")
        );
    }

    #[test]
    fn anchor_resolves_relative_explicit_value() {
        assert_eq!(
            resolve_local_root_with(Some("data/local-files"), Some("/srv/pack/WZ")),
            PathBuf::from("/srv/pack/WZ/data/local-files")
        );
    }

    #[test]
    fn absolute_explicit_value_wins_over_anchor() {
        assert_eq!(
            resolve_local_root_with(Some("/data/attach"), Some("/srv/pack/WZ")),
            PathBuf::from("/data/attach")
        );
    }

    #[test]
    fn missing_anchor_keeps_relative_default() {
        // 活规约 file-manager::fallback-path-literal：LOCAL_FILE_STORAGE_ROOT 设与不设同值
        // （本实现根本不通读该变量）；空/空白显式值同样回落缺省根。
        assert_eq!(
            resolve_local_root_with(None, None),
            PathBuf::from(DEFAULT_LOCAL_ROOT)
        );
        assert_eq!(
            resolve_local_root_with(Some("  "), Some("")),
            PathBuf::from(DEFAULT_LOCAL_ROOT)
        );
    }
}
