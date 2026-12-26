//! High-level file service combining storage backends + DB repository.
//!
//! 上传事务（无半完成态）：SHA-256 → 事务内写链（标量 qk_size → 文件行 →
//! info-url → stor-plc-url → file_rr_url）→ 字节落盘
//! （失败回滚，无孤儿 DB 行/磁盘残留）。下载经 URL 链解析存储位置，按
//! `info-url.scheme` 路由到对应后端（local/s3/oss）。
//!
//! checksum 闭环（零 DDL，isahl 冻结）：SHA-256 存 `info-url.notice`
//! （`sha256:{hex}` 前缀）；下载重算比对（ChecksumMismatch）；无前缀旧记录跳过。

use std::sync::Arc;

use sqlx::PgPool;

use crate::backend::StorageBackend;
use crate::error::FileError;
use crate::models::{DownloadResult, FileRecord, FileTableKind, UpdateRequest, UploadRequest};
use crate::repository::FileRepository;

/// scheme → 存储后端路由表（FileManager 构造，lib.rs）。
pub trait BackendResolver: Send + Sync {
    /// 按 scheme 取后端；未知 scheme 返回 Err（诚实失败）。
    fn backend_for_scheme(&self, scheme: &str) -> Result<Arc<dyn StorageBackend>, FileError>;
    /// 默认上传后端。
    fn default_backend(&self) -> Arc<dyn StorageBackend>;
    /// 默认上传 scheme（写入 info-url.scheme）。
    fn default_scheme(&self) -> &str;
}

/// High-level file service.
#[derive(Clone)]
pub struct FileService {
    storage: Arc<dyn StorageBackend>,
    repo: Arc<dyn FileRepository>,
    pool: PgPool,
    backends: Arc<dyn BackendResolver>,
}

impl FileService {
    pub fn new(
        storage: Arc<dyn StorageBackend>,
        repo: Box<dyn FileRepository>,
        pool: PgPool,
        backends: Arc<dyn BackendResolver>,
    ) -> Self {
        Self {
            storage,
            repo: Arc::from(repo),
            pool,
            backends,
        }
    }

    /// 上传：SHA-256 → 事务写链 → 字节落盘（失败整体回滚）。
    /// `namespace` 为存储空间分隔键（X-Namespace header，格式由调用方校验）。
    /// kind↔扩展名 + magic bytes 双校验（服务层兜底，HTTP 层另有 400 前置校验）。
    pub async fn upload(
        &self,
        namespace: &str,
        req: UploadRequest,
    ) -> Result<FileRecord, FileError> {
        let data = &req.data;
        if data.is_empty() {
            return Err(FileError::InvalidKey("empty file".into()));
        }

        // kind↔扩展名白名单 + 二进制 magic bytes 校验
        let ext = req.filename.rsplit('.').next().unwrap_or("").to_lowercase();
        if !req.table_kind.allowed_extensions().contains(&ext.as_str()) {
            return Err(FileError::InvalidKey(format!(
                "扩展名 .{ext} 不属于 kind {:?}",
                req.table_kind
            )));
        }
        if !validate_magic(&ext, data) {
            return Err(FileError::InvalidKey(format!(
                "内容与 .{ext} 类型不符（magic bytes 校验失败）"
            )));
        }

        // SHA-256 内容校验和（SECURITY_SPEC §6：禁止 MD5；sha2 0.11 用 hex 编码）
        use sha2::{Digest, Sha256};
        let checksum = hex::encode(Sha256::digest(data));

        // 文件 id 预生成（磁盘路径 + code 需要）
        let file_id: i64 = sqlx::query_scalar("SELECT isahl.gen_next_zuid()")
            .fetch_one(&self.pool)
            .await?;

        // 存储键：`{namespace}/{table_kind}/{file_id}/{filename}`（namespace 物理分隔）
        let rel_path = self.storage_key(namespace, req.table_kind, file_id, &req.filename);
        let scheme = self.backends.default_scheme().to_string();

        let mut tx = self.pool.begin().await?;

        // 1. 大小标量：qk_size → zc_id_scal-data.mark = 字节数（事务内创建，防孤儿标量行）
        let size_id = common::scalar::ScalarService::new(self.pool.clone())
            .find_or_create_mark_tx(
                &mut tx,
                sqlx::types::Decimal::from(data.len() as u64),
                r#"isahl."zc_id_scal-data""#,
                "size",
            )
            .await
            .map_err(|e| FileError::Config(format!("scalar: {e}")))?;

        // 2. 文件行（活表；encoding 用表 DEFAULT UTF-8；table 名来自编译期常量枚举）
        let code = req
            .code
            .clone()
            .unwrap_or_else(|| format!("FIL-{}", file_id));
        let insert_sql = req.table_kind.sql().insert;
        sqlx::query(sqlx::AssertSqlSafe(insert_sql))
            .bind(file_id)
            .bind(&req.filename)
            .bind(&code)
            .bind(size_id)
            .bind(req.created_by_id)
            .bind(req.dk_scene)
            .bind(req.dk_factor)
            .bind(req.dk_function)
            .bind(req.ck_category)
            .bind(&req.ak_benefit_user)
            .bind(&req.ak_permit_user)
            .bind(&req.ak_access_user)
            .execute(&mut *tx)
            .await?;

        // 3. URL 链（AVIC/WZ 实证）：info-url → stor-plc-url → file_rr_url
        //    info-url.notice 存 `sha256:{hex}`（checksum 零 DDL 落库位；scheme/path 列
        //    为存储定位权威，notice 不再冗余存 storage_key）
        //    坐标三元组（§6.12 声明即必须）：URL 链继承本次上传请求的维度坐标
        //    （与同事务的文件行同源 req.dk_*，不另行推导/硬编码 ZUID）
        let info_id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_info-url"
               (id, notice, scheme, path, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7) RETURNING id"#,
        )
        .bind(format!("sha256:{checksum}"))
        .bind(&scheme)
        .bind(&rel_path)
        .bind(req.created_by_id)
        .bind(req.dk_scene)
        .bind(req.dk_factor)
        .bind(req.dk_function)
        .fetch_one(&mut *tx)
        .await?;
        let stor_id: i64 = sqlx::query_scalar(
            // v10.1.1 起地址改为 place_rr_address 关系桥
            r#"INSERT INTO isahl."zc_id_stor-plc-url"
               (id, notice, code, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6) RETURNING id"#,
        )
        .bind(format!("FIL-{} 存储位置", file_id))
        .bind(&code)
        .bind(req.created_by_id)
        .bind(req.dk_scene)
        .bind(req.dk_factor)
        .bind(req.dk_function)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            r#"INSERT INTO isahl.zc_id_place_rr_address
               (ref_left, ref_right, created_by_id) VALUES ($1, $2, $3)"#,
        )
        .bind(stor_id)
        .bind(info_id)
        .bind(req.created_by_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_file_rr_url"
               (id, notice, ref_left, ref_right, created_by_id)
               VALUES (isahl.gen_next_uid(427), $1, $2, $3, $4)"#,
        )
        .bind(format!("file-{} → url", file_id))
        .bind(file_id)
        .bind(stor_id)
        .bind(req.created_by_id)
        .execute(&mut *tx)
        .await?;

        // 5. 字节落盘（事务内：失败回滚，无孤儿 DB 行/磁盘残留）
        self.storage
            .put(&rel_path, data.clone(), &req.content_type)
            .await?;

        tx.commit().await?;

        Ok(FileRecord {
            id: file_id,
            created_at: chrono::Utc::now(),
            created_by_id: req.created_by_id,
            filename: Some(req.filename),
            encoding: None,
            code: Some(code),
            size: Some(data.len() as i64),
            dk_scene: req.dk_scene,
            dk_factor: req.dk_factor,
            dk_function: req.dk_function,
            ck_category: req.ck_category,
            ak_benefit_user: req.ak_benefit_user,
            ak_permit_user: req.ak_permit_user,
            ak_access_user: req.ak_access_user,
            scheme: Some(scheme),
            storage_path: Some(rel_path),
            url: Some(format!("/api/files/{}", file_id)),
            checksum: Some(checksum),
        })
    }

    /// 下载：经 URL 链解析存储位置，按 scheme 路由后端读字节 + checksum 校验
    /// （旧记录无 checksum → 跳过校验）。
    pub async fn download(&self, file_id: i64) -> Result<DownloadResult, FileError> {
        let record = self
            .repo
            .find_by_id(file_id, None)
            .await?
            .ok_or(FileError::NotFound(file_id))?;

        let (scheme, path) = self
            .repo
            .resolve_storage_path(file_id)
            .await?
            .ok_or_else(|| FileError::NotFound(file_id))?;

        let backend = self.backends.backend_for_scheme(&scheme)?;
        let data = backend.get(&path).await?;

        if let Some(expected) = record.checksum.as_deref() {
            use sha2::{Digest, Sha256};
            let actual = hex::encode(Sha256::digest(&data));
            if actual != expected {
                return Err(FileError::ChecksumMismatch);
            }
        }

        Ok(DownloadResult {
            data,
            filename: record.filename.clone().unwrap_or_else(|| "file".into()),
            content_type: content_type_for(&record.filename.clone().unwrap_or_default())
                .to_string(),
            record,
        })
    }

    /// 下载字节区间 `[start, end]`（单区间；调用方负责 416/206 语义）。
    /// checksum 校验仅对整文件下载（download）执行——区间读取无法本地重算全文件。
    pub async fn download_range(
        &self,
        file_id: i64,
        start: u64,
        end: u64,
    ) -> Result<DownloadResult, FileError> {
        let record = self
            .repo
            .find_by_id(file_id, None)
            .await?
            .ok_or(FileError::NotFound(file_id))?;

        let (scheme, path) = self
            .repo
            .resolve_storage_path(file_id)
            .await?
            .ok_or_else(|| FileError::NotFound(file_id))?;

        let backend = self.backends.backend_for_scheme(&scheme)?;
        let data = backend.get_range(&path, start, end).await?;

        Ok(DownloadResult {
            data,
            filename: record.filename.clone().unwrap_or_else(|| "file".into()),
            content_type: content_type_for(&record.filename.clone().unwrap_or_default())
                .to_string(),
            record,
        })
    }

    /// 软删 + 磁盘清理（best effort：字节删除失败不阻断 DB 软删）。
    pub async fn delete(&self, file_id: i64, deleted_by_id: Option<i64>) -> Result<(), FileError> {
        // 纵深防御：带操作者即要求「仅创建者」写面授权（读面放宽不传导到删除）。
        if let Some(uid) = deleted_by_id {
            if self.repo.find_by_id_owned(file_id, uid).await?.is_none() {
                return Err(FileError::NotFound(file_id));
            }
        }
        let (scheme, path) = self
            .repo
            .resolve_storage_path(file_id)
            .await?
            .ok_or(FileError::NotFound(file_id))?;
        if let Ok(backend) = self.backends.backend_for_scheme(&scheme) {
            let _ = backend.delete(&path).await;
        }
        self.repo.soft_delete(file_id, deleted_by_id).await?;
        Ok(())
    }

    /// 更新（PUT）：可选替换字节 / 改名 / 更新 ak_* 授权列。
    /// - 改名 → 存储对象 move + 链 path 更新
    /// - 替换字节 → 重算 checksum（链 notice）+ size 标量
    ///
    /// 字节操作 best effort（与 delete 同口径：DB 失败回滚后字节可能已动）。
    pub async fn update(&self, file_id: i64, req: UpdateRequest) -> Result<FileRecord, FileError> {
        let chain = self
            .repo
            .resolve_chain(file_id)
            .await?
            .ok_or(FileError::NotFound(file_id))?;
        let record = self
            .repo
            .find_by_id(file_id, None)
            .await?
            .ok_or(FileError::NotFound(file_id))?;

        let old_filename = record.filename.clone().unwrap_or_default();
        let new_filename = req.filename.clone().unwrap_or_else(|| old_filename.clone());
        let filename_changed = new_filename != old_filename;
        let replacing = req.data.is_some();

        // 新字节/新文件名校验：kind 扩展名 + magic bytes
        if replacing || filename_changed {
            let ext = new_filename.rsplit('.').next().unwrap_or("").to_lowercase();
            if !chain.kind.allowed_extensions().contains(&ext.as_str()) {
                return Err(FileError::InvalidKey(format!(
                    "扩展名 .{ext} 不属于 kind {:?}",
                    chain.kind
                )));
            }
        }
        if let Some(data) = &req.data {
            let ext = new_filename.rsplit('.').next().unwrap_or("").to_lowercase();
            if !validate_magic(&ext, data) {
                return Err(FileError::InvalidKey(format!(
                    "内容与 .{ext} 类型不符（magic bytes 校验失败）"
                )));
            }
        }

        // 新存储键：替换旧 path 最后一段（文件名段净化——与上传同源，禁止原名直入键）
        let new_path = if filename_changed {
            let (prefix, _) = chain
                .path
                .rsplit_once('/')
                .ok_or_else(|| FileError::Config(format!("存储键缺少目录: {}", chain.path)))?;
            format!("{prefix}/{}", key_safe_filename(&new_filename))
        } else {
            chain.path.clone()
        };

        // 新 checksum（替换时计算）
        let new_checksum = if let Some(data) = &req.data {
            use sha2::{Digest, Sha256};
            Some(hex::encode(Sha256::digest(data)))
        } else {
            None
        };

        let mut tx = self.pool.begin().await?;

        // 字节操作（事务内：失败回滚）
        let backend = self.backends.backend_for_scheme(&chain.scheme)?;
        if filename_changed {
            backend.move_object(&chain.path, &new_path).await?;
        }
        if let Some(data) = &req.data {
            let content_type = content_type_for(&new_filename).to_string();
            backend.put(&new_path, data.clone(), &content_type).await?;
        }

        // 1. 文件行：notice + 可选 ak_* + 可选 qk_size
        let size_id: Option<i64> = if replacing {
            let data = req.data.as_ref().expect("replacing");
            Some(
                common::scalar::ScalarService::new(self.pool.clone())
                    .find_or_create_mark_tx(
                        &mut tx,
                        sqlx::types::Decimal::from(data.len() as u64),
                        r#"isahl."zc_id_scal-data""#,
                        "size",
                    )
                    .await
                    .map_err(|e| FileError::Config(format!("scalar: {e}")))?,
            )
        } else {
            None
        };

        // 静态前缀（表名编译期固化）+ 运行期追加可选 SET 项
        let mut row_sql = chain.kind.sql().update_notice.to_string();
        let mut param = 2;
        if req.ak_access_user.is_some() {
            param += 1;
            row_sql.push_str(&format!(", ak_access_user = ${param}"));
        }
        if req.ak_permit_user.is_some() {
            param += 1;
            row_sql.push_str(&format!(", ak_permit_user = ${param}"));
        }
        if req.ak_benefit_user.is_some() {
            param += 1;
            row_sql.push_str(&format!(", ak_benefit_user = ${param}"));
        }
        if size_id.is_some() {
            param += 1;
            row_sql.push_str(&format!(", qk_size = ${param}"));
        }
        row_sql.push_str(" WHERE id = $1 AND deleted_at IS NULL");

        let mut row_q = sqlx::query(sqlx::AssertSqlSafe(row_sql.as_str()))
            .bind(file_id)
            .bind(&new_filename);
        if let Some(v) = &req.ak_access_user {
            row_q = row_q.bind(v);
        }
        if let Some(v) = &req.ak_permit_user {
            row_q = row_q.bind(v);
        }
        if let Some(v) = &req.ak_benefit_user {
            row_q = row_q.bind(v);
        }
        if let Some(v) = size_id {
            row_q = row_q.bind(v);
        }
        row_q.execute(&mut *tx).await?;

        // 2. URL 链：info-url path（改名）+ notice（替换时覆盖 checksum）
        let notice: Option<String> = new_checksum.as_ref().map(|cs| format!("sha256:{cs}"));
        sqlx::query(
            r#"UPDATE isahl."zc_id_info-url"
               SET path = $1, notice = COALESCE($2, notice), updated_at = NOW()
               WHERE id = $3 AND deleted_at IS NULL"#,
        )
        .bind(&new_path)
        .bind(notice)
        .bind(chain.info_url_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        self.repo
            .find_by_id(file_id, None)
            .await?
            .ok_or(FileError::NotFound(file_id))
    }

    /// 文件元数据——**读面**行级谓词（`ROW_AUTH_READ`）：创建者 / 显式 `ak_*` 授权 /
    /// **未声明限制的行**（外部身份上传，三列全空）⇒ 平台可见（用户裁决 2026-10-08
    /// 「平台要看到全部的」）。`user=None` ⇒ 内部调用不过滤。
    pub async fn get_metadata(
        &self,
        file_id: i64,
        user: Option<i64>,
    ) -> Result<Option<FileRecord>, FileError> {
        self.repo.find_by_id(file_id, user).await
    }

    /// 文件元数据——**写面**行级谓词（`ROW_AUTH_WRITE`）：创建者或显式 `ak_*` 授权者
    /// （**不含**读面的「三列全空即开放」）。
    /// 删除 / 改写端点 MUST 用本取径做前置（读面放宽不得传导到破坏性操作）。
    pub async fn get_metadata_owned(
        &self,
        file_id: i64,
        user: i64,
    ) -> Result<Option<FileRecord>, FileError> {
        self.repo.find_by_id_owned(file_id, user).await
    }

    /// 列表（带行级授权过滤 + namespace 隔离 + 本体维度过滤），返回 `(records, total)`。
    #[allow(clippy::too_many_arguments)] // 列表过滤维度参数（场景/因子/功能/分页）
    pub async fn list_by_context(
        &self,
        table_kind: FileTableKind,
        user: Option<i64>,
        namespace: Option<&str>,
        dk_scene: Option<i64>,
        dk_factor: Option<i64>,
        dk_function: Option<i64>,
        page: i64,
        page_size: i64,
    ) -> Result<(Vec<FileRecord>, i64), FileError> {
        let limit = page_size.clamp(1, 100);
        let offset = (page.max(1) - 1) * limit;
        self.repo
            .list_by_context(
                table_kind,
                user,
                namespace,
                dk_scene,
                dk_factor,
                dk_function,
                limit,
                offset,
            )
            .await
    }

    /// presigned 直连下载 URL：local 后端无直连语义 → None（调用方回退代理下载）；
    /// S3/OSS → 后端签名 URL（含 CDN 短路）。
    pub async fn presigned_url(
        &self,
        file_id: i64,
        expires_in_secs: u64,
    ) -> Result<Option<String>, FileError> {
        let chain = self
            .repo
            .resolve_chain(file_id)
            .await?
            .ok_or(FileError::NotFound(file_id))?;
        if chain.scheme == crate::models::SCHEME_LOCAL {
            return Ok(None);
        }
        let backend = self.backends.backend_for_scheme(&chain.scheme)?;
        let url = backend.presigned_url(&chain.path, expires_in_secs).await?;
        Ok(Some(url))
    }

    /// 存储键：`{namespace}/{table_kind}/{file_id}/{filename}`（文件名段经
    /// [`key_safe_filename`] 净化——原名不从键承载，见该函数文档）。
    /// 实现委托模块级 [`storage_key`]（单一实现：Service 与外部写件方共用）。
    fn storage_key(
        &self,
        namespace: &str,
        kind: FileTableKind,
        file_id: i64,
        filename: &str,
    ) -> String {
        storage_key(namespace, kind, file_id, filename)
    }
}

/// 存储键 **单一实现**：`{namespace}/{kind}/{file_id}/{filename}`。
///
/// 读端契约见 [`crate::repository`] 的 `resolve_kind`——它取 path 的**第 2 段**作 kind，
/// 并以 `{ns}/%` 前缀做列表/行授权过滤 ⇒ 任何写件方 MUST 用本函数生成键，
/// MUST NOT 自拼（否则平台侧「解不出 kind / 扫不到行 / 找不到字节」）。
/// 外部写件方（如门户 OpenActivity 的上传链）经本函数复用，无需构造 [`FileService`]。
pub fn storage_key(namespace: &str, kind: FileTableKind, file_id: i64, filename: &str) -> String {
    format!(
        "{}/{}/{}/{}",
        namespace,
        kind.path_segment(),
        file_id,
        key_safe_filename(filename)
    )
}

/// 存储键文件名段净化：**原名是元数据**（存文件行 `notice`，下载文件名/界面展示用），
/// 键段只承担存储定位——故允许有损。
///
/// 规则（只做「字符替换 + 形态约束」，无哈希/无截断——`file_id` 目录已保证唯一）：
/// - Unicode 字母数字（含中文）+ `.` / `-` / `_` 原样保留；
/// - 其余（空格、括号、引号、`/`、`\`…）逐字符替换为 `_`；
/// - 连续 `.` 折叠为单个（杜绝 `..` 穿越形态）、剥除首部 `.`（隐藏文件形态）；
/// - 结果为空（纯符号原名）→ 占位 `_`（键只需合法，原名不在此）。
///
/// 该净化在**写入侧**（上传 + 改名）统一执行，读取侧不再依赖字符集白名单
/// （见 [`crate::backend::LocalBackend`] 的 `validate_key`——历史键自愈）。
pub fn key_safe_filename(filename: &str) -> String {
    let mut out = String::with_capacity(filename.len());
    // 首字符视作「前导点」→ 前导 `.` 不落键（HTTP 层亦拒首部 `.`）
    let mut prev_dot = true;
    for c in filename.chars() {
        if c == '.' {
            if !prev_dot {
                out.push('.');
            }
            prev_dot = true;
        } else {
            prev_dot = false;
            out.push(if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            });
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

/// MIME 判定：扩展名静态 match（非结构化解析；与 WZ contract 同口径）。
pub fn content_type_for(filename: &str) -> &'static str {
    match filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "tif" | "tiff" => "image/tiff",
        // 视频族（下载/预览内容类型；缺项会退化为 application/octet-stream ⇒ 浏览器只能下载，
        // 前端 blob 预览（lib/attachment-preview）也因类型而下载——用户报「视频点击后是下载的」的根因）
        "mp4" => "video/mp4",
        // `.mov` 按 `video/mp4` 供：Chrome/Edge 的内联播放清单**不含 `video/quicktime`** ⇒ 直开只
        // 会下载（用户实测：绕车视频点了仍下载）；MOV 与 MP4 同属 ISO-BMFF 容器 ⇒ 按 mp4 提供即可
        // 内联播放（可播性由内部编码决定：H.264/HEVC ✓，ProRes ✗ 会报播放错误而非下载）。
        "mov" => "video/mp4",
        "webm" => "video/webm",
        // 同理：Chrome 不认 `video/x-matroska` ⇒ 按 WebM 供（Matroska 即 WebM 的基底容器）。
        "mkv" => "video/webm",
        "avi" => "video/x-msvideo",
        "m4v" => "video/x-m4v",
        "mpg" | "mpeg" => "video/mpeg",
        "3gp" => "video/3gpp",
        "wmv" => "video/x-ms-wmv",
        // 音频族（同理：缺项会退化为 application/octet-stream ⇒ 前端只能下载）。
        // `.opus` 唯一封装即 Ogg ⇒ 与 `.ogg` 同供 `audio/ogg`。
        "wav" => "audio/wav",
        "ogg" | "opus" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp3" => "audio/mpeg",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsm" => "application/vnd.ms-excel.sheet.macroEnabled.12",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "zip" => "application/zip",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "md" | "markdown" => "text/markdown",
        "json" => "application/json",
        "yaml" | "yml" => "text/yaml",
        "xml" => "application/xml",
        "log" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// 二进制 magic bytes 校验（静态字节签名，非结构化格式解析——NO_REGEX 合规）。
/// txt 免检；pdf/png/jpg 固定头；doc/xls/ppt 为 OLE 复合文档；docx/xlsx/xlsm/ods/pptx/zip 为 ZIP 容器；
/// 音视频族 = 各容器规范规定的固定签名（与 pdf/png/jpg 同级强度，MUST NOT 落 `_ => true` 免检兜底）。
/// 长度门槛只保证切片安全与签名的最小完整度，不解析媒体流。
pub fn validate_magic(ext: &str, data: &[u8]) -> bool {
    match ext {
        "pdf" => data.starts_with(b"%PDF-"),
        "png" => data.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "jpg" | "jpeg" => data.starts_with(&[0xFF, 0xD8, 0xFF]),
        "zip" | "docx" | "xlsx" | "xlsm" | "ods" | "pptx" => data.starts_with(b"PK\x03\x04"),
        "doc" | "xls" | "ppt" => {
            data.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1])
        }
        "txt" => true,
        // ── 音视频族 ──
        // WAV：RIFF 是通用容器头（AVI / WAVE 共用）⇒ 必须核偏移 8 的形态类型。
        "wav" => data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WAVE"),
        // Ogg / Opus：Ogg 页捕获模式（RFC 3533；Opus 唯一文件封装即 Ogg，RFC 7845）。
        "ogg" | "opus" => data.starts_with(b"OggS"),
        // MP3：ID3v2 标签起始，或 MPEG 音频帧同步（首字节 FF 且次字节高 3 位全 1）。
        "mp3" => {
            data.starts_with(b"ID3")
                || (data.len() >= 2 && data[0] == 0xFF && (data[1] & 0xE0) == 0xE0)
        }
        // MP4 / M4A：ISO-BMFF 首盒恒为 `ftyp`（盒 = 4 字节长度 + 4 字节类型）。
        "mp4" | "m4a" => data.len() >= 12 && data.get(4..8) == Some(b"ftyp"),
        // MOV：现代 QuickTime 以 `ftyp` 起始；QuickTime 2000 之前的 `.mov` 无 `ftyp` 盒、直接以
        // 顶层原子起始（兼容面——原子类型是 QuickTime 文件格式规范定义的固定 4 字节类型码）。
        "mov" => {
            let head = data.get(4..8);
            (data.len() >= 12 && head == Some(b"ftyp"))
                || [b"moov", b"mdat", b"wide", b"free", b"skip", b"pnot"]
                    .iter()
                    .any(|atom| head == Some(*atom))
        }
        // WebM：EBML 头元素 ID（WebM = Matroska 子集，同头；不解析 DocType）。
        "webm" => data.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        _ => true, // 白名单外扩展名由调用方（kind 白名单）拦截
    }
}

#[cfg(test)]
mod content_type_tests {
    use super::{content_type_for, validate_magic};
    use crate::models::FileTableKind;

    /// 下载/预览内容类型：视频族 MUST 非 `octet-stream`——用户报「视频点击后是下载的」即因缺项
    /// 退化为 octet-stream（前端 blob 预览随类型走 ⇒ 只能下载）。
    #[test]
    fn video_and_image_extensions_have_real_content_types() {
        for (name, expect) in [
            ("a.mp4", "video/mp4"),
            ("a.mov", "video/mp4"),
            ("a.webm", "video/webm"),
            ("a.mkv", "video/webm"),
            ("a.avi", "video/x-msvideo"),
            ("a.gif", "image/gif"),
            ("a.webp", "image/webp"),
            ("a.heic", "image/heic"),
            ("a.tiff", "image/tiff"),
            ("a.csv", "text/csv"),
            ("a.json", "application/json"),
            (
                "a.pptx",
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            ),
        ] {
            assert_eq!(content_type_for(name), expect, "{name} 内容类型");
        }
        assert_eq!(content_type_for("a.unknownext"), "application/octet-stream");
    }

    /// Office 容器 magic：pptx/xlsm/ods = ZIP 头、ppt = OLE 头（此前落 `_ => true` 免检兜底）。
    #[test]
    fn office_magic_is_enforced() {
        let zip = b"PK\x03\x04rest";
        let ole = [0xD0u8, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        assert!(validate_magic("pptx", zip));
        assert!(validate_magic("xlsm", zip));
        assert!(validate_magic("ods", zip));
        assert!(validate_magic("ppt", &ole));
        assert!(!validate_magic("pptx", b"not-a-zip"));
        assert!(!validate_magic("ppt", b"not-ole"));
    }

    /// 音频族内容类型（MIME 单源 = `content_type_for`）：此前无音频映射 ⇒ 退化为
    /// `application/octet-stream`，前端只能下载；视频族三项已存在，一并钉住。
    #[test]
    fn audio_extensions_have_real_content_types() {
        for (name, expect) in [
            ("voice.wav", "audio/wav"),
            ("voice.ogg", "audio/ogg"),
            ("voice.opus", "audio/ogg"),
            ("voice.m4a", "audio/mp4"),
            ("voice.mp3", "audio/mpeg"),
            ("clip.mp4", "video/mp4"),
            ("clip.mov", "video/mp4"),
            ("clip.webm", "video/webm"),
        ] {
            assert_eq!(content_type_for(name), expect, "{name} 内容类型");
        }
    }

    /// 音视频容器 magic（此前落 `_ => true` 免检兜底）：8 个新扩展名全部有固定签名判据，
    /// 伪造扩展名 MUST 被拒；`.mov` 保留 QuickTime 旧式顶层原子兼容面。
    #[test]
    fn audio_video_magic_is_enforced() {
        // 各容器最小合法头
        let wav: &[u8] = b"RIFF\x24\x00\x00\x00WAVEfmt ";
        let ogg: &[u8] = b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00";
        let mp3_id3: &[u8] = b"ID3\x03\x00\x00\x00\x00\x00\x00";
        let mp3_sync: &[u8] = &[0xFF, 0xFB, 0x90, 0x64, 0x00, 0x00];
        let ftyp: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2";
        let webm: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3, 0x01, 0x00, 0x00, 0x00];

        // 正例：各容器真实头
        for (ext, data) in [
            ("wav", wav),
            ("ogg", ogg),
            ("opus", ogg),
            ("mp3", mp3_id3),
            ("mp3", mp3_sync),
            ("mp4", ftyp),
            ("m4a", ftyp),
            ("mov", ftyp),
            ("webm", webm),
        ] {
            assert!(validate_magic(ext, data), ".{ext} 合法头应通过");
        }
        // `.mov` 兼容面：QuickTime 2000 之前的旧式顶层原子（无 ftyp 首盒）MUST 放行
        for atom in [b"moov", b"mdat", b"wide", b"free", b"skip", b"pnot"] {
            let mut data = b"\x00\x00\x00\x08".to_vec();
            data.extend_from_slice(atom);
            assert!(
                validate_magic("mov", &data),
                ".mov 旧式原子 {} 应放行",
                String::from_utf8_lossy(atom)
            );
        }

        // 负例：纯文本内容冒充 8 个扩展名 ⇒ 全拒
        for ext in ["wav", "ogg", "opus", "m4a", "mp3", "mp4", "mov", "webm"] {
            assert!(
                !validate_magic(ext, b"plain text, not a media container"),
                ".{ext} 文本内容应拒"
            );
        }
        // RIFF 非 WAVE（AVI 形态）/ 截断
        assert!(!validate_magic("wav", b"RIFF\x24\x00\x00\x00AVI LIST"));
        assert!(!validate_magic("wav", b"RIFF\x24\x00\x00\x00WAV"));
        // 非帧同步：首字节非 FF / 次字节高 3 位非全 1
        assert!(!validate_magic("mp3", &[0xFE, 0xFF, 0x00, 0x00]));
        assert!(!validate_magic("mp3", &[0xFF, 0x1F, 0x00, 0x00]));
        // ftyp 偏移错位（偏移 4 为 moov）；mp4 / m4a 不放宽旧式原子；ftyp 盒截断（< 12）
        assert!(!validate_magic("mp4", b"\x00\x00\x00\x0Cmoovftyp"));
        assert!(!validate_magic("mp4", b"\x00\x00\x00\x0Cmoov"));
        assert!(!validate_magic("m4a", b"\x00\x00\x00\x0Cmoov"));
        assert!(!validate_magic("mp4", b"\x00\x00\x00\x0Cftyp"));
        // `.mov` 未知顶层原子 / 原子头截断
        assert!(!validate_magic("mov", b"\x00\x00\x00\x08junk"));
        assert!(!validate_magic("mov", b"\x00\x00\x00\x08moo"));
        // EBML 头错 / Ogg 捕获模式错
        assert!(!validate_magic("webm", &[0x1A, 0x45, 0xDF, 0xA4, 0x00]));
        assert!(!validate_magic("ogg", b"OggX\x00\x02"));
        assert!(!validate_magic("opus", b"OpusHead"));
    }

    /// Document 白名单成员：8 个新扩展名归 Document（不新增 kind），其余 kind 白名单不变；
    /// 既有 22 个 document 扩展名逐字保留。
    #[test]
    fn av_extensions_belong_to_document_kind_only() {
        let document = FileTableKind::Document.allowed_extensions();
        for ext in ["wav", "ogg", "opus", "m4a", "mp3", "mp4", "mov", "webm"] {
            assert!(document.contains(&ext), "Document 白名单须含 {ext}");
            for kind in [
                FileTableKind::Image,
                FileTableKind::Avatar,
                FileTableKind::Package,
                FileTableKind::Versioned,
            ] {
                assert!(
                    !kind.allowed_extensions().contains(&ext),
                    "{kind:?} 白名单不应含 {ext}"
                );
            }
        }
        // 既有 22 个逐字不变（逐字集合正本 = `file-storage :: file-storage-upload-limits`）
        for ext in [
            "pdf", "png", "jpg", "jpeg", "doc", "docx", "xls", "xlsx", "xlsm", "ods", "ppt",
            "pptx", "txt", "md", "markdown", "csv", "tsv", "json", "log", "yaml", "yml", "xml",
        ] {
            assert!(document.contains(&ext), "既有扩展名 {ext} 须保留");
        }
        assert_eq!(document.len(), 30, "22 既有 + 8 音视频");
    }
}
