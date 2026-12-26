#!/usr/bin/env bash
# ============================================================
# ns-test-db.sh — ns 测试库声明读取器（`.alioth/platform.conf` 的 `TEST_DB`）
#
# 为什么需要：`scripts/cargo-test.sh` 与 `common::testing` 的缺省派生是 `{ns_lower}_test`；
# 当某 ns 的测试数据面实际落在平台测试库（如 SE 的数据已迁入 `aliothstudio_test`，
# 旧 `se_test` 只是模型更名前的快照）时，派生值会指向陈旧库。声明面 `TEST_DB` 是该覆盖的
# **唯一**来源（本文件是唯一解析实现；调用方禁自行 grep 该键）。
#
# 契约：
#   - 只读；不连库、不写文件。
#   - 未声明 / 声明面不可读 / 值不以 `_test` 结尾 → rc=1（调用方回落派生值，不臆造）。
#   - 声明面定位：优先 `ns_repo_root`（平台仓符号链接布局）；若 `PROJECT_ROOT` 本身就是该
#     ns 仓（仓名 `Alioth-NS-<ns>`），取其根 `.alioth/platform.conf`。
#
# 用法:
#   source scripts/lib/ns-test-db.sh
#   ns_test_db SE            # → aliothstudio_test（rc=0）；未声明 rc=1
#   bash scripts/lib/ns-test-db.sh --self-test
# ============================================================

_ns_test_db_lib_dir="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
if [ -z "${PROJECT_ROOT:-}" ]; then
  PROJECT_ROOT="$(cd "${_ns_test_db_lib_dir}/../.." && pwd)"
fi
# shellcheck source=ns-repo.sh
source "${_ns_test_db_lib_dir}/ns-repo.sh"

# ns_test_db <ns> —— 输出声明的测试库名（必须 `*_test`）；未声明 rc=1。
ns_test_db() {
  local ns="${1:-}" conf="${2:-}" db
  [ -n "$ns" ] || return 1
  if [ -z "$conf" ]; then
    if conf="$(ns_repo_conf "$ns" 2>/dev/null)" && [ -f "$conf" ]; then
      :
    elif [ -f "${PROJECT_ROOT}/.alioth/platform.conf" ] &&
      [ "$(basename "${PROJECT_ROOT}")" = "Alioth-NS-${ns}" ]; then
      conf="${PROJECT_ROOT}/.alioth/platform.conf"
    else
      return 1
    fi
  fi
  [ -f "$conf" ] || return 1
  # 声明面为 shell 片段：subshell source 取键（NO_REGEX_FOR_PARSING）。
  # 先清 ambient TEST_DB：声明面缺该键时不得继承调用方 shell 变量（test-all 的 TEST_DB
  # 是测试库 URL，曾被误当库名读回 → 所有 ns 测试库解析成平台 URL）。
  # shellcheck source=/dev/null
  db="$(
    unset TEST_DB
    source "$conf" >/dev/null 2>&1
    printf '%s' "${TEST_DB:-}"
  )"
  [ -n "$db" ] || return 1
  case "$db" in
    *_test) printf '%s\n' "$db" ;;
    *) return 1 ;;
  esac
}

# ── 自检（--self-test；返回 0=全部通过）──────────────────────────────────
# 仅直接执行时运行：source 本文件的调用方（如 reset-db.sh --self-test 的非法参数路径）
# MUST NOT 因位置参数同名而提前 exit。
if [ "${BASH_SOURCE[0]}" = "$0" ] && [ "${1:-}" = "--self-test" ]; then
  _tmp="$(mktemp -d)"
  trap 'rm -rf "$_tmp"' EXIT
  _fail=0
  _assert() { # $1=描述 $2=期望 $3=实得
    if [ "$2" = "$3" ]; then printf 'ok   %s\n' "$1"; else printf 'FAIL %s（期望 %s，实得 %s）\n' "$1" "$2" "$3"; _fail=1; fi
  }
  printf 'TEST_DB=aliothstudio_test\n' >"$_tmp/conf"
  _assert "声明命中" "aliothstudio_test" "$(ns_test_db SE "$_tmp/conf")"
  printf 'FE_PORT=1\n' >"$_tmp/conf"
  _assert "未声明 → 空" "" "$(ns_test_db SE "$_tmp/conf")"
  printf 'TEST_DB=aliothstudio_dev\n' >"$_tmp/conf"
  _assert "非 *_test → 拒" "" "$(ns_test_db SE "$_tmp/conf")"
  printf 'FE_PORT=1\n' >"$_tmp/conf"
  TEST_DB="postgres://isahl@localhost:5432/aliothstudio_test" _assert "ambient TEST_DB 不泄漏" "" "$(TEST_DB="postgres://isahl@localhost:5432/aliothstudio_test" ns_test_db SE "$_tmp/conf")"
  exit "$_fail"
fi
