#!/bin/bash
# ensure-meta-jwt-keys.sh — Meta JWT 密钥对的幂等生成与 env 供给（唯一实现，多启动链共用）。
#
# 为什么：`JwtConfig::from_env` fail-loud（change remove-meta-superuser-role 收口 HEAD 既存
# 明文回退私钥）⇒ 所有 Meta 后端启动链（scripts/dev/dev-meta.sh、Meta/backend/.mise.toml
# dev 任务、scripts/env/start.sh、scripts/meta/deploy.sh 打包）MUST 先经本函数供给
# `META_JWT_PRIVATE_KEY_PATH`；密钥对缺任一（fresh checkout / 半套密钥）时生成 EC P-256
# 对到 `Meta/jwt/`（私钥 600，不入 Git）。
# 显式供给优先：`META_JWT_PRIVATE_KEY`（inline PEM）或已设的 `_PATH` 不被覆盖
# （`load_private_key` 优先级：inline `_KEY` > `_PATH`）；顺带 unset 对称禁键 `JWT_SECRET`。
ensure_meta_jwt_keys() {
    local root dir
    root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
    dir="${root}/Meta/jwt"
    mkdir -p "$dir"
    if [ ! -f "${dir}/meta_jwt_private.pem" ] || [ ! -f "${dir}/meta_jwt_public.pem" ]; then
        echo "⚠️  Meta JWT keys not found, generating in ${dir}..."
        openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 \
            -outform PEM -out "${dir}/meta_jwt_private.pem" 2>/dev/null
        openssl pkey -in "${dir}/meta_jwt_private.pem" -pubout \
            -outform PEM -out "${dir}/meta_jwt_public.pem" 2>/dev/null
        chmod 600 "${dir}/meta_jwt_private.pem"
        echo "✓ Meta EC P-256 key pair generated"
    fi
    if [ -z "${META_JWT_PRIVATE_KEY:-}" ] && [ -z "${META_JWT_PRIVATE_KEY_PATH:-}" ]; then
        export META_JWT_PRIVATE_KEY_PATH="${dir}/meta_jwt_private.pem"
        export META_JWT_PUBLIC_KEY_PATH="${dir}/meta_jwt_public.pem"
    fi
    # Unset JWT_SECRET to prevent symmetric fallback
    unset JWT_SECRET 2>/dev/null || true
}
