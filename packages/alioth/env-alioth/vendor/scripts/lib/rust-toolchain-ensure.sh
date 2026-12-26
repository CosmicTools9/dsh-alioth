#!/usr/bin/env bash
# rust-toolchain-ensure.sh — 预装根 `rust-toolchain.toml` 钉住的 Rust 工具链（串行、幂等）
#
# 背景（2026-11-12 盒上实证）：新仓库首次 `build-ns.sh` 触发 rustup 同步；并发 rustup 进程
# 争用同一 `~/.rustup/downloads` 目录 ⇒ `component download failed ... rename ... No such file
# or directory`，整轮构建中止。预装一次即可让构建期的 cargo 不再自行同步。
#
# 语义：只负责「装好」；版本真相源 = 根 `rust-toolchain.toml`（本文件 MUST NOT 复制版本号）。
# 非 rustup 管理（发行版 cargo / 交叉环境）⇒ no-op，交给 cargo 原生报错。
#
# 用法：source 后调用 `alioth_ensure_rust_toolchain [project_root]`

alioth_ensure_rust_toolchain() {
    local root="${1:-${PROJECT_ROOT:-$(pwd)}}"
    local pin_file="${root}/rust-toolchain.toml"
    local channel rustup_bin=""

    [ -f "$pin_file" ] || return 0
    channel="$(sed -n -E 's/^[[:space:]]*channel[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' "$pin_file" 2>/dev/null | head -1)"
    [ -n "$channel" ] || return 0

    if command -v rustup >/dev/null 2>&1; then
        rustup_bin="$(command -v rustup)"
    elif [ -x "${HOME}/.cargo/bin/rustup" ]; then
        rustup_bin="${HOME}/.cargo/bin/rustup"
    fi
    [ -n "$rustup_bin" ] || return 0

    if "$rustup_bin" toolchain list 2>/dev/null | grep -q "^${channel}-"; then
        return 0
    fi

    echo "  [toolchain] 预装钉住工具链 ${channel}（串行；避免构建期并发 rustup 同步竞态）"
    if ! "$rustup_bin" toolchain install "$channel" --profile default; then
        echo "  [toolchain] ❌ 工具链安装失败：${channel}" >&2
        echo "             可设置 RUSTUP_DIST_SERVER 指向镜像（如 http://mirror.isahl.com:6464/rust）后重试" >&2
        return 1
    fi
}
