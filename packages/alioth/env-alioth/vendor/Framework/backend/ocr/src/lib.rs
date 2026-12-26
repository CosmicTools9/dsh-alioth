//! ocr — Framework 基础能力：OCR sidecar 客户端、准确率优先选路、失败可见。
//!
//! 配置源 = `isahl."zc_id_prot-env_config"` code `integration:ocr`（复用 `env_config`）。
//! 契约 = `Pre-Proc/WZ/tools/ocr-sidecar-rs/README.md`（`/capabilities` + `/recognize`）。

mod client;

pub use client::*;
