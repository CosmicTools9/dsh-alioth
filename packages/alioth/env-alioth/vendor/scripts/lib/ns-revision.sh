#!/usr/bin/env bash
# ns-revision.sh — namespace 仓 revision 记录与校验（部署链单一实现）
#
# 事故（2026-11-18 盒子）：「运单详情委托号跳大委托」修复在 ns 仓 commit e71265ff7
# （11-17 16:35），而盒子 ns 仓 tip 停在 565a690e8（16:22）；部署只同步了平台仓 ⇒
# 模块 dist/Gateway FE 全部由旧 ns 源码构建，线上长期未生效。
#
# 判据：
#   build   → 写 `Deploy/{ns}/NS_REVISION`（revision/expected/dirty/built_at）；
#   可选期望 → `ALIOTH_EXPECT_NS_REV`（部署方传入本地 ns HEAD）：不匹配即失败。
#   release → 校验当前 ns 仓 HEAD == 构建记录 revision；有 expected 时再对一次；
#             tracked 面脏 ⇒ 警告（构建自未提交状态，产物不可复现）。

# ns_repo_root <ns> —— 由 Pre-Proc/{ns} 挂载点反推 ns 仓根（实目录/符号链接均可）；无则空。
ns_repo_root() {
    local ns="${1:?ns}"
    local mount="$PROJECT_ROOT/Pre-Proc/$ns"
    [ -e "$mount" ] || return 0
    # 可移植绝对路径：BSD `readlink` 无 `-f`（macOS 会 fail 或静默输出空）⇒ 先用 `cd … && pwd -P`，
    # 该形态在 GNU/BSD 两侧语义一致（符号链接逐级解析）。
    local real
    real="$(cd "$mount" 2>/dev/null && pwd -P)" || real=""
    # <nsroot>/Pre-Proc/<ns> → <nsroot>
    dirname "$(dirname "$real")"
}

# ns_repo_revision <ns> —— 输出 `<hash>\t<dirty:0|1>`；不可用时 rc=1。
ns_repo_revision() {
    local ns="${1:?ns}" root
    root="$(ns_repo_root "$ns")"
    [ -n "$root" ] && [ -d "$root/.git" ] || return 1
    local rev dirty=0
    rev="$(git -C "$root" rev-parse HEAD 2>/dev/null)" || return 1
    if [ -n "$(git -C "$root" status --porcelain --untracked-files=no 2>/dev/null)" ]; then
        dirty=1
    fi
    printf '%s\t%s\n' "$rev" "$dirty"
}

# ns_write_revision <ns> <deploy_ns_dir> [expected]
ns_write_revision() {
    local ns="${1:?ns}" out_dir="${2:?deploy_dir}" expected="${3:-}"
    local rec root dirty
    rec="$(ns_repo_revision "$ns")" || return 0
    root="$(ns_repo_root "$ns")"
    printf 'revision=%s\nexpected=%s\ndirty=%s\nrepo=%s\nbuilt_at=%s\n' \
        "${rec%%$'\t'*}" "${expected:-}" "${rec##*$'\t'}" "$root" \
        "$(date -u +%Y-%m-%dT%H:%M:%SZ)" >"$out_dir/NS_REVISION"
}

# ns_assert_expected <ns> <expected> —— 与当前 HEAD 比对；不匹配打印并 rc=1。
ns_assert_expected() {
    local ns="${1:?ns}" expected="${2:?expected}" rec
    rec="$(ns_repo_revision "$ns")" || { echo "ns-revision: 无法读取 ns 仓 revision（ns=${ns}）" >&2; return 1; }
    local rev="${rec%%$'\t'*}"
    if [ "$rev" != "$expected" ]; then
        echo "ns-revision: ns 仓 revision 不匹配（ns=${ns}）" >&2
        echo "  当前:   ${rev}" >&2
        echo "  期望:   ${expected}" >&2
        echo "  → 先同步 ns 仓（git fetch/reset 或 git archive 投递）再构建/发布" >&2
        return 1
    fi
}
