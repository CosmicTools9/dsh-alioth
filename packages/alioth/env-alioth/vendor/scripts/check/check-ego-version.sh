#!/usr/bin/env bash
# check-ego-version.sh — ego-browser 版本核对（最低基线语义，不钉死版本）
#
# 规则（2026-11-08 裁决）：ego 是外部 app，**更新的版本一律可用**；本脚本只守「不低于基线」。
# 低于基线（可能需要退化版本）⇒ 退出码 1，除非显式 `EGO_ALLOW_OLDER=1`（明确要退化时用）。
# 版本变化后仍建议重跑视觉验证冒烟（bun scripts/visual-verify.ts ensure + capture）。
#
# 用法:
#   bash scripts/check/check-ego-version.sh
# 退出码: 0 = 未安装（信息性）/ 版本 ≥ 基线；1 = 低于基线且未显式豁免
set -uo pipefail
# ── 路径定位（不依赖 CWD） ─────────────────────────────
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

# 最低基线（下限，不是目标版本）；更新的运行时不需要改这里。
EXPECTED="${EGO_EXPECTED_VERSION:-0.6.2.7}"

# 能力边界（2026-09-28 实测定型；正本 = .agents/skills/ego-browser/SKILL.md §平台差异：Linux）：
#   · ${EXPECTED} = **macOS app 内嵌 runtime** 线。Linux 线（上游 ego-lite rootless host / 社区 fork）API 为
#     facade 代际（无 flat helpers）⇒ 两线版本必然不等；Linux 下本脚本只报「存在性/可诊断性」，
#     **不构成视觉验证可用性判据**（可用性由适配层承接：scripts/lib/ego-cli.{ts,sh} + egoCompatPrelude()，
#     视觉验证在 Linux 本机可执行——判据见 SKILL 同名小节）。

if ! command -v ego-browser >/dev/null 2>&1; then
    echo "⚠️  ego-browser 未安装（期望 v${EXPECTED}）。"
    echo "   安装: 参考 .agents/skills/ego-browser/SKILL.md（或 ego-browser onboarding）"
    exit 0
fi

ACTUAL=$(ego-browser --version 2>&1 | head -1 || echo "unknown")
# Linux host（上游 ego-lite Linux / 社区 fork）无 `--version` 子命令：回退 `--doctor` 可诊断性判定。
# Linux 线本就不与 macOS 版本基线比较（见文件头注释）：doctor 报 status: ok 即放行；
# 若 doctor 为 JSON 且带真实版本号，则走下方常规版本比较。
case "$ACTUAL" in
  Usage:* | usage:* | "")
    DOCTOR=$(ego-browser --doctor 2>&1 || true)
    if printf '%s\n' "$DOCTOR" | grep -qE '(^|[[:space:]])status:[[:space:]]*ok([[:space:]]|$)'; then
        echo "✅ ego-browser 版本兼容（Linux facade 运行时可用，doctor status=ok）"
        exit 0
    fi
    JSON_DOCTOR_STATUS=$(printf '%s' "$DOCTOR" | jq -r '.status // "unknown"' 2>/dev/null || echo "unknown")
    if [[ "$JSON_DOCTOR_STATUS" == "ok" ]]; then
        echo "✅ ego-browser 版本兼容（Linux facade 运行时可用，doctor status=ok）"
        exit 0
    fi
    ACTUAL=$(printf '%s' "$DOCTOR" | jq -r '.version // "unknown"' 2>/dev/null || echo "unknown")
    ;;
esac

if [[ "$ACTUAL" == *"$EXPECTED"* ]]; then
    echo "✅ ego-browser 版本匹配: ${ACTUAL}"
    exit 0
fi

# 版本号提取（输出形如 `ego-browser 0.6.2.9`）；取不到即按未知处理。
ACTUAL_VER=$(printf '%s' "$ACTUAL" | grep -oE '[0-9]+\.[0-9]+\.[0-9]+(\.[0-9]+)?' | head -1)
if [[ -n "$ACTUAL_VER" ]]; then
    NEWEST=$(printf '%s\n%s\n' "$EXPECTED" "$ACTUAL_VER" | sort -V | tail -1)
    if [[ "$NEWEST" == "$ACTUAL_VER" ]]; then
        # 更新的版本一律可用：只记录，不阻断。
        echo "✅ ego-browser 版本兼容（≥ 基线 ${EXPECTED}）: ${ACTUAL}"
        exit 0
    fi
fi

if [[ "${EGO_ALLOW_OLDER:-0}" == "1" ]]; then
    echo "⚠️  ego-browser 低于基线（已显式 EGO_ALLOW_OLDER=1 放行）: 基线 ${EXPECTED}，当前 ${ACTUAL}"
    echo "   明确需要退化版本时才保留该豁免；否则请升级 ego-browser。"
    exit 0
fi

echo "✗ ego-browser 低于基线: 基线 ${EXPECTED}，当前 ${ACTUAL}"
echo "  低版本可能缺少视觉验证/E2E 依赖的能力；升级即恢复。"
echo "  确实要退化运行时，用 EGO_ALLOW_OLDER=1 显式放行（并在会话/提交说明里标注原因）。"
echo "  Linux 线（facade 代际）与 macOS 基线不等属预期：可用性由 scripts/lib/ego-cli.{ts,sh} 适配层承接。"
exit 1
