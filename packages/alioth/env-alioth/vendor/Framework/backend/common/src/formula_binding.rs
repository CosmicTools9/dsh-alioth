//! 标准→公式绑定（`isahl."zc_id_standard_r_formula"`）的**类型分档唯一生效**口径。
//!
//! 语义（模型字段 `is_active` = 「生效」；change `fix-formula-binding-single-active`）：
//! - 绑定类型 = `ref_right` 指向的**公式叶表**（`zc_id_formula` 的物理继承子表：
//!   `zc_id_form-billing` / `zc_id_form-mapping` / `zc_id_form-term` / …）——由行 `tableoid` 判定，
//!   MUST NOT 用 `code` 前缀、`notice` 文案或调用方自报类型代替；
//! - 同一 `ref_left`（标准）下，**每种公式类型至多一条生效绑定**：写径 MUST 走本模块
//!   [`bind_formula_active_tx`]（判定类型 → 同类型其它生效行失效 → 本行生效）；读径 MUST 在
//!   自行查询时加 `deleted_at IS NULL AND is_active = TRUE`。
//!
//! 读径谓词不抽成共享 SQL 片段：各消费方查询形状不同（LATERAL / JOIN / 计数），共享片段会把
//! SQL 结构固化成跨 crate 契约；本模块只持有**写侧不变量**与**类型判定**这一条真源。

use sqlx::PgConnection;

use crate::error::AliothError;

/// `ref_right` 的公式叶类型（`tableoid` 对应物理表名，如 `zc_id_form-billing`）。
///
/// 行不存在或已软删 ⇒ `None`（类型未定；写径据此 fail-closed）。
pub async fn formula_leaf_type(
    conn: &mut PgConnection,
    formula_id: i64,
) -> Result<Option<String>, AliothError> {
    // 叶表归属唯一实现 = `crate::sql::leaf_relname!`（`pg_class.relname`；MUST NOT 用
    // `tableoid::regclass::text`——文本随会话 search_path 漂移）。
    sqlx::query_scalar(concat!(
        "SELECT ",
        crate::leaf_relname!(f),
        " AS kind FROM isahl.zc_id_formula f WHERE f.id = $1 AND f.deleted_at IS NULL"
    ))
    .bind(formula_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 绑定公式并置生效（调用方管理事务）——标准→公式桥的**唯一写件**。
///
/// 步骤：判定 `ref_right` 的类型 → 同 `ref_left` 同类型其它生效绑定置 `is_active = FALSE`
/// → 本绑定生效（既有 `(ref_left, ref_right)` 活行复用并置真，否则新建）。
/// 返回判定出的公式叶类型（可读日志/响应）。
///
/// `qk_period` 不参与唯一键：桥当前没有任何按期间并存的写径，模型也无该语义。
pub async fn bind_formula_active_tx(
    conn: &mut PgConnection,
    standard_id: i64,
    formula_id: i64,
    user_id: i64,
) -> Result<String, AliothError> {
    let kind =
        formula_leaf_type(conn, formula_id)
            .await?
            .ok_or_else(|| AliothError::Validation {
                field: "ref_right".to_string(),
                message: format!("不是存活的公式行（zc_id_formula）：{formula_id}"),
            })?;

    // 同标准并发绑定串行化：唯一性靠「读同类型 → 改其它行 → 写本行」的事务内读-改-写，
    // 无 DB 约束可表达（类型 = 行 `tableoid`，索引表达式不能跨表子查询）⇒ 用事务级
    // advisory lock 防两个并发绑定各自看不到对方而双双生效。
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("zc_id_standard_r_formula:{standard_id}"))
        .execute(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?;

    // 同类型其它生效绑定失效（类型判据 = 物理叶表 oid；`qk_period` 不参与）。
    sqlx::query(
        r#"UPDATE isahl."zc_id_standard_r_formula" rf
              SET is_active = FALSE, updated_at = NOW(), updated_by_id = $3
            WHERE rf.ref_left = $1
              AND rf.deleted_at IS NULL
              AND rf.is_active = TRUE
              AND rf.ref_right <> $2
              AND (SELECT f.tableoid FROM isahl.zc_id_formula f
                    WHERE f.id = rf.ref_right AND f.deleted_at IS NULL)
                = (SELECT f.tableoid FROM isahl.zc_id_formula f
                    WHERE f.id = $2 AND f.deleted_at IS NULL)"#,
    )
    .bind(standard_id)
    .bind(formula_id)
    .bind(user_id)
    .execute(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;

    // 幂等：`(ref_left, ref_right)` 已有活行（唯一索引面）⇒ 复用置生效，否则新建。
    let existing: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_standard_r_formula"
            WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL
            ORDER BY id DESC LIMIT 1"#,
    )
    .bind(standard_id)
    .bind(formula_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;
    match existing {
        Some(id) => {
            sqlx::query(
                r#"UPDATE isahl."zc_id_standard_r_formula"
                      SET is_active = TRUE, updated_at = NOW(), updated_by_id = $2
                    WHERE id = $1"#,
            )
            .bind(id)
            .bind(user_id)
            .execute(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        }
        None => {
            sqlx::query(
                r#"INSERT INTO isahl."zc_id_standard_r_formula"
                       (ref_left, ref_right, is_active, created_by_id)
                   VALUES ($1, $2, TRUE, $3)"#,
            )
            .bind(standard_id)
            .bind(formula_id)
            .bind(user_id)
            .execute(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        }
    }

    Ok(kind)
}
