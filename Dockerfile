# dsh-alioth — the complete AppAgent pipeline as a deployable container.
#
# The image ships the full Alioth consumer plugin group: PostgreSQL 18 (PGDG build,
# started by the entry script on /data — env-alioth connects through
# ALIOTH_DATABASE_URL and never provisions a cluster of its own),
# an assembled model source given as ALIOTH_MODEL_SOURCE (`builtin` was retired 2026-09-24;
# the package ships no snapshot). The keyless --check assembles a fixture source itself.
# the file-based semantic dictionaries, bun (prototype gates), and the dsh web
# entry point. Model-visible behavior: `dsh --profile web --patch <bundle>`.
#
# Harness sourcing (2026-09-04): @deepseek-ai devDependencies resolve to the
# deepseek-harness source tree (Alioth line, pinned in docker.yml). The build context MUST
# contain a sibling `deepseek-harness/` checkout (docker.yml provides it; local
# builds: clone it next to this repo and build from the parent directory, or
# pass the harness as an additional context).
#
# Build: node dsh-alioth/scripts/docker-build.mjs --tag dsh-alioth:local
#        (stages dsh-alioth/ + deepseek-harness/ + AliothMeta/ source trees plus the
#         Linux ego-lite driver package from --ego-lite-home / ~/.local/opt/ego-lite;
#         Chromium itself is Debian bookworm's native chromium apt package. Raw
#         `docker build` works when those staged dirs exist. Pass --without-ego-lite
#         to opt out of bundling the in-container browser capture backend.)
# Sandbox: the image ships bubblewrap + a user-namespace bwrap wrapper at
# /usr/local/bin/bwrap (works on kernels without Landlock, e.g. pre). On hosts whose
# kernel lacks Landlock (or under rootless Docker), start containers with
# --security-opt seccomp=docker/seccomp-bwrap.json so bwrap's user-namespace syscalls
# are permitted; other Docker default seccomp rules stay active.
# Run:    docker run --rm --security-opt seccomp=dsh-alioth/docker/seccomp-bwrap.json \
#           -p 3100:3100 -e DEEPSEEK_API_KEY=... -v alioth-data:/data dsh-alioth
# Self-check (keyless): docker run --rm --security-opt seccomp=dsh-alioth/docker/seccomp-bwrap.json \
#           dsh-alioth --check   # entry starts PG, then runs docker-check.sh

# Default Linux builder base MUST stay on Debian bookworm (glibc 2.36), matching
# the runtime image node:24.20-slim (glibc 2.36). Default tag follows AliothMeta's
# rust-toolchain.toml channel; the stage also honors that file's exact channel.
ARG RUST_BUILDER_IMAGE=rust:1.100.1-slim-bookworm

# ── bridge-build stage: compile app_agent_verify_bridge (mandatory in image) ──
FROM ${RUST_BUILDER_IMAGE} AS bridge-build
COPY AliothMeta/ /alioth-meta/
WORKDIR /alioth-meta/Meta/backend
# - trigger-registry/build.rs calls `psql` at compile time: an exit-1 stub plus a
#   dead loopback BUILD_DATABASE_URL select its official empty-graph WARN path in
#   milliseconds, never touching any database (and no apt-get in slim container).
# - rsproxy sparse registry mirrors crates.io inside containers where crates.io
#   downloads are slow; --locked enforces Cargo.lock reproducibility.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/alioth-target,sharing=locked \
    mkdir -p /tmp/bridge-bin \
 && printf '#!/bin/sh\nexit 1\n' > /tmp/bridge-bin/psql \
 && chmod +x /tmp/bridge-bin/psql \
 && CHANNEL="$(sed -n 's/^[[:space:]]*channel[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' /alioth-meta/rust-toolchain.toml | head -n1)" \
 && if [ -z "${CHANNEL}" ]; then echo "FAIL: cannot read toolchain channel from rust-toolchain.toml" >&2; exit 1; fi \
 && if ! /usr/local/cargo/bin/rustup toolchain list | grep -q "^${CHANNEL}"; then \
      /usr/local/cargo/bin/rustup toolchain install "${CHANNEL}" --profile minimal; \
    fi \
 && /usr/local/cargo/bin/rustup default "${CHANNEL}" \
 && printf 'precedence ::ffff:0:0/96 100\n' >> /etc/gai.conf \
 && PATH="/tmp/bridge-bin:${PATH}" \
    CARGO_TARGET_DIR=/alioth-target \
    CARGO_NET_RETRY=10 \
    BUILD_DATABASE_URL="postgres://postgres@127.0.0.1:1/bridge_build_offline" \
    CARGO_BUILD_JOBS=4 \
    /usr/local/cargo/bin/cargo +${CHANNEL} \
      --config 'source.crates-io.replace-with="sjtu-sparse"' \
      --config 'source.sjtu-sparse.registry="sparse+https://mirrors.sjtug.sjtu.edu.cn/crates.io-index/"' \
      build --release --locked -p app-agent --bin app_agent_verify_bridge \
      -p ontology-mapping --bin ontology-mapping -p ontology-gen-bridge --bin ontology-gen-bridge \
 && cp /alioth-target/release/app_agent_verify_bridge /usr/local/bin/app_agent_verify_bridge \
 && cp /alioth-target/release/ontology-mapping /usr/local/bin/ontology-mapping \
 && cp /alioth-target/release/ontology-gen-bridge /usr/local/bin/ontology-gen-bridge \
 && chmod 0755 /usr/local/bin/app_agent_verify_bridge /usr/local/bin/ontology-mapping /usr/local/bin/ontology-gen-bridge \
 && ( /usr/local/bin/app_agent_verify_bridge --help > /tmp/bridge-help.txt 2>&1 || true ) \
 && grep -q 'pipeline_catalog' /tmp/bridge-help.txt \
 && rm -f /tmp/bridge-help.txt

# ── build stage: install the workspace with production binaries ──
FROM node:24.20-slim AS build
# node-pty/koffi compile native bits when prebuilds are missing (linux-arm64).
# 部分网络 deb.debian.org HTTP:80 超时；统一走 TUNA 镜像（含 security 源，aliyun debian 源部分网络返回 403）。
RUN sed -i -e 's|deb.debian.org|mirrors.tuna.tsinghua.edu.cn|g' -e 's|security.debian.org|mirrors.tuna.tsinghua.edu.cn|g' /etc/apt/sources.list.d/debian.sources \
  && apt-get update && apt-get install -y --no-install-recommends python3 make g++ git \
  && rm -rf /var/lib/apt/lists/*
RUN corepack enable && corepack prepare pnpm@12.8.1 --activate

# Host harness source tree first: this workspace's @deepseek-ai devDeps
# resolve through ../deepseek-harness, and the harness must be built before
# /app's install links against its lib output.
WORKDIR /deepseek-harness
# The whole source tree, not an enumerated subset: the harness host build
# type-checks files across packages/, apps/, vendor/, native/, scripts/ and the
# root configs, so any missing directory surfaces as a build failure one at a
# time. .git/node_modules are excluded by the context .dockerignore the workflow
# writes (and by the sibling layout docker.yml checks out).
COPY deepseek-harness/ ./
# Prefer IPv4 over IPv6 in glibc getaddrinfo: OrbStack containers receive Cloudflare
# IPv6 answers for cdn.sheetjs.com (xlsx tarball in harness lockfile) whose IPv6 route
# hangs/resets while IPv4 returns 200 in <2s. Build stage only, affects all pnpm installs below.
RUN printf 'precedence ::ffff:0:0/96 100\n' >> /etc/gai.conf
# Native Linux system binaries (flock N-API addon for glibc/musl + static musl
# landlock-run launcher). macOS checkouts only carry darwin-arm64 binaries, so an
# unbuilt Linux image fails every session turn on flock system.node and lacks the
# workspace-write Landlock sandbox launcher. Compiled into /deepseek-harness below,
# which the runtime stage copies wholesale.
RUN sed -i -e 's|deb.debian.org|mirrors.tuna.tsinghua.edu.cn|g' -e 's|security.debian.org|mirrors.tuna.tsinghua.edu.cn|g' /etc/apt/sources.list.d/debian.sources \
 && apt-get update && apt-get install -y --no-install-recommends musl-tools \
 && rm -rf /var/lib/apt/lists/* \
 && node native/system/scripts/build.ts --host-addon-only \
 && mkdir -p native/system/packages/linux-arm64/bin \
 && musl-gcc -std=c11 -Os -Wall -Wextra -Werror -static -s native/system/packages/entry/src/main.c -o native/system/packages/linux-arm64/bin/landlock-run \
 && chmod 0755 native/system/packages/linux-arm64/bin/landlock-run \
 && test -s native/system/packages/linux-arm64/bin/glibc/system.node \
 && test -x native/system/packages/linux-arm64/bin/landlock-run
# Not frozen, same reason as CI: the harness workspace lists out-of-root
# members (../dsh-chess, ../../.dsh-chess/profiles) whose importers are in its
# lockfile but cannot be checked out here. Lifecycle scripts are skipped: they
# install git hooks and runtime helpers (lefthook, spawn-helper) that this
# build-only stage never uses, and the first of them exits without git.
# 可选 npm registry 镜像（如 https://registry.npmmirror.com）：默认留空保持 registry.npmjs.org 不变，
# 对 npmjs 直连不稳定的构建网络在 docker build 传 --build-arg NPM_REGISTRY=https://registry.npmmirror.com 即可。
ARG NPM_REGISTRY=""
ARG XLSX_TARBALL_MIRROR=""
RUN { if [ -n "${NPM_REGISTRY}" ]; then printf 'registry=%s\n' "${NPM_REGISTRY}"; fi; printf 'fetch-timeout=600000\nfetch-retries=5\n'; } > /root/.npmrc \
 && if [ -n "${XLSX_TARBALL_MIRROR}" ]; then sed -i "s|https://cdn.sheetjs.com|${XLSX_TARBALL_MIRROR}|g" pnpm-lock.yaml && find packages apps vendor -maxdepth 4 -name package.json -exec sed -i "s|https://cdn.sheetjs.com|${XLSX_TARBALL_MIRROR}|g" {} +; fi \
 && pnpm install --no-frozen-lockfile --ignore-scripts
# AppCreator client patches (session pick gate, namespace isolation, picker
# controls): replayed from the consumer workspace before building.
# The two library faces, run as the binaries the package scripts wrap. Explicitly
# NOT `pnpm run build:lib:*`: (1) `build:lib:host` ends with
# `pnpm --filter @deepseek-ai/dsh-desktop run bundle`, whose tsdown config hard-codes
# `git rev-parse HEAD` and therefore fails in a build context without `.git`
# (rc.2 introduced this; the CI image build died on it), and the container never runs
# the desktop app, so that artifact is not needed here; (2) `pnpm run` also refuses
# outright when a workspace lock disagrees with its manifests.
# generate-typert runs first: the expanded sequence below skips build:lib:*'s
# pipeline (desktop bundle needs git), and rc.3 made the typert artifacts
# (/remote entries, ClientRemote members) a prerequisite of BOTH compiler faces.
RUN node --import tsx/esm scripts/generate-typert.ts \
 && node --max-old-space-size=8192 ./node_modules/typescript/bin/tsc -b tsconfig.host.json \
 && ./node_modules/.bin/tsdown --env.DSH_BUILD_FACE host \
 && node --max-old-space-size=8192 ./node_modules/typescript/bin/tsc -b tsconfig.client.json \
 && ./node_modules/.bin/tsdown --env.DSH_BUILD_FACE client
# The console serves BUILT client artifacts (`apps/web/dist` + the client build record). The
# library builds above do not produce them: a lib-only image ships the console with stale or
# missing client assets and it fails to load plugins (`Failed to load plugins`, no composer),
# while `/landing` still answers 200. Built through the consumer's single entrypoint script so
# the Dockerfile and the ops release runner share one implementation.
COPY dsh-alioth/scripts/build-harness-web.ts /tmp/build-harness-web.ts
# The build context excludes .git, so pass the checkout's commit in: the harness's helper reads
# `git rev-parse HEAD` and its result is baked into the client bundle + the build record.
ARG GIT_COMMIT=
RUN DSH_BUILD_COMMIT="${GIT_COMMIT}" node --import tsx /tmp/build-harness-web.ts .

# ── the consumer workspace ──
# The build context is the PARENT of both checkouts (see the header), so the
# consumer sources carry the same dsh-alioth/ prefix as the harness sources
# above — without it the build fails on missing COPY sources.
WORKDIR /app
COPY dsh-alioth/package.json dsh-alioth/pnpm-workspace.yaml dsh-alioth/pnpm-lock.yaml ./
COPY dsh-alioth/packages ./packages
COPY dsh-alioth/examples ./examples
COPY dsh-alioth/scripts ./scripts
COPY dsh-alioth/tsconfig*.json ./
# onnxruntime-node / sharp run their native postinstall steps; allowBuilds in
# pnpm-workspace.yaml already whitelists them.
ARG XLSX_TARBALL_MIRROR=""
RUN if [ -n "${XLSX_TARBALL_MIRROR}" ]; then sed -i "s|https://cdn.sheetjs.com|${XLSX_TARBALL_MIRROR}|g" /app/pnpm-lock.yaml; fi \
 && pnpm install --frozen-lockfile
# Native deps must be present for the runtime stage without the toolchain.
#
# STALE / DEAD (noted 2026-09-22, left in place deliberately): the runtime stage
# below never copies /app/runtime-* — it copies the whole /app/packages and
# /app/node_modules trees, so these six filters produce nothing the image uses.
# Their package list is also frozen at the pre-2026-09-22 set and does not name
# guard-alioth / tool-alioth-verify / verify-alioth. Removing them is a
# behaviour-adjacent change to another author's build steps, so it is flagged
# here rather than done: either delete the block or point it at the packages
# that actually need their native deps materialised.
RUN pnpm --filter '@dsh-alioth/env-alioth' deploy --legacy --prod /app/runtime-env \
  && pnpm --filter '@dsh-alioth/tool-alioth' deploy --legacy --prod /app/runtime-tool \
  && pnpm --filter '@dsh-alioth/tool-alioth-meta' deploy --legacy --prod /app/runtime-meta \
  && pnpm --filter '@dsh-alioth/tool-alioth-workflow' deploy --legacy --prod /app/runtime-workflow \
  && pnpm --filter '@dsh-alioth/tool-alioth-orchestrator' deploy --legacy --prod /app/runtime-orchestrator \
  && pnpm --filter '@dsh-alioth/bundle-alioth' deploy --legacy --prod /app/runtime-bundle

# ── frontend-assets stage: build real @alioth frontend shared packages from AliothMeta source ──
# Module frontend `tsc --noEmit` and `vite build` / `check-namespace-frontend` consume
# @alioth/api, @alioth/components, @alioth/composables and @alioth/config/vite via
# real `dist/` JS + `.d.ts` (built here on Linux, no prebuilt host artifacts).
FROM node:24.20-slim AS frontend-assets
RUN corepack enable && corepack prepare pnpm@12.8.1 --activate
ARG NPM_REGISTRY=""
WORKDIR /femeta
COPY AliothMeta/package.json AliothMeta/pnpm-workspace.yaml AliothMeta/pnpm-lock.yaml /femeta/
COPY AliothMeta/Framework/frontend /femeta/Framework/frontend
RUN { printf 'registry=%s\n' "${NPM_REGISTRY:-https://registry.npmmirror.com}"; printf 'fetch-timeout=600000\nfetch-retries=5\n'; } > /femeta/.npmrc \
 && find /femeta/Framework/frontend -maxdepth 2 \( -name node_modules -o -name dist -o -name '*.tsbuildinfo' \) -exec rm -rf {} + 2>/dev/null || true
RUN FILTERS="--filter @alioth/types --filter @alioth/utils --filter @alioth/i18n --filter @alioth/api --filter @alioth/hooks --filter @alioth/ontology --filter @alioth/config --filter @alioth/components --filter @alioth/composables" \
 && pnpm install --no-frozen-lockfile --ignore-scripts $FILTERS \
 && for pkg in types utils i18n api hooks ontology config components composables; do \
      (cd "Framework/frontend/$pkg" && pnpm run build); \
    done \
 && test -f /femeta/Framework/frontend/api/dist/index.d.ts \
 && test -f /femeta/Framework/frontend/api/dist/index.js \
 && test -f /femeta/Framework/frontend/components/dist/index.d.ts \
 && test -f /femeta/Framework/frontend/composables/dist/index.js \
 && test -f /femeta/Framework/frontend/config/vite/index.js

# ── runtime stage: slim + Rust toolchain (cargo test / cargo-check.sh gates) ──
FROM node:24.20-slim AS runtime
# bun — the declared prototype-gate runtime (distribution dependency).
# bun pinned to the AliothMeta stack version (prototype gates must match); pnpm for frontend gate dependency self-heal.
RUN npm install -g bun@1.4.2 pnpm@12.8.1 --silent
# Rust toolchain + rustup settings (default = workspace channel) from bridge-build
# (same bookworm glibc; no second download). cargo test / cargo-check.sh gates and
# linking crates like ring need a C toolchain + git (cargo git checkouts).
COPY --chown=node:node --from=bridge-build /usr/local/rustup /usr/local/rustup
COPY --chown=node:node --from=bridge-build /usr/local/cargo /usr/local/cargo
# rsproxy.cn 实测返回 504；SJTU 稀疏索引 + CDN 包实测 ~1s 返回 200。IPv4 优先防 crates 静态域 IPv6 超时。
RUN printf '[source.crates-io]\nreplace-with = "sjtu-sparse"\n[source.sjtu-sparse]\nregistry = "sparse+https://mirrors.sjtug.sjtu.edu.cn/crates.io-index/"\n' \
      > /usr/local/cargo/config.toml \
  && chown node:node /usr/local/cargo/config.toml
# PostgreSQL 18.6 via PGDG — aligned with the AliothMeta stack (Homebrew 18.6)
# and with the host deployments. This is THE database the container uses:
# env-alioth takes it through ALIOTH_DATABASE_URL (set by docker-entry.sh).
RUN sed -i -e 's|deb.debian.org|mirrors.tuna.tsinghua.edu.cn|g' -e 's|security.debian.org|mirrors.tuna.tsinghua.edu.cn|g' /etc/apt/sources.list.d/debian.sources \
  && apt-get update && apt-get install -y --no-install-recommends locales curl ca-certificates gnupg build-essential pkg-config libssl-dev git \
  && sed -i 's/# en_US.UTF-8/en_US.UTF-8/' /etc/locale.gen && locale-gen en_US.UTF-8 \
  && curl -fsSL https://www.postgresql.org/media/keys/ACCC4CF8.asc | gpg --dearmor -o /usr/share/keyrings/pgdg.gpg \
  && echo "deb [signed-by=/usr/share/keyrings/pgdg.gpg] https://mirrors.aliyun.com/postgresql/repos/apt bookworm-pgdg main" > /etc/apt/sources.list.d/pgdg.list \
  && apt-get update && apt-get install -y --no-install-recommends postgresql-18 \
  && rm -rf /var/lib/apt/lists/*
# bubblewrap bash sandbox backend (separate layer so the heavy PG layer stays cached).
# The /usr/local/bin/bwrap wrapper adapts the harness's bwrap profile for rootless
# Docker user namespaces and bind-mounts a persistent per-namespace CARGO_HOME
# (under /data/alioth/cargo-homes) since /usr/local/cargo is ro inside bwrap;
# shipped seccomp profile enables CLONE_NEWUSER/mount rules.
RUN sed -i -e 's|deb.debian.org|mirrors.tuna.tsinghua.edu.cn|g' -e 's|security.debian.org|mirrors.tuna.tsinghua.edu.cn|g' /etc/apt/sources.list.d/debian.sources \
  && apt-get update && apt-get install -y --no-install-recommends bubblewrap \
  && rm -rf /var/lib/apt/lists/*
COPY --chmod=0755 dsh-alioth/docker/bwrap /usr/local/bin/bwrap
COPY dsh-alioth/docker/seccomp-bwrap.json /opt/alioth-tools/bwrap-seccomp.json

# Real browser capture backend: Debian bookworm's own Chromium (native glibc 2.36
# build + all Debian shared library deps + CJK fonts for Chinese prototypes) paired
# with the Linux ego-lite Node driver (facade generation) staged as `ego-lite/`.
# Host Ubuntu ego-lite chromium-root/deps-root cannot be reused here because that
# binary requires newer glibc and its symlinks target /home/<user> absolute paths.
ARG EGO_LITE_ENABLED=1
RUN if [ "${EGO_LITE_ENABLED}" = "1" ]; then \
      sed -i -e 's|deb.debian.org|mirrors.tuna.tsinghua.edu.cn|g' -e 's|security.debian.org|mirrors.tuna.tsinghua.edu.cn|g' /etc/apt/sources.list.d/debian.sources \
      && apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends chromium fonts-noto-cjk fontconfig \
      && rm -rf /var/lib/apt/lists/*; \
    fi
COPY ego-lite/ /opt/ego-lite/
COPY --chmod=0755 dsh-alioth/docker/ego-browser /usr/local/bin/ego-browser
RUN if [ "${EGO_LITE_ENABLED}" = "1" ]; then \
      test -x /usr/bin/chromium \
      && test -f /opt/ego-lite/ego-lite/package/ego-browser/dist/out/index.js \
      || (echo "FAIL: chromium or ego-lite driver missing in image" >&2; exit 1); \
    fi \
  && mkdir -p /home/node/.cache/ego-lite \
  && chown -R node:node /home/node /opt/ego-lite
WORKDIR /app

# Workspace sources (tsx runs .ts directly; strip-only compatible). The
# node_modules tree links @deepseek-ai/* into the harness checkout, so the
# harness package directories (lib output + manifests, no node_modules —
# their dependencies resolve through /app/node_modules/.pnpm) must ship too.
COPY --from=build /app/package.json /app/pnpm-workspace.yaml /app/
COPY --from=build /app/pnpm-lock.yaml /app/
COPY --from=build /app/node_modules /app/node_modules
COPY --from=build /app/packages /app/packages
COPY --from=build /app/scripts /app/scripts
COPY --from=build /app/examples /app/examples
COPY --from=build /app/tsconfig*.json /app/
COPY --from=build /deepseek-harness/packages /deepseek-harness/packages
COPY --from=build /deepseek-harness/vendor /deepseek-harness/vendor
COPY --from=build /deepseek-harness/apps /deepseek-harness/apps
COPY --from=build /deepseek-harness/native /deepseek-harness/native
COPY --from=build /deepseek-harness/package.json /deepseek-harness/package.json
# The client build record travels with the client artifacts it describes: the console's
# served bundle is bound to it (commit + public environment values baked at build time),
# so a runtime image without it is the same class of failure as a stale web face.
COPY --from=build /deepseek-harness/.dsh-build /deepseek-harness/.dsh-build

# Licenses/notices for redistributed code. Apache-2.0 §4(a)/(d) requires giving
# recipients a copy of the License and retaining NOTICE; MIT requires retaining
# the copyright + permission notice. Without these the image redistributes both
# Apache-2.0 (plugin group, vendored model artifacts) and MIT (harness) code
# without their licenses. scripts/docker-check.sh asserts each file exists.
COPY dsh-alioth/LICENSE dsh-alioth/NOTICE dsh-alioth/THIRD_PARTY_NOTICES.md /app/
COPY --from=build /deepseek-harness/LICENSE /deepseek-harness/THIRD_PARTY_NOTICES.md /deepseek-harness/

# Bridge binary is compiled in the bridge-build stage above — always shipped.
COPY --from=bridge-build /usr/local/bin/app_agent_verify_bridge /opt/alioth-bridge/app_agent_verify_bridge
# ontology-mapping prototype-check gate binary (block 1.3 / module 1.5 program gates):
# runtime stage has no cargo/rust toolchain, so ship the prebuilt binary and point
# the gate runner's ALIOTH_ONTOLOGY_MAPPING_BIN resolution at it.
COPY --from=bridge-build /usr/local/bin/ontology-mapping /opt/alioth-tools/ontology-mapping
# ontology-gen-bridge: alioth_sources_scaffold Rust full-leg generator (runtime has no cargo).
COPY --from=bridge-build /usr/local/bin/ontology-gen-bridge /opt/alioth-bridge/ontology-gen-bridge
# Real built @alioth frontend shared packages (types/components/composables/config…)
# consumed by ns frontend supply channel (link: specs) and tsc / vite / preset checks.
COPY --chown=node:node --from=frontend-assets /femeta /opt/alioth-fe-ws

# Pre-Proc and bridge artifact root share ONE directory on the persistent /data
# volume: preProcRoot=/data/Pre-Proc ⇒ bridge --root=/data ⇒ bridge modeling,
# pipeline, openspec and debug tools read/write the exact same Pre-Proc tree as
# alioth_app_write / alioth_verify_artifacts (no separate isolated bridge fork).
ENV DSH_WEB_PORT=3100 \
    DSH_OPEN=false \
    ALIOTH_DATA_ROOT=/data/alioth \
    ALIOTH_PRE_PROC_ROOT=/data/Pre-Proc \
    DSH_EMBEDDING_CACHE_DIR=/data/alioth/embedding-cache \
    APPAGENT_VERIFY_BRIDGE_BIN=/opt/alioth-bridge/app_agent_verify_bridge \
    ALIOTH_ONTOLOGY_MAPPING_BIN=/opt/alioth-tools/ontology-mapping \
    ONTOLOGY_MAPPING_BIN=/opt/alioth-tools/ontology-mapping \
    ALIOTH_GEN_BRIDGE_BIN=/opt/alioth-bridge/ontology-gen-bridge \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH="/usr/local/cargo/bin:/usr/lib/postgresql/18/bin:${PATH}" \
    PGPASSWORD=alioth \
    EGO_LINUX=1 \
    EGO_LITE_HOME=/opt/ego-lite \
    ALIOTH_TMP_ROOT=/tmp

# Entry/check scripts (root-owned, world-readable, executable) and the data
# volume, then drop to the non-root node user — Postgres refuses to run as root,
# and the cluster lives under /data (metadata-only chown, no data copy).
COPY dsh-alioth/scripts/docker-entry.sh dsh-alioth/scripts/docker-check.sh dsh-alioth/scripts/pg-unix-relay.mjs /app/scripts/
RUN chmod +x /app/scripts/docker-entry.sh /app/scripts/docker-check.sh /app/scripts/pg-unix-relay.mjs \
  && chmod 0755 /opt/alioth-tools /opt/alioth-bridge/app_agent_verify_bridge /opt/alioth-bridge/ontology-gen-bridge /opt/alioth-tools/ontology-mapping \
  && mkdir -p /data/Pre-Proc \
  && chown -R node:node /app /opt/alioth-bridge /opt/alioth-tools \
  && chown -R node:node /data
VOLUME ["/data"]
EXPOSE 3100 3900
# Link @dsh-alioth/* + dsh-page-feedback into the shipped profiles' node_modules at image
# build time (loader resolves bare entry names from the profile dir; fresh containers
# otherwise fail every Alioth plugin import). Also expose esbuild on PATH and in /app's
# .bin: prototype-tool.js looks for <contentRoot>/node_modules/.bin/esbuild then PATH
# `esbuild`, and production node_modules does not place esbuild at the root .bin.
RUN ln -sf "$( (ls -d /app/node_modules/.pnpm/@esbuild+linux-arm64@*/node_modules/@esbuild/linux-arm64/bin/esbuild 2>/dev/null || ls -d /app/node_modules/.pnpm/@esbuild+linux-x64@*/node_modules/@esbuild/linux-x64/bin/esbuild) | head -1 )" /usr/local/bin/esbuild \
 && ln -sf /usr/local/bin/esbuild /app/node_modules/.bin/esbuild \
 && ln -sf /app/node_modules/.bin/tsc /usr/local/bin/tsc \
 && ln -sf /app/node_modules/.bin/vite /usr/local/bin/vite \
 && chown -h node:node /usr/local/bin/esbuild /app/node_modules/.bin/esbuild \
 && HOME=/home/node DSH_HOME=/home/node/.dsh DSH_HARNESS_ROOT=/deepseek-harness bash /app/scripts/link-dsh-profiles.sh \
 && chown -R node:node /home/node/.dsh \
 && esbuild --version

# Bare npm imports of vendored Meta scripts (`scripts/lib/parsers.ts` js-yaml/cheerio/css-tree/
# meriyah etc.) are Meta root tool deps, present in pnpm's hoisted `.pnpm/node_modules` rather
# than dsh's root node_modules. Link them at container-root `/node_modules` (and vendor parent)
# so both `/app/.../vendor/scripts/*` and provisioned `/data/scripts/*` resolve them via upward
# node_modules walk. Appended at the tail so all heavy build layers stay cache-hot.
RUN ln -sfn /app/node_modules/.pnpm/node_modules /node_modules \
  && ln -sfn /app/node_modules/.pnpm/node_modules /app/packages/alioth/env-alioth/vendor/node_modules \
  && chown -h node:node /node_modules /app/packages/alioth/env-alioth/vendor/node_modules
USER node

ENTRYPOINT ["/app/scripts/docker-entry.sh"]
