//! 状态桥读写 —— `zc_id_lifecycle_r_primary-status` / `zc_id_lifecycle_r_status` 唯一载体
//!
//! 规约不变量（ALIOTH_ONTOLOGY_SPEC §1.2）：状态不存源表、不入 comments；
//! ref_left=实体行、ref_right=`stus-*` 字典行。
//! 提取自 contract service `transition.rs`（REUSE_FIRST：procure/contract 共用，
//! 禁止各 service 手搓重复实现）。

use sqlx::{Executor, PgConnection, Postgres, Transaction};

use crate::sql_dispatch::{SqlRegistry, StaticSql};
use crate::AliothError;

/// 状态字典表 → 静态 SQL：每条 SQL 在**编译期**由 `concat!` 固化（表名是字面量，
/// 运行期无拼串、无 `AssertSqlSafe`）。SQL 正文单一来源（宏内一处），
/// 族成员新增 = 在调用处加一行表名，未知表 fail-visible（不回落、不静默）。
///
/// 注册表载体 = [`SqlRegistry`]（设施单源：`common::sql_dispatch`）。
macro_rules! status_dict_sqls {
    ($($table:literal),+ $(,)?) => {
        &[$((
            $table,
            StaticSql::new(concat!(
                "SELECT st.code FROM \"isahl\".\"zc_id_lifecycle_r_primary-status\" ps \
                 JOIN \"isahl\".\"", $table, "\" st ON st.id = ps.ref_right AND st.deleted_at IS NULL \
                 WHERE ps.ref_left = $1 AND ps.deleted_at IS NULL \
                 ORDER BY ps.id DESC LIMIT 1"
            )),
        )),+]
    };
}

const STATUS_DICT_SQL: SqlRegistry<StaticSql> = SqlRegistry {
    label: "未知状态字典表",
    entries: status_dict_sqls![
        "zc_id_stus-agreement",
        "zc_id_stus-contract",
        "zc_id_stus-operation",
        "zc_id_stus-prod-made",
        "zc_id_stus-prod-purchase",
        "zc_id_stus-prod-request",
        "zc_id_stus-prod-sales",
        "zc_id_stus-smt-voucher",
        "zc_id_stus-template",
        "zc_id_stus-trade",
    ],
};

/// 状态字典表 → 「按 code 取字典行 id」静态 SQL（与 [`STATUS_DICT_SQL`] 同族同口径：
/// 表名是编译期字面量，未知表 fail-visible）。写入方拿 code 时用本表解析 `ref_right`。
macro_rules! status_id_sqls {
    ($($table:literal),+ $(,)?) => {
        &[$((
            $table,
            StaticSql::new(concat!(
                "SELECT id FROM \"isahl\".\"", $table, "\" \
                 WHERE code = $1 AND deleted_at IS NULL \
                 ORDER BY id DESC LIMIT 1"
            )),
        )),+]
    };
}

const STATUS_ID_SQL: SqlRegistry<StaticSql> = SqlRegistry {
    label: "未知状态字典表",
    entries: status_id_sqls![
        "zc_id_stus-agreement",
        "zc_id_stus-contract",
        "zc_id_stus-operation",
        "zc_id_stus-prod-made",
        "zc_id_stus-prod-purchase",
        "zc_id_stus-prod-request",
        "zc_id_stus-prod-sales",
        "zc_id_stus-smt-voucher",
        "zc_id_stus-template",
        "zc_id_stus-trade",
    ],
};

fn status_dict_sql(dict_table: &str) -> Result<&'static str, AliothError> {
    STATUS_DICT_SQL
        .get(dict_table)
        .map(|sql| sql.as_str())
        .map_err(AliothError::from)
}

/// 读实体当前状态 code（无桥接行 → None；字典 code 原样返回，不剥前缀）。
///
/// executor 泛型：`&PgPool` 或 `&mut PgConnection` / 事务内连接均可。
pub async fn current_status_opt<'e, E>(
    executor: E,
    entity_id: i64,
    dict_table: &str,
) -> Result<Option<String>, AliothError>
where
    E: Executor<'e, Database = Postgres>,
{
    let sql = status_dict_sql(dict_table)?;
    let code: Option<String> = sqlx::query_scalar(sql)
        .bind(entity_id)
        .fetch_optional(executor)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(code)
}

/// 按 code 解析状态字典行 id（字典表未注册 ⇒ `Err`，fail-visible；code 不存在/软删 ⇒ `None`）。
///
/// 用途：写径只知道语义 code（如 `OP-RUNNING`）却需要 `ref_right` 字典 id 时——
/// MUST 经本函数解析，MUST NOT 手拼字典表 SQL（同 [`current_status_opt`] 的静态注册表口径）。
pub async fn status_id_by_code<'e, E>(
    executor: E,
    dict_table: &str,
    code: &str,
) -> Result<Option<i64>, AliothError>
where
    E: Executor<'e, Database = Postgres>,
{
    let sql = STATUS_ID_SQL
        .get(dict_table)
        .map(|s| s.as_str())
        .map_err(AliothError::from)?;
    let id: Option<i64> = sqlx::query_scalar(sql)
        .bind(code)
        .fetch_optional(executor)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(id)
}

/// 运营任务状态字典（模型侧 `zc_id_stus-operation`；行由 Meta 模型中心人工供给）。
///
/// 语义（`ALIOTH_ONTOLOGY_SPEC` §4.2）：任务运行阶段的状态挂在**主状态桥**
/// `zc_id_lifecycle_r_primary-status` 上——状态不入源表、不入 comments。
pub const OPERATION_STATUS_DICT: &str = "zc_id_stus-operation";

/// 运行阶段状态码（与字典行一一对应；`flag` 供阶段谓词消费：doing/end/end）。
pub const OPERATION_RUNNING: &str = "OP-RUNNING";
pub const OPERATION_SUCCEEDED: &str = "OP-SUCCEEDED";
pub const OPERATION_FAILED: &str = "OP-FAILED";

/// 运营任务状态写径（**best-effort，fail-closed 语义**）：字典/行未就绪、判定失败 ⇒ 告警 + `Ok(false)`
/// 跳过，MUST NOT 让业务写径失败（任务结果本身另有落点，状态是派生语义）。
///
/// - 解析：`status_id_by_code`（注册表单源）→ 无 id ⇒ 跳过；
/// - 幂等：当前状态已等于目标 code ⇒ 跳过（免无谓 UPDATE）；
/// - 写入：`upsert_status_tx`（桥唯一写径，`check-status-write-runtime` 门禁口径）。
pub async fn write_operation_status(
    pool: &sqlx::PgPool,
    user_id: i64,
    entity_id: i64,
    code: &str,
) -> Result<bool, AliothError> {
    let status_id = match status_id_by_code(pool, OPERATION_STATUS_DICT, code).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            log::warn!(
                "运营状态字典缺 code={code}（{OPERATION_STATUS_DICT} 行未供给）；跳过状态写径"
            );
            return Ok(false);
        }
        Err(e) => {
            log::warn!("运营状态字典不可用（{OPERATION_STATUS_DICT}）：{e}；跳过状态写径");
            return Ok(false);
        }
    };
    let current = current_status_opt(pool, entity_id, OPERATION_STATUS_DICT)
        .await
        .unwrap_or(None);
    if current.as_deref() == Some(code) {
        return Ok(false);
    }
    let mut tx = pool.begin().await.map_err(AliothError::from_sqlx)?;
    upsert_status_tx(&mut tx, entity_id, status_id, user_id).await?;
    tx.commit().await.map_err(AliothError::from_sqlx)?;
    Ok(true)
}

/// 事务内 upsert 主状态桥（isahl 冻结无 DB 唯一约束——原位更新活行，无行则插入；
/// 同 accounts-receivable 写路径范式）
/// 事务内 upsert 续约状态桥（`zc_id_lifecycle_r_status`，code='renewal_status'；
/// 双状态分离（contract-dual-status spec）：续约流转只更新续约状态，不动主状态桥）
pub async fn upsert_renewal_status_tx(
    tx: &mut Transaction<'_, Postgres>,
    entity_id: i64,
    status_id: i64,
    user_id: i64,
) -> Result<(), AliothError> {
    let updated = sqlx::query(
        "UPDATE \"isahl\".\"zc_id_lifecycle_r_status\" SET \
           ref_right = $2, updated_at = NOW(), updated_by_id = $3, \
           deleted_at = NULL, deleted_by_id = NULL \
         WHERE ref_left = $1 AND code = 'renewal_status' AND deleted_at IS NULL",
    )
    .bind(entity_id)
    .bind(status_id)
    .bind(user_id)
    .execute(&mut **tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    if updated.rows_affected() == 0 {
        sqlx::query(
            "INSERT INTO \"isahl\".\"zc_id_lifecycle_r_primary-status\" \
             (ref_left, ref_right, code, notice, created_by_id) VALUES ($1, $2, 'renewal_status', '续约状态流转', $3)",
        )
        .bind(entity_id)
        .bind(status_id)
        .bind(user_id)
        .execute(&mut **tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    }
    Ok(())
}

/// 状态字典行的**阶段归类**（`isahl.status_flag`）
///
/// DDL 约束：该列为 `isahl.status_flag` 枚举、**NOT NULL 且无默认值**（`ENVIRONMENT_SPEC.md §11.4`），
/// 故字典行 INSERT MUST 显式给值。语义 = 「该状态处于本体生命周期的哪个阶段」
/// （`ALIOTH_ONTOLOGY_SPEC.md §4.2`）：
///
/// - `start` 起始态：草稿 / 待受理 / 未激活类
/// - `end` 终态：完成 / 驳回 / 终止类
/// - `doing` 中间态：其余（"已提交 / 审核中 / 已发布 / 已签收"等仍在流转者归此）
///
/// 匹配口径 = **code 词尾段**（`ST-DRAFT` / `cert-state-draft` / `ps-planned` 均命中 `draft`）。
/// 适用面：运行期由调用方提供 code、且拿不到字典行语义上下文（notice / 所属表）的写入路径；
/// 种子与领域字典的逐行取值仍以各自显式声明为准（`Framework/seed/*` 写 `flag` 字面量）。
pub fn flag_for_status_code(code: &str) -> &'static str {
    const END: &[&str] = &[
        "approved",
        "rejected",
        "refused",
        "passed",
        "completed",
        "complete",
        "done",
        "closed",
        "canceled",
        "cancelled",
        "settled",
        "voided",
        "void",
        "expired",
        "invalidated",
        "revoked",
        "withdrawn",
        "retired",
        "scrapped",
        "abolished",
        "obsolete",
        "archived",
        "terminated",
        "disabled",
        "deprecated",
        "failed",
        "ended",
        "finished",
        "compliant",
        // 终态语义补充（与 Framework/seed 的显式取值对齐：放行/修复/删除/处理/实施/适用/执行/逾期）
        "released",
        "fixed",
        "deleted",
        "handled",
        "implemented",
        "applicable",
        "executed",
        "overdue",
        "resolved",
        "resigned",
    ];
    const START: &[&str] = &[
        "draft", "new", "pending", "open", "created", "init", "unread", "inactive", "planned",
        "applied", "todo",
    ];
    let trimmed = code.trim();
    let full = trimmed.to_ascii_lowercase();
    let tail = trimmed
        .rsplit(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if END.contains(&full.as_str()) || END.contains(&tail.as_str()) {
        return "end";
    }
    if START.contains(&full.as_str()) || START.contains(&tail.as_str()) {
        return "start";
    }
    "doing"
}

pub async fn upsert_status_tx(
    tx: &mut PgConnection,
    entity_id: i64,
    status_id: i64,
    user_id: i64,
) -> Result<(), AliothError> {
    // 模型约束：`zc_id_lifecycle_r_primary-status` 上 `UNIQUE (ref_left)` 覆盖**含软删行**，
    // 故按 (ref_left) 原地复活/更新，而不是「看不到未删行就 INSERT」（否则撞唯一键）。
    let updated = sqlx::query(
        "UPDATE \"isahl\".\"zc_id_lifecycle_r_primary-status\" SET \
           ref_right = $2, updated_at = NOW(), updated_by_id = $3, \
           deleted_at = NULL, deleted_by_id = NULL \
         WHERE ref_left = $1",
    )
    .bind(entity_id)
    .bind(status_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    if updated.rows_affected() == 0 {
        sqlx::query(
            "INSERT INTO \"isahl\".\"zc_id_lifecycle_r_primary-status\" \
             (ref_left, ref_right, notice, created_by_id) VALUES ($1, $2, '状态流转', $3) \
             ON CONFLICT (ref_left) DO UPDATE SET ref_right = EXCLUDED.ref_right, \
               updated_at = NOW(), deleted_at = NULL, deleted_by_id = NULL",
        )
        .bind(entity_id)
        .bind(status_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    }
    Ok(())
}

/// 状态写径（带**业务生效时间**）：语义与 `upsert_status_tx` 完全一致（按 `ref_left` 原地复活/更新，
/// 规避 `UNIQUE (ref_left)` 含软删行），额外把 `status_date` 落为调用方给定的业务时间。
///
/// 为何独立变体：`status_date` 是可选业务列——绝大多数调用不需它（`upsert_status_tx` 保持不写该列，
/// 避免给存量调用引入列变更）；写它的调用 MUST 经本变体，MUST NOT 手写 SQL（`check-status-write-runtime`）。
pub async fn upsert_status_with_date_tx(
    tx: &mut PgConnection,
    entity_id: i64,
    status_id: i64,
    user_id: i64,
    status_date: chrono::DateTime<chrono::Utc>,
) -> Result<(), AliothError> {
    let updated = sqlx::query(
        "UPDATE \"isahl\".\"zc_id_lifecycle_r_primary-status\" SET \
           ref_right = $2, status_date = $4, updated_at = NOW(), updated_by_id = $3, \
           deleted_at = NULL, deleted_by_id = NULL \
         WHERE ref_left = $1",
    )
    .bind(entity_id)
    .bind(status_id)
    .bind(user_id)
    .bind(status_date)
    .execute(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    if updated.rows_affected() == 0 {
        sqlx::query(
            "INSERT INTO \"isahl\".\"zc_id_lifecycle_r_primary-status\" \
             (ref_left, ref_right, notice, status_date, created_by_id) \
             VALUES ($1, $2, '状态流转', $4, $3) \
             ON CONFLICT (ref_left) DO UPDATE SET ref_right = EXCLUDED.ref_right, \
               status_date = EXCLUDED.status_date, updated_at = NOW(), \
               deleted_at = NULL, deleted_by_id = NULL",
        )
        .bind(entity_id)
        .bind(status_id)
        .bind(user_id)
        .bind(status_date)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{flag_for_status_code, status_dict_sql, STATUS_DICT_SQL, STATUS_ID_SQL};

    /// 两张注册表成员集合 MUST 相等（缺一即「读得到、写不了」的半个面）。
    #[test]
    fn status_registries_share_member_set() {
        let mut dict: Vec<&str> = STATUS_DICT_SQL.keys().collect();
        let mut ids: Vec<&str> = STATUS_ID_SQL.keys().collect();
        dict.sort_unstable();
        ids.sort_unstable();
        assert_eq!(dict, ids, "STATUS_DICT_SQL 与 STATUS_ID_SQL 成员 MUST 一致");
        assert!(
            dict.contains(&"zc_id_stus-operation"),
            "运营任务状态字典 MUST 已登记（首个消费者 = exchange-ingest 运行阶段）"
        );
    }

    /// 未登记的字典表 ⇒ fail-visible（不回落、不静默）。
    #[test]
    fn unknown_dict_table_fails_visible() {
        assert!(status_dict_sql("zc_id_stus-__not_registered__").is_err());
        assert!(
            STATUS_ID_SQL.get("zc_id_stus-__not_registered__").is_err(),
            "未登记表 MUST 在 id 注册表同样 fail-visible"
        );
    }

    #[test]
    fn flag_for_status_code_阶段归类() {
        // 起始态
        for c in [
            "draft",
            "ST-DRAFT",
            "cert-state-draft",
            "ps-planned",
            "pending",
            "unread",
            "IOT-INACTIVE",
        ] {
            assert_eq!(flag_for_status_code(c), "start", "期望 start: {c}");
        }
        // 终态
        for c in [
            "approved",
            "rejected",
            "completed",
            "CNT-DONE",
            "closed",
            "ST-SETTLED",
            "PTC-TERMINATED",
            "CERT-REVOKED",
            "sign-released",
            "invalidated",
            "CT-INVALIDATED",
        ] {
            assert_eq!(flag_for_status_code(c), "end", "期望 end: {c}");
        }
        // 中间态（仍在流转：已提交 / 审核中 / 已发布 / 已签收 / 已读）
        for c in [
            "read",
            "published",
            "cb-effective",
            "ag-submitted",
            "cert-state-review",
            "ST-SIGNED",
            "ra-assessing",
            "",
        ] {
            assert_eq!(flag_for_status_code(c), "doing", "期望 doing: {c}");
        }
    }
}
