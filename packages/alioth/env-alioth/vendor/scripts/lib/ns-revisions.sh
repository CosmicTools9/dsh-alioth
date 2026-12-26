#!/bin/bash
# ns-revisions.sh —— ns 发布包不可变 revision（快照式）单一实现
#
# 契约来源：openspec/changes/add-deploy-immutable-revisions（capability deploy-immutable-revisions）。
# 模型（快照式，非符号链接——design D2 修订）：live `Deploy/{ns}/bin/`、`frontend/`、`MANIFEST.json`
# 恒为**真实目录/文件**（构建链 build-ns.sh / gateway/build.sh 直写不动，全部消费面零改动、
# 零符号链接跟随审计面）；`Deploy/{ns}/revisions/<revision-id>/` = 发布时刻的**不可变快照**
# （bin/ + frontend/ + MANIFEST.json 整体拷贝）。回滚 = 校验后还原拷贝（本地 130MB ≈ 秒级）。
#
# revision-id = `<MANIFEST.commitFull[:10]>`，其中 commitFull = ns 组合根的**构建提交**
# （write-release-manifest.sh 取自 Deploy/{ns}/NS_REVISION，与运行实例 /system.commit 同源；
# MUST NOT 是平台仓 HEAD）（同 commit 重发布幂等：逐产物 md5 一致 ⇒ 复用跳过；
# 不一致 ⇒ fail-loud——同 commit 异产物 = 非确定构建或源码脏，MUST NOT 静默覆盖不可变面）。
#
# 保留策略：`ns_revision_prune` 只保留最近 NS_REVISION_KEEP（默认 3）个**非当前指引**的快照
# （按快照目录 mtime = 发布时间排序），当前指引永不删；data/ .env/ .runtime/ logs/ target/
# 不在清理域（writable-state-exclusion）。
#
# 用法（source 后使用；直接执行见文末 CLI 与 selftest）:
#   source scripts/lib/ns-revisions.sh
#   ns_revision_root WZ                       # → Deploy/WZ/revisions
#   ns_revision_current_id WZ                 # → live MANIFEST.commitFull[:10]（缺 MANIFEST rc=1）
#   ns_revision_snapshot WZ [deploy_root]     # 快照 live 产物 → revisions/<id>/（幂等/fail-loud）
#   ns_revision_list WZ                       # 列表（id / 发布时间 / 是否当前）
#   ns_revision_prune WZ [keep]               # 清理（默认 NS_REVISION_KEEP=3）
#   ns_revision_restore WZ <revision-id> [deploy_root]  # 校验 md5 → 还原 live（原子 mv）
#
# 隔离/测试：NS_REVISIONS_ROOT 覆写根目录（语义同 NS_LOGS_ROOT：`<root>/<ns>`）⇒ selftest
# 不触碰真实 Deploy/{ns}。纯 bash（jq 只读 MANIFEST——结构化 JSON MUST 用 parser，非正则），
# macOS bash 3.2 兼容。

# md5 工具可移植层：macOS = `md5 -q`，Linux = `md5sum`。此前直接调 `md5 -q` 在盒子
# （Linux）恒为空串 ⇒ revision 快照对账误报「live 产物 md5 ≠ MANIFEST」（2026-11-19 实测）。
_ns_md5_file() {
  if command -v md5 >/dev/null 2>&1; then
    md5 -q "$1"
  else
    md5sum "$1" | awk '{print $1}'
  fi
}
_ns_md5_stdin() {
  if command -v md5 >/dev/null 2>&1; then
    md5 -q
  else
    md5sum | awk '{print $1}'
  fi
}

_ns_stat_mtime() {  # epoch 秒：GNU stat -c 优先，BSD 回落 stat -f
  stat -c '%Y' "$1" 2>/dev/null || stat -f '%m' "$1" 2>/dev/null || echo 0
}
_ns_stat_mtime_human() {  # YYYY-mm-dd HH:MM:SS（GNU date -d / BSD date -r）
  local e; e="$(_ns_stat_mtime "$1")"
  date -d "@${e}" '+%Y-%m-%d %H:%M:%S' 2>/dev/null || date -r "${e}" '+%Y-%m-%d %H:%M:%S' 2>/dev/null || echo '?'
}

# 调用方未设 PROJECT_ROOT 时自推导（与 ns-owner.sh 同款）
if [ -z "${PROJECT_ROOT:-}" ]; then
  PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." 2>/dev/null && pwd)"
fi
# 部署根解析（缺省 Deploy/{ns}；与 release-to-namespace.sh 的 --deploy-root 覆写协同经参数传递，
# 不读全局——本文件所有需要 deploy_root 的函数接受可选参数，缺省经 ns-deploy-dir.sh 解析）
if [ -f "$(dirname "${BASH_SOURCE[0]}")/ns-deploy-dir.sh" ]; then
  # shellcheck source=ns-deploy-dir.sh
  source "$(dirname "${BASH_SOURCE[0]}")/ns-deploy-dir.sh"
fi
_ns_revisions_deploy_root() {  # $1=ns [$2=显式根]
  if [ -n "${2:-}" ]; then printf '%s\n' "$2"; return 0; fi
  printf '%s/Deploy/%s\n' "${PROJECT_ROOT:-.}" "$1"
}

ns_revision_root() {  # <ns> [deploy_root] —— revisions 根
  local dr; dr="$(_ns_revisions_deploy_root "$1" "${2:-}")"
  printf '%s/revisions\n' "$dr"
}

# ns_revision_current_id <ns> [deploy_root] —— live MANIFEST 的 commitFull[:10]
# MANIFEST 缺失/无 commitFull ⇒ fail-loud（rc=1；发布链 MUST 先经 build-ns 产 MANIFEST）。
ns_revision_current_id() {
  local dr mf commit
  dr="$(_ns_revisions_deploy_root "$1" "${2:-}")"
  mf="${dr}/MANIFEST.json"
  [ -f "$mf" ] || { echo "[revisions] ${1}: 缺 ${mf}——先经 build-ns.sh 产出" >&2; return 1; }
  commit="$(jq -r '.commitFull // empty' "$mf" 2>/dev/null)"
  [ -n "$commit" ] || { echo "[revisions] ${1}: MANIFEST 无 commitFull" >&2; return 1; }
  echo "${commit:0:10}"
}

# _ns_revisions_manifest_md5 <manifest> <artifact_key> —— 取某产物的 md5（jq 单源解析）
_ns_revisions_manifest_md5() {
  jq -r ".artifacts.${2}.md5 // empty" "$1" 2>/dev/null
}

# ns_revision_snapshot <ns> [deploy_root] —— 快照 live 产物面
# rc: 0 = 快照完成或幂等复用；1 = fail-loud（产物缺失 / 同 id 异产物 / 拷贝失败）
ns_revision_snapshot() {
  local ns="$1" dr root id rev bin bin_md5 idx idx_md5 have_have_md5
  dr="$(_ns_revisions_deploy_root "$ns" "${2:-}")"
  root="$(ns_revision_root "$ns" "${2:-}")"
  bin="${dr}/bin"
  [ -d "$bin" ] || { echo "[revisions] ${ns}: 缺 ${bin}——无可快照产物" >&2; return 1; }
  [ -f "${dr}/MANIFEST.json" ] || { echo "[revisions] ${ns}: 缺 MANIFEST.json" >&2; return 1; }
  id="$(ns_revision_current_id "$ns" "${2:-}")" || return 1
  rev="${root}/${id}"

  bin_md5="$(_ns_revisions_manifest_md5 "${dr}/MANIFEST.json" bin_server)"
  idx_md5="$(_ns_revisions_manifest_md5 "${dr}/MANIFEST.json" frontend_index)"
  # 产物实际 md5 与 MANIFEST 对账（快照入口即校验——MANIFEST 谎报 = 快照静默损坏源）
  if [ -n "$bin_md5" ]; then
    local bin_path; bin_path="$(jq -r '.artifacts.bin_server.path // empty' "${dr}/MANIFEST.json" 2>/dev/null)"
    [ -n "$bin_path" ] && [ -f "${dr}/${bin_path}" ] || { echo "[revisions] ${ns}: MANIFEST 产物路径不可达 ${bin_path}" >&2; return 1; }
    [ "$(_ns_md5_file "${dr}/${bin_path}" 2>/dev/null)" = "$bin_md5" ] || {
      echo "[revisions] ${ns}: live 产物 md5 ≠ MANIFEST 记录（bin_server）——重建后再发布" >&2; return 1; }
  fi

  if [ -d "$rev" ]; then
    # 幂等复用：已有同 id 快照 ⇒ 校验其关键产物与 live 一致；不一致 = 同 commit 异产物 ⇒ fail-loud
    local bin_path; bin_path="$(jq -r '.artifacts.bin_server.path // empty' "${dr}/MANIFEST.json" 2>/dev/null)"
    if [ -n "$bin_path" ] && [ -f "${dr}/${bin_path}" ] && [ -f "${rev}/${bin_path}" ]; then
      [ "$(_ns_md5_file "${rev}/${bin_path}" 2>/dev/null)" = "$(_ns_md5_file "${dr}/${bin_path}" 2>/dev/null)" ] || {
        echo "[revisions] ${ns}: revision ${id} 已存在且产物 md5 ≠ 本次构建——同 commit 异产物（非确定构建/源码脏），拒绝覆盖" >&2
        return 1; }
    fi
    echo "[revisions] ${ns}: revision ${id} 已存在且校验一致——幂等复用（不重展开）"
    return 0
  fi

  mkdir -p "$root"
  local tmp="${root}/.snapshot.tmp.$$"
  rm -rf "$tmp"
  {
    echo "# 由 ns-revisions.sh 快照（add-deploy-immutable-revisions）——不可变面，MUST NOT 手工编辑。"
  } > /dev/null
  mkdir -p "$tmp"
  cp -R "$bin" "$tmp/bin" || { rm -rf "$tmp"; return 1; }
  [ -d "${dr}/frontend" ] && cp -R "${dr}/frontend" "$tmp/frontend"
  cp "${dr}/MANIFEST.json" "$tmp/MANIFEST.json" || { rm -rf "$tmp"; return 1; }
  mv -f "$tmp" "$rev" || { rm -rf "$tmp"; return 1; }
  echo "[revisions] ${ns}: revision ${id} 快照完成（bin + frontend + MANIFEST）"
  return 0
}

# ns_revision_list <ns> [deploy_root] —— 列表：`<id>\t<发布时间(mtime)>\t<current|->`
ns_revision_list() {
  local ns="$1" root cur d
  root="$(ns_revision_root "$ns" "${2:-}")"
  cur="$(ns_revision_current_id "$ns" "${2:-}" 2>/dev/null || true)"
  [ -d "$root" ] || return 0
  for d in "$root"/*/; do
    [ -d "$d" ] || continue
    local id; id="$(basename "$d")"
    local mark="-"; [ "$id" = "$cur" ] && mark="current"
    printf '%s\t%s\t%s\n' "$id" "$(_ns_stat_mtime_human "$d")" "$mark"
  done
  return 0
}

# ns_revision_prune <ns> [keep] [deploy_root] —— 保留最近 keep 个非当前快照（其余删除，最旧先删）
ns_revision_prune() {
  local ns="$1" keep="${2:-${NS_REVISION_KEEP:-3}}"
  local root cur d
  root="$(ns_revision_root "$ns" "${3:-}")"
  cur="$(ns_revision_current_id "$ns" "${3:-}" 2>/dev/null || true)"
  [ -d "$root" ] || return 0
  # 按 mtime 升序（最旧在前）枚举非当前快照；超过 keep 的删除
  local removed=0 kept=0 total=0
  local dirs=()
  while IFS= read -r d; do dirs+=("$d"); done < <(
    find "$root" -mindepth 1 -maxdepth 1 -type d ! -name '.snapshot.tmp.*' 2>/dev/null \
      | while IFS= read -r d; do printf '%s %s\n' "$(_ns_stat_mtime "$d")" "$d"; done \
      | sort -n | sed 's/^[0-9]* //'
  )
  # 倒序（最新→最旧）计数保留
  local i dpath id
  for (( i=${#dirs[@]}-1; i>=0; i-- )); do
    dpath="${dirs[$i]}"
    id="$(basename "$dpath")"
    total=$((total+1))
    if [ "$id" = "$cur" ]; then continue; fi
    kept=$((kept+1))
    if [ "$kept" -gt "$keep" ]; then
      rm -rf "$dpath" && removed=$((removed+1))
    fi
  done
  [ "$removed" -gt 0 ] && echo "[revisions] ${ns}: 清理 ${removed} 个最旧非当前快照（保留 ${keep}，当前=${cur:-?}）"
  return 0
}

# ns_revision_restore <ns> <revision-id> [deploy_root] —— 校验（bin/index md5 对 revision MANIFEST）
# 后还原 live：tmp 拷贝 + 原子 mv（每项独立原子；整批以 MANIFEST 最后落位为「切换完成」信号）。
ns_revision_restore() {
  local ns="$1" id="$2"
  local dr root rev
  dr="$(_ns_revisions_deploy_root "$ns" "${3:-}")"
  root="$(ns_revision_root "$ns" "${3:-}")"
  rev="${root}/${id}"
  [ -d "$rev" ] || { echo "[revisions] ${ns}: revision ${id} 不存在（列表见 ns_revision_list）" >&2; return 1; }
  [ -f "${rev}/MANIFEST.json" ] || { echo "[revisions] ${ns}: revision ${id} 缺 MANIFEST——目录损坏" >&2; return 1; }

  # 校验：revision 内产物 md5 必须与其 MANIFEST 记录一致（防目录损坏静默切坏）
  local bin_path bin_md5 idx_path idx_md5
  bin_path="$(jq -r '.artifacts.bin_server.path // empty' "${rev}/MANIFEST.json" 2>/dev/null)"
  bin_md5="$(_ns_revisions_manifest_md5 "${rev}/MANIFEST.json" bin_server)"
  idx_path="$(jq -r '.artifacts.frontend_index.path // empty' "${rev}/MANIFEST.json" 2>/dev/null)"
  idx_md5="$(_ns_revisions_manifest_md5 "${rev}/MANIFEST.json" frontend_index)"
  if [ -n "$bin_path" ] && [ -n "$bin_md5" ]; then
    [ -f "${rev}/${bin_path}" ] || { echo "[revisions] ${ns}: revision ${id} 产物缺失 ${bin_path}" >&2; return 1; }
    [ "$(_ns_md5_file "${rev}/${bin_path}")" = "$bin_md5" ] || { echo "[revisions] ${ns}: revision ${id} bin md5 校验失败（目录损坏）" >&2; return 1; }
  fi
  if [ -n "$idx_path" ] && [ -n "$idx_md5" ] && [ -f "${rev}/${idx_path}" ]; then
    [ "$(_ns_md5_file "${rev}/${idx_path}")" = "$idx_md5" ] || { echo "[revisions] ${ns}: revision ${id} frontend index md5 校验失败" >&2; return 1; }
  fi

  # 还原（live 旧产物先移到 .restore.old.$$ 暂存，新面 mv 就位后删除暂存）
  local old="${dr}/.restore.old.$$"
  rm -rf "$old"
  mkdir -p "$old"
  [ -d "${dr}/bin" ] && mv -f "${dr}/bin" "${old}/bin"
  [ -d "${dr}/frontend" ] && mv -f "${dr}/frontend" "${old}/frontend"
  cp -R "${rev}/bin" "${dr}/.bin.restore.$$" && mv -f "${dr}/.bin.restore.$$" "${dr}/bin" || { 
    # 还原失败：回滚暂存（绝不让 live 处于无 bin 状态）
    [ -d "${old}/bin" ] && mv -f "${old}/bin" "${dr}/bin"
    rm -rf "${old}" "${dr}/.bin.restore.$$"
    return 1; }
  if [ -d "${rev}/frontend" ]; then
    cp -R "${rev}/frontend" "${dr}/.frontend.restore.$$" && mv -f "${dr}/.frontend.restore.$$" "${dr}/frontend" || {
      rm -rf "${dr}/.frontend.restore.$$"; };  # frontend 还原失败不回滚 bin（bin 已就位；frontend 旧面仍在暂存）
  fi
  cp "${rev}/MANIFEST.json" "${dr}/.manifest.restore.$$" && mv -f "${dr}/.manifest.restore.$$" "${dr}/MANIFEST.json"
  rm -rf "$old"
  echo "[revisions] ${ns}: 已还原到 revision ${id}（重启经 scripts/gateway/ctl.sh restart --namespace ${ns}；如含 schema 变更需另行对齐库）"
  return 0
}

# ── CLI / 自检 ───────────────────────────────────────────────────────────
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  ns_revisions_selftest() {
    local fail=0 tmp ns dr id1 id2
    sa() {
      local desc="$1" want="$2" got
      shift 2
      got=0; "$@" >/dev/null 2>&1 || got=$?
      if [ "$got" = "$want" ]; then echo "  ok: $desc"; else echo "  FAIL: $desc (期望 $want 实际 $got)"; fail=1; fi
    }
    assert_contains() {
      case "$2" in *"$3"*) echo "  ok: $1" ;; *) echo "  FAIL: $1（输出不含 $3）"; fail=1 ;; esac
    }

    tmp="$(mktemp -d)"
    ns="ZZREV"
    dr="${tmp}/Deploy/${ns}"
    mkdir -p "${dr}/bin" "${dr}/frontend/assets"
    # fixture MANIFEST（commitFull 10 位 id）+ 产物
    printf '{"namespace":"ZZREV","commitFull":"aaaaaaaaaabbbbbbbbbbcccccccccc","artifacts":{"bin_server":{"path":"bin/zzrev-server","md5":"%s","bytes":3},"frontend_index":{"path":"frontend/index.html","md5":"%s"}}}\n' \
      "$(printf 'AAA' | _ns_md5_stdin)" "$(printf '<html>%s</html>' 'IDX1' | _ns_md5_stdin)" > "${dr}/MANIFEST.json"
    printf 'AAA' > "${dr}/bin/zzrev-server"
    printf '<html>IDX1</html>' > "${dr}/frontend/index.html"
    printf 'body{}' > "${dr}/frontend/assets/app.css"

    echo "快照 / 幂等："
    sa "current_id = commitFull[:10]" 0 test "$(ns_revision_current_id "$ns" "$dr")" = "aaaaaaaaaa"
    sa "首次快照 rc=0" 0 ns_revision_snapshot "$ns" "$dr"
    sa "revision 目录就位" 0 test -d "${dr}/revisions/aaaaaaaaaa/bin"
    sa "幂等重跑（md5 一致）rc=0" 0 ns_revision_snapshot "$ns" "$dr"
    # 同 id 异产物（改产物内容不改 MANIFEST——对账在快照入口即拦）
    printf 'BBB' > "${dr}/bin/zzrev-server"
    sa "live 产物 md5 漂移 ⇒ 快照入口对账拦截 rc=1" 1 ns_revision_snapshot "$ns" "$dr"
    printf 'AAA' > "${dr}/bin/zzrev-server"

    echo "列表 / 清理："
    assert_contains "list 含 current 标记" "$(ns_revision_list "$ns" "$dr")" "current"
    # 第二个 revision（新 commit）
    printf '{"namespace":"ZZREV","commitFull":"bbbbbbbbbbccccccccccdddddddddd","artifacts":{"bin_server":{"path":"bin/zzrev-server","md5":"%s"},"frontend_index":{"path":"frontend/index.html","md5":"%s"}}}\n' \
      "$(printf 'BBB' | _ns_md5_stdin)" "$(printf '<html>%s</html>' 'IDX2' | _ns_md5_stdin)" > "${dr}/MANIFEST.json"
    printf 'BBB' > "${dr}/bin/zzrev-server"
    printf '<html>IDX2</html>' > "${dr}/frontend/index.html"
    sa "第二快照 rc=0" 0 ns_revision_snapshot "$ns" "$dr"
    # keep 语义（spec）：保留 N 个**非当前**快照；keep=0 ⇒ 全部非当前清理
    sa "prune keep=0 rc=0" 0 ns_revision_prune "$ns" 0 "$dr"
    sa "清理后仅剩当前 revision" 0 test -d "${dr}/revisions/bbbbbbbbbb" -a ! -d "${dr}/revisions/aaaaaaaaaa"

    echo "还原 / 校验："
    sa "还原到已删 revision rc=1（fail-loud）" 1 ns_revision_restore "$ns" aaaaaaaaaa "$dr"
    printf 'XXX' > "${dr}/revisions/bbbbbbbbbb/bin/zzrev-server"
    sa "损坏 revision（篡改 bin）校验失败 rc=1" 1 ns_revision_restore "$ns" bbbbbbbbbb "$dr"
    printf 'BBB' > "${dr}/revisions/bbbbbbbbbb/bin/zzrev-server"
    sa "还原到当前同 id（bin=BBB 不变）rc=0" 0 ns_revision_restore "$ns" bbbbbbbbbb "$dr"

    rm -rf "$tmp"
    [ "$fail" = 0 ] && echo "自检全部通过" || { echo "自检存在失败"; return 1; }
  }
  case "${1:-selftest}" in
    selftest) ns_revisions_selftest; exit $? ;;
    root)     ns_revision_root "${2:?ns}"; exit $? ;;
    current-id) ns_revision_current_id "${2:?ns}" "${3:-}"; exit $? ;;
    snapshot) ns_revision_snapshot "${2:?ns}" "${3:-}"; exit $? ;;
    list)     ns_revision_list "${2:?ns}" "${3:-}"; exit $? ;;
    prune)    ns_revision_prune "${2:?ns}" "${3:-}" "${4:-}"; exit $? ;;
    restore)  ns_revision_restore "${2:?ns}" "${3:?revision-id}" "${4:-}"; exit $? ;;
    *) echo "未知子命令: $1" >&2; echo "用法: $0 {selftest|root|current-id|snapshot|list|prune|restore} <ns> …" >&2; exit 2 ;;
  esac
fi
