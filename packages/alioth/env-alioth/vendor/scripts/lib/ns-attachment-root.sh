#!/bin/bash
# ns-attachment-root.sh — 附件落盘根的**shell 侧单源**（change `align-portal-attachment-root`）。
#
# 为什么需要它：平台（Gateway /api/files 本地后端）不可配 env（活规约
# `file-manager::config-single-source`：MUST NOT 提供 `LOCAL_FILE_STORAGE_ROOT` 等环境变量路径），
# 其解析序 = `zc_id_stor-plc-path.url` → `settings.base_path` → 固定字面
# `framework_file_manager::DEFAULT_LOCAL_ROOT`（`./data/local-files`，**相对进程 CWD**）；
# 而启动器把 Gateway 的 CWD 钉在 `${PROJECT_ROOT}/Deploy/${ns}`
# （`scripts/gateway/start.sh` 的 `cd "${DEPLOY_KEYS_DIR}"`）。
#
# ⇒ 部署形态的**平台解析根** = `${deploy_ns}/data/local-files`；门户（OpenActivity）的
# `OA_DOCUMENT_ATTACHMENT_ROOT` MUST 物化为该根的**绝对路径**，否则两侧各写各的树
# （线上实测：元数据可读、字节 `LocalBackend::get` key not found → `GET /api/files/{id}` 404
# `File(id=0)` → 附件在平台看不到）。
#
# 与 Rust 常量的同源判据 = `scripts/check/check-portal-attachment-root.ts`（断言两处字面量相等）。
# 本文件 MUST NOT 被复制出第二份默认根字面量；消费方一律 source 本文件。

# shellcheck disable=SC2034  # 供 source 方使用
NS_ATTACHMENT_DEFAULT_ROOT="./data/local-files"

# ns_attachment_root_expected <deploy_ns_dir> —— 部署形态下平台解析出的存储根（绝对路径）。
# 入参 = `Deploy/{ns}` 目录（可为符号链接；调用方负责保证其为绝对路径）。
ns_attachment_root_expected() {
    printf '%s/data/local-files' "${1%/}"
}
