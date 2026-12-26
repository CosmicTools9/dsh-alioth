#!/usr/bin/env bash
# ansi.sh — 终端颜色与日志前缀的**唯一来源**（tty 门控）
#
# 为什么存在（2026-10-29 审计）：`RED='\033[0;31m'` 一类色块散落在 40+ 个脚本里，其中
#   只有 scripts/db/residual-rows.sh 做了 tty 门控 ⇒ 管道/日志/机器通道被 ANSI 转义污染：
#   Meta DB 运维页以 PROGRESS_PROTOCOL=1 的**非 TTY 管道**消费 db 脚本输出，实测收到原始
#   ESC 序列（渲染成乱码）。本库 = 该写法的单源；改色值/改门控只改这里。
#
# 门控优先级（自上而下，命中即定）：
#   ① `ANSI_FORCE=1`         ⇒ 强制彩色（逐次显式设定，故压过环境级偏好；唯一合法例外：
#                               输出被包装器捕获后再渲染、或机器通道需要保色并在下游解析）
#   ② `NO_COLOR` 非空        ⇒ 素色（https://no-color.org 约定；环境级用户偏好）
#   ③ stdout 不是终端        ⇒ 素色（管道 / 重定向 / $(...) / CI）
#   ④ 其余                   ⇒ 彩色
#   注意：判定发生在 **source 时刻**。脚本若在 source 之后才 `exec >` 重定向到文件，
#   颜色按 source 时刻的 stdout 决定（与旧的 residual-rows.sh 范式一致）。
#
# 用法：
#   source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/ansi.sh"
#   ANSI_TAG='[exec-sql]'      # 可选：日志前缀；未设 = 无前缀（如 `log 开工` → `开工`）
#   log 开工; ok 完成; warn 注意; err 失败      # warn/err 走 stderr
#
# 删掉本地色块后若脚本自带 log/ok/warn/err 且**形状与本库一致**（`echo -e "${色}[tag]${NC} $*"`，
# warn/err 走 stderr），直接设 ANSI_TAG 即可，不必保留本地函数。
#
# 自检：`bash scripts/lib/ansi.sh` ⇒ 双态断言 + 四档演示（rc=0 全过）

if [[ -z "${_ANSI_SH_SOURCED:-}" ]]; then
_ANSI_SH_SOURCED=1

# ── 状态计算（可重入：自检块在命令替换子 shell 内重跑以模拟管道态）──
_ansi_init() {
    ANSI_ON=0
    if [[ "${ANSI_FORCE:-0}" == "1" ]]; then
        ANSI_ON=1
    elif [[ -n "${NO_COLOR:-}" ]]; then
        ANSI_ON=0
    elif [[ -t 1 ]]; then
        ANSI_ON=1
    fi
    if [[ "$ANSI_ON" == "1" ]]; then
        RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'
        BLUE='\033[0;34m'; CYAN='\033[0;36m'; MAGENTA='\033[0;35m'
        BOLD='\033[1m'; NC='\033[0m'
    else
        RED=''; GREEN=''; YELLOW=''; BLUE=''; CYAN=''; MAGENTA=''; BOLD=''; NC=''
    fi
}
_ansi_init

# 日志前缀（调用方设置；如 '[exec-sql]'）。未设 ⇒ 无前缀。
ANSI_TAG="${ANSI_TAG:-}"

# $1=颜色转义 $2=流(1|2) 其余=消息。彩色态与旧写法 `echo -e "${C}[tag]${NC} $*"` 逐字节等价。
_ansi_say() {
    local color="${1:-}" stream="${2:-1}"; shift 2
    local line
    if [[ -n "${ANSI_TAG}" ]]; then
        line="${color}${ANSI_TAG}${NC} $*"
    else
        line="${color}$*${NC}"
    fi
    if [[ "$stream" == "2" ]]; then
        echo -e "$line" >&2
    else
        echo -e "$line"
    fi
}

log()  { _ansi_say "$BLUE" 1 "$@"; }
ok()   { _ansi_say "$GREEN" 1 "$@"; }
warn() { _ansi_say "$YELLOW" 2 "$@"; }
err()  { _ansi_say "$RED" 2 "$@"; }

# ── 自检（双态断言；只用 bash 内建，不依赖 tty 也不依赖外部工具）──
_ansi_self_check() {
    local fails=0 probe
    # ① 管道态（命令替换 ⇒ stdout 非终端）⇒ 素色：ANSI_ON=0 且色值全空
    probe=$( _ansi_init; printf '%s|%s' "$ANSI_ON" "$RED$GREEN$YELLOW$BLUE$NC" )
    if [[ "$probe" != "0|" ]]; then
        printf 'FAIL ① 管道态未素色：%s\n' "$probe"; fails=$((fails + 1))
    fi
    # ② ANSI_FORCE=1 ⇒ 彩色，色值与历史写法逐字节一致（YELLOW 归一到 1;33 粗体）
    probe=$( ANSI_FORCE=1 _ansi_init
            if [[ "$ANSI_ON" == "1" && "$RED" == '\033[0;31m' && "$GREEN" == '\033[0;32m' \
                  && "$YELLOW" == '\033[1;33m' && "$BLUE" == '\033[0;34m' \
                  && "$CYAN" == '\033[0;36m' && "$MAGENTA" == '\033[0;35m' \
                  && "$BOLD" == '\033[1m' && "$NC" == '\033[0m' ]]; then
                printf ok
            else
                printf 'bad(%s)' "$ANSI_ON"
            fi )
    if [[ "$probe" != "ok" ]]; then
        printf 'FAIL ② 强制彩色态色值不符：%s\n' "$probe"; fails=$((fails + 1))
    fi
    # ③ ANSI_FORCE 压过环境级 NO_COLOR（逐次显式 > 环境偏好）
    probe=$( ANSI_FORCE=1 NO_COLOR=1 _ansi_init; printf '%s|%s' "$ANSI_ON" "$RED" )
    if [[ "$probe" != '1|\033[0;31m' ]]; then
        printf 'FAIL ③ ANSI_FORCE 未压过 NO_COLOR：%s\n' "$probe"; fails=$((fails + 1))
    fi
    # ③b 仅 NO_COLOR（未强制）⇒ 素色
    probe=$( NO_COLOR=1 _ansi_init; printf '%s|%s' "$ANSI_ON" "$RED" )
    if [[ "$probe" != "0|" ]]; then
        printf 'FAIL ③b NO_COLOR 未素色化：%s\n' "$probe"; fails=$((fails + 1))
    fi
    # ④ 帮手输出：素色态无 ESC、文案与彩色态逐字一致
    probe=$( _ansi_init; ANSI_TAG='[t]'; log 'msg' )
    if [[ "$probe" != "[t] msg" ]]; then
        printf 'FAIL ④ 素色态 log 文案不符：%s\n' "$probe"; fails=$((fails + 1))
    fi
    probe=$( ANSI_FORCE=1 _ansi_init; ANSI_TAG='[t]'; log 'msg' )
    if [[ "$probe" != $'\033[0;34m[t]\033[0m msg' ]]; then
        printf 'FAIL ⑤ 彩色态 log 字节不符：%s\n' "$probe"; fails=$((fails + 1))
    fi
    # ⑥ 无前缀态：不留前导空格；warn/err 走 stderr
    probe=$( _ansi_init; ANSI_TAG=''; log 'msg' )
    if [[ "$probe" != "msg" ]]; then
        printf 'FAIL ⑥ 无前缀 log 多了前缀空格：%s\n' "$probe"; fails=$((fails + 1))
    fi
    probe=$( _ansi_init; ANSI_TAG='[t]'; warn 'w' 2>&1 )
    if [[ "$probe" != "[t] w" ]]; then
        printf 'FAIL ⑦ warn 未走 stderr/文案不符：%s\n' "$probe"; fails=$((fails + 1))
    fi
    if [[ "$fails" -eq 0 ]]; then
        printf '✅ ansi.sh 自检通过（8/8）\n'
        return 0
    fi
    printf '❌ ansi.sh 自检失败：%s 项\n' "$fails"
    return 1
}

# ── 直接执行：四档演示 + 自检 ──
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
    printf '状态：ANSI_ON=%s  stdout_tty=%s  ANSI_FORCE=%s  NO_COLOR=%s\n' \
        "$ANSI_ON" "$([[ -t 1 ]] && printf 1 || printf 0)" \
        "${ANSI_FORCE:-0}" "${NO_COLOR:-<unset>}"
    ANSI_TAG='[ansi]'
    log  'log 演示：蓝色前缀，stdout'
    ok   'ok 演示：绿色前缀，stdout'
    warn 'warn 演示：黄色前缀，stderr'
    err  'err 演示：红色前缀，stderr'
    _ansi_self_check
    exit $?
fi

fi
