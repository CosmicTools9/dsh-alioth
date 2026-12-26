#!/usr/bin/env bash
# mise-probe.sh — hook 面 mise 探测**唯一实现**（2026-10-12 留置清单清空）
#
# 此前 pre-commit / commit-msg / pre-push 三 hook 各持一份 `mise_exec_or_plain`
# （2026-10-08 的 timeout 修复在 pre-push 漏改——正是三副本漂移的实证,后对齐）。
# 语义：门禁子进程需要 mise 管理的工具（rustfmt / cargo / node 等），非交互 shell
# 默认拿不到 ⇒ 有 mise 且其 env 可用时经 `mise exec --` 执行；否则回退裸命令
# （MUST NOT 因缺 mise 阻断提交/推送）。
# 探测带 timeout 5：无界探测把「工具未装」放大成「每次挂数分钟」
# （2026-10-08 实测单次 7m45s）；超时即走裸命令回退（同「缺 mise」语义）。

mise_exec_or_plain() {
    if command -v mise >/dev/null 2>&1 && timeout 5 mise exec -- true >/dev/null 2>&1; then
        mise exec -- "$@"
    else
        "$@"
    fi
}
