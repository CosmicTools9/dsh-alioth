#!/usr/bin/env bash
# frontend-fingerprint.sh — 前端构建**内容**指纹（唯一实现；替代 mtime 判据）
#
# 事故（2026-11-18 盒子）：模块 dist 由历史部署/rsync 带入并保留 mtime，源码 mtime 更旧
# ⇒ `build-ns.sh` 判「已是最新」跳过重建；Gateway FE 又未重打 ⇒ 线上长期运行旧包。
# mtime 在「复制/打包/共享 checkout」下不可信，判据 MUST 是构建输入的内容指纹。
#
# 域：
#   shared = 平台共享前端面（Framework/frontend 源码 + workspace/lock）——模块与 Gateway 共用
#   module = 单个模块 frontend 树（排除 node_modules/dist/.vite/coverage）
# 指纹算法与 scripts/lib/src-fingerprint.sh 同构：路径序稳定 → 内容流 → sha256。

frontend_sha_tool() {
    if command -v sha256sum >/dev/null 2>&1; then
        printf 'sha256sum'
    elif command -v shasum >/dev/null 2>&1; then
        printf 'shasum -a 256'
    else
        printf 'openssl dgst -sha256'
    fi
}

_frontend_hash_stream() {
    # stdin → 十六进制摘要
    local tool
    tool="$(frontend_sha_tool)"
    case "$tool" in
        sha256sum) sha256sum | awk '{print $1}' ;;
        "shasum -a 256") shasum -a 256 | awk '{print $1}' ;;
        *) openssl dgst -sha256 | awk '{print $NF}' ;;
    esac
}

_frontend_stream_files() {
    # $@ = roots；输出稳定序的「路径 + 内容」流
    local root
    for root in "$@"; do
        [ -d "$root" ] || continue
        find "$root" -type f \
            -not -path '*/node_modules/*' -not -path '*/dist/*' \
            -not -path '*/.vite/*' -not -path '*/coverage/*' \
            -not -path '*/test-results/*' -not -path '*/.git/*' \
            -print 2>/dev/null
    done | LC_ALL=C sort | while IFS= read -r f; do
        printf '%s\n' "$f"
        cat "$f" 2>/dev/null || true
    done
}

# frontend_shared_fingerprint <repo_root>
frontend_shared_fingerprint() {
    local repo_root="${1:?repo_root}"
    local roots=("$repo_root/Framework/frontend")
    local extra=()
    [ -f "$repo_root/pnpm-lock.yaml" ] && extra+=("$repo_root/pnpm-lock.yaml")
    [ -f "$repo_root/pnpm-workspace.yaml" ] && extra+=("$repo_root/pnpm-workspace.yaml")
    {
        _frontend_stream_files "${roots[@]}"
        local f
        for f in "${extra[@]}"; do
            printf '%s\n' "$f"
            cat "$f"
        done
    } | _frontend_hash_stream
}

# frontend_module_fingerprint <repo_root> <module_frontend_dir>
frontend_module_fingerprint() {
    local repo_root="${1:?repo_root}"
    local fe_dir="${2:?module_frontend_dir}"
    _frontend_stream_files "$fe_dir" | _frontend_hash_stream
}

# frontend_modules_digest <repo_root> <ns>
# 所有模块 dist 产物（single-spa.es.js）的路径+内容摘要——Gateway FE 必须与之一致。
frontend_modules_digest() {
    local repo_root="${1:?repo_root}" ns="${2:?ns}"
    local base="$repo_root/Pre-Proc/$ns/Sources/Apps/Modules"
    {
        [ -d "$base" ] && find "$base" -type f -path '*/frontend/dist/single-spa.es.js' -print 2>/dev/null \
            | LC_ALL=C sort \
            | while IFS= read -r f; do
                printf '%s\n' "$f"
                cat "$f"
            done
    } | _frontend_hash_stream
}

# frontend_write_stamp <stamp_file> <shared_fp> <module_fp>
frontend_write_stamp() {
    local stamp="$1" shared="$2" module="$3"
    mkdir -p "$(dirname "$stamp")"
    printf 'shared=%s\nmodule=%s\n' "$shared" "$module" >"$stamp"
}

# frontend_stamp_matches <stamp_file> <shared_fp> <module_fp>
frontend_stamp_matches() {
    local stamp="$1" shared="$2" module="$3"
    [ -f "$stamp" ] || return 1
    [ "$(sed -n 's/^shared=//p' "$stamp" | head -1)" = "$shared" ] || return 1
    [ "$(sed -n 's/^module=//p' "$stamp" | head -1)" = "$module" ] || return 1
    return 0
}
