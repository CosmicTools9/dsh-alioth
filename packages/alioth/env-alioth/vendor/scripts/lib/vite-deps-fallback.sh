#!/usr/bin/env bash
# vite-deps-fallback.sh — vite deps 优化器卡死检测 + 自动修复（dev FE 白屏自愈，共享）
#
# 供给方：scripts/dev/dev-gateway.sh（Gateway FE）、scripts/dev/dev-openactivity.sh（OpenActivity FE）
# 背景（2026-09-03 白屏事故）：内嵌优化器偶发永不完成（.vite/deps 空、deps URL 504 → 白屏）；
# 手动 `npx vite optimize` 实测秒级正常——检测到即补产物并重启 FE 复用缓存。
#
# 用法（调用方需先设 PROJECT_ROOT；FE 目录/端口由参数给）:
#   source scripts/lib/vite-deps-fallback.sh
#   fe_deps_probe_url <port>                       # 输出 deps 引用整段路径（无引用输出空）
#   fe_deps_dir <fe_dir> <ref>                     # 由引用推导 deps 产物目录
#   fe_deps_fallback <fe_dir> <port> <log_file> [pid_file] [pid_key]
#     0 = 无需修复或已修复；1 = 修复失败
#     修复成功时导出 FE_DEPS_NEW_PID（新 vite PID）；给了 pid_file+pid_key 时同步回写
#   fe_pid_file_set <file> <key> <value>           # 便携回写 KEY=value（无 sed 方言依赖）

# 从 main.tsx 模块引用抓 deps URL 的**整段路径**（含 ns 缓存段与 `deps/`），无引用返回空。
# 形如 `node_modules/.vite/<ns>/deps/react.js?v=<hash>`；旧共享形态
# `node_modules/.vite/deps/react.js?v=<hash>` 同样匹配。
# MUST 整段取用（HTTP GET 与盘面定位同源）：cacheDir 的 ns 段正本 = vite.config.ts::CACHE_NS，
# 本库 MUST NOT 另立「ns → 目录名」归一化规则（两处规则必然漂移）。
fe_deps_probe_url() {
    local port="$1"
    curl -s --noproxy '*' -m 3 "http://127.0.0.1:${port}/src/main.tsx" 2>/dev/null \
        | grep -oE 'node_modules/\.vite/[[:alnum:]._/-]*\.js\?v=[a-f0-9]+' | head -1
}

# fe_deps_dir <fe_dir> <ref> —— deps 产物目录 = 引用的目录部分（布局无关：含/不含 ns 缓存段均正确）
fe_deps_dir() {
    local fe_dir="$1" path="${2:-}"
    case "$path" in
        node_modules/.vite/*) printf '%s/%s' "$fe_dir" "${path%/*}" ;;
        *) return 0 ;;
    esac
}

# 就绪等待唯一实现 = gateway-lifecycle.sh（gw_wait_until；缺省由本库自持时按同目录取）
if ! command -v gw_wait_until >/dev/null 2>&1; then
    # shellcheck source=gateway-lifecycle.sh
    source "$(dirname "${BASH_SOURCE[0]}")/gateway-lifecycle.sh"
fi

# fe_deps_probe_ready <port> —— 就绪谓词（gw_wait_until 用），命中时引用落 _FE_DEPS_REF。
# 判据 = 引用**非空**：fe_deps_probe_url 的 rc 受调用方 pipefail 影响（grep 未命中时可否判假不恒定），
# 故 MUST NOT 拿 rc 当就绪判据。
fe_deps_probe_ready() {
    _FE_DEPS_REF="$(fe_deps_probe_url "$1")"
    [ -n "$_FE_DEPS_REF" ]
}

# 便携回写 pid 文件里的 KEY=<pid> 行（无 sed -i 方言依赖）
fe_pid_file_set() {
    local file="$1" key="$2" value="$3" tmp line found=0
    [ -f "$file" ] || return 1
    tmp="${file}.tmp.$$"
    : > "$tmp" || return 1
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in
            "${key}="*) printf '%s=%s\n' "$key" "$value" >> "$tmp"; found=1 ;;
            *) printf '%s\n' "$line" >> "$tmp" ;;
        esac
    done < "$file"
    if [ "$found" = 0 ]; then
        printf '%s=%s\n' "$key" "$value" >> "$tmp"
    fi
    mv -f "$tmp" "$file"
}

# fe_deps_count <fe_dir> <ref> —— deps 下 .js 产物数（0 表示该缓存段优化器未产出）
# 只数引用指向的那一个缓存段：跨 ns 聚合会把「别的 ns 有产物」误判成本 ns 健康。
fe_deps_count() {
    local dir f n=0
    dir="$(fe_deps_dir "$1" "${2:-}")"
    [ -n "$dir" ] || { echo 0; return 0; }
    for f in "$dir"/*.js; do
        [ -e "$f" ] && n=$((n + 1))
    done
    echo "$n"
}

# fe_deps_http_code <url>
fe_deps_http_code() {
    curl -s --noproxy '*' -o /dev/null -m 3 -w '%{http_code}' "$1" 2>/dev/null || true
}

# fe_deps_fallback <fe_dir> <port> <log_file> [pid_file] [pid_key]
fe_deps_fallback() {
    local fe_dir="$1" port="$2" log_file="$3" pid_file="${4:-}" pid_key="${5:-}"
    local ref code n root_code new_pid
    ref="$(fe_deps_probe_url "$port")"
    if [ -n "$ref" ]; then
        code="$(fe_deps_http_code "http://127.0.0.1:${port}/${ref}")"
        [ "$code" = "200" ] && return 0
    fi
    # ref 空 + root 不可达 = FE 未就绪（交调用方就绪等待报错）
    root_code="$(fe_deps_http_code "http://127.0.0.1:${port}/")"
    [ "$root_code" != "200" ] && return 0
    # ref 空 + root 可达 = 模块转换尚未产出（仍在冷启动）⇒ 不判卡死：判据只能来自真实 deps URL
    [ -z "$ref" ] && return 0
    n="$(fe_deps_count "$fe_dir" "$ref")"
    echo -e "\033[1;33m[vite-fallback]\033[0m deps 优化器卡死（产物 ${n:-0} 个，${ref} → HTTP ${code:-—}），手动 optimize + 重启 FE…"
    # 先杀 dev server（占锁会干扰 optimize），optimize 秒级产出缓存，重启即复用不再走内嵌优化
    local holder
    holder="$(lsof -ti :"$port" 2>/dev/null || true)"
    # shellcheck disable=SC2086 # 有意按空白切分多个 PID
    [ -n "$holder" ] && kill $holder 2>/dev/null || true
    sleep 1
    (cd "$fe_dir" && npx vite optimize >/dev/null 2>&1) || return 1
    n="$(fe_deps_count "$fe_dir" "$ref")"
    if [ "${n:-0}" -eq 0 ]; then
        echo -e "\033[0;31m[vite-fallback]\033[0m optimize 后仍无 deps 产物"
        return 1
    fi
    (cd "$fe_dir" && nohup ${FE_DEPS_START_CMD:-bun run dev -- --port "$port"} > "$log_file" 2>&1 &) || return 1
    sleep 1
    new_pid="$(lsof -ti :"$port" 2>/dev/null | head -1 || true)"
    # 输出契约：调用方据此更新自身 FE PID 变量/pid 文件
    # shellcheck disable=SC2034
    FE_DEPS_NEW_PID="$new_pid"
    [ -n "$pid_file" ] && [ -n "$pid_key" ] && [ -n "$new_pid" ] && fe_pid_file_set "$pid_file" "$pid_key" "$new_pid"
    # 重启后就绪等待（冷启动 + 缓存复用 <2s；10×1s = 原预算，无等待会探测过早误报）
    _FE_DEPS_REF=""
    gw_wait_until 10 1 fe_deps_probe_ready "$port" >/dev/null || true
    ref="$_FE_DEPS_REF"
    if [ -z "$ref" ]; then
        echo -e "\033[0;31m[vite-fallback]\033[0m 重启后无 deps 引用（FE 未就绪）"
        return 1
    fi
    code="$(fe_deps_http_code "http://127.0.0.1:${port}/${ref}")"
    if [ "$code" = "200" ]; then
        echo -e "\033[0;32m[vite-fallback]\033[0m deps 已修复（HTTP 200，FE PID ${new_pid:-?}）"
        return 0
    fi
    echo -e "\033[0;31m[vite-fallback]\033[0m 重启后仍 ${code}——白屏风险，查 ${log_file}"
    return 1
}
