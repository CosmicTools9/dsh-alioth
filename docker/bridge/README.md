# docker/bridge — bridge binary 说明（镜像内已自动编译，无需手工放置二进制）

容器镜像构建时由 `Dockerfile` 的专用 `bridge-build` 多阶段**自动编译并强制打入**
`app_agent_verify_bridge`（安装于 `/opt/alioth-bridge/app_agent_verify_bridge`，经
`APPAGENT_VERIFY_BRIDGE_BIN` 指向；编译基底固定 Debian bookworm 以匹配运行镜像
`node:24.20-slim` 的 glibc 2.36）。`docker-check.sh` 与 CI 冒烟均强制校验该二进制存在且可执行，
**不再接受可选缺失的镜像**。

## 构建镜像（唯一推荐入口，自动带桥二进制）

```sh
# 自动暂存 dsh-alioth / deepseek-harness / AliothMeta 三棵源码树的干净受控文件，
# 清理 target / node_modules / 本地 .cargo 配置后执行 docker build（桥二进制在镜像内自动编译）。
node scripts/docker-build.mjs --tag dsh-alioth:local --meta-root ../AliothMeta
```

也可直接执行 `docker build`，只要所用构建上下文根目录下同时存在 `dsh-alioth/`、
`deepseek-harness/` 与 `AliothMeta/` 三个目录。

## 本目录的角色

本目录不再向镜像投递预编译二进制。如需为**非 Docker 的本机/外部 Linux 进程**单独生成一份
桥二进制（配合 `APPAGENT_VERIFY_BRIDGE_BIN` 指向），仍可使用独立工具脚本：

```sh
# macOS / Linux 宿主机产出独立 Linux 二进制（输出到 docker/bridge/app_agent_verify_bridge）
# 注意：该产物不用于 Dockerfile 构建，镜像构建始终走上面的多阶段自动编译。
node scripts/prepare-bridge-binary.ts

# 校验已有 Linux ELF 产物
node scripts/prepare-bridge-binary.ts --verify-artifact docker/bridge/app_agent_verify_bridge
```

独立脚本同样默认使用 `rust:<channel>-slim-bookworm`（`<channel>` 读自
`<AliothMeta>/rust-toolchain.toml`；`BRIDGE_RUST_IMAGE` 可覆盖但必须保持 bookworm 基底，
避免 trixie glibc 2.41 二进制在运行镜像 glibc 2.36 下报 `GLIBC_2.xx not found`）。
