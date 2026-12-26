#!/bin/bash
# disk-headroom.sh — 构建/编译入口的磁盘余量守卫（**唯一实现**）
#
# 为什么存在（2026-10-14 盒 ecs-29734-0001 实证）：共享依赖层多轮累计 16G 吃满 40G 盘 ⇒
# PostgreSQL 连 PID/WAL 都写不下，直接宕 ⇒ SSO 连不上库、站点 502。守卫的判据不是
# 「够不够这一次构建」，而是「构建完事后这台机器还能不能跑」。
#
# 阈值（实测依据：单次 ns release 全量构建净耗 ~3G；PG 数据面 1.7G；3+1.7≈4.7G 取整 ⇒ 5G）：
#   ALIOTH_MIN_FREE_GB       硬拒绝阈值，默认 5（低于即拒绝启动）
#   ALIOTH_WARN_FREE_GB      告警阈值，默认 10（低于即告警，仍继续；危险来自多轮累计）
#   ALIOTH_SKIP_DISK_GATE=1  跳过检查（仅排障用）
#
# 用法（重消耗入口 MUST 接线，接线点 = 任何会写编译产物/构建缓存的入口）：
#   source "${PROJECT_ROOT}/scripts/lib/disk-headroom.sh"
#   alioth_require_disk_headroom "<用途标签>"

# alioth_free_gb <path> — 打印可用空间 GiB（向下取整）；无法解析时返回 1
alioth_free_gb() {
  local path="${1:-${PROJECT_ROOT:-$PWD}}" avail_kb
  # df -Pk：POSIX 输出（1024 块）；数据行第 4 列 = available（macOS/Linux 同形）
  avail_kb="$(df -Pk "$path" 2>/dev/null | awk 'NR==2 {print $4}')"
  case "${avail_kb}" in ''|*[!0-9]*) return 1 ;; esac
  printf '%s\n' "$((avail_kb / 1024 / 1024))"
}

# alioth_disk_cleanup_hints — 清理面清单（按收益排序；全部为可再生物，不含 Backup/ 与数据库数据目录）
alioth_disk_cleanup_hints() {
  local root="${PROJECT_ROOT:-$PWD}"
  echo "   清理面清单（按收益排序，均为可再生物）："
  echo "     ① 编译产物：rm -rf ${root}/target ${root}/Meta/backend/target（日常面见 rust-clean 技能）"
  echo "     ② 共享依赖层（ns 构建缓存，历史涨到 16G；须在仓根执行）：rm -rf \"\$(bash scripts/cargo-target.sh ns ${NS:-WZ})\""
  echo "     ③ check/门禁临时层：rm -rf \"$(dirname "${root}")/.tmp\"/alioth-check*"
  echo "     ④ /tmp 大件（>100M 且 >7 天）：bash scripts/deploy/reclaim-tmp.sh"
  echo "     ⑤ sccache 缓存：sccache --stop-server && rm -rf \${SCCACHE_DIR:-~/.cache/sccache}"
  echo "     ⑥ pnpm store：pnpm store prune"
}

# alioth_require_disk_headroom <用途标签> [<检测路径，默认 PROJECT_ROOT>] — 余量不足即 exit 1
alioth_require_disk_headroom() {
  local purpose="${1:-构建}"
  local path="${2:-${PROJECT_ROOT:-$PWD}}"
  if [ "${ALIOTH_SKIP_DISK_GATE:-0}" = "1" ]; then
    echo "→ 磁盘门禁：已跳过（ALIOTH_SKIP_DISK_GATE=1）"
    return 0
  fi
  local avail_gb
  if ! avail_gb="$(alioth_free_gb "$path")"; then
    echo "→ 磁盘门禁：无法解析可用空间（跳过检查）"
    return 0
  fi
  local min_gb="${ALIOTH_MIN_FREE_GB:-5}" warn_gb="${ALIOTH_WARN_FREE_GB:-10}"
  if [ "$avail_gb" -lt "$min_gb" ]; then
    echo "❌ 磁盘可用空间不足：${avail_gb}G < ${min_gb}G（阈值）——拒绝启动：${purpose}" >&2
    alioth_disk_cleanup_hints >&2
    echo "   （确需绕过：ALIOTH_SKIP_DISK_GATE=1 …；阈值覆写：ALIOTH_MIN_FREE_GB=<n>）" >&2
    exit 1
  fi
  if [ "$avail_gb" -lt "$warn_gb" ]; then
    echo "⚠ 磁盘余量偏低：${avail_gb}G 可用（告警线 ${warn_gb}G）——${purpose}结束后请回收编译产物" >&2
  else
    echo "→ 磁盘门禁：可用 ${avail_gb}G ≥ ${min_gb}G ✓"
  fi
}
