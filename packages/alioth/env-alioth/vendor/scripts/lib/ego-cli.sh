#!/bin/bash
# ego-cli.sh — ego-browser CLI 代际适配（shell 侧薄壳）
#
# 用法：
#   source scripts/lib/ego-cli.sh
#   ego_cli_argv            # → 打印需追加的 argv（stdin 代际为空串；nodejs 代际为 "nodejs"）
#   ego_cli_style           # → nodejs | stdin
#
# 例：ego-browser $(ego_cli_argv) > out 2>&1 <<'EOF' … EOF      # 注意 stdin 代际下展开为空 ⇒ 合法
#
# 判据单源化（2026-10-11）：本文件此前自持与 TS 侧逐条一致的探针副本——现整体委托
# scripts/lib/ego-cli.ts（判据正本；VV_EGO_CLI_STYLE 覆写 / `--help` 含 nodejs 探针均由
# 其 egoCliStyle() 承载）。消费方（avic-caasec-pipeline.sh / check-ego-task-spaces.sh）
# 本就硬依赖 bun ⇒ 零新增依赖。

_ego_cli_lib_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
ego_cli_style() {
  bun "${_ego_cli_lib_dir}/ego-cli.ts" style
}
ego_cli_argv() {
  [ "$(ego_cli_style)" = "nodejs" ] && printf 'nodejs' || printf ''
}
