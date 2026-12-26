//! 扩展注册表的**进程级句柄**（手写写径消费声明面的唯一取法）。
//!
//! 问题：`extensions/*.yaml` 的声明由 Gateway 启动期装入 `AppExtensionRegistry`（随装配流程下传），
//! 而 **ns 手写写径**（自有 handler / service，如运行端点）不持有该句柄 ⇒ 声明了状态机却无运行期
//! 影响。本模块把启动期注册表挂到进程级句柄上，供手写写径经
//! [`crate::ext_hooks::validate_status_transition`] 消费**同一份**声明（零第二份加载）。
//!
//! 语义：
//! - [`install`] 只接受**首次**安装（重复安装返回 `false`，不覆盖——避免运行期换装导致的判定漂移）；
//! - [`get`] 未安装 ⇒ `None`（测试 / 未装配形态：调用方按「未声明扩展」放行，与既有降级一致）。

use std::sync::{Arc, OnceLock};

use runtime_engine::AppExtensionRegistry;

static EXTENSION_REGISTRY: OnceLock<Arc<AppExtensionRegistry>> = OnceLock::new();

/// 安装进程级注册表（首个调用者生效；返回 `true` = 本次安装成功）。
pub fn install(registry: Arc<AppExtensionRegistry>) -> bool {
    EXTENSION_REGISTRY.set(registry).is_ok()
}

/// 取进程级注册表（未安装 ⇒ `None`）。
pub fn get() -> Option<Arc<AppExtensionRegistry>> {
    EXTENSION_REGISTRY.get().cloned()
}
