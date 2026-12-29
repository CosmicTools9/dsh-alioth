#!/bin/sh
# shellcheck disable=SC2016 # this file passes intentional single-quoted JS/bash scripts to node -e and bash -c
# Keyless container self-check (entry `--check`):
#   1. composition smoke — full plugin group on a real Context (it asserts the
#      model-facing tool set itself, so the count is never stale here),
#      assembled model source ready, schema_info round-trip, doctor core green
#   2. doctor — model snapshot + PostgreSQL 18 (started by docker-entry.sh) + isahl_meta health
# Exits non-zero on any failure. No LLM key, no network needed.
set -eu

echo "== dsh-alioth container self-check =="
echo "--- composition smoke (group mount, tools, round-trip) ---"
node --import tsx /app/scripts/smoke-composition.ts
echo "--- console build artifacts (web face built, not just the libraries) ---"
for f in /deepseek-harness/apps/web/dist/index.html /deepseek-harness/.dsh-build/client-build-environment.json; do
  if [ ! -f "$f" ]; then
    echo "FAIL: $f missing — the console would serve missing/stale client assets (Failed to load plugins)";
    exit 1;
  fi
done
echo "console artifacts OK: $(find /deepseek-harness/apps/web/dist -type f | wc -l | tr -d ' ') files in dist, record commit=$(sed -n 's/.*\"DSH_CLIENT_COMMIT_HASH\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p' /deepseek-harness/.dsh-build/client-build-environment.json | head -n 1)"
echo "--- licenses/notices (redistributed code must ship its license) ---"
for f in /app/LICENSE /app/NOTICE /app/THIRD_PARTY_NOTICES.md \
         /deepseek-harness/LICENSE /deepseek-harness/THIRD_PARTY_NOTICES.md; do
  if [ ! -f "$f" ]; then
    echo "FAIL: $f missing — the image redistributes Apache-2.0/MIT code without its license/notice";
    exit 1;
  fi
done
echo "licenses/notices OK"
echo "--- app_agent_verify_bridge binary (shipped & executable) ---"
BRIDGE_BIN="${APPAGENT_VERIFY_BRIDGE_BIN:-/opt/alioth-bridge/app_agent_verify_bridge}"
if [ ! -x "${BRIDGE_BIN}" ]; then
  echo "FAIL: app_agent_verify_bridge is not executable at ${BRIDGE_BIN}";
  exit 1
fi
BRIDGE_HELP="$("${BRIDGE_BIN}" --help 2>&1 || true)"
case "${BRIDGE_HELP}" in
  *pipeline_catalog*) echo "bridge binary OK: ${BRIDGE_BIN}" ;;
  *) echo "FAIL: bridge --help lacks pipeline_catalog contract: ${BRIDGE_HELP}"; exit 1 ;;
esac
ONTOLOGY_MAPPING_BIN="${ALIOTH_ONTOLOGY_MAPPING_BIN:-/opt/alioth-tools/ontology-mapping}"
if [ ! -x "${ONTOLOGY_MAPPING_BIN}" ]; then
  echo "FAIL: ontology-mapping gate binary is not executable at ${ONTOLOGY_MAPPING_BIN}";
  exit 1
fi
echo "ontology-mapping gate binary OK: ${ONTOLOGY_MAPPING_BIN}"
GEN_BRIDGE_BIN="${ALIOTH_GEN_BRIDGE_BIN:-/opt/alioth-bridge/ontology-gen-bridge}"
if [ ! -x "${GEN_BRIDGE_BIN}" ]; then
  echo "FAIL: ontology-gen-bridge binary is not executable at ${GEN_BRIDGE_BIN}";
  exit 1
fi
echo "ontology-gen-bridge binary OK: ${GEN_BRIDGE_BIN}"
for toolchain_cmd in cargo rustc cc pnpm bun; do
  if ! command -v "${toolchain_cmd}" >/dev/null 2>&1; then
    echo "FAIL: gate toolchain command '${toolchain_cmd}' is not on PATH in runtime image";
    exit 1
  fi
done
cargo --version && rustc --version && pnpm --version
echo "runtime gate toolchain OK (cargo/rustc/cc/pnpm/bun)"
# Native session flock addon + Landlock launcher (headless/web turns fail without them on Linux).
node -e '
const fs = require("node:fs"), path = require("node:path");
const base = path.join("/deepseek-harness", "native", "system", "packages", `linux-${process.arch}`, "bin");
for (const rel of ["glibc/system.node", "landlock-run"]) {
  const p = path.join(base, rel);
  if (!fs.existsSync(p) || fs.statSync(p).size === 0) { console.error("FAIL: native system binary missing/empty: " + p); process.exit(1); }
  fs.accessSync(p, fs.constants.X_OK);
}
console.log("native system binaries OK: glibc/system.node + landlock-run (linux-" + process.arch + ")");
'
# prototype-tool.js ESBUILD_BIN fallback resolves `esbuild` on PATH.
if ! command -v esbuild >/dev/null 2>&1; then
  echo "FAIL: esbuild is not on PATH (prototype-tool.js build requires it)";
  exit 1
fi
esbuild --version
echo "esbuild on PATH OK"
echo "--- sandbox backend functional probe (bwrap wrapper or Landlock launcher) ---"
if ! command -v bwrap >/dev/null 2>&1; then
  echo "FAIL: bwrap (bubblewrap) is not on PATH in runtime image";
  exit 1;
fi
if bwrap --ro-bind / / --dev /dev --unshare-pid --proc /proc --die-with-parent --tmpfs /tmp -- true >/dev/null 2>&1; then
  echo "sandbox backend OK: bubblewrap via /usr/local/bin/bwrap wrapper"
  # Sandboxed cargo must get a writable, persistent CARGO_HOME (not read-only /usr/local/cargo).
  PROBE_WS="$(mktemp -d /tmp/bwrap-ws-XXXXXX)"
  PROBE_BASE="$(mktemp -d /tmp/bwrap-cargo-base-XXXXXX)"
  if ALIOTH_CARGO_HOME_BASE="${PROBE_BASE}" bwrap --ro-bind / / --dev /dev --unshare-pid --proc /proc --die-with-parent --tmpfs /tmp --bind "${PROBE_WS}" "${PROBE_WS}" -- bash -c 'case "${CARGO_HOME:-}" in /usr/local/cargo) echo "FAIL: CARGO_HOME still points at read-only /usr/local/cargo"; exit 1;; esac; touch "${CARGO_HOME}/.persist-probe" && cargo --version' >/dev/null 2>&1; then
    CARGO_OK=0
  else
    CARGO_OK=$?
  fi
  if ALIOTH_CARGO_HOME_BASE="${PROBE_BASE}" bwrap --ro-bind / / --dev /dev --unshare-pid --proc /proc --die-with-parent --tmpfs /tmp --bind "${PROBE_WS}" "${PROBE_WS}" -- bash -c 'test -f "${CARGO_HOME}/.persist-probe"' >/dev/null 2>&1; then
    PERSIST_OK=0
  else
    PERSIST_OK=$?
  fi
  rm -rf "${PROBE_WS}" "${PROBE_BASE}"
  if [ "${CARGO_OK}" -ne 0 ] || [ "${PERSIST_OK}" -ne 0 ]; then
    echo "FAIL: sandboxed CARGO_HOME is not writable/persistent (writable=${CARGO_OK}, persisted=${PERSIST_OK})";
    exit 1;
  fi
  echo "sandbox CARGO_HOME writable & persistent OK"
else
  case "$(uname -m)" in
    aarch64) LL_ARCH=arm64 ;;
    x86_64) LL_ARCH=x64 ;;
    *) LL_ARCH="" ;;
  esac
  LL_RUN="/deepseek-harness/native/system/packages/linux-${LL_ARCH}/bin/landlock-run"
  if [ -n "${LL_ARCH}" ] && [ -x "${LL_RUN}" ] && "${LL_RUN}" --probe >/dev/null 2>&1; then
    echo "sandbox backend OK: landlock-run (${LL_RUN})"
  else
    echo "FAIL: no usable bash sandbox backend (bwrap probe failed and landlock-run is unsupported)";
    echo "  On kernels without Landlock (or rootless Docker), run the container with:";
    echo "    --security-opt seccomp=<repo>/docker/seccomp-bwrap.json";
    exit 1;
  fi
fi
echo "--- doctor (assembled fixture model source, environment PostgreSQL) ---"
# `builtin` is retired and a container self-check must stay keyless: assemble a fixture source
# (vendored kit + a tiny registry seed) for the check itself. A real deployment passes its own
# ALIOTH_MODEL_SOURCE (see the Dockerfile header).
node --import tsx /app/scripts/assemble-model-source.ts --out /tmp/alioth-check/model-source --fixture-seed
# A freshly created /data has no semantic index: it rebuilds on the first semantic_search,
# so its absence must not fail the container check. Every other check still gates.
ALIOTH_DATA_ROOT="${ALIOTH_DATA_ROOT:-/tmp/alioth-check}" \
ALIOTH_MODEL_SOURCE=/tmp/alioth-check/model-source \
  node --import tsx /app/scripts/alioth-doctor.ts --allow-unbuilt-semantic-index

if [ -f /opt/ego-lite/ego-lite/package/ego-browser/dist/out/index.js ]; then
  echo "--- ego-lite Linux browser backend (real visual-verify capture & probe) ---"
  for f in /usr/bin/chromium /opt/ego-lite/ego-lite/package/ego-browser/dist/out/index.js \
           /app/packages/alioth/env-alioth/vendor/Framework/frontend/components/src/components/feedback-annotation/core/inpage-resolver.ts \
           /app/packages/alioth/env-alioth/vendor/Framework/frontend/components/src/components/feedback-annotation/core/inpage-quote-resolver.ts; do
    if [ ! -e "$f" ]; then
      echo "FAIL: browser capture dependency missing: $f";
      exit 1
    fi
  done
  if ! command -v ego-browser >/dev/null 2>&1; then
    echo "FAIL: ego-browser wrapper missing on PATH";
    exit 1
  fi
  rm -rf /tmp/ego-check-vv /tmp/ego-check-page.html
  cat > /tmp/ego-check-page.html <<'HTML'
<!doctype html><html><head><meta charset="utf-8"></head><body><div id="root"><h1>容器内真实浏览器采集自检</h1><div style="width:360px;height:96px;background:#2563eb;color:#fff;padding:16px">渲染正常</div></div></body></html>
HTML
  if ! VV_OUT="$(cd /tmp && ALIOTH_TMP_ROOT=/tmp timeout 120 bun /app/packages/alioth/env-alioth/vendor/scripts/visual-verify.ts capture file:///tmp/ego-check-page.html --out /tmp/ego-check-vv 2>&1)"; then
    echo "FAIL: visual-verify capture failed: ${VV_OUT}";
    exit 1
  fi
  node -e '
const fs=require("fs");
for (const f of ["desktop.png","tablet.png","mobile.png"]) {
  const b=fs.readFileSync("/tmp/ego-check-vv/"+f);
  if (b.length<256 || b.toString("latin1",0,8)!=="\x89PNG\r\n\x1a\n") { console.error("bad PNG",f,b.length); process.exit(1); }
}
const lay=JSON.parse(fs.readFileSync("/tmp/ego-check-vv/layout-desktop.json","utf8"));
if (lay.ready!==true || lay.viewport!=="desktop" || !(lay.vw>0)) { console.error("bad layout",lay); process.exit(1); }
console.log("visual-verify capture OK: 3 real PNGs + ready layout (desktop="+lay.w+"x"+lay.h+")");
' || exit 1
  rm -rf /tmp/ego-check-vv /tmp/ego-check-page.html
  PROBE_JSON="$(ALIOTH_TMP_ROOT=/tmp bun /app/packages/alioth/env-alioth/vendor/scripts/visual-verify.ts probe 2>/dev/null || true)"
  case "${PROBE_JSON}" in
    *'"status":"ok"'*) echo "visual-verify runtime probe OK (Linux facade compat prelude)" ;;
    *) echo "FAIL: visual-verify probe did not return status:ok: ${PROBE_JSON}"; exit 1 ;;
  esac
fi
echo "== self-check OK =="
