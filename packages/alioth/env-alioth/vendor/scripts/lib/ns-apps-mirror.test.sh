#!/bin/bash
# ns-apps-mirror.test.sh — `scripts/lib/ns-apps-mirror.sh` 回归（正负对照 + 排除集 + prune + 幂等）
#
# 用法: bash scripts/lib/ns-apps-mirror.test.sh   （PASS → exit 0）
#
# 判据（change untrack-deploy-derived-surface）：
#   1) 全树镜像 = 逐 app rsync 的抽取前口径（排除 target/ node_modules/ *.log prototype.html
#      *.bundle.js versions/；源内被排除项 MUST NOT 出现在目标）
#   2) prune：目标端多余的一级 app 目录 MUST 被删除
#   3) 单 app 镜像：目标端多余文件 MUST 被删除（--delete 语义）
#   4) 幂等：连续两次镜像后目录摘要不变
#   5) 源缺失：无操作、返回 0（不误删目标）
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/ns-apps-mirror.sh
source "$HERE/ns-apps-mirror.sh"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/ns-apps-mirror.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
SRC="$TMP/src"
DST="$TMP/dst"
PASS=0
FAIL=0

ok() { echo "  ✓ $*"; PASS=$((PASS + 1)); }
bad() { echo "  ✗ $*"; FAIL=$((FAIL + 1)); }

# pass_if <描述> <命令…>：命令成功 ⇒ ok，否则 bad
pass_if() {
    local desc="$1"
    shift
    if "$@" >/dev/null 2>&1; then
        ok "$desc"
    else
        bad "$desc"
    fi
}

# ── 夹具 ────────────────────────────────────────────────
mkdir -p "$SRC/app-a/extensions" "$SRC/app-a/target" "$SRC/app-a/node_modules" "$SRC/app-a/versions/0001"
printf '{"id":"app-a"}\n' > "$SRC/app-a/app.json"
printf 'x\n' > "$SRC/app-a/extensions/rules.yaml"
printf 'junk\n' > "$SRC/app-a/target/build.bin"
printf 'junk\n' > "$SRC/app-a/node_modules/dep.js"
printf 'junk\n' > "$SRC/app-a/versions/0001/app.json"
printf 'junk\n' > "$SRC/app-a/prototype.html"
printf 'junk\n' > "$SRC/app-a/x.bundle.js"
printf 'log\n' > "$SRC/app-a/run.log"
mkdir -p "$SRC/app-b"
printf '{"id":"app-b"}\n' > "$SRC/app-b/app.json"

# 目标端预置：幻影 app + 应用内多余文件
mkdir -p "$DST/app-ghost" "$DST/app-a/old"
printf 'ghost\n' > "$DST/app-ghost/app.json"
printf 'stale\n' > "$DST/app-a/old/stale.txt"

# ── 1) 全树镜像 ─────────────────────────────────────────
ns_apps_mirror_all "$SRC" "$DST" "" >/dev/null
pass_if "常规文件随镜像" test -f "$DST/app-a/app.json"
pass_if "extensions 随镜像" test -f "$DST/app-a/extensions/rules.yaml"
pass_if "多 app 全量镜像" test -f "$DST/app-b/app.json"
pass_if "prune 幻影目录" test ! -e "$DST/app-ghost"
for n in target node_modules versions prototype.html x.bundle.js run.log; do
    pass_if "排除集：$n" test ! -e "$DST/app-a/$n"
done
pass_if "镜像同步清除应用内陈旧文件" test ! -e "$DST/app-a/old"
pass_if "计数 = 2" test "${NS_APPS_MIRROR_COUNT}" = "2"

# ── 4) 幂等 ─────────────────────────────────────────────
dir_digest() {
    (cd "$1" && find . -type f -exec cksum {} + 2>/dev/null | sort)
}
BEFORE="$(dir_digest "$DST")"
ns_apps_mirror_all "$SRC" "$DST" "" >/dev/null
AFTER="$(dir_digest "$DST")"
pass_if "幂等：二次镜像摘要不变" test "$BEFORE" = "$AFTER"

# ── 3) 单 app 镜像 ─────────────────────────────────────
mkdir -p "$TMP/dst-app/app-a/extra"
printf 'stale\n' > "$TMP/dst-app/app-a/extra/stale.txt"
ns_apps_mirror_app "$SRC/app-a" "$TMP/dst-app/app-a" ""
pass_if "单 app：app.json 同步" test -f "$TMP/dst-app/app-a/app.json"
pass_if "单 app：--delete 清陈旧" test ! -e "$TMP/dst-app/app-a/extra"
pass_if "单 app：versions/ 排除" test ! -e "$TMP/dst-app/app-a/versions"

# ── 5) 源缺失不误删 ────────────────────────────────────
ns_apps_mirror_all "$TMP/nonexistent" "$DST" ""
pass_if "源缺失：目标保留（不误删）" test -f "$DST/app-a/app.json"
pass_if "源缺失：计数归零" test "${NS_APPS_MIRROR_COUNT}" = "0"

echo ""
if [ "$FAIL" -eq 0 ]; then
    echo "PASS：$PASS 项通过，0 失败"
    exit 0
fi
echo "FAIL：$PASS 通过 / $FAIL 失败"
exit 1
