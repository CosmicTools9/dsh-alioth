//! 进程级执行注册表的「安装 → NS 追加」契约（NS 组合根启动钩子消费面）。
//!
//! 独立测试进程（独立 `OnceLock`），故安装/追加时序可确定性断言：
//! 1. 未安装 ⇒ 追加 Err（fail-closed）；
//! 2. 安装生产注册表（内置执行体）后追加本 ns 执行体 ⇒ 追加进同一实例；
//! 3. 同键重复追加 = 覆盖（worker 多次调用钩子幂等，内置执行体不丢失）。

use approval::operation_contract::{
    execution_registry, install_production_registry, register_operation_handler, OperationContract,
    OperationHandler, BUILTIN_AUDIT_HANDLER,
};
use std::sync::Arc;

struct MarkerHandler;

#[async_trait::async_trait]
impl OperationHandler for MarkerHandler {
    async fn execute(
        &self,
        _contract: &OperationContract,
        _input: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({ "marker": true }))
    }
}

#[test]
fn ns_handlers_append_into_installed_registry() {
    // 1. 宿主未安装 ⇒ NS 追加 fail-closed（不静默丢弃）。
    let uninstalled = register_operation_handler("ns.marker", Arc::new(MarkerHandler));
    assert!(
        uninstalled.is_err(),
        "未安装时追加 MUST Err: {uninstalled:?}"
    );
    assert!(execution_registry().is_none());

    // 2. 宿主安装生产注册表（内置执行体非空基线）。
    assert!(install_production_registry());
    let registry = execution_registry().expect("installed");
    assert!(registry.contains(BUILTIN_AUDIT_HANDLER));
    let baseline = registry.len();

    // 3. NS 追加：同一实例可见、内置执行体不丢。
    register_operation_handler("ns.marker", Arc::new(MarkerHandler)).expect("append");
    assert!(registry.contains("ns.marker"));
    assert_eq!(registry.len(), baseline + 1);

    // 4. 重复追加（worker 重入）= 覆盖，不堆叠。
    register_operation_handler("ns.marker", Arc::new(MarkerHandler)).expect("append again");
    assert_eq!(registry.len(), baseline + 1);

    // 5. 第二次安装被单次安装语义拒绝（追加不是第二次安装）。
    assert!(!install_production_registry());
    assert!(execution_registry()
        .expect("still installed")
        .contains("ns.marker"));
}
