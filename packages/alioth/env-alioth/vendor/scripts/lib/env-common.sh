#!/usr/bin/env bash
# env-common.sh — 非开发环境（pre/prod）启动共享库
# 被 scripts/pre/start.sh 和 scripts/prod/start.sh source
# 提供 nohup 后台启动模式 + 端口发现 + PID 管理

set -euo pipefail
# ── 路径定位（不依赖 CWD） ─────────────────────────────
# 本库自身锚点用**局部**变量：MUST NOT 覆盖调用方的 SCRIPT_DIR/PROJECT_ROOT。
# 语义基准 = **仓根**（本库内部一律走 `${PROJECT_ROOT}/Framework|Meta|scripts|logs`），
# 调用方（scripts/pre|prod/start.sh）已把 PROJECT_ROOT 设为仓根 ⇒ 此处只在其未设时兜底。
# 原实现无条件覆盖（`PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"` = <repo>/scripts）⇒
# 调用方后续 `${PROJECT_ROOT}/scripts/lib/...` 解析成 scripts/scripts/...，pre/prod 启动链整条从死
# （实测 scripts/pre/start.sh --help 在第一处 source 即 404）。
EC_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LIB_DIR="$EC_LIB_DIR"
PROJECT_ROOT="${PROJECT_ROOT:-$(cd "${EC_LIB_DIR}/../.." && pwd)}"

# ── 颜色（被 source 后也生效） ─────────────────────────────
# 单源：scripts/lib/ansi.sh（tty 门控；非 tty/管道自动素色）
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/ansi.sh"
ANSI_TAG='[env]'


# ── 加载 mise 环境 ────────────────────────────────────────
if command -v mise &>/dev/null; then
    eval "$(mise env)" 2>/dev/null || true
fi

# ── 端口释放 ──────────────────────────────────────────────
# 契约：成功 = 函数返回后该端口**确无监听**；释放不掉 MUST 非零返回（调用方据此 fail-loud）。
# 原实现三处静默：① 缺 lsof 时命令替换空值 ⇒ 当作「无占用」直接放行；② 只 kill 一次；
# ③ 不复查。后果 = 组件启动时才 AddrInUse，而启动器/晋升仍报成功
# （2026-11-02 实测：pre 晋升时 Meta FE 的 49494 被 dev `pnpm dev` 占用未被清，preview
#  exit 1，promote 仍写回执 rc=0）。
free_port() {
    local port="${1:-}"
    [ -z "$port" ] && return 0
    if ! command -v lsof >/dev/null 2>&1; then
        echo "free_port: 缺 lsof，无法确认端口 ${port} 已释放（拒绝静默继续）" >&2
        return 1
    fi
    local pids pid
    pids="$(lsof -ti ":$port" 2>/dev/null || true)"
    [ -z "$pids" ] && return 0
    for pid in $pids; do kill "$pid" 2>/dev/null || true; done
    sleep 1
    pids="$(lsof -ti ":$port" 2>/dev/null || true)"
    for pid in $pids; do kill -9 "$pid" 2>/dev/null || true; done
    sleep 1
    if lsof -ti ":$port" >/dev/null 2>&1; then
        echo "free_port: 端口 ${port} 仍被占用（pid: $(lsof -ti ":$port" | tr '\n' ' ')）——拒绝静默继续" >&2
        return 1
    fi
    return 0
}

# ── 从 .mise.toml 解析 SERVER_ADDR ─────────────────────────
# 解析工具 MUST 为 POSIX（BSD grep 无 -P：/usr/bin/grep -oP 报 `invalid option -- P`，
# 真机 macOS 上原实现恒失败 ⇒ 端口静默回落默认值）。
parse_mise_server_addr() {
    local dir="${1:-}"
    [ -z "$dir" ] && return 1
    local toml="${dir}/.mise.toml"
    [ ! -f "$toml" ] && return 1
    local addr
    addr="$(sed -n -E 's/^[[:space:]]*SERVER_ADDR[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' "$toml" 2>/dev/null | head -1)"
    [ -n "$addr" ] || return 1
    printf '%s' "$addr"
}

# ── 从 vite.config.ts 解析端口 ─────────────────────────────
parse_vite_port() {
    local dir="${1:-}"
    [ -z "$dir" ] && return 1
    local config="${dir}/vite.config.ts"
    [ ! -f "$config" ] && config="${dir}/vite.config.js"
    [ ! -f "$config" ] && return 1
    local port
    port="$(sed -n -E 's/.*port:[[:space:]]*([0-9]+).*/\1/p' "$config" 2>/dev/null | head -1)"
    [ -n "$port" ] || return 1
    printf '%s' "$port"
}

# ── 构建所有后端（--release） ──────────────────────────────
# 目标目录一律经映射（scripts/lib/cargo-target-dirs.sh）：Framework/SSO 是 root workspace
# 成员 ⇒ 用途 check；Meta 独立 workspace ⇒ 用途 meta。MUST NOT 依赖 cwd 默认推导。
build_all_backends() {
    # sccache 编译缓存接线（唯一实现 = scripts/lib/sccache.sh；幂等、fail-soft，未安装不阻断构建）
    # shellcheck source=scripts/lib/sccache.sh
    source "${LIB_DIR}/sccache.sh"
    sccache_enable_if_available "env-common build_all_backends"
    log "构建所有后端服务（release 模式）..."
    # 本步 cd 落点 = Framework/backend，但该目录**没有** Cargo.toml/workspace 根 ⇒ cargo 上溯到
    # 仓库根 workspace ⇒ 实际编译**平台面全量**（Framework + SSO + Gateway lib +
    # OpenActivity），产物落用途 check。命名如实反映实际编译集：ns 二进制与组合根 gateway-host
    # 均不在此步（见下方 build-ns.sh）。
    log "root workspace（Framework + SSO + Gateway lib + OpenActivity）..."
    (cd "${PROJECT_ROOT}/Framework/backend" && env CARGO_TARGET_DIR="$(bash "${PROJECT_ROOT}/scripts/cargo-target.sh" check)" cargo build --workspace --release) || {
        err "root workspace 构建失败（包含 Framework / SSO / Gateway lib / OpenActivity）"
        exit 1
    }
    log "Meta/backend..."
    (cd "${PROJECT_ROOT}/Meta/backend" && env CARGO_TARGET_DIR="$(bash "${PROJECT_ROOT}/scripts/cargo-target.sh" meta)" cargo build --release --bin meta-backend) || {
        err "Meta/backend 构建失败"
        exit 1
    }
    log "SSO/backend..."
    (cd "${PROJECT_ROOT}/SSO/backend" && env CARGO_TARGET_DIR="$(bash "${PROJECT_ROOT}/scripts/cargo-target.sh" check)" cargo build --release) || {
        err "SSO/backend 构建失败"
        exit 1
    }
    log "Gateway/backend..."
    # canonical 入口（compilation capability `release-build-via-script`）：target 隔离
    # （--target-dir Deploy/{ns}/target）、feature 门控（--no-default-features --features
    # {ns},sso）、macOS 签名单点实现——三者只在 scripts/build-ns.sh 一处，本行不内联 cargo。
    # 生产口径不含 preproc-proxy（未认证反代 /preproc/*、/api/pre_proc/*）——该 feature
    # 仅 dev 形态需要，由 dev 任务显式追加（mise run -C Gateway/backend dev）。
    # NS 未设时默认 alioth（build-ns.sh 侧已做大小写归一，统一落 Deploy/Alioth/）。
    bash "${PROJECT_ROOT}/scripts/build-ns.sh" "${NS:-alioth}" release || {
        err "Gateway/backend 构建失败"
        exit 1
    }
    ok "所有后端构建完成"
}

# ── 构建所有前端 ──────────────────────────────────────────
build_all_frontends() {
    log "构建所有前端..."
    log "Framework/frontend..."
    (cd "${PROJECT_ROOT}/Framework/frontend" && pnpm run -r build) || {
        err "Framework/frontend 构建失败"
        exit 1
    }
    log "Meta/frontend..."
    (cd "${PROJECT_ROOT}/Meta/frontend" && pnpm build) || {
        err "Meta/frontend 构建失败"
        exit 1
    }
    log "Gateway/frontend..."
    # Gateway shell 是多 namespace 模板：vite.config 的 requireVitePort 要求 VITE_PORT（槽位 FE），
    # 非 production 时 requireViteNamespace 还要求 VITE_NAMESPACE ⇒ 裸 `pnpm build` 必失败
    # （实测 2026-09-27：`VITE_PORT 未设置或非法（当前 ""）`，pre/prod --build 整链因此断）。
    # 槽位唯一事实源 = Deploy/ports.conf（经 ns-ports.sh，与 dev 同槽位）；NODE_ENV=production
    # 与发布用途一致（并免去模板身份校验）。
    # shellcheck source=ns-name.sh
    source "${LIB_DIR}/ns-name.sh" 2>/dev/null || true
    # shellcheck source=ns-ports.sh
    source "${LIB_DIR}/ns-ports.sh" 2>/dev/null || true
    local _ns _fe
    _ns="$(ns_canon "${NS:-${NAMESPACE:-alioth}}" 2>/dev/null || echo "${NS:-${NAMESPACE:-alioth}}")"
    _fe="$(ns_port "$_ns" fe 2>/dev/null || true)"
    (cd "${PROJECT_ROOT}/Gateway/frontend" && \
        NODE_ENV=production VITE_PORT="${_fe:-${VITE_PORT:-41717}}" VITE_NAMESPACE="$_ns" pnpm build) || {
        err "Gateway/frontend 构建失败"
        exit 1
    }
    ok "所有前端构建完成"
}

# ── SYSTEM_CONFIG_ENC_KEY 初始化 ───────────────────────────
# 自包含 helper（PROJECT_ROOT 由调用方设定）
source "${LIB_DIR}/system-config-enc-key.sh"

# ── 层注册表按 ns 分区（唯一实现）──────────────────────────
# 契约：层实例的运行态产物（pid/log）MUST 按 ns 分区——文件名 = `<ns>.<tag>.{pid,log}`。
# 反例（2026-12-07 实测）：原实现把 tier 当主机单实例（`<tag>.pid`），`--stop` 遍历目录全层 kill
# ⇒ 晋升/启动任意 ns 都会杀掉同机其他 ns 的层实例（SE 被 AVIC-CAASEC 的 pre 晋升误杀）。
# 判据 = gate `ns-layer-registry-isolation`（scripts/check/check-ns-layer-registry.ts）；
# 规约 = ENVIRONMENT_SPEC §6.9「层注册表按 ns 分区」。
env_layer_key() {
    local ns="${NS_CANON:-}"
    if [ -z "$ns" ]; then
        echo "层注册表按 ns 分区：缺 NS_CANON——调用方 MUST 先解析 namespace（拒绝无 ns 的全层写/停）" >&2
        return 2
    fi
    printf '%s' "$ns"
}

# ── nohup 后台启动服务 ────────────────────────────────────
# 用法：nohup_start <log_tag> <work_dir> <env_file_path> <command...>
# 返回：通过 $NOHUP_PID 输出 PID
# 注册表键 = `<ns>.<tag>`（见上方 env_layer_key）；同机多 ns 并存时互不覆盖。
nohup_start() {
    local tag="$1"; shift
    local work_dir="$1"; shift
    local env_file="$1"; shift
    local key
    key="$(env_layer_key)" || exit 1
    local log_dir="${PROJECT_ROOT}/logs/${ENV_NAME}"
    mkdir -p "$log_dir"
    local log_file="${log_dir}/${key}.${tag}.log"
    local pid_file="${log_dir}/${key}.${tag}.pid"

    cd "$work_dir"

    # 加载解密环境变量
    if [ -f "$env_file" ]; then
        export $(grep -v '^\s*#' "$env_file" | grep -v '^\s*$' | xargs) 2>/dev/null || true
    fi

    log "启动 $tag → ${log_file}"

    # nohup 启动，stderr 也重定向到日志
    nohup "$@" > "$log_file" 2>&1 &
    local pid=$!
    echo "$pid" > "$pid_file"
    NOHUP_PID=$pid

    cd "$PROJECT_ROOT"
    ok "$tag 已启动 (PID: $pid)"
}

# ── 停止层服务（按 ns 收窄）────────────────────────────────
# 用法：stop_services <ns|--all>
#   <ns>    只停该 ns 的实例（注册表键前缀 `<ns>.`）——默认语义，MUST NOT 越界 kill 其他 ns；
#   --all   显式停整层（唯一合法全层收尾入口 = scripts/pre-prod/stop.sh，经 `--stop-all` 转发）。
# 空参数 MUST 失败：历史无参形态 = 全层 kill，正是跨 ns 误杀的根因（2026-12-07）。
stop_services() {
    local scope="${1:-}"
    local log_dir="${PROJECT_ROOT}/logs/${ENV_NAME}"
    if [ -z "$scope" ]; then
        echo "stop_services: MUST 指定 <ns> 或 --all（无参 = 全层 kill，已收窄；见 ENVIRONMENT_SPEC §6.9）" >&2
        return 2
    fi
    local pattern
    case "$scope" in
        --all) pattern="*.pid" ;;
        *)     pattern="${scope}.*.pid" ;;
    esac
    log "停止 ${ENV_NAME} 服务（范围: ${scope}）..."
    local stopped=0
    if [ -d "$log_dir" ]; then
        for pid_file in "$log_dir"/$pattern; do
            [ -f "$pid_file" ] || continue
            local pid svc_name
            pid=$(cat "$pid_file" 2>/dev/null || true)
            svc_name=$(basename "$pid_file" .pid)
            if [ -n "$pid" ]; then
                log "停止 $svc_name (PID: $pid)..."
                kill "$pid" 2>/dev/null && ok "$svc_name 已停止" || warn "$svc_name 未运行"
                stopped=$((stopped + 1))
            fi
            rm -f "$pid_file"
        done
    fi
    ok "${ENV_NAME} 已停止（范围: ${scope}；处理 ${stopped} 个实例）"
}
