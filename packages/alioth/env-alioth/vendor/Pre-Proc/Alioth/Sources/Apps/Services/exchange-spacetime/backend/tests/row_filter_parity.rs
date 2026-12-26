//! `ROW_FILTER` ↔ 文本单源常量的逐字一致性（BACKEND_FRAMEWORK §7.3.4）。
//!
//! §7.3.4 要求 `AliothDbEntity::ROW_FILTER` **必须是静态字面量**（该片段恒以原文拼接进四读径 SQL，
//! 门禁 `check-entity-row-filter` 的 R2 判据禁变量/常量引用）⇒ 声明面无法引用
//! `CANONICAL_EXCHANGE_ROW_FILTER` 或 `SIMULATED_ROW_EXCLUSION`，副本不可避免。
//! 本测试兜住两处的逐字漂移：任一侧改文本而另一侧未跟随 ⇒ 红灯。
//!
//! Task 2.8（`add-command-center-c4kisr-closure`）：交换事件实体的行作用域 = canonical 谓词
//! **组合**模拟行隔离谓词（`AND`，非替换）——模拟行不因坐标避开 canonical 三元组而漏出。

use alioth_service_exchange_ingest::canonical_fact::{
    CANONICAL_EXCHANGE_ROW_FILTER, SIMULATED_ROW_EXCLUSION,
};
use alioth_service_exchange_spacetime::models::ExchangeEvent;
use crud::AliothDbEntity;

#[test]
fn row_filter_matches_canonical_single_source() {
    let expected = format!("{CANONICAL_EXCHANGE_ROW_FILTER} AND {SIMULATED_ROW_EXCLUSION}");
    assert_eq!(
        <ExchangeEvent as AliothDbEntity>::ROW_FILTER,
        expected,
        "ExchangeEvent::ROW_FILTER 与 canonical 单源常量 + 模拟行隔离谓词不一致（BACKEND_FRAMEWORK §7.3.4 静态字面量副本必须逐字同步）"
    );
}
