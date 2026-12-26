//! 关闭预算与信号保护（add-gateway-signal-shutdown-budget）——Gateway 与 SSO 双消费的单源实现。
//!
//! 三点校准法（对照 nocobase v3 `node/server.ts` / `shutdown-budget.mjs`，按本仓双监督线校准）：
//! 1. **预算按监督器校准**：缺省 8000ms < 包面 `GW_STOP_GRACE`（默认 10s，
//!    `scripts/lib/gateway-lifecycle.sh`）；dev 层 supervisor TERM→5s→KILL ⇒ dev 链注入
//!    4000ms（`dev-gateway.sh`）。比监督者杀得更慢的预算永远不可达，还会跳过清理。
//! 2. **启动窗口保护**：HTTP server 绑定完成前（迁移/种子幂等重放段）的 SIGTERM/SIGINT 被
//!    记录而非致命——启动完成、锁与资源正常释放后自关闭；窗口内第二次信号强杀（防卡死启动
//!    不可中断）。
//! 3. **全程预算 + 强杀兜底**：drain 与预算 race，超时强制退出——绝不停在半关状态。
//!
//! env：`ALIOTH_SHUTDOWN_BUDGET_MS`（显式值优先；下限钳制 250ms）。

use std::time::Duration;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;

/// 关闭预算环境变量名（dev 链注入 4000；缺省 [`DEFAULT_BUDGET_MS`]）。
pub const SHUTDOWN_BUDGET_ENV: &str = "ALIOTH_SHUTDOWN_BUDGET_MS";
/// 缺省预算（ms）：经包面 `GW_STOP_GRACE`（10s）校准——30s 级缺省在本仓监督线下不可达。
pub const DEFAULT_BUDGET_MS: u64 = 8000;
/// 预算下限（ms）：防误配 0/极小值让优雅关闭退化为立即杀。
pub const MIN_BUDGET_MS: u64 = 250;
/// 强杀边际（ms）：预算内为最终清理预留的余量（对齐 nocobate margin 语义：drain 上限 =
/// 预算 − 边际）。
pub const FORCE_EXIT_MARGIN_MS: u64 = 1000;

/// 解析关闭预算（env 优先；缺省 [`DEFAULT_BUDGET_MS`]；下限钳制）。
pub fn resolve_budget_ms() -> u64 {
    let raw = std::env::var(SHUTDOWN_BUDGET_ENV).ok();
    let parsed = raw
        .as_deref()
        .map(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(None);
    match parsed {
        Some(v) if v >= MIN_BUDGET_MS => v,
        Some(_) => {
            eprintln!(
                "[shutdown] {SHUTDOWN_BUDGET_ENV} 低于下限 {MIN_BUDGET_MS}ms——钳制为 {MIN_BUDGET_MS}ms"
            );
            MIN_BUDGET_MS
        }
        None => DEFAULT_BUDGET_MS,
    }
}

/// HTTP drain 上限（= 预算 − 强杀边际；边际内完成退出动作）。
pub fn drain_timeout(budget_ms: u64) -> Duration {
    Duration::from_millis(
        budget_ms
            .saturating_sub(FORCE_EXIT_MARGIN_MS)
            .max(MIN_BUDGET_MS),
    )
}

/// 信号保护器：启动窗口记录 → 窗口结束转常驻等待。
///
/// 生命周期：
/// ```ignore
/// let guard = SignalGuard::install();          // main 入口：安装双听（TERM/INT）
/// // …迁移/种子/绑定…期间：
/// if guard.received().is_some() { /* 照常完成启动，随后走关闭 */ }
/// let waiter = guard.into_waiter();            // server handle 取得后：转常驻等待
/// let signal = waiter.wait().await;            // 阻塞至信号
/// ```
pub struct SignalGuard {
    /// 状态通道读取端（启动窗口轮询 / 转 waiter 后等待）。
    received: watch::Receiver<WatchState>,
    /// 发送端（keeper：随 guard 存活，waiter 接管后保证 changed() 不因发送端关闭而误返）。
    _keeper: watch::Sender<WatchState>,
}

#[derive(Clone, Default, PartialEq)]
struct WatchState {
    /// 启动窗口内首信号（SIGTERM/SIGINT 名）。
    startup: Option<&'static str>,
    /// 启动窗口内是否出现第二次信号。
    second_in_startup: bool,
    /// 启动窗口是否结束（`into_waiter` 调用后）。
    startup_done: bool,
}

impl SignalGuard {
    /// 安装 SIGTERM+SIGINT 监听（幂等于进程信号面；tokio runtime 内调用）。
    pub fn install() -> std::io::Result<Self> {
        let (tx, rx) = watch::channel(WatchState::default());
        let mut term = signal(SignalKind::terminate())?;
        let mut int = signal(SignalKind::interrupt())?;
        let tx_term = tx.clone();
        let tx_int = tx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = term.recv() => {
                        tx_term.send_modify(|s| {
                            if s.startup.is_some() && !s.startup_done {
                                s.second_in_startup = true;
                            } else if s.startup.is_none() {
                                s.startup = Some("SIGTERM");
                            }
                        });
                    }
                    _ = int.recv() => {
                        tx_int.send_modify(|s| {
                            if s.startup.is_some() && !s.startup_done {
                                s.second_in_startup = true;
                            } else if s.startup.is_none() {
                                s.startup = Some("SIGINT");
                            }
                        });
                    }
                }
            }
        });
        Ok(Self {
            received: rx,
            _keeper: tx,
        })
    }

    /// 启动窗口内是否已收到信号（`Some("SIGTERM")` 形态）。
    pub fn received(&self) -> Option<&'static str> {
        self.received.borrow().startup
    }

    /// 窗口内第二次信号 ⇒ 调用方 MUST 强制退出（`exit(1)`）。
    pub fn second_signal_in_startup(&self) -> bool {
        self.received.borrow().second_in_startup
    }

    /// 启动窗口结束：转常驻等待器（此后信号经 [`ShutdownWaiter::wait`] 返回）。
    pub fn into_waiter(self) -> ShutdownWaiter {
        let Self { received, _keeper } = self;
        // 窗口结束时若首信号已存在，waiter 的 wait() 须立即返回它（自关闭路径）
        ShutdownWaiter { state: received }
    }
}

/// 常驻关闭等待器（server handle 就位后持有）。
pub struct ShutdownWaiter {
    state: watch::Receiver<WatchState>,
}

impl ShutdownWaiter {
    /// 等待关闭信号：启动窗口内已记录的信号立即返回；否则阻塞至 SIGTERM/SIGINT。
    pub async fn wait(&mut self) -> &'static str {
        loop {
            {
                let current = self.state.borrow().clone();
                if let Some(sig) = current.startup {
                    return sig;
                }
            }
            if self.state.changed().await.is_err() {
                // 发送端存活于 guard（本结构持有 keeper），实际不可达；防御性返回
                return "SIGTERM";
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // env 操控 MUST 单用例串行（并行用例会互抢进程级 env）；此处覆盖缺省/下限钳制/显式值全矩阵。
    #[test]
    fn budget_default_floor_and_env() {
        std::env::remove_var(SHUTDOWN_BUDGET_ENV);
        assert_eq!(resolve_budget_ms(), DEFAULT_BUDGET_MS);
        assert_eq!(
            drain_timeout(DEFAULT_BUDGET_MS).as_millis() as u64,
            DEFAULT_BUDGET_MS - FORCE_EXIT_MARGIN_MS
        );
        std::env::set_var(SHUTDOWN_BUDGET_ENV, "100"); // 低于下限 ⇒ 钳制
        assert_eq!(resolve_budget_ms(), MIN_BUDGET_MS);
        std::env::set_var(SHUTDOWN_BUDGET_ENV, "2500");
        assert_eq!(resolve_budget_ms(), 2500);
        std::env::remove_var(SHUTDOWN_BUDGET_ENV);
    }
}
