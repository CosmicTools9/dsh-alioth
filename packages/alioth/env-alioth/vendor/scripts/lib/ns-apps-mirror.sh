#!/bin/bash
# ns-apps-mirror.sh — `Deploy/{ns}/Apps` 发布面镜像的**唯一实现**（全树 / 单 app）。可 source 的纯函数库。
#
# 判据:
#   - openspec/specs/deploy-surface-convergence :: release-apps-mirror-prune（镜像目录集对齐）
#   - openspec/specs/repo-layout :: deploy-build-artifacts-not-tracked（Apps 为**派生面**，MUST NOT 入库；
#     承载 change untrack-deploy-derived-surface）
# 唯一消费者:
#   - scripts/deploy/release-to-namespace.sh（全树，发布前）
#   - scripts/build-ns.sh（全树，dev/构建面物化——全新 checkout 未发布时运行面仍需 {DEPLOY_PATH}/Apps）
#   - scripts/gateway/publish-app.sh（单 app，publish 快照）
# 回归: scripts/lib/ns-apps-mirror.test.sh（与抽取前口径等价 + 排除集 + prune + 幂等）
#
# 排除集（唯一常量；与抽取前 release/publish 的历史口径一致）:
#   target/ node_modules/ *.log prototype.html *.bundle.js versions/
#   —— versions/ 为 AppAgent 本地版本快照（gitignored），MUST NOT 随包（publish 抽取时补齐此排除）。
# 兜底清理: strip-overlay.mjs（批注 overlay）+ 残留 prototype.html（原型真相源 = Prototypes/Apps/）。

: "${GREEN:=}"; : "${YELLOW:=}"; : "${NC:=}"

NS_APPS_MIRROR_EXCLUDES=(
    --exclude='target/'
    --exclude='node_modules/'
    --exclude='*.log'
    --exclude='prototype.html'
    --exclude='*.bundle.js'
    --exclude='versions/'
)

# 全树镜像的 app 计数（供调用方打印「无 app」告警）；由 ns_apps_mirror_all 写入。
NS_APPS_MIRROR_COUNT=0

# 兜底清理：批注 overlay + 残留原型（best-effort，失败不阻断；与历史段同语义）
_ns_apps_mirror_scrub() {
    local dir="$1" root="${2:-}"
    if [[ -n "$root" && -f "$root/scripts/feedback/strip-overlay.mjs" ]]; then
        bun "$root/scripts/feedback/strip-overlay.mjs" "$dir" >/dev/null 2>&1 || true
    fi
    find "$dir" -name 'prototype.html' -delete 2>/dev/null || true
}

# ns_apps_mirror_all <preproc_apps_dir> <deploy_apps_dir> [<project_root>]
#   1) prune：删除 <deploy_apps_dir> 下不在 <preproc_apps_dir> 的一级子目录（唯一实现 = prune_extra_subdirs）
#   2) 逐 app rsync --delete（排除集 = NS_APPS_MIRROR_EXCLUDES）
#   3) 兜底清理 overlay / 原型残留
#   源目录缺失 ⇒ 无操作（返回 0，计数置 0）；目录不存在时自动创建目标。
ns_apps_mirror_all() {
    local src="$1" dst="$2" root="${3:-}"
    NS_APPS_MIRROR_COUNT=0
    [[ -d "$src" ]] || return 0
    mkdir -p "$dst"
    # shellcheck source=scripts/deploy/prune-mirror.sh
    source "$(dirname "${BASH_SOURCE[0]}")/../deploy/prune-mirror.sh"
    prune_extra_subdirs "$src" "$dst" "Apps"
    local app_dir name
    for app_dir in "$src"/*/; do
        [[ -d "$app_dir" ]] || continue
        name="$(basename "${app_dir%/}")"
        rsync -a --delete "${NS_APPS_MIRROR_EXCLUDES[@]}" "${app_dir%/}" "$dst/"
        echo -e "  ${GREEN}✓ Apps/${name}${NC}"
        NS_APPS_MIRROR_COUNT=$((NS_APPS_MIRROR_COUNT + 1))
    done
    _ns_apps_mirror_scrub "$dst" "$root"
    echo -e "  ${GREEN}✓ 已清理发布面原型与批注 overlay${NC}"
    return 0
}

# ns_apps_mirror_app <preproc_app_dir> <deploy_app_dir> [<project_root>]
#   单 app 镜像（publish 快照）；目标目录不存在时自动创建。
ns_apps_mirror_app() {
    local src="$1" dst="$2" root="${3:-}"
    mkdir -p "$dst"
    # 目标 = app 目录本身 ⇒ 源 MUST 带尾斜杠（内容语义）；无尾斜杠会嵌套出 app/app/
    # （2026-11-08 抽取时实测：publish-app.sh 旧内联写法有该嵌套缺陷，此处一并修正）。
    rsync -a --delete "${NS_APPS_MIRROR_EXCLUDES[@]}" "${src%/}/" "$dst/"
    _ns_apps_mirror_scrub "$dst" "$root"
    return 0
}
