#!/bin/bash
# e2e-login.sh — E2E 登录流程的**唯一实现**（HTTP token 登录 / 浏览器表单登录 / 会话态判定）
#
# 为什么要有（2026-10-29 审计，change unify-e2e-wait-and-login）：登录曾内联 ≥10 份——
# 各自的 curl 载荷、jq 与 bun 两套 token 提取口径、各自的表单选择器与轮询节拍，
# 连两对逐字孪生（final-e2e-batch{,2}.sh、browser-button-test.ts↔nav-traversal.ts）都各写一遍。
#
# 契约（调用方 MUST 经本库，MUST NOT 内联第二份）：
#   · token 提取口径**唯一** = `jq -r '.access_token // empty'`（不得用 bun/JSON.parse 另立）
#   · 登录成功的判据 = 响应 token 非空（HTTP 面）/ 离开登录页（浏览器面），不是 HTTP 状态码
#
# 用法：
#   source scripts/lib/e2e-login.sh
#   TOKEN="$(el_http_token "$BASE" "$USER" "$PASS")" || exit 1
#   el_ui_login "$BASE" "$USER" "$PASS" --user-sel '#identifier' --pass-sel '#password' --path /auth/login
#
# 依赖：jq（token 提取 / JSON 载荷构造）；浏览器面另需 ego 桥（见下）。
#
# 浏览器面的传输适配（EL_EGO_CALL）：
#   缺省调用 `api <action> [args_json]`（= scripts/e2e/ego-helpers.sh 的桥）。
#   自持 ego-api.mjs 包装的调用方（如 wz-e2e-full-data.sh）只需定义同签名的包装函数并
#   `export EL_EGO_CALL=<函数名>` 即可复用同一份表单登录实现。
#
# 环境变量缺省（均可在调用处覆盖，用于保留逐脚本原值）：
#   EL_UI_USER_SEL / EL_UI_PASS_SEL   表单字段选择器（缺省 #identifier / #password）
#   EL_UI_PATH                        导航落点路径（缺省 /：未登录会重定向到登录页）
#   EL_UI_TIMEOUT                     离开登录页的总预算秒数（缺省 15）
#   EL_HTTP_USER_FIELD                登录载荷用户名字段（缺省 username）

# ── 传输适配 ─────────────────────────────────────────────────────────────
# el_ego <action> [args_json] —— stdout = ego 桥原始 JSON
el_ego() {
  local fn="${EL_EGO_CALL:-api}"
  if ! command -v "$fn" >/dev/null 2>&1; then
    echo "el_ego: 未找到 ego 桥函数 ${fn}（先 source scripts/e2e/ego-helpers.sh，或设 EL_EGO_CALL）" >&2
    return 1
  fi
  "$fn" "$@"
}

# el_eval_js <js-code> —— 页面内求值；stdout = data（字符串原样），失败空 + rc≠0
el_eval_js() {
  local code="${1:?el_eval_js 需要 js 代码}" args out
  args="$(jq -nc --arg c "$code" '{code:$c}')" || return 1
  out="$(el_ego evaluate "$args" 2>/dev/null)" || return 1
  printf '%s' "$out" | jq -r '.data // empty' 2>/dev/null
}

# el_pathname —— 当前 location.pathname（失败为空）
el_pathname() { el_eval_js 'location.pathname'; }

# el_on_login_page <pathname> —— 0 = 仍在登录页
#   覆盖 /login、/auth/login 及带前缀/查询的变体（两个历史口径 `grep -q "/login"` 与
#   `grep -qE "/login|/auth/login"` 的并集，后者被前者子串覆盖）
el_on_login_page() {
  case "${1:-}" in
    */login*) return 0 ;;
  esac
  return 1
}

# ── HTTP token 登录（curl + jq）───────────────────────────────────────────
# el_http_token <base_url> <user> <pass> [login_path] [timeout_s] [connect_timeout_s]
#   stdout = access_token（成功）；失败 ⇒ stdout 空 + stderr 诊断 + rc≠0。
#   login_path 缺省 /auth/login；timeout 缺省 15s、connect 缺省 5s（各站点原值经参数保留）。
el_http_token() {
  local base="${1:?el_http_token 需要 base_url}" user="${2:-}" pass="${3:-}"
  local path="${4:-/auth/login}" timeout="${5:-15}" connect="${6:-5}"
  local field="${EL_HTTP_USER_FIELD:-username}"
  local payload resp token
  payload="$(jq -nc --arg u "$user" --arg p "$pass" --arg f "$field" '{($f):$u,password:$p}')" || return 1
  resp="$(curl -s --connect-timeout "$connect" -m "$timeout" -X POST "${base}${path}" \
    -H 'Content-Type: application/json' -d "$payload" 2>/dev/null)" || {
    echo "el_http_token: 请求失败（${base}${path}）" >&2
    return 1
  }
  token="$(printf '%s' "$resp" | jq -r '.access_token // empty' 2>/dev/null || true)"
  if [ -z "$token" ]; then
    echo "el_http_token: 未取到 access_token（${base}${path}，响应 $(printf '%s' "$resp" | head -c 180)）" >&2
    return 1
  fi
  printf '%s\n' "$token"
}

# ── 浏览器表单登录 ───────────────────────────────────────────────────────
# el_ui_login <base_url> <user> <pass> [--user-sel S] [--pass-sel S] [--click-sel S]
#            [--path P] [--timeout N]
#   0 = 已登录（原本已登录或表单登录成功）/ 1 = 登录失败 / 2 = 参数错误。
#   成功判据 = 离开登录页；表单提交按钮缺省按文案（登录 / Sign in）或 `[type=submit]` 定位，
#   与两个历史实现（网关文案按钮 / Meta submit 按钮）等价。
el_ui_login() {
  if [ $# -lt 3 ]; then
    echo "el_ui_login: 需要 <base_url> <user> <pass>" >&2
    return 2
  fi
  local base="${1%/}" user="$2" pass="$3"
  shift 3
  local user_sel="${EL_UI_USER_SEL:-#identifier}" pass_sel="${EL_UI_PASS_SEL:-#password}"
  local click_sel="" path="${EL_UI_PATH:-/}" timeout="${EL_UI_TIMEOUT:-15}"
  while [ $# -gt 0 ]; do
    case "$1" in
      --user-sel) user_sel="${2:-}"; shift 2 ;;
      --pass-sel) pass_sel="${2:-}"; shift 2 ;;
      --click-sel) click_sel="${2:-}"; shift 2 ;;
      --path) path="${2:-/}"; shift 2 ;;
      --timeout) timeout="${2:-15}"; shift 2 ;;
      *)
        echo "el_ui_login: 未知参数 $1" >&2
        return 2
        ;;
    esac
  done
  case "$path" in
    /*) ;;
    *) path="/${path}" ;;
  esac
  if [ -z "$user" ] || [ -z "$pass" ]; then
    echo "el_ui_login: 缺少凭据（user/pass）——无法登录，任务将停在登录页" >&2
    return 1
  fi

  el_ego navigate "$(jq -nc --arg u "${base}${path}" '{url:$u}')" >/dev/null 2>&1 || true
  el_ego wait_ready "$(jq -nc --argjson t 15 '{timeout:$t}')" >/dev/null 2>&1 || true

  local current
  current="$(el_pathname)"
  if ! el_on_login_page "$current"; then
    echo "✅ 已登录（${current:-/}）"
    return 0
  fi

  el_ego fill "$(jq -nc --arg s "$user_sel" --arg v "$user" '{selector:$s,value:$v}')" >/dev/null 2>&1 || true
  el_ego fill "$(jq -nc --arg s "$pass_sel" --arg v "$pass" '{selector:$s,value:$v}')" >/dev/null 2>&1 || true
  if [ -n "$click_sel" ]; then
    el_ego click "$(jq -nc --arg s "$click_sel" '{selector:$s}')" >/dev/null 2>&1 || true
  else
    el_eval_js '(() => { const bs = [...document.querySelectorAll("button")]; const t = (x) => (x.textContent || "").trim(); const b = bs.find((x) => t(x) === "登录" || t(x) === "登 录" || t(x) === "Sign in") || bs.find((x) => x.type === "submit"); if (!b) return "no-button"; b.click(); return "clicked"; })()' >/dev/null 2>&1 || true
  fi

  # 轮询离开登录页（250ms 粒度，总预算 = timeout 秒）
  local attempts=$((timeout * 4)) i=0
  while [ "$i" -lt "$attempts" ]; do
    sleep 0.25
    current="$(el_pathname)"
    if ! el_on_login_page "$current"; then
      echo "✅ 登录成功（${current:-/}）"
      return 0
    fi
    i=$((i + 1))
  done
  echo "❌ 登录失败（仍在 ${current:-登录页}）" >&2
  return 1
}
