#!/usr/bin/env bash
# outbound-credential-bootstrap.sh — 出向凭据 dev 自动供给（仓库通用，任何开发机开箱即用）
#
# 为什么：`isahl_auth.outbound_client.app_secret_enc` 是 AES-256-GCM 密文（密钥 = 进程环境
# `OUTBOUND_ENC_KEY`，32B base64）。两个常见失效态都会让页面「加载失败」：
#   ① 进程环境缺 `OUTBOUND_ENC_KEY` ⇒ `内部错误：OUTBOUND_ENC_KEY 未设置：无法解密出向凭据`；
#   ② 行内密文缺失/是明文脏数据/是他机密钥密文 ⇒ 解密失败或被装载拒绝。
# 历史上这两态都要人工补，且补的命令默认落到 `aliothstudio_dev`（非 ns 库）⇒ 别人照做必失败。
# 本片段把「密钥缺失即本机生成 + 密文就地补齐」收敛为 dev 启动链的自动步骤（无需人工）。
#
# 用法（source 后调用；调用方 MUST 检查返回值）：
#   source "${PROJECT_ROOT}/scripts/lib/outbound-credential-bootstrap.sh"
#   ensure_outbound_credentials "$NAMESPACE" || exit 1        # env 文件默认 Deploy/{ns}/.env
#   ensure_outbound_credentials "$NAMESPACE" "$OPEN_ENV" || exit 1
#
# 语义（幂等；本文件 MUST NOT 覆盖调用方的通用变量——一律 OCB_ 前缀）：
#   1. env 文件缺 `OUTBOUND_ENC_KEY` ⇒ `openssl rand -base64 32` 追加；缺 `OUTBOUND_APP_SECRET`
#      ⇒ 本机 dev 占位追加；缺 `OUTBOUND_RUNTIME_MODE` ⇒ 追加 `production`（`outbound-client`
#      构造 fail-closed：未设置/非法值一律报错，无隐式默认）。既有非空值**永不覆盖**，重复执行
#      不重复追加。三者随即 export（BE 子进程继承——Open/.env 面不放这些键，靠继承面供到门户后端）。
#   2. 目标库取自该 env 文件的 `DATABASE_URL`（回退进程环境）；**均缺失即报错**，MUST NOT
#      默认 `aliothstudio_dev`（历史事故：供给落到错误的库）。
#   3. 对该库 `isahl_auth.outbound_client` 中 `enabled=TRUE AND deleted_at IS NULL` 的每一行，
#      由 `scripts/db/provision-outbound-credential.ts --all-enabled` 就地补齐/重加密密文
#      （已是本机可解密的 enc: 幂等跳过；表缺失 = 模型未发布 → 跳过）。
#   4. 任一失败 ⇒ 返回非零（fail-loud，调用方 MUST NOT 静默继续）。
#
# 机密边界：生成的密钥只写本机 env 文件（`Deploy/{ns}/.env`，gitexclude 面），MUST NOT 入 git
# （含种子/示例/fixture）；本文件本身不含任何密文。

# 路径定位（不依赖 CWD）；OCB_ 前缀防 clobber 调用方变量
OCB_SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OCB_PROJECT_ROOT="$(cd "${OCB_SCRIPT_DIR}/../.." && pwd)"

ocb__info() { printf '[outbound] %s\n' "$*"; }
ocb__warn() { printf '[outbound] WARN: %s\n' "$*" >&2; }
ocb__err() { printf '[outbound] ERROR: %s\n' "$*" >&2; }

# ocb__env_get <file> <key> —— 取 env 文件里该键的值（后出现的行生效，与 `source` 一致）
ocb__env_get() {
    local f="$1" k="$2" v
    [ -f "$f" ] || return 1
    v="$(grep -E "^${k}=" "$f" 2>/dev/null | tail -1 | cut -d= -f2- || true)"
    if [ -n "$v" ]; then printf '%s' "$v"; return 0; fi
    return 1
}

# ocb__env_ensure <file> <key> <value> —— 仅当该键缺失/为空时追加一行（幂等，绝不覆盖既有真值）
ocb__env_ensure() {
    local f="$1" k="$2" v="$3"
    if ocb__env_get "$f" "$k" >/dev/null 2>&1; then return 0; fi
    printf '\n# 出向凭据 dev 自愈（scripts/lib/outbound-credential-bootstrap.sh；本地生成，MUST NOT 入 git）\n%s=%s\n' "$k" "$v" >> "$f"
}

# ensure_outbound_credentials <ns> [env-file]
ensure_outbound_credentials() {
    local ns="${1:-${NAMESPACE:-}}" env_file="${2:-}"
    if [ -z "$ns" ]; then
        ocb__err "缺少 namespace（用法: ensure_outbound_credentials <ns> [env-file]）"
        return 2
    fi
    if [ -z "$env_file" ]; then
        env_file="${OCB_PROJECT_ROOT}/Deploy/${ns}/.env"
    fi
    if [ ! -f "$env_file" ]; then
        ocb__err "env 文件缺失：${env_file}"
        return 2
    fi
    local missing=""
    local bin
    for bin in openssl psql bun; do
        command -v "$bin" >/dev/null 2>&1 || missing="${missing} ${bin}"
    done
    if [ -n "$missing" ]; then
        ocb__err "工具缺失：${missing# }（生成密钥 / 供给密文需要）"
        return 2
    fi

    # 1) 主密钥 + 明文占位（缺失即本机生成；既有非空值不覆盖）
    local key secret
    key="$(ocb__env_get "$env_file" OUTBOUND_ENC_KEY || true)"
    if [ -z "$key" ]; then
        key="$(openssl rand -base64 32)"
        ocb__env_ensure "$env_file" OUTBOUND_ENC_KEY "$key"
        ocb__info "OUTBOUND_ENC_KEY 缺失 → 已本机生成 32B base64 并写入 ${env_file}（本地机密，不入 git）"
    fi
    secret="$(ocb__env_get "$env_file" OUTBOUND_APP_SECRET || true)"
    if [ -z "$secret" ]; then
        secret="dev-outbound-$(openssl rand -hex 16)"
        ocb__env_ensure "$env_file" OUTBOUND_APP_SECRET "$secret"
        ocb__info "OUTBOUND_APP_SECRET 缺失 → 已本机生成 dev 占位并写入 ${env_file}"
    fi
    export OUTBOUND_ENC_KEY="$key"
    export OUTBOUND_APP_SECRET="$secret"

    # 1bis) 出向运行模式（非机密）：`outbound-client` 构造 fail-closed——未设置/非法值一律报错
    # （production|mock，无隐式默认）。缺失 ⇒ 追加 production（既有非空值不覆盖），随即 export
    # 供 BE 子进程继承。
    if [ -z "$(ocb__env_get "$env_file" OUTBOUND_RUNTIME_MODE || true)" ]; then
        ocb__env_ensure "$env_file" OUTBOUND_RUNTIME_MODE "production"
        ocb__info "OUTBOUND_RUNTIME_MODE 缺失 → 已写入 production（出向构造 fail-closed 需显式模式）"
    fi
    export OUTBOUND_RUNTIME_MODE="$(ocb__env_get "$env_file" OUTBOUND_RUNTIME_MODE || true)"

    # 2) 目标库：env 文件 → 进程环境 → 报错（MUST NOT 默认 dev 库）
    local db_url db_name
    db_url="$(ocb__env_get "$env_file" DATABASE_URL || true)"
    if [ -z "$db_url" ]; then db_url="${DATABASE_URL:-}"; fi
    if [ -z "$db_url" ]; then
        ocb__err "取自 ${env_file} 与进程环境的 DATABASE_URL 均缺失——拒绝默认 aliothstudio_dev（历史事故：供给落到错误的库）"
        return 2
    fi
    db_name="${db_url%%\?*}"
    db_name="${db_name##*/}"

    # 3) 就地补齐/重加密 enabled 行（唯一实现 = provision-outbound-credential.ts --all-enabled）
    local tool="${OCB_PROJECT_ROOT}/scripts/db/provision-outbound-credential.ts"
    if [ ! -f "$tool" ]; then
        ocb__err "供给工具缺失：${tool}"
        return 2
    fi
    ocb__info "供给出向凭据（库=${db_name}，env=${env_file}）"
    if ! bun "$tool" --all-enabled --env-file "$env_file" --database-url "$db_url"; then
        ocb__err "出向凭据供给失败（库=${db_name}）——出向功能将不可用；MUST NOT 静默继续"
        return 1
    fi
    return 0
}
