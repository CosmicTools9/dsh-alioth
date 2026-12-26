//! 确定性 ZIP 生成（`cta-evidence-package/v1` 固定参数）。
//!
//! 固定项（design D7；与 [`super::verification`] 的核验判据一一对应）：
//! - 成员按 UTF-8 路径字节序**升序**写入（无目录条目）；
//! - 条目时间戳固定 DOS 1980-01-01 00:00:00（不写当前时间）；
//! - 权限固定 `0o600`（Unix 模式，普通文件类型）；
//! - 压缩固定 `DEFLATED`（zip crate 默认级别 6）；
//! - 不写注释/额外字段/随机值；同一成员集两次生成 MUST 字节相同。

use std::io::{Cursor, Write};

use common::AliothError;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

use super::manifest::MemberInput;

/// 固定条目时间戳（DOS 1980-01-01 00:00:00 = zip crate `DateTime::default()`）。
fn fixed_timestamp() -> DateTime {
    DateTime::default()
}

/// 固定条目权限（仅权限位；`unix_permissions` 由 crate 组装文件类型位）。
const FIXED_UNIX_MODE: u32 = 0o600;

/// 生成确定性 ZIP 字节（`members` MUST 已按路径排序；本函数再校验一次顺序）。
pub fn write_zip(members: &[MemberInput]) -> Result<Vec<u8>, AliothError> {
    for pair in members.windows(2) {
        if pair[1].path.as_bytes() < pair[0].path.as_bytes() {
            return Err(AliothError::Internal(format!(
                "证据包成员顺序漂移：{} 在 {} 之后（生成器要求路径升序）",
                pair[1].path, pair[0].path
            )));
        }
    }
    let mut buffer = Cursor::new(Vec::<u8>::new());
    {
        let mut writer = ZipWriter::new(&mut buffer);
        for member in members {
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .last_modified_time(fixed_timestamp())
                .unix_permissions(FIXED_UNIX_MODE);
            writer
                .start_file(member.path.as_str(), options)
                .map_err(|error| AliothError::Internal(format!("ZIP 成员写入失败：{error}")))?;
            writer
                .write_all(&member.content)
                .map_err(|error| AliothError::Internal(format!("ZIP 内容写入失败：{error}")))?;
        }
        writer
            .finish()
            .map_err(|error| AliothError::Internal(format!("ZIP 收尾失败：{error}")))?;
    }
    Ok(buffer.into_inner())
}

/// 打包后的完整渲染结果（封存与下载共用；不持久化 ZIP 字节）。
#[derive(Debug, Clone)]
pub struct RenderedPackage {
    /// 最终 ZIP 字节（按需生成，封存核验后即释放）。
    pub zip: Vec<u8>,
    /// 规范化内容摘要。
    pub content_digest: String,
    /// ZIP 字节摘要。
    pub package_digest: String,
    /// manifest JSON 字节（作为附件持久化，下载时用于重建）。
    pub manifest_json: Vec<u8>,
    /// 回执 JSON 字节（包含 `packageDigest`）。
    pub receipt_json: Vec<u8>,
}
