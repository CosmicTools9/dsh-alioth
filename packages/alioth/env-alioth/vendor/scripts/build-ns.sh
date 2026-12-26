#!/bin/bash
# build-ns.sh — 按 namespace 编译 standalone binary 并输出到 Deploy/{ns}/bin/
#
# 用法:
#   bash scripts/build-ns.sh WZ [profile] [--clean] [--target-root <dir>] [--dev]
#   bash scripts/build-ns.sh Alioth [profile]
#   bash scripts/build-ns.sh AVIC-CAASEC [profile]
#
# --dev（dev 启动链专用）：跳过部署面专属产物——OpenActivity 二进制与其前端 dist、ns 模块
#   前端 dist。dev 栈由 dev-openactivity.sh（vite dev + cargo run）与 Gateway FE 的
#   `virtual:auto-routes`（直接 import 模块 src）承接，这些产物在 dev 下无消费方。
#   Gateway/SSO 二进制、OpenAPI 文档、apps.json 照常产出（运行面需要）。
#
# --service <id>（可选）：只编译指定 Service 单元的 backend crate（不构建模块前端、不产 Gateway
#   二进制）。用于改一个服务时的快速验证；静态组合根（gateway-host 一次性注册全部服务）
#   **无法只链接单个服务**——需要部署面二进制时与 --link 联用，仍会走完整 Gateway 构建。
#   <id> 可传 service id（如 transport-operations）或 Cargo 包名（wz-service-transport-operations）。
# --link：与 --service 联用；Service 编译成功后继续完整 Gateway/SSO 构建并安装二进制。
#
# --target-root <dir>（可选、缺省 = 现状行为）：覆写**产物落点根**（默认 ${PROJECT_ROOT}/Deploy/{ns}）。
#   给定值时产物（bin/、Open/、apps.json）落 <dir>，**不触碰 live Deploy/{ns}**——供隔离链在暂存
#   副本上构建（与 release-to-namespace.sh --deploy-root 传同一 <dir>）。
#
# profile 默认 release，可指定 dev
# --clean 在构建前移除**共享依赖层**（全 ns 共用；本次将全量重建，影响所有 ns 的下次构建）；
#         MUST NOT 触碰 Deploy/{ns}/bin/（运行中实例可能持有该二进制）
#
# Meta 不是 namespace，不接受本脚本的参数：其权威构建 = scripts/meta/build.sh
# （产物 Meta/backend/target/），打包 = scripts/meta/deploy.sh --target Release/Meta。
#
# Framework/backend/   ← 根 workspace：共享基础设施 + SSO + Gateway
# Pre-Proc/{ns}/       ← 独立 workspace，各自有独立的 Cargo.lock + target 目录
# 构建 gateway binary：build-ns.sh 在 Gateway/backend 下执行
#   cargo build --manifest-path Gateway/host/Cargo.toml -p gateway-host --no-default-features --features {ns},sso --target-dir "$(bash scripts/cargo-target.sh ns {ns})"
# Service crates 跨 workspace 通过 path deps 引用，Cargo 自动解析。
# 日常开发：cd Pre-Proc/{ns} && cargo check -p {ns}-service-xxx

set -euo pipefail
ORIGINAL_ARGS=("$@")  # 留底原始参数——解析循环会 shift 消费 $@，ns 检出重定位 exec 必须用留底

# 参数解析：位置参数 <namespace> [profile] + 可选旗标 --clean / --target-root <dir> / --target <triple>（位置无关）
#   --target <triple>：交叉编译（cargo zigbuild；产物落 <shared>/<triple>/<profile>/）。
#   非 darwin 三元组自动跳过 macOS 专属交付面收尾（strip/provenance/ad-hoc 重签）。
CLEAN=false
TARGET_ROOT_OVERRIDE=""
SKIP_MODULES=""
ONLY_MODULES=""
SERVICE=""
LINK=false
CROSS_TARGET=""
# --dev：dev 启动链专用构建——跳过**部署面专属**产物（OpenActivity 二进制 + 其前端 dist、
# ns 模块前端 dist）。理由：dev 栈由 dev-openactivity.sh（vite dev + cargo run）与
# Gateway FE 的虚拟路由（直接 import 模块 src）承接，部署面 dist/二进制无人消费；
# 实测基线那次该段 28s（OA 单元需重编；缓存热时 ~4s）+ 模块前端重建时间（模块 src 变更时每模块数秒）。
# 不影响 Gateway/SSO 二进制、OpenAPI 文档与 apps.json（运行面需要）。
DEV_FAST=false
POSITIONAL=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --clean) CLEAN=true ;;
    --dev) DEV_FAST=true ;;
    --target)
      shift
      CROSS_TARGET="${1:-}"
      if [ -z "$CROSS_TARGET" ]; then
        echo "❌ --target 需要一个三元组参数（如 aarch64-unknown-linux-musl）" >&2
        exit 1
      fi
      ;;
    --target-root)
      shift
      TARGET_ROOT_OVERRIDE="${1:-}"
      if [ -z "$TARGET_ROOT_OVERRIDE" ]; then
        echo "❌ --target-root 需要一个目录参数" >&2
        exit 1
      fi
      ;;
    --skip-modules) SKIP_MODULES=1 ;;
    --only-modules) ONLY_MODULES=1 ;;
    --service)
      shift
      SERVICE="${1:-}"
      if [ -z "$SERVICE" ]; then
        echo "❌ --service 需要一个 service id 或 Cargo 包名" >&2
        exit 1
      fi
      ;;
    --link) LINK=true ;;
    *) POSITIONAL+=("$1") ;;
  esac
  shift
done

NS="${POSITIONAL[0]:?Usage: build-ns.sh <namespace> [profile] [--clean] [--target-root <dir>] [--target <triple>] [--skip-modules] [--only-modules] [--service <id> [--link]]}"
PROFILE="${POSITIONAL[1]:-release}"
PROJECT_ROOT="$(cd "$(dirname "$0")/.." && pwd)"

# ── ns 检出内直跑支持（2026-12-17 修复：ns 仓根直跑曾静默跳过构建 exit 0）──
# 形态判定：平台仓根的 Pre-Proc/{ns} 为符号链接；ns 仓根的 Pre-Proc/{ns} 为实目录。
# ns 检出形态下，经本仓 .alioth/platform.conf 的 META_DIR 反推平台根并重定位 PROJECT_ROOT
# （构建产物路径/发现面/种子链全部以平台根为基准）；定位失败 fail-loud，MUST NOT 静默降级。
if [ -n "${NS:-}" ] && [ ! -L "${PROJECT_ROOT}/Pre-Proc/${NS}" ] && [ -f "${PROJECT_ROOT}/Pre-Proc/${NS}/gateway-host/Cargo.toml" ] && [ -f "${PROJECT_ROOT}/.alioth/platform.conf" ]; then
  META_DIR_REL="$(sed -n 's/^META_DIR=//p' "${PROJECT_ROOT}/.alioth/platform.conf" | head -1)"
  if [ -z "$META_DIR_REL" ]; then
    echo "❌ [ns-repo] ${PROJECT_ROOT}/.alioth/platform.conf 缺 META_DIR——无法定位平台根（fail-loud）" >&2
    exit 1
  fi
  PLATFORM_ROOT="$(cd "${PROJECT_ROOT}/${META_DIR_REL}" 2>/dev/null && pwd -P)" || {
    echo "❌ [ns-repo] 平台根 ${PROJECT_ROOT}/${META_DIR_REL} 解析失败（fail-loud）" >&2
    exit 1
  }
  [ -f "${PLATFORM_ROOT}/scripts/build-ns.sh" ] || {
    echo "❌ [ns-repo] 平台根 ${PLATFORM_ROOT} 缺 scripts/build-ns.sh（fail-loud）" >&2
    exit 1
  }
  echo "→ ns 检出内直跑：PROJECT_ROOT 重定位 ${PROJECT_ROOT} → 平台根 ${PLATFORM_ROOT}"
  exec bash "${PLATFORM_ROOT}/scripts/build-ns.sh" ${ORIGINAL_ARGS[@]+"${ORIGINAL_ARGS[@]}"}
fi

# ── 交叉编译编排（--target <triple>）──────────────────────────────────────
# 为什么走 zigbuild：目标机（如 aarch64 Linux/ARM 主机）无 Rust 工具链且内存有限，
# 交叉构建比目标机原生构建稳定；openssl-sys 为 vendored ⇒ 目标机无需系统 TLS。
# 产物落点由 cargo 决定：<target-dir>/<triple>/<profile>/<bin> ⇒ 取产物路径 MUST 带三元组段。
CARGO_BUILD_CMD=(cargo build)
CARGO_TARGET_ARGS=()
TARGET_SUBDIR=""
TRIM_APPLICABLE=true
if [ -n "$CROSS_TARGET" ]; then
  if ! command -v cargo-zigbuild >/dev/null 2>&1; then
    echo "❌ --target ${CROSS_TARGET} 需要 cargo-zigbuild（cargo install cargo-zigbuild + zig）" >&2
    exit 1
  fi
  CARGO_BUILD_CMD=(cargo zigbuild)
  CARGO_TARGET_ARGS=(--target "$CROSS_TARGET")
  TARGET_SUBDIR="/${CROSS_TARGET}"
  case "$CROSS_TARGET" in
    *-apple-darwin) TRIM_APPLICABLE=true ;;
    # strip/provenance 清理/ad-hoc 重签是 macOS 交付面动作，对 ELF 不仅不适用还缺工具
    *) TRIM_APPLICABLE=false ;;
  esac
fi

# 交付面收尾（唯一原语 = scripts/lib/artifact-trim.sh）；非 darwin 目标显式跳过并说明
trim_delivery_binary() {
  local bin="$1"
  if [ "$TRIM_APPLICABLE" = true ]; then
    trim_release_binary "$bin"
  else
    echo "  ℹ️  跳过 macOS 专属交付面收尾（strip/provenance/重签）：target=${CROSS_TARGET} 非 darwin"
  fi
}

# ns 仓 revision 记录/校验（部署链单一实现）
# shellcheck source=scripts/lib/ns-revision.sh
source "$PROJECT_ROOT/scripts/lib/ns-revision.sh"

# 前端内容指纹（模块 dist 新鲜度 + Gateway FE 产物摘要的唯一实现）
# shellcheck source=scripts/lib/frontend-fingerprint.sh
source "$PROJECT_ROOT/scripts/lib/frontend-fingerprint.sh"

# 可选：部署方传入本地 ns HEAD；落后/领先都拒绝构建（2026-11-18 盒子事故）
if [ -n "${ALIOTH_EXPECT_NS_REV:-}" ]; then
    if ! ns_assert_expected "$NS" "$ALIOTH_EXPECT_NS_REV"; then
        exit 1
    fi
fi
record_ns_revision() {
    local dir="${DEPLOY_NS_DIR:-$PROJECT_ROOT/Deploy/$NS}"
    [ -d "$dir" ] || return 0
    ns_write_revision "$NS" "$dir" "${ALIOTH_EXPECT_NS_REV:-}"
}

# ── 磁盘余量门禁（唯一实现 = scripts/lib/disk-headroom.sh；硬拒绝 5G / 告警 10G）──
# `--only-modules` 只跑前端 vite（几十 MB），不编译 Rust ⇒ 不占构建盘，豁免本闸门。
if [ "${ONLY_MODULES:-0}" = "1" ]; then
    : # 跳过磁盘闸门（模块前端构建不产生大产物）
else
    # shellcheck source=scripts/lib/disk-headroom.sh
    source "${PROJECT_ROOT}/scripts/lib/disk-headroom.sh"
    alioth_require_disk_headroom "ns 构建（${NS:-<ns>}）"
fi

# 依赖源择源（多镜像回退）：项目级 .cargo/config.toml 缺失时择源一次——避免 cargo 卡在不可达
# 用户级源并长时间持有包缓存锁（多会话互相阻塞）。实现见 lib/cargo-run.sh。
if [ -f "${PROJECT_ROOT}/scripts/lib/cargo-run.sh" ]; then
    # shellcheck source=scripts/lib/cargo-run.sh
    # shellcheck disable=SC1091
    source "${PROJECT_ROOT}/scripts/lib/cargo-run.sh"
    cargo_ensure_source_config "${PROJECT_ROOT}"
fi

# 入参归一：namespace 名大小写不敏感（唯一实现 = scripts/lib/ns-name.sh）。
# 调用点（scripts/lib/env-common.sh、prod/pre 启动链、restart-gateway.sh）历史上传小写
# `${NS:-alioth}`；不归一时 `Deploy/alioth/*` 会与 `Deploy/Alioth/*` 分裂出两套部署面
# （大小写契约 = docs/specs/REPO_LAYOUT_SPEC.md §名称大小写契约；判据 = check-layout-name-case）。
source "$PROJECT_ROOT/scripts/lib/ns-name.sh"
NS="$(ns_canon "$NS")"
NS_LOWER="$(ns_lower "$NS")"

if [ -n "$SERVICE" ] && [ "${ONLY_MODULES:-0}" = "1" ]; then
  echo "❌ --service 与 --only-modules 不能同时使用" >&2
  exit 1
fi
if [ "$LINK" = true ] && [ -z "$SERVICE" ]; then
  echo "❌ --link 必须与 --service <id> 联用" >&2
  exit 1
fi
if [ -n "$SERVICE" ]; then
  # Service-only 构建不产模块前端；避免进入 build_ns_module_frontends 的 no-op/误构建面
  SKIP_MODULES=1
fi

# ── ns 模块前端构建（`Sources/Apps/Modules/*/frontend`）────────────────────────────
# 为什么必须在部署构建里做（2026-11-02 用户实证）：模块代码由 `gateway/build.sh --frontend`
# 在构建期打包进 `Deploy/{ns}/frontend/assets/single-spa-*.js` ⇒ **模块 dist 不重建，
# 工作台就永远是旧 UI**。当时盒上 18 个模块 dist 全部停在 2026-09-09（本脚本此前无此步），
# 表现为「下单委托页出现地图」「前端和本地不一样」。
# 增量：`dist/single-spa.es.js` 比 `src` 新则跳过；失败 fail-closed（坏包不许发布）。
build_ns_module_frontends() {
    if [ "${SKIP_MODULES:-0}" = "1" ]; then
        echo "⏭  跳过模块前端构建（--skip-modules）"
        return 0
    fi
    if ! command -v pnpm >/dev/null 2>&1; then
        echo "⚠️  未找到 pnpm — 跳过模块前端构建（模块 UI 将停留在现有 dist）"
        return 0
    fi
    ensure_shared_frontend_dists || return 1
    local modules_dir="$PROJECT_ROOT/Pre-Proc/$NS/Sources/Apps/Modules"
    if [ ! -d "$modules_dir" ]; then
        echo "⏭  无 Pre-Proc/$NS/Sources/Apps/Modules — 跳过模块前端构建"
        return 0
    fi
      local m_fe m_id m_mark m_built=0 m_skipped=0 m_failed=""
      local logdir="${TMPDIR:-/tmp}/alioth-module-build"
      mkdir -p "$logdir"
      # 新鲜度判据 = **内容指纹**（mtime 在 rsync/打包/共享 checkout 下不可信——2026-11-18 盒子事故：
      # 旧 dist 保留旧 mtime 却含旧代码，源码 mtime 更旧 ⇒ 被误判「已是最新」而跳过）。
      # 指纹域 = 模块 frontend 树 + 平台共享前端面（Framework/frontend + workspace/lock），
      # 构建成功后把两段指纹写入 dist/.alioth-src.sha256；缺失/不匹配即重建。
      local shared_fp m_stamp m_module_fp
      shared_fp="$(frontend_shared_fingerprint "$PROJECT_ROOT")"
      for m_fe in "$modules_dir"/*/frontend; do
          [ -f "$m_fe/package.json" ] || continue
          m_id="$(basename "$(dirname "$m_fe")")"
          m_mark="$m_fe/dist/single-spa.es.js"
          m_stamp="$m_fe/dist/.alioth-src.sha256"
          m_module_fp="$(frontend_module_fingerprint "$PROJECT_ROOT" "$m_fe")"
          if [ -f "$m_mark" ] && frontend_stamp_matches "$m_stamp" "$shared_fp" "$m_module_fp"; then
              m_skipped=$((m_skipped + 1))
              continue
          fi
          echo "→ Building module frontend: $m_id"
          if (cd "$m_fe" && pnpm build >"$logdir/$m_id.log" 2>&1); then
              m_built=$((m_built + 1))
              frontend_write_stamp "$m_stamp" "$shared_fp" "$m_module_fp"
          else
              m_failed="$m_failed $m_id"
              echo "❌ 模块前端构建失败: ${m_id}（日志 $logdir/$m_id.log）" >&2
          fi
      done
    echo "✅ 模块前端：重建 $m_built / 已是最新 $m_skipped"
    if [ -n "$m_failed" ]; then
        echo "❌ 模块前端构建失败:$m_failed — 修好后重跑（工作台 FE 必须基于最新模块 dist 打包）" >&2
        return 1
    fi
    return 0
}

# 仅构建模块前端（快速验证/单独刷新模块 UI）：`build-ns.sh <NS> --only-modules`
if [ "${ONLY_MODULES:-0}" = "1" ]; then
    build_ns_module_frontends || exit 1
    record_ns_revision
    exit 0
fi

# 共享前端包（workspace exports 指向 dist，不是 src）是模块/门户构建的输入。
# 任一 dist 缺失或落后于 src 时，Vite 在应用构建阶段才报无法解析包名（2026-11-24 实测：
# @alioth/components dist 缺失，Rust 编完后 OpenActivity 前端才失败）。构建前置、幂等。
ensure_shared_frontend_dists() {
    local root="$PROJECT_ROOT/Framework/frontend" pkg name mark
    [ -d "$root" ] || return 0
    if ! command -v pnpm >/dev/null 2>&1; then
        echo "⚠️  未找到 pnpm — 无法构建共享前端包（前端构建将失败）" >&2
        return 0
    fi
    for pkg in "$root"/*/; do
        [ -f "$pkg/package.json" ] || continue
        # 仅处理 exports/main 指向 dist 的包；src 直出的包（如 activity-shell）不在本面
        grep -q '"main"[[:space:]]*:[[:space:]]*"\./dist/index\.js"' "$pkg/package.json" || continue
        mark="$pkg/dist/index.js"
        if [ -f "$mark" ] && [ -z "$(find "$pkg/src" -type f -newer "$mark" -print -quit 2>/dev/null)" ]; then
            continue
        fi
        name="$(sed -n 's/^[[:space:]]*"name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$pkg/package.json" | head -1)"
        [ -n "$name" ] || continue
        echo "→ Building shared frontend: $name"
        if ! (cd "$PROJECT_ROOT" && pnpm --filter "$name" build); then
            echo "❌ 共享前端包构建失败: ${name}（应用前端无法解析其导入）" >&2
            return 1
        fi
    done
}

# ns 构建产物落点（唯一映射 = scripts/lib/cargo-target-dirs.sh 的 `ns` 用途）。2026-10-04 用户裁决
# 起该用途为**共享依赖层**（全 ns 同目录 ⇒ 同源依赖图只编译一份，重开 ADR D-026 作用域）；
# `CARGO_TARGET_DIR_NS` 覆写可回到 per-ns 隔离。本脚本 MUST 经此变量取落点、MUST NOT 内联裸路径
# （判据 = scripts/check/check-ns-build-target-single-source.ts）。
source "$PROJECT_ROOT/scripts/lib/cargo-target-dirs.sh"
NS_BUILD_TARGET_DIR="$(cargo_target_dir ns "$NS")"

# Deploy/{ns} 归属解析（单一实现 = scripts/lib/ns-deploy-dir.sh）：拆分后 Deploy/{ns} 归 ns 仓，
# 平台仓缺该目录时自动建立相对符号链接 → ../Alioth-NS-<ns>/Deploy/<ns>；否则本脚本会在平台仓
# 另建一份空 Deploy/{ns}（缺 .env/apps.json/Apps）⇒ 产物与运行面分叉（2026-09-25 实证）。
# --target-root <dir> 覆写时**不触碰 live Deploy/{ns}**（隔离链：在 <dir> 下落产物，供暂存副本构建）。
DEPLOY_NS_DIR="$PROJECT_ROOT/Deploy/$NS"
if [ -n "$TARGET_ROOT_OVERRIDE" ]; then
    DEPLOY_NS_DIR="$TARGET_ROOT_OVERRIDE"
    mkdir -p "$DEPLOY_NS_DIR"
    echo "→ --target-root：产物落隔离根 ${DEPLOY_NS_DIR}（不触碰 ${PROJECT_ROOT}/Deploy/${NS}）"
else
    if [ -f "$PROJECT_ROOT/scripts/lib/ns-deploy-dir.sh" ]; then
        # shellcheck source=scripts/lib/ns-deploy-dir.sh
        # shellcheck disable=SC1091
        source "$PROJECT_ROOT/scripts/lib/ns-deploy-dir.sh"
        ns_deploy_dir_ensure "$NS"
    fi
fi

# ── 兼容落点：`Deploy/{ns}/target` = **指向共享依赖层的符号链接** ─────────────
# 为什么保留该路径：多处既有调用点（dev/prod/pre start、restart-gateway、dev-openactivity、
# env-common、promote、manifest…）以 `Deploy/{ns}/target` 表达「该 ns 的构建缓存」。共享层上线后
# 若它们仍写该路径，会重新分裂出 per-ns 依赖图（正是本次要消除的）。做成软链 ⇒ 全部调用点无须
# 改动即落同一物理目录，「单一落点」语义成立且落点可自证（realpath 相同）。
# 自愈两种遗留态：① 真目录（旧 per-ns 缓存，忽略态/可再生）⇒ 移除并打印；② 指向他处的旧链接 ⇒ 重指。
# --target-root 隔离链下跳过（隔离根无 legacy `target` 消费者；不改动 live 面）。
NS_TARGET_LINK="$DEPLOY_NS_DIR/target"
if [ -z "$TARGET_ROOT_OVERRIDE" ] && [ -e "$NS_TARGET_LINK" ] && [ ! -L "$NS_TARGET_LINK" ]; then
  echo "→ 迁移遗留 per-ns 编译缓存：移除 ${NS_TARGET_LINK}（$(du -sh "${NS_TARGET_LINK}" 2>/dev/null | cut -f1)）；构建缓存已由共享依赖层接管"
  rm -rf "$NS_TARGET_LINK"
elif [ -z "$TARGET_ROOT_OVERRIDE" ] && [ -L "$NS_TARGET_LINK" ] && [ "$(readlink "${NS_TARGET_LINK}")" != "$NS_BUILD_TARGET_DIR" ]; then
  echo "→ 重指构建缓存链接：$(readlink "${NS_TARGET_LINK}") → ${NS_BUILD_TARGET_DIR}"
  rm -f "$NS_TARGET_LINK"
fi
if [ -z "$TARGET_ROOT_OVERRIDE" ]; then
  # 无论链接是否已存在都确保**共享层目标目录**存在：
  # `.tmp` 清理后符号链接会残留为 broken link，只补链不补目录会让 `cargo --target-dir
  # Deploy/{ns}/target` 报 `Not a directory (os error 20)`（2026-11-02 实测）。
  mkdir -p "$(dirname "${NS_TARGET_LINK}")" "$NS_BUILD_TARGET_DIR"
  if [ ! -L "$NS_TARGET_LINK" ]; then
    # 绝对链接：目标是仓外共享层（~/.tmp），相对链接在 Deploy/{ns} 归属迁移后易脆。
    ln -sfn "$NS_BUILD_TARGET_DIR" "$NS_TARGET_LINK"
    echo "→ 构建缓存落点：${NS_TARGET_LINK} -> ${NS_BUILD_TARGET_DIR}（共享依赖层）"
  fi
fi

# 二进制落盘唯一实现（同目录临时文件 + rename）：直接 cp 覆盖运行中实例持有的文件会
# ETXTBSY（`文本文件忙`）致整个构建失败，见该库头部。
source "$PROJECT_ROOT/scripts/lib/atomic-install.sh"

# 触发线检测（add-build-threshold-check）：二进制 >500MB → 失败（时间线已移除）
source "$PROJECT_ROOT/scripts/lib/build-thresholds.sh"

# 交付面体积收敛（reduce-build-artifact-size）：strip → provenance xattr → ad-hoc 重签
# 三步固定顺序、不可拆（strip 会使签名失效）；未 strip 的 cargo 输出保持原样供定位
source "$PROJECT_ROOT/scripts/lib/artifact-trim.sh"

# 钉住工具链预装（串行一次）+ 磁盘余量前置：
# 2026-11-12 盒上实证——① 首次构建触发 rustup 并发同步，争用 downloads 目录致下载失败；
# ② 构建末段磁盘仅余 67M（release 全量重编 + 共享依赖层），安装/发布步骤险失败。
source "$PROJECT_ROOT/scripts/lib/rust-toolchain-ensure.sh"
alioth_ensure_rust_toolchain "$PROJECT_ROOT"
source "$PROJECT_ROOT/scripts/lib/disk-headroom.sh"
alioth_require_disk_headroom "cargo build (${NS} ${PROFILE})" "$PROJECT_ROOT"

if [ "$PROFILE" = "release" ]; then
  CARGO_FLAGS="--release"
  TARGET_DIR_SUFFIX="release"
  # release: 关闭 incremental（只缓存全量编译产物）
  export CARGO_PROFILE_RELEASE_INCREMENTAL=false
else
  CARGO_FLAGS=""
  TARGET_DIR_SUFFIX="debug"
fi

# ── sccache 编译缓存接线（唯一实现 = scripts/lib/sccache.sh）────────────────────
# 状态文案只能由该实现产生（MUST NOT 在本脚本或别处硬编码「已启用」）；未接线/已停用时
# 由其打印原因与启用方式。接线面覆盖 debug 与 release 两种 profile（跨 ns / 跨 target
# 目录复用依赖编译），门禁见 scripts/check/check-sccache-wiring.ts。
# shellcheck source=scripts/lib/sccache.sh
source "${PROJECT_ROOT}/scripts/lib/sccache.sh"
sccache_enable_if_available "build-ns ${NS} ${PROFILE}"

echo "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"
echo "  Building standalone binary for namespace: $NS"
echo "  Profile: $PROFILE"
echo "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"


# ── namespace 白名单校验 ────────────────────────────────────────────────
# 先于清理与构建：未知值 MUST 在任何删除动作前被拒绝（--clean 的路径护栏）。
# 登记集单源 = scripts/lib/ns-name.sh（ns_is_known/ns_names_all），禁止字面清单。
if ! ns_is_known "$NS"; then
    echo "❌ Unknown namespace: $NS"
    echo "   Supported namespaces: $(ns_names_all | paste -sd, -)"
    echo "   （Meta 不是 namespace：构建 = scripts/meta/build.sh；打包 = scripts/meta/deploy.sh --target Release/Meta）"
    exit 1
fi

# ── 可选：清理编译缓存（--clean）───────────────────────────────────────────
# 清理目标 = **共享依赖层**（`cargo_target_dir ns` 的落点；2026-10-04 裁决后全 ns 共用）
# ⇒ 本操作**影响所有 ns 的下次构建**（各 ns 定向 crate 将重编；同源依赖与第三方由 sccache
#   与热缓存吸收）。需要只清某个 ns 的 per-ns 隔离缓存时，先用
#   `CARGO_TARGET_DIR_NS=<root>/Deploy/<ns>/target` 覆写构建，再手工清理该目录。
# MUST NOT 触 bin/：运行中实例可能持有 Deploy/{ns}/bin/{ns}-server，删除会中断服务，
# 且无必要——产物由随后的构建替换。
# 路径取自唯一映射 lib（非外部输入）；NS 已经 ns_canon 归一 + 上方白名单校验。
# 位置 MUST 在构建之前：本脚本的构建分支自带 cargo build，清理若后置会删掉刚产出的二进制。
if [ "$CLEAN" = true ]; then
  NS_TARGET_DIR="$NS_BUILD_TARGET_DIR"
  # 变量一律用 ${VAR} 花括号边界：裸 $VAR 紧邻全角字符（如「（」）时，bash 在 set -u 下
  # 会把全角字符的首字节并入变量名 → `unbound variable`（本仓已两次踩到，见
  # fix(pre-push) 的同名缺陷）。MUST NOT 改写为裸 $-形态。
  if [ -d "${NS_TARGET_DIR}" ]; then
    echo "→ --clean: 移除共享依赖层 ${NS_TARGET_DIR} ($(du -sh "${NS_TARGET_DIR}" 2>/dev/null | cut -f1))——本次将全量重建（影响所有 ns 的下次构建）"
    rm -rf "${NS_TARGET_DIR}"
  else
    echo "→ --clean: 编译缓存不存在（${NS_TARGET_DIR}）——跳过清理"
  fi
  echo ""
fi

# ── SSO 形态（单一事实源 = Deploy/sso-mode.conf；读取器 = scripts/lib/ns-sso-mode.sh）──
# embedded → 内嵌 SSO（feature `sso`）；remote → 只反代（feature `sso-remote`）且独立 SSO
# 与 Gateway 同发布单元（Deploy/{ns}/bin/gateway-sso）。读取器对未登记 ns 非零退出（不做
# 隐默默认）。契约: openspec/specs/sso-remote-auth-proxy :: per-namespace-sso-mode-contract。
# shellcheck source=scripts/lib/ns-sso-mode.sh
source "$PROJECT_ROOT/scripts/lib/ns-sso-mode.sh"
SSO_FEATURE="$(ns_sso_feature "$NS")"

# ── Service 级部分构建（--service）────────────────────────────────────────
# 目标：改单个 Service 时先只编译该 crate，避免每次都等完整 gateway-host 依赖图。
# 注意：这不是可部署产物；Gateway 的 build.rs 一次性注册全部服务，静态二进制无法只链接
# 一个服务。需要部署时用 --link 继续完整 Gateway 构建（此时其他服务通常已在缓存中）。
resolve_ns_service_dir() {
  local wanted="$1" root candidate
  local svc_id="${wanted#${NS_LOWER}-service-}"
  svc_id="${svc_id#wz-service-}"
  for root in \
    "$PROJECT_ROOT/Pre-Proc/$NS/Sources/Apps/Services" \
    "$PROJECT_ROOT/Pre-Proc/$NS/Sources/Services" \
    "$PROJECT_ROOT/Pre-Proc/$NS/Sources/Open/Services"; do
    candidate="$root/$svc_id/backend"
    if [ -f "$candidate/Cargo.toml" ]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}

build_ns_service() {
  local wanted="$1" svc_dir pkg
  if ! svc_dir="$(resolve_ns_service_dir "$wanted")"; then
    echo "❌ 找不到 Service: ${wanted}（已查 Sources/Apps/Services、Sources/Services、Sources/Open/Services）" >&2
    return 1
  fi
  pkg="$(sed -n 's/^name[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$svc_dir/Cargo.toml" | head -1)"
  if [ -z "$pkg" ]; then
    echo "❌ 无法从 ${svc_dir}/Cargo.toml 读取 package name" >&2
    return 1
  fi
  echo "→ Building Service only: ${pkg}（${svc_dir#"$PROJECT_ROOT"/}）"
  export SERVICES_SOURCE_PATH="$PROJECT_ROOT/Pre-Proc"
  ( cd "$PROJECT_ROOT/Pre-Proc/$NS" && \
    "${CARGO_BUILD_CMD[@]}" $CARGO_FLAGS -p "$pkg" \
      "${CARGO_TARGET_ARGS[@]+"${CARGO_TARGET_ARGS[@]}"}" \
      --target-dir "$NS_BUILD_TARGET_DIR" )
  echo "✅ Service built: ${pkg}"
}

if [ -n "$SERVICE" ]; then
  build_ns_service "$SERVICE" || exit 1
  if [ "$LINK" != true ]; then
    echo "ℹ️  仅编译 Service，未生成 Gateway 二进制（需要部署面产物时加 --link；静态组合根无法只链接单个服务）"
    exit 0
  fi
  echo "→ --link：继续完整 Gateway 构建（服务级产物不是可部署二进制）"
fi

# ── 组合根来源（move-composition-root-to-ns；平台回落分支已退役 2026-10-06）─────────────
# 唯一组合根 = ns 自持 Pre-Proc/{ns}/gateway-host（default = 本 ns 服务集，仅 --features
# {sso}，bin 名 {ns}-server，build.rs 扫描根 MUST 显式传 SERVICES_SOURCE_PATH）。
# auto（默认）= ns host 存在即走 ns；缺失即 fail-loud（先实例化，无从回退——平台模板的
# 裸 ns feature 桩先期已删，旧 platform 回落路径必报未知 feature，故退役）。
HOST_ORIGIN="${ALIOTH_HOST_ORIGIN:-auto}"
NS_HOST_MANIFEST="$PROJECT_ROOT/Pre-Proc/$NS/gateway-host/Cargo.toml"
if [ "$HOST_ORIGIN" != "auto" ] && [ "$HOST_ORIGIN" != "ns" ]; then
  echo "❌ ALIOTH_HOST_ORIGIN=${HOST_ORIGIN} 不受支持：平台回落分支已退役（2026-10-06，5/5 ns 已迁移）。" >&2
  echo "   唯一组合根 = ns 自持 Pre-Proc/{ns}/gateway-host（用 auto 或缺省即可）。" >&2
  exit 1
fi
if [ ! -f "$NS_HOST_MANIFEST" ]; then
  echo "❌ 缺 ${NS_HOST_MANIFEST}——ns 组合根未实例化（平台回落已退役，无从回退）" >&2
  echo "   先实例化：bun scripts/gateway/instantiate-ns-host.ts --ns $NS --repo <ns 仓根>" >&2
  exit 1
fi

# ── 构建 ────────────────────────────────────────────────────────────────
# （NS 已过白名单校验 ns_is_known；此前此处有一份与白名单重复的字面 case，已按登记集单源收口删除）
TARGET_DIR="$DEPLOY_NS_DIR/bin"
BINARY_NAME="${NS_LOWER}-server"
echo "→ Building Gateway (origin=ns, namespace=$NS, features=${SSO_FEATURE}, target=$NS_BUILD_TARGET_DIR)..."
cd "$PROJECT_ROOT"
BINARY_SRC="$NS_BUILD_TARGET_DIR$TARGET_SUBDIR/$TARGET_DIR_SUFFIX/${NS_LOWER}-server"
# ns host 的 build.rs 扫描根 MUST 显式传入（默认相对路径在 ns 布局下 fail-closed panic）
export SERVICES_SOURCE_PATH="$PROJECT_ROOT/Pre-Proc"
# 服务集变化（新增/删除服务目录）由模板 build.rs 的目录级 rerun-if-changed 覆盖
# （2026-09-26 注入）；service.json 内容变化由文件级 rerun 覆盖——无需显式失效。
"${CARGO_BUILD_CMD[@]}" $CARGO_FLAGS --manifest-path "$NS_HOST_MANIFEST" -p gateway-host --features "${SSO_FEATURE},s3" "${CARGO_TARGET_ARGS[@]+"${CARGO_TARGET_ARGS[@]}"}" --target-dir "$NS_BUILD_TARGET_DIR"

# Ensure target dir exists
mkdir -p "$TARGET_DIR"

# Copy binary
check_binary_size_threshold "$BINARY_SRC"

# 原子替换：目标可能正被运行中实例执行（Linux 上对执行中的文件开写态 → ETXTBSY），
# rename 只换目录项，老进程继续持有旧 inode（无需停服）。
install_executable_atomic "$BINARY_SRC" "$TARGET_DIR/$BINARY_NAME"

# 产物新鲜度断言（fail-loud）：二进制 mtime MUST ≥ NS 仓 HEAD 提交时刻——
# 二进制不可能包含比它更新的提交；不满足 = 旧产物冒充新构建（静默发放）。
# （2026-12-17 实证：ns 仓根直跑曾绕过构建并 exit 0，11月旧二进制被当新货部署到生产。）
HEAD_EPOCH="$(git -C "$(dirname "$NS_HOST_MANIFEST")" log -1 --format=%ct 2>/dev/null)" || HEAD_EPOCH=""
BIN_MTIME="$(stat -c %Y "$BINARY_SRC" 2>/dev/null || stat -f %m "$BINARY_SRC")"
if [ -n "$HEAD_EPOCH" ] && [ "$BIN_MTIME" -lt "$HEAD_EPOCH" ]; then
  echo "❌ [freshness] ${BINARY_SRC} mtime=${BIN_MTIME} 早于 NS 仓 HEAD 提交 ${HEAD_EPOCH}——旧产物冒充新构建，fail-loud（HEAD 提交晚于产物，必有代码未进包）" >&2
  exit 1
fi

# macOS 15+ provenance sandbox + 交付面剥符号（reduce-build-artifact-size）：
# ① 剥符号（本机 strip 默认档：去符号表，保留 __eh_frame 展开表）② 清理 provenance xattr
# ③ ad-hoc 重签——三步顺序固定，由原语统一实施（未 strip 的 <共享依赖层>/release/ 副本保留）。
trim_delivery_binary "$TARGET_DIR/$BINARY_NAME"

echo "✅ Binary written: $TARGET_DIR/$BINARY_NAME"
echo "   Size: $(du -h "$TARGET_DIR/$BINARY_NAME" | cut -f1)"
echo ""

# ── 独立 SSO 产物（仅 SSO 形态 = remote）──────────────────────────────────
# remote 形态下 Gateway 不内嵌 SSO，认证 / PDP / JWKS 全走独立进程 ⇒ 独立 SSO MUST 与
# Gateway 同发布单元（Deploy/{ns}/bin/gateway-sso），否则发布包无法启动该 ns（启动器的
# SSO 前置进程无可执行）。与 Gateway 共用同一 target 目录 ⇒ 依赖编译缓存复用。
if [ "$SSO_FEATURE" = "sso-remote" ]; then
  echo "→ Building standalone SSO (形态=remote, target=$NS_BUILD_TARGET_DIR)..."
  cd "$PROJECT_ROOT"
  SSO_BINARY_SRC="$NS_BUILD_TARGET_DIR$TARGET_SUBDIR/$TARGET_DIR_SUFFIX/gateway-sso"
  # ns host 承载 gateway-sso bin（required-features=sso-remote，src 零副本指 SSO/backend）
  "${CARGO_BUILD_CMD[@]}" $CARGO_FLAGS --manifest-path "$NS_HOST_MANIFEST" --bin gateway-sso --features sso-remote "${CARGO_TARGET_ARGS[@]+"${CARGO_TARGET_ARGS[@]}"}" --target-dir "$NS_BUILD_TARGET_DIR"
  mkdir -p "$TARGET_DIR"
  check_binary_size_threshold "$SSO_BINARY_SRC"
  install_executable_atomic "$SSO_BINARY_SRC" "$TARGET_DIR/gateway-sso"
  trim_delivery_binary "$TARGET_DIR/gateway-sso"
  echo "✅ Standalone SSO written: $TARGET_DIR/gateway-sso"
  echo "   Size: $(du -h "$TARGET_DIR/gateway-sso" | cut -f1)"
  echo ""
fi

# ── OpenActivity（按需启用，Gateway 构建等位；refactor-openactivity-gateway-parity D15）──
# 启用判据 = Pre-Proc/{ns}/Open/Apps/*/app.json 存在（组合契约声明外部协同门户）；
# 未启用 ns 跳过（无 bin 产物、不创建 Open 运行面）。
if [ "$DEV_FAST" = true ]; then
    echo "⏭  --dev：跳过 OpenActivity 部署面产物（二进制 + 前端 dist；dev 栈由 dev-openactivity.sh 从源码起 BE/FE）"
elif [ -n "$(find "$PROJECT_ROOT/Pre-Proc/$NS/Open/Apps" -mindepth 2 -maxdepth 2 -name app.json -print -quit 2>/dev/null)" ]; then
    echo "→ Building OpenActivity (opt-in, target=$NS_BUILD_TARGET_DIR)..."
    cd "$PROJECT_ROOT"
    # ns host 承载 openactivity-server bin（required-features=openactivity，零副本指 OpenActivity/backend）
    "${CARGO_BUILD_CMD[@]}" $CARGO_FLAGS --manifest-path "$NS_HOST_MANIFEST" --bin openactivity-server --features openactivity "${CARGO_TARGET_ARGS[@]+"${CARGO_TARGET_ARGS[@]}"}" --target-dir "$NS_BUILD_TARGET_DIR"
    # 落点 = Deploy/{ns}/Open/bin/（运行时归属布局：OpenActivity 管理 Deploy/{ns}/Open/，
    # 契约见 openspec/specs/external-entry 与 openactivity-runtime::gateway-parity-build）。
    # MUST NOT 写入 Deploy/{ns}/bin/（该目录归 Gateway 二进制）。
    OA_BIN="$DEPLOY_NS_DIR/Open/bin/openactivity-server"
    OA_BIN_SRC="$NS_BUILD_TARGET_DIR$TARGET_SUBDIR/$TARGET_DIR_SUFFIX/openactivity-server"
    mkdir -p "$(dirname "$OA_BIN")"
    # 触发线检查 MUST 先于落盘（与 Gateway 分支同序）：超限产物不得进入交付目录
    check_binary_size_threshold "$OA_BIN_SRC"
    # 同 Gateway：原子替换（运行中 OpenActivity 实例持有旧 inode 时 cp 会 ETXTBSY）
    install_executable_atomic "$OA_BIN_SRC" "$OA_BIN"
    # 交付面剥符号 + provenance 清理 + ad-hoc 重签（同 Gateway，单一原语；顺序不可拆）
    trim_delivery_binary "$OA_BIN"

    echo "✅ OpenActivity binary written: $OA_BIN ($(du -h "$OA_BIN" | cut -f1))"

    # ── OpenActivity 前端（per-namespace 隔离落点 = Deploy/{ns}/Open/frontend）──
    # 门户静态面由此目录服务（release 只校验、不复制：共享 `OpenActivity/frontend/dist` 被多调用方
    # 覆写，从中复制会造成跨 ns 错配且不可检测）。
    # 依赖缺失（无 node_modules/pnpm，如纯 Rust 构建机）时**不阻断**：产物缺失由 release 校验 fail-closed。
    OA_FE_DIR="$DEPLOY_NS_DIR/Open/frontend"
    if [ -n "$SERVICE" ] && [ -f "$OA_FE_DIR/index.html" ]; then
        # 服务级快速验证不承载门户静态面：已有产物即跳过，避免每次后台改动白等一次 Vite build。
        echo "⏭ --service：跳过 OpenActivity 前端重建（已有产物 ${OA_FE_DIR}）"
    elif command -v pnpm >/dev/null 2>&1; then
        ensure_shared_frontend_dists || exit 1
        # 依赖自动安装（与 dev 预检同口径）：node_modules 缺失或 package.json / 根 lockfile
        # 更新过 ⇒ 先 pnpm install，避免纯构建机缺新增依赖（如 docx-preview）静默构建失败。
        OA_FE_ROOT="$PROJECT_ROOT/OpenActivity/frontend"
        ROOT_LOCK="$PROJECT_ROOT/pnpm-lock.yaml"
        need_install=false
        [ -d "$OA_FE_ROOT/node_modules" ] || need_install=true
        [ -f "$OA_FE_ROOT/package.json" ] && [ "$OA_FE_ROOT/package.json" -nt "$OA_FE_ROOT/node_modules" ] && need_install=true
        [ -f "$ROOT_LOCK" ] && [ "$ROOT_LOCK" -nt "$OA_FE_ROOT/node_modules" ] && need_install=true
        if [ "$need_install" = true ]; then
            echo "→ Installing OpenActivity frontend deps (pnpm install --filter openactivity-frontend)..."
            if ! (cd "$PROJECT_ROOT" && pnpm install --filter openactivity-frontend --no-frozen-lockfile); then
                echo "❌ OpenActivity 前端依赖安装失败（检查 pnpm-lock/package.json）" >&2
                exit 1
            fi
        fi
        echo "→ Building OpenActivity frontend (target=$OA_FE_DIR)..."
        if (cd "$PROJECT_ROOT" && \
            ALIOTH_FE_OUT_DIR="$OA_FE_DIR" \
            ALIOTH_FE_NAMESPACE="$NS" \
            ALIOTH_BUILD_COMMIT="$(git -C "$PROJECT_ROOT" rev-parse HEAD 2>/dev/null || echo '')" \
            pnpm --filter openactivity-frontend build); then
            echo "✅ OpenActivity frontend written: $OA_FE_DIR"
            # require-桩断言（2026-10-12 门户白屏事故防复发）：上游 lib dist（如
            # @alioth/components）若把 CJS 依赖内嵌且内部 require('react'/'react-dom')
            # 因外化残留为运行时桩，浏览器无 require ⇒ 挂载即崩、全站白屏。
            # 构建成功不等于可运行——产物必须零字面 require 调用才放行。
            OA_BUNDLE="$(ls "$OA_FE_DIR"/assets/index-*.js 2>/dev/null | head -1)"
            if [ -n "$OA_BUNDLE" ] && ! node -e '
                const s = require("fs").readFileSync(process.argv[1], "utf8");
                const hits = s.match(/[A-Za-z_$][\w$]{0,4}\(([`"\x27])(react|react-dom)\1\)/g) || [];
                if (hits.length) { console.error("require-stub hits:", hits.slice(0, 5)); process.exit(1); }
            ' "$OA_BUNDLE"; then
                echo "❌ OpenActivity 产物含运行时 require 桩（CJS 内嵌+外化缺陷）——禁止发布"
                echo "    排查：上游 lib 包（Framework/frontend/*）external 是否覆盖该依赖；"
                echo "    参照 2026-10-12 修复：components vite.config external += /^use-sync-external-store(\\/.*)?\$/"
                exit 1
            fi
        else
            echo "❌ OpenActivity frontend 构建失败 — 发布前必须修复（openactivity-runtime::gateway-parity-build）"
            echo "    重试: ALIOTH_FE_OUT_DIR=$OA_FE_DIR ALIOTH_FE_NAMESPACE=$NS pnpm --filter openactivity-frontend build"
            exit 1
        fi
    else
        echo "⚠️  未找到 pnpm — 跳过 OpenActivity 前端构建（release 校验会 fail-closed）"
    fi
else
    echo "⏭  OpenActivity 未启用（无 Pre-Proc/$NS/Open/Apps/*/app.json）— 跳过"
fi

# ── ns 模块前端（构建期必需；实现见 build_ns_module_frontends）──────────────
# dev 链跳过：Gateway FE 经 `virtual:auto-routes` 直接 import 模块 **src**
# （`Framework/frontend/config/vite/app-assembly.ts` 的模块路径判据即 `.../Modules/<m>/frontend/src/`），
# 部署面 dist 在 dev 下无消费方。
if [ "$DEV_FAST" = true ]; then
    echo "⏭  --dev：跳过 ns 模块前端 dist 构建（dev FE 直接 import 模块 src）"
else
    build_ns_module_frontends || exit 1
fi

# ── Gateway 前端最终打包（部署面唯一入口）────────────────────────────────────
# 模块 dist 已更新后必须重打 Gateway FE；`.alioth-frontend-build.json` 的 modulesDigest
# 由 gateway/build.sh --frontend 写入，release 校验缺它即拒发。此前两步分离 ⇒
# `build-ns.sh WZ release` 成功后 release 仍报「frontend/ 缺 modulesDigest」，
# 必须人工补跑（2026-11-19 实测）。--service/--dev/--target-root 不触碰 live FE。
if [ "$DEV_FAST" = true ] || [ -n "$SERVICE" ] || [ -n "$TARGET_ROOT_OVERRIDE" ]; then
    echo "⏭  跳过 Gateway 前端打包（dev/service/隔离根）"
else
    echo "→ Building Gateway frontend（模块 dist 指纹随产物写入）..."
    bash "$PROJECT_ROOT/scripts/gateway/build.sh" --frontend --namespace "$NS"
fi

# ── OpenAPI 文档产物（供给链：构建期重生成；发布包随包交付）──────────────────────
# 生成逻辑单源 = scripts/lib/openapi-doc.ts（CLI 壳 scripts/openapi-generate.ts）。
# 产物落 Pre-Proc/{ns}/openapi.json = 真相源（提交归 ns 仓）；发布期由
# release-to-namespace.sh 显式复制进 Deploy/{ns}/openapi.json（Gateway DEPLOY_PATH 语义读该路径）。
# 新鲜度/缺失由门禁 check-openapi-doc-drift 拦截；构建期失败（幽灵路径 / 非法动作声明）即
# fail-loud（set -e），MUST NOT 静默把陈旧/缺失文档带进发布包。
echo "→ Generating OpenAPI doc (Pre-Proc/$NS/openapi.json)..."
bun "$PROJECT_ROOT/scripts/openapi-generate.ts" --ns "$NS"

# apps.json 聚合（APP_EXTENSION §4.5）：生产模式 App 发现数据源，随包生成
# 聚合器 = `scripts/gen-apps-json.ts`（Bun）——**不用 jq**：本机 jq 可能是 jaq，对多输入文件
# 逐个输出 ⇒ ≥2 个 app 时写出多个顶层文档，Gateway `parse_apps_json` 解析失败、App 发现为空
# （2026-09-23 实测 Alioth 2 app）
DEPLOY_ROOT="$DEPLOY_NS_DIR"
# Apps 镜像物化（派生面，MUST NOT 入库——change untrack-deploy-derived-surface）：
#   运行面消费 = Gateway 启动期 load_extensions（`{DEPLOY_PATH}/Apps/*/extensions`）+ App 发现 self-heal
#   （`apps.rs` 扫描 `{DEPLOY_PATH}/Apps/*/app.json`）。全新 checkout 未发布时由本段补齐；
#   语义单源 = scripts/lib/ns-apps-mirror.sh（与 release/publish 同源，MUST NOT 另写 rsync 口径）。
# shellcheck source=scripts/lib/ns-apps-mirror.sh
source "$PROJECT_ROOT/scripts/lib/ns-apps-mirror.sh"
ns_apps_mirror_all "$PROJECT_ROOT/Pre-Proc/$NS/Apps" "$DEPLOY_ROOT/Apps" "$PROJECT_ROOT"
if [ -d "$PROJECT_ROOT/Pre-Proc/$NS/Apps" ]; then
    if bun "$PROJECT_ROOT/scripts/gen-apps-json.ts" "$PROJECT_ROOT/Pre-Proc/$NS/Apps" "$DEPLOY_ROOT/apps.json"; then
        :
    else
        echo "⚠️  apps.json 生成失败"
    fi
fi

record_ns_revision

echo "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"
echo "  Done. Start with:"
echo "    cd Deploy/$NS && ./bin/$BINARY_NAME"
echo "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"
