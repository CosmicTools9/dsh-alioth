#!/bin/bash
# ns-name.sh — namespace 名归一的唯一实现
#
# namespace 名在不同用途下需要两种形态，历史上各脚本自行转换，导致同一字面值
# 在不同调用点解析出不同目录（例如 `Deploy/alioth/target` 与 `Deploy/Alioth/target`
# 并存，编译隔离被静默破坏）：
#   - 规范目录名：Alioth / WZ / AVIC-CAASEC / SE / Cosmic-Tools / MAT / IPSA / BIX（`Deploy/{ns}`、`Pre-Proc/{ns}`）
#   - cargo feature 名：全小写（alioth / wz / avic-caasec / se / cosmic-tools / mat / ipsa / bix）
#
# 用法（调用方 source 本文件后使用）：
#   ns_canon alioth       # → Alioth
#   ns_canon WZ           # → WZ
#   ns_lower Alioth       # → alioth
#
# 未登记的名字原样返回，交由调用方既有的报错分支处理（合法性判定经 `ns_is_known`）。
# 实现只用参数扩展与 tr：MUST NOT 使用 `${var,,}`/`${var^^}`（macOS bash 3.2 报
# `bad substitution`，同缺陷已在 restart-gateway.sh 实测触发）。

# 登记表（唯一字面清单）：`大写键:规范名`。lookup / is_known / names_all 同源驱动，
# 禁止在库外另持第二份 ns 名清单（判据：check-ns-topology 断言⑥）。
_NS_CANON_TABLE="ALIOTH:Alioth WZ:WZ AVIC-CAASEC:AVIC-CAASEC SE:SE COSMIC-TOOLS:Cosmic-Tools MAT:MAT IPSA:IPSA BIX:BIX"

# _ns_canon_lookup <大写名> —— 查表：已知 → stdout 规范名 rc=0；未知 → rc=1
_ns_canon_lookup() {
    local e
    for e in $_NS_CANON_TABLE; do
        [ "$1" = "${e%%:*}" ] && { printf '%s' "${e#*:}"; return 0; }
    done
    return 1
}

# ns_names_all —— 全部规范 ns 名（每行一个；登记序）
ns_names_all() {
    local e
    for e in $_NS_CANON_TABLE; do
        printf '%s\n' "${e#*:}"
    done
}

# ns_canon <name> —— 输出规范 namespace 名（大小写不敏感）
ns_canon() {
    local key canon
    key="$(printf '%s' "${1:-}" | tr '[:lower:]' '[:upper:]')"
    canon="$(_ns_canon_lookup "$key")" || { printf '%s' "${1:-}"; return 0; }
    printf '%s' "$canon"
}

# ns_is_known <name> —— 0 = 已登记 canonical ns；1 = 未登记（纯字符串判定，不触文件系统）
ns_is_known() {
    local key
    key="$(printf '%s' "${1:-}" | tr '[:lower:]' '[:upper:]')"
    _ns_canon_lookup "$key" >/dev/null
}

# ns_lower <name> —— 输出 cargo feature 名（全小写）
ns_lower() {
    printf '%s' "${1:-}" | tr '[:upper:]' '[:lower:]'
}
