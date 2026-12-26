//! 运行状态机行为验收（Task 2）：注册表 MUST 来自**实际** `Apps/cta-foundry/extensions/statemachines.yaml`
//! （不是字符串比较），迁移经 `crud::ext_hooks::advance_operation_status` 执行，
//! 断言合法迁移写主状态桥、非法迁移被拒且桥零变化。
//!
//! 键口径 = `crud::handler::entity_keys`（`[ENTITY_NAME, 物理表名]`），即运行期对 `entity:` 的字面匹配。

mod support;

use std::sync::Arc;

use common::status::{
    current_status_opt, status_id_by_code, OPERATION_FAILED, OPERATION_RUNNING,
    OPERATION_STATUS_DICT, OPERATION_SUCCEEDED,
};
use runtime_engine::{AppExtensionRegistry, ExtensionLoader};
use serde_json::json;

use support::{insert_endpoint, insert_run, run_isolated};

const APP_CODE: &str = "cta-foundry";
/// `crud::handler::entity_keys::<DiscoveryRun>()` 的两形。
const DISCOVERY_KEYS: &[&str] = &["discovery_run", "zc_id_oper-observe_prj"];

/// 从实际 YAML 目录装出进程级注册表（首个安装者生效；同源重复安装无副作用）。
fn install_registry_from_real_yaml() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../../../Alioth/Apps/cta-foundry/extensions");
    assert!(dir.is_dir(), "实际扩展目录不存在：{}", dir.display());
    let profile =
        ExtensionLoader::load_from_dir(APP_CODE, &dir).expect("加载实际 statemachines.yaml");
    assert!(
        !profile.state_machines.is_empty(),
        "实际 YAML MUST 声明至少一个状态机"
    );
    let registry = Arc::new(AppExtensionRegistry::new());
    registry.register(profile);
    let _ = crud::ext_registry::install(registry);
}

#[tokio::test]
async fn real_yaml_machine_allows_start_and_rejects_undeclared_transition() {
    run_isolated(|pool, base| async move {
        install_registry_from_real_yaml();
        let registry = crud::ext_registry::get().expect("进程级注册表 MUST 已安装");

        // 键可解析性（正向证据）：单数 ENTITY_NAME 命中、双 s 形不命中。
        assert!(
            registry
                .get_state_machine(APP_CODE, "discovery_run")
                .is_some(),
            "实际 YAML MUST 声明 discovery_run（entity_keys 首键）"
        );
        assert!(
            registry
                .get_state_machine(APP_CODE, "discovery_runs")
                .is_none(),
            "复数键 MUST NOT 命中（说明断言确实经 YAML，而非空注册表放行）"
        );

        // 字典就绪（写径 best-effort：缺行会静默跳过 ⇒ 本用例必须显式失败而不是假绿）。
        for code in [OPERATION_SUCCEEDED, OPERATION_RUNNING, OPERATION_FAILED] {
            assert!(
                status_id_by_code(&pool, OPERATION_STATUS_DICT, code)
                    .await
                    .expect("读运营状态字典")
                    .is_some(),
                "运营状态字典缺 code={code}——状态机行为验收不得跳过"
            );
        }

        let endpoint = base + 71;
        let run = base + 72;
        insert_endpoint(&pool, endpoint, json!({"base_url": "http://127.0.0.1:9/"})).await;
        insert_run(&pool, run, endpoint).await;

        // 合法迁移：YAML `start: from [OP-SUCCEEDED, OP-FAILED] → OP-RUNNING`
        common::status::write_operation_status(&pool, 1, run, OPERATION_SUCCEEDED)
            .await
            .expect("预置当前态");
        let advanced = crud::ext_hooks::advance_operation_status(
            &pool,
            1,
            run,
            DISCOVERY_KEYS,
            APP_CODE,
            OPERATION_RUNNING,
            "start",
        )
        .await
        .expect("声明过的迁移 MUST 通过");
        assert!(
            advanced,
            "合法迁移 MUST 真实写主状态桥（false = 字典/写径被跳过）"
        );
        assert_eq!(
            current_status_opt(&pool, run, OPERATION_STATUS_DICT)
                .await
                .expect("读主状态桥"),
            Some(OPERATION_RUNNING.to_string()),
            "主状态桥 MUST 落到 OP-RUNNING"
        );

        // 非法迁移：YAML 未声明 `OP-SUCCEEDED → OP-FAILED` 的任何迁移
        // （引擎先按 event+from+to 匹配，未命中再按 from→to 回落；两者皆无 ⇒ 拒绝）。
        common::status::write_operation_status(&pool, 1, run, OPERATION_SUCCEEDED)
            .await
            .expect("预置非法迁移起点");
        let rejected = crud::ext_hooks::advance_operation_status(
            &pool,
            1,
            run,
            DISCOVERY_KEYS,
            APP_CODE,
            OPERATION_FAILED,
            "fail",
        )
        .await;
        assert!(
            rejected.is_err(),
            "未声明的 (OP-SUCCEEDED → OP-FAILED) MUST 被拒（实得 {rejected:?}）"
        );
        assert_eq!(
            current_status_opt(&pool, run, OPERATION_STATUS_DICT)
                .await
                .expect("读主状态桥"),
            Some(OPERATION_SUCCEEDED.to_string()),
            "被拒迁移 MUST NOT 改写主状态桥"
        );
    })
    .await;
}
