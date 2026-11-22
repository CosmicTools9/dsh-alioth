#!/usr/bin/env bash
# Boot the DeepSeek Harness web profile with the full Alioth plugin group
# (bundle patch: env + tool/guard/verify plugins + auth trio + billing +
# feedback) and open the browser. Needs DEEPSEEK_API_KEY for real model calls;
# ALIOTH_PRE_PROC_ROOT overrides the default Pre-Proc root. A previous dsh
# instance still holding the port is stopped automatically (SIGTERM, then
# SIGKILL); a non-dsh process on the port aborts the launch instead.
set -euo pipefail

HOST="${DSH_WEB_HOST:-127.0.0.1}"
PORT="${DSH_WEB_PORT:-3100}"
URL="http://${HOST}:${PORT}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

# The bundle mounts every plugin BY PACKAGE NAME and the web profile resolves
# them through DSH's profile fallback, so the @dsh-alioth/* links must exist
# before boot — otherwise the launch dies with "Cannot find package … imported
# from ~/.dsh/profiles/web/". Idempotent, and it fails loudly on a missing
# package directory, which is the right place to notice one.
bash "$ROOT/scripts/link-dsh-profiles.sh"

# Stop a previous dsh web instance on $PORT. Only dsh-launched processes are
# reaped (the harness bin path names deepseek-harness, and the workspace is
# named dsh-alioth — a bare '/dsh/' substring matches neither); anything else
# must be freed by the operator.
free_port() {
  local pids
  pids="$(lsof -nP -tiTCP:"$PORT" -sTCP:LISTEN 2>/dev/null || true)"
  [ -z "$pids" ] && return 0
  local pid cmd
  for pid in $pids; do
    cmd="$(ps -p "$pid" -o command= 2>/dev/null || true)"
    if [ -z "$cmd" ] || ! printf '%s' "$cmd" | grep -qE '/dsh/|dsh-alioth|deepseek-harness'; then
      echo "port $PORT is held by a non-dsh process (pid $pid): $cmd" >&2
      exit 1
    fi
  done
  echo "stopping previous dsh web instance on port $PORT: $pids" >&2
  # shellcheck disable=SC2086 # $pids carries multiple PIDs intentionally
  kill $pids 2>/dev/null || true
  for _ in $(seq 1 10); do
    if ! lsof -nP -tiTCP:"$PORT" -sTCP:LISTEN >/dev/null 2>&1; then return 0; fi
    sleep 0.3
  done
  echo "previous instance did not stop gracefully, forcing" >&2
  # shellcheck disable=SC2086 # $pids carries multiple PIDs intentionally
  kill -9 $pids 2>/dev/null || true
  sleep 0.3
}

free_port

pnpm exec dsh --profile web --patch packages/alioth/bundle-alioth/cordis.patch.yml --host "$HOST" --port "$PORT" &
SERVER_PID=$!
cleanup() { kill "$SERVER_PID" 2>/dev/null || true; }
trap cleanup EXIT INT TERM

ready=false
for _ in $(seq 1 120); do
  # Any HTTP response means the server is serving: the harness web auth answers
  # 401 on "/" without the boot token URL, so -f (fail on 4xx) would never pass
  # and this loop would kill a healthy server after the timeout.
  if curl -s -o /dev/null "$URL" 2>/dev/null; then
    ready=true
    break
  fi
  if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    echo "dsh web server exited before becoming ready" >&2
    exit 1
  fi
  sleep 0.5
done

if [ "$ready" != true ]; then
  echo "dsh web server did not become ready on $URL" >&2
  exit 1
fi

echo "dsh web serving at $URL"
if [ "${DSH_OPEN:-1}" != "0" ]; then
  open "$URL"
  echo "opened $URL in the default browser"
fi

wait "$SERVER_PID"
