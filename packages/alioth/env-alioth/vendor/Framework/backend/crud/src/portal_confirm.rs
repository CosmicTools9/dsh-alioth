//! 门户确认行（`zc_id_oper-confirm_bill`）写径单源。
//!
//! 三个闭集用例共享同一 INSERT 形态：目标行表 + 属权谓词 + `NOT EXISTS` 幂等守卫；
//! id 走列默认（`gen_next_zuid`），`_f_`/`_t_` 由坐标 function code 单源派生。
//! 表名/谓词全部编译期固化（无运行期插值）。

use common::AliothError;
use sqlx::PgConnection;

/// 门户确认用例（编译期闭集）。
#[derive(Clone, Copy, Debug)]
pub enum PortalConfirmCase {
    /// 承运结算：`zc_id_bill-check` ⋈ `bill-check_rr_trade_order` ⋈ `orde-land`
    SupplierSettlement,
    /// 客户账单：`zc_id_bill-check.fk_subject`
    CustomerBill,
    /// 渠道对账：`zc_id_oper-check_bill.ak_permit_user @> ARRAY[uid]`
    ChannelRecon,
}

const CONFIRM_INSERT_SQL: &str = r#"
INSERT INTO "isahl"."zc_id_oper-confirm_bill"
    (notice, created_by_id, ak_permit_user, ak_access_user, fk_previous, _f_, _t_,
     dk_scene, dk_factor, dk_function)
SELECT $2, $3, ARRAY[$3]::bigint[], ARRAY[$3]::bigint[], bc.id, $5, $6,
       (SELECT id FROM "isahl"."zc_id_scene" WHERE code = 'GC' AND deleted_at IS NULL LIMIT 1),
       (SELECT id FROM "isahl"."zc_id_factor" WHERE code = 'FJA' AND deleted_at IS NULL LIMIT 1),
       (SELECT id FROM "isahl"."zc_id_function" WHERE code = '↓_BE' AND deleted_at IS NULL LIMIT 1)
FROM {FROM} bc
WHERE bc.id = $1 AND bc.deleted_at IS NULL
  AND NOT EXISTS (
      SELECT 1 FROM "isahl"."zc_id_oper-confirm_bill" cb
      WHERE cb.fk_previous = bc.id AND cb.deleted_at IS NULL)
  AND {OWNED}
RETURNING id
"#;

const FROM_BILL_CHECK: &str = r#""isahl"."zc_id_bill-check""#;
const FROM_OPER_CHECK: &str = r#""isahl"."zc_id_oper-check_bill""#;
const OWNED_SUPPLIER: &str = r#"EXISTS (
    SELECT 1 FROM "isahl"."zc_id_bill-check_rr_trade_order" r
    JOIN "isahl"."zc_id_orde-land" w
      ON w.id = r.ref_right AND w.fk_object = $4 AND w.deleted_at IS NULL
    WHERE r.ref_left = bc.id AND r.deleted_at IS NULL)"#;
const OWNED_CUSTOMER: &str = "bc.fk_subject = $4";
const OWNED_CHANNEL: &str = "bc.ak_permit_user @> ARRAY[$4]::bigint[]";

fn sql_for(case: PortalConfirmCase) -> String {
    let (from, owned) = match case {
        PortalConfirmCase::SupplierSettlement => (FROM_BILL_CHECK, OWNED_SUPPLIER),
        PortalConfirmCase::CustomerBill => (FROM_BILL_CHECK, OWNED_CUSTOMER),
        PortalConfirmCase::ChannelRecon => (FROM_OPER_CHECK, OWNED_CHANNEL),
    };
    CONFIRM_INSERT_SQL
        .replace("{FROM}", from)
        .replace("{OWNED}", owned)
}

/// 落确认行（属权 + 幂等）；目标行不属当前主体或已确认 ⇒ `Ok(None)`。
pub async fn insert_portal_confirm_tx(
    conn: &mut PgConnection,
    case: PortalConfirmCase,
    uid: i64,
    subject: i64,
    target_id: i64,
    notice: &str,
) -> Result<Option<i64>, AliothError> {
    let (form, tier) = trigger_registry::lifecycle::derive_form_type("↓_BE").ok_or_else(|| {
        AliothError::BadRequest("确认行坐标 function 无法派生 _f_/_t_".to_string())
    })?;
    let sql = sql_for(case);
    let row: Option<(i64,)> = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(target_id)
        .bind(notice)
        .bind(uid)
        .bind(subject)
        .bind(form)
        .bind(tier)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| AliothError::Database(e.to_string()))?;
    Ok(row.map(|r| r.0))
}
