#!/bin/sh
# dsh-alioth container entry point.
# Default: launch the web GUI with the Alioth plugin group mounted.
# `--check`: keyless composition self-check (dump-config + doctor), exit code.
set -eu

PATCH_FILE="${ALIOTH_PATCH:-/app/packages/alioth/bundle-alioth/cordis.patch.yml}"

# Start PostgreSQL 18.6 (PGDG) on /data/pg unless an external database URL is
# given. This is the database env-alioth uses — the plugin never provisions a
# cluster of its own, so a container with neither fails loud.
ensure_pg() {
  if [ -n "${ALIOTH_DATABASE_URL:-}" ]; then
    # Optional host-Unix-socket -> container-loopback TCP relay: gives every
    # consumer (env-alioth pg, AppAgent bridge, ontology-mapping CLI reading
    # DATABASE_URL) a numeric URL host even when host PG listens on socket/loopback only.
    if [ -n "${ALIOTH_PG_UNIX_RELAY_SOCKET:-}" ]; then
      relay_port="${ALIOTH_PG_UNIX_RELAY_PORT:-15432}"
      if [ ! -S "${ALIOTH_PG_UNIX_RELAY_SOCKET}" ]; then
        echo "dsh-alioth: PG relay socket missing: ${ALIOTH_PG_UNIX_RELAY_SOCKET}" >&2
        exit 1
      fi
      PG_RELAY_UNIX_SOCKET="${ALIOTH_PG_UNIX_RELAY_SOCKET}" \
      PG_RELAY_LISTEN_HOST=127.0.0.1 \
      PG_RELAY_LISTEN_PORT="${relay_port}" \
        node /app/scripts/pg-unix-relay.mjs > /tmp/pg-unix-relay.log 2>&1 &
      relay_ready=0
      for _ in $(seq 1 50); do
        if node -e "const s=require('net').connect({host:'127.0.0.1',port:Number(process.argv[1])});s.on('connect',()=>{s.destroy();process.exit(0)});s.on('error',()=>process.exit(1))" "${relay_port}" 2>/dev/null; then
          relay_ready=1
          break
        fi
        sleep 0.1
      done
      if [ "${relay_ready}" != "1" ]; then
        echo "dsh-alioth: PG relay failed to listen on 127.0.0.1:${relay_port}" >&2
        cat /tmp/pg-unix-relay.log >&2 || true
        exit 1
      fi
    fi
    export DATABASE_URL="${DATABASE_URL:-$ALIOTH_DATABASE_URL}"
    echo "dsh-alioth: using external database ${ALIOTH_DATABASE_URL%%@*}@${ALIOTH_DATABASE_URL##*@}"
    return
  fi
  PGDATA=/data/pg
  if [ ! -f "${PGDATA}/PG_VERSION" ]; then
    echo "dsh-alioth: initializing PostgreSQL 18.6 at ${PGDATA}"
    printf '%s\n' "${PGPASSWORD}" > /tmp/pgpw
    initdb -D "${PGDATA}" -U alioth --auth=password --pwfile=/tmp/pgpw -E UTF8 --locale=C.UTF-8
    rm -f /tmp/pgpw
  fi
  pg_ctl -D "${PGDATA}" -l /data/pg.log -o "-p 5432 -k /tmp" start
  # The registry database is this deployment's own; it must never be a database that
  # carries the Alioth model (env-alioth refuses that — see packages/alioth/env-alioth/src/bootstrap.ts).
  if ! psql -h 127.0.0.1 -p 5432 -U alioth -d postgres -tAc "SELECT 1 FROM pg_database WHERE datname = 'dsh_alioth'" | grep -q 1; then
    # A volume created before 2026-09-24 named it `alioth` (the naming this contract retired):
    # rename in place so the existing registry and its `dsh_alioth*` schemas survive.
    if psql -h 127.0.0.1 -p 5432 -U alioth -d postgres -tAc "SELECT 1 FROM pg_database WHERE datname = 'alioth'" | grep -q 1; then
      echo "dsh-alioth: renaming legacy database alioth -> dsh_alioth"
      psql -h 127.0.0.1 -p 5432 -U alioth -d postgres -c 'ALTER DATABASE alioth RENAME TO dsh_alioth'
    else
      createdb -h 127.0.0.1 -p 5432 -U alioth dsh_alioth
    fi
  fi
  export ALIOTH_DATABASE_URL="postgres://alioth:${PGPASSWORD}@127.0.0.1:5432/dsh_alioth"
  trap 'pg_ctl -D "${PGDATA}" stop -m fast >/dev/null 2>&1 || true' EXIT
  echo "dsh-alioth: PostgreSQL 18.6 ready at ${ALIOTH_DATABASE_URL}"
}

if [ "${1:-}" = "--check" ]; then
  ensure_pg
  /app/scripts/docker-check.sh
  rc=$?
  exit "${rc}"
fi

if [ -z "${DEEPSEEK_API_KEY:-}" ]; then
  echo "dsh-alioth: DEEPSEEK_API_KEY is not set — the web UI will refuse model calls." >&2
fi

ensure_pg
# Content-root node_modules must be a REAL directory on the persistent /data volume
# for workspace `pnpm install` (never a symlink into image /app/node_modules); clean
# up the earlier symlink form if present on an existing volume.
if [ -L /data/node_modules ]; then
  rm -f /data/node_modules 2>/dev/null || true
fi
mkdir -p /data/node_modules 2>/dev/null || true
# Existing named volumes provisioned before scripts/schema was vendored keep
# their old /data/scripts; fill ONLY the missing schema dir (never overwrite).
if [ -d /data/scripts ] && [ ! -e /data/scripts/schema ] && [ -d /app/packages/alioth/env-alioth/vendor/scripts/schema ]; then
  cp -R /app/packages/alioth/env-alioth/vendor/scripts/schema /data/scripts/schema 2>/dev/null || true
fi
# verify_artifacts.rs `check_script_path` reads ONTOLOGY_MAPPING_BIN (not ALIOTH_ONTOLOGY_MAPPING_BIN);
# also materialize the contract path <contentRoot>/target/debug/ontology-mapping on the persistent
# /data volume (outside bwrap) for program/relative fallbacks.
export ONTOLOGY_MAPPING_BIN="${ONTOLOGY_MAPPING_BIN:-${ALIOTH_ONTOLOGY_MAPPING_BIN:-/opt/alioth-tools/ontology-mapping}}"
if [ -x "${ONTOLOGY_MAPPING_BIN}" ]; then
  mkdir -p /data/target/debug 2>/dev/null || true
  ln -sfn "${ONTOLOGY_MAPPING_BIN}" /data/target/debug/ontology-mapping 2>/dev/null || true
fi
# Idempotent repair for custom DSH_HOME / persisted profile volumes: ensure @dsh-alioth/*
# entry packages resolve from the active profile's node_modules before boot.
DSH_HOME="${DSH_HOME:-${HOME}/.dsh}" DSH_HARNESS_ROOT=/deepseek-harness bash /app/scripts/link-dsh-profiles.sh
echo "dsh-alioth: launching web profile with patch ${PATCH_FILE}"
exec /app/node_modules/.bin/dsh --profile web --patch "${PATCH_FILE}" "$@"
