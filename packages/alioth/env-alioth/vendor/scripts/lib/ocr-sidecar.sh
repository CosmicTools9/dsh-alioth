#!/usr/bin/env bash
# OCR sidecar 联动（2026-10-18 证件 OCR；2026-10-22 随 dev/部署启动）。
# 口径：未安装 ⇒ 跳过（OCR_AUTO_INSTALL=1 时自动安装）；启动失败 ⇒ 仅告警
# （证件 OCR 降级为手工填写，不阻断 dev/部署）。
ocr_ensure_started() {
  local root="${PROJECT_ROOT:-$(pwd)}"
  local venv="${OCR_VENV:-${XDG_CACHE_HOME:-$HOME/.cache}/alioth-ocr/venv}"
  local port="${OCR_PORT:-8899}"
  local log="${TMPDIR:-/tmp}/alioth-ocr-sidecar.log"

  if [ ! -x "$venv/bin/python" ]; then
    # 默认自动安装（用户 2026-10-22）；OCR_AUTO_INSTALL=0 可关闭
    if [ "${OCR_AUTO_INSTALL:-1}" != "0" ] && [ -f "$root/scripts/ocr/install.sh" ]; then
      echo "  ⏳ OCR sidecar 未安装 ⇒ OCR_AUTO_INSTALL=1，正在安装依赖（首次需数分钟）…"
      if ! bash "$root/scripts/ocr/install.sh"; then
        echo "  ⚠ OCR sidecar 安装失败 —— 证件 OCR 降级为手工填写"
        return 0
      fi
    else
      echo "  ⏭ OCR sidecar 未安装（跳过；安装：bash ${root}/scripts/ocr/install.sh，或设 OCR_AUTO_INSTALL=1 自动安装）"
      return 0
    fi
  fi
  if curl -sf -m 2 "http://127.0.0.1:${port}/health" >/dev/null 2>&1; then
    echo "  ✓ OCR sidecar 已在 :${port}"
    return 0
  fi
  # 就绪判据 = 运行时依赖可导入（**存在 ≠ 可用**）：venv 存在但只装了 pip（install.sh 中途失败，
  # 典型因解释器过新无 wheel）时，旧实现会永远跳过安装、每次启动白等 60s 健康轮询再报「启动失败」，
  # 且报错文案把环境缺口说成启动故障（2026-10-25 实测：venv 建于 10-23 02:06，pip list 仅 pip，
  # 日志只剩 `No module named uvicorn` ×27）。此处即时跳过并点名修复命令。
  # 探针成本：uvicorn/fastapi 真 import（半成品 venv 判据），rapidocr_onnxruntime 只 find_spec
  # （真 import 会连带加载 onnxruntime，每次启动数秒 + 内存，dev 启动链不需要付这笔钱）。
  if ! "$venv/bin/python" -c 'import uvicorn, fastapi, importlib.util as u; assert u.find_spec("rapidocr_onnxruntime") and u.find_spec("onnxruntime")' >/dev/null 2>&1; then
    echo "  ⚠ OCR sidecar venv 不完整（${venv}/bin/python 缺 uvicorn/fastapi/rapidocr_onnxruntime）"
    echo "     ——跳过启动（证件 OCR 降级为手工填写）。诊断：bash ${root}/scripts/ocr/install.sh --check"
    echo "     修复：bash ${root}/scripts/ocr/install.sh（解释器须 3.9–3.11；不满足会 fail-loud 并给出处置）"
    return 0
  fi
  # 独立会话启动（start_new_session）：调用方退出/终端关闭/CI 超时杀进程组时 sidecar 存活。
  "$venv/bin/python" - "$venv/bin/python" "$port" "$log" "$root" <<'PY'
import subprocess
import sys

exe, port, log, root = sys.argv[1:5]
with open(log, "ab") as fh:
    subprocess.Popen(
        [exe, "-m", "uvicorn", "scripts.ocr.sidecar:app",
         "--host", "127.0.0.1", "--port", port, "--app-dir", root],
        cwd=root,
        stdin=subprocess.DEVNULL,
        stdout=fh,
        stderr=fh,
        start_new_session=True,
    )
PY
  # 启动即预加载模型（用户 2026-10-22）：首次加载需数秒，轮询健康最长 60s；
  # /health 200 = 模型已就绪（预加载在 app startup 内完成，不阻塞首个识别）。
  local n=0
  while [ "$n" -lt 120 ]; do
    if curl -sf -m 2 "http://127.0.0.1:${port}/health" >/dev/null 2>&1; then
      echo "  ✓ OCR sidecar 启动于 :${port}（模型已预加载）"
      return 0
    fi
    sleep 0.5
    n=$((n + 1))
  done
  echo "  ⚠ OCR sidecar 启动失败（${log}）——证件 OCR 将降级为手工填写"
  return 0
}
