/// SSO 独立进程入口
///
/// 实现了完整的独立部署。当嵌入 Gateway 时，Gateway 直接调用
/// `gateway_sso::configure_routes` 而非启动此进程。
use gateway_sso::Config;

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    std::panic::set_hook(Box::new(|info| {
        eprintln!("[SSO PANIC] {:?}", info);
        let backtrace = std::backtrace::Backtrace::force_capture();
        eprintln!("{:?}", backtrace);
    }));

    eprintln!("Starting AliothStudio SSO Service...");

    // PDP 属权查询上限（2026-10-22 SSO 池打满事故）：单条 SQL 默认 8s。
    // 进程级默认（仓库通用）——各 ns 启动器无需重复注入；显式 env 优先。
    if std::env::var_os("DATABASE_STATEMENT_TIMEOUT_MS").is_none() {
        std::env::set_var("DATABASE_STATEMENT_TIMEOUT_MS", "8000");
    }

    let config = Config::from_env().map_err(|e| std::io::Error::other(e.to_string()))?;

    let mut logger_builder = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or(&config.log_level),
    );
    logger_builder.format_timestamp_millis();
    logger_builder.init();
    log::info!("SSO config loaded: server_addr={}", config.server_addr);

    // 系统配置凭证解密密钥（与 Gateway `main.rs` 同契约）：邮箱口令等 DB 内 `enc:` 字段
    // 依赖它解密。缺省时解密不可用（非 `enc:` 的明文凭据不受影响）。
    match std::env::var("SYSTEM_CONFIG_ENC_KEY") {
        Ok(enc_key) => match system_config::crypto::init_encryption(&enc_key) {
            Ok(()) => log::info!("System-config encryption initialized"),
            Err(e) => log::warn!("Failed to initialize system-config encryption: {e}"),
        },
        Err(_) => log::warn!(
            "SYSTEM_CONFIG_ENC_KEY not set, system-config credentials will not be decrypted"
        ),
    }

    #[cfg(feature = "ns-wiring")]
    let wx_drivers = ns_wiring::wechat_miniapp_drivers();
    #[cfg(not(feature = "ns-wiring"))]
    let wx_drivers: Vec<Box<dyn common::WechatMiniappLogin>> = Vec::new();

    // 关闭预算与信号保护（add-gateway-signal-shutdown-budget）：SIGTERM/SIGINT 双听 +
    // 预算内 graceful drain（`ServerHandle::stop(true)`）+ 超时强杀；启动窗口内信号被
    // 记录、启动完成后自关闭，二次信号强杀。缺省预算经包面 GW_STOP_GRACE（10s）校准，
    // dev 链注入 4000ms（< supervisor TERM 5s 宽限 ⇒ 停止在 KILL 升级前自完成）。
    let signal_guard = common::shutdown::SignalGuard::install()
        .map_err(|e| std::io::Error::other(format!("install signal guard: {e}")))?;
    let server = gateway_sso::build_server_with_drivers(config, wx_drivers).await?;
    if signal_guard.second_signal_in_startup() {
        log::error!("second shutdown signal during startup; forcing exit");
        std::process::exit(1);
    }
    let handle = server.handle();
    let budget_ms = common::shutdown::resolve_budget_ms();
    actix_web::rt::spawn(async move {
        let mut waiter = signal_guard.into_waiter();
        let sig = waiter.wait().await;
        log::info!("Received {sig}; graceful shutdown (budget {budget_ms}ms)");
        let _ = tokio::time::timeout(
            common::shutdown::drain_timeout(budget_ms),
            handle.stop(true),
        )
        .await;
        log::info!("SSO shutdown complete.");
        std::process::exit(0);
    });
    server.await
}
