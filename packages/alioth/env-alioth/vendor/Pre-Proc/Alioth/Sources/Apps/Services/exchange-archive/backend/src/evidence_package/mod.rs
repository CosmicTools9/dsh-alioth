//! `cta-evidence-package/v1` 独立核验库。
//!
//! 本模块只接受证据包字节与可选回执，不连接业务数据库、不依赖案件/选材模型、
//! 不执行包内任何脚本或 HTML。结论边界（design D7）：
//!
//! - 提供回执且包号、版本、`contentDigest`、`packageDigest` 全部一致 → `Verified`；
//! - 无回执但包内自洽 → `InternalConsistent`（**不得**据此声称来源可信）；
//! - 任一成员篡改/缺失/多余、重复或危险路径、保管链断链、双哈希不符 → `Failed`。
//!
//! `manifest.json` 不参与 `contentDigest`（不能包含自身哈希），也不在包内记录
//! `packageDigest`（ZIP 字节在写入后才最终确定）；`packageDigest` 由回执承载并与
//! 实际 ZIP 字节比对。

pub mod manifest;
pub mod service;
mod verification;
pub mod zip_writer;

pub use verification::{
    content_digest, verify_package, CustodyRecord, DigestMember, PackageManifest, PackageMember,
    Receipt, VerificationIssue, VerificationReport, VerificationStatus, FORMAT_VERSION,
};
