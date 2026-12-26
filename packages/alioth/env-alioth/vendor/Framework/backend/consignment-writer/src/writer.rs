//! 委托写链事务（create_full）——迁移自 transport-dispatch
//! `repositories::FjdRepository::create_consignment_inner`（原 600+ 行表级全链，行为等价迁移）：
//!
//! Step 顺序：货描校验 → TrafficLine 校验 → scal-weight/amount → orde-land 主档（+rr_contract 幂等桥）
//! → segm-date 时间窗 → scal-price（成交单价）→ freight_road-sales（+request + prod-sales 桥）
//! → rr_stop×2（ST-DEPART/ARRIVE）→ prod-loading → storage 运力占用 → com-voucher 凭证（守卫）
//! → deta-trade_order（DTL + DTL-LDG）→ 货描标签桥。
//!
//! 主体语义参数化：`customer_id`/运营组织解析外置（WriteContext），事务内不再按 user 解析组织。

use crate::coords::{resolve_coords, WriterDk};
use crate::mirror::{insert_order_mirror_family_tx, OrderMirrorInput};
use crate::models::{
    CreateConsignmentInput, CreateConsignmentOutput, PartyAuthorization, PartyAuthorizationKind,
    WriteContext,
};
use common::AliothError as WriterError;
use common::AliothError;
use sqlx::PgConnection;

/// 委托主档叶表 SQL（族编译期固化；family 由入口白名单校验）
const ORDER_INSERT_ROAD: &str = r#"INSERT INTO "isahl"."zc_id_orde-land" (id, code, notice, fk_subject, fk_object, fk_contract, comments, created_by_id, "_f_", "_t_", dk_scene, dk_factor, dk_function, ak_permit_user, ak_access_user)
   VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, ARRAY[$13]::bigint[], ARRAY[$13]::bigint[])
   RETURNING id"#;
const ORDER_INSERT_RAIL: &str = r#"INSERT INTO "isahl"."zc_id_orde-railway" (id, code, notice, fk_subject, fk_object, fk_contract, comments, created_by_id, "_f_", "_t_", dk_scene, dk_factor, dk_function, ak_permit_user, ak_access_user)
   VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, ARRAY[$13]::bigint[], ARRAY[$13]::bigint[])
   RETURNING id"#;
const REQUEST_INSERT_ROAD: &str = r#"INSERT INTO "isahl"."zc_id_prod-freight_road-request"
   (id, code, notice, comments, "fk_subj-demand", "fk_subj-provider",
    fk_line, qk_w_lading,
    dk_scene, dk_factor, dk_function, qk_price, "_f_", "_t_", created_by_id,
    ak_permit_user, fk_previous)
   VALUES (isahl.gen_next_zuid(), $1, $2, $3::text,
           $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, ARRAY[$14]::bigint[], $15)
   RETURNING id"#;
const REQUEST_INSERT_RAIL: &str = r#"INSERT INTO "isahl"."zc_id_prod-freight_rail-request"
   (id, code, notice, comments, "fk_subj-demand", "fk_subj-provider",
    fk_line, qk_w_lading,
    dk_scene, dk_factor, dk_function, qk_price, "_f_", "_t_", created_by_id,
    ak_permit_user, fk_previous)
   VALUES (isahl.gen_next_zuid(), $1, $2, $3::text,
           $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, ARRAY[$14]::bigint[], $15)
   RETURNING id"#;
const POOL_PRODUCT_ROAD: &str = r#"SELECT r.ref_left FROM "isahl"."zc_id_prod-payload_rr_stor-container" r
   LEFT JOIN "isahl"."zc_id_prod-freight_road-sales" pp
     ON pp.id = r.ref_left AND pp.deleted_at IS NULL
   WHERE r.ref_right = $1 AND r.qk_p_capacity IS NOT NULL AND r.deleted_at IS NULL
   ORDER BY CASE WHEN pp.code LIKE 'CAP-SALE-%' THEN 0
                 WHEN pp.code LIKE 'CAP-TL-%' THEN 1
                 WHEN pp.code LIKE 'CAP-LINE-%' THEN 2 ELSE 3 END NULLS LAST
   LIMIT 1"#;
const POOL_PRODUCT_RAIL: &str = r#"SELECT r.ref_left FROM "isahl"."zc_id_prod-payload_rr_stor-container" r
   LEFT JOIN "isahl"."zc_id_prod-freight_rail-sales" pp
     ON pp.id = r.ref_left AND pp.deleted_at IS NULL
   WHERE r.ref_right = $1 AND r.qk_p_capacity IS NOT NULL AND r.deleted_at IS NULL
   ORDER BY CASE WHEN pp.code LIKE 'CAP-SALE-%' THEN 0
                 WHEN pp.code LIKE 'CAP-TL-%' THEN 1
                 WHEN pp.code LIKE 'CAP-LINE-%' THEN 2 ELSE 3 END NULLS LAST
   LIMIT 1"#;

fn order_insert_sql(family: &str) -> &'static str {
    if family == "rail" {
        ORDER_INSERT_RAIL
    } else {
        ORDER_INSERT_ROAD
    }
}
fn request_insert_sql(family: &str) -> &'static str {
    if family == "rail" {
        REQUEST_INSERT_RAIL
    } else {
        REQUEST_INSERT_ROAD
    }
}
fn pool_product_sql(family: &str) -> &'static str {
    if family == "rail" {
        POOL_PRODUCT_RAIL
    } else {
        POOL_PRODUCT_ROAD
    }
}

// ============================================
// 凭证族「物/货」列（交易对象）——运行期探测 SQL 模板
// ============================================
//
// 交易对象列＝凭证族的「物/货」列（货 = 卖方销售产品，模型声明目标 `zc_id_prod-sales`
// 销售子树）：新模型为 `fk_payload`，模型未同步的库仍是 `fk_production`。以下模板统一含
// `{title_col}` 占位符，运行期以 `trigger_registry::stock_materialization::voucher_title_column`
// 的探测值替换后执行——读/写/守卫 rec 键同列同源。替换值恒为该函数返回的两个编译期
// 字面量之一（非用户输入、非表名），故替换结果经 `sqlx::AssertSqlSafe` 执行
// （先例：trigger-registry `TITLE_VOUCHER_INSERT_SQL` 同模式）。

/// 容量池损坏凭证防御（父表级只读校验；`{title_col}` = 交易对象列）
const CORRUPT_VOUCHER_COUNT_SQL: &str = r#"SELECT COUNT(*) FROM "isahl"."zc_id_stat-sto-voucher" v
               LEFT JOIN "isahl"."zc_id_scale" si ON si.id = v.qk_income
               LEFT JOIN "isahl"."zc_id_scale" so ON so.id = v.qk_outgo
               WHERE v.{title_col} = $1 AND v.deleted_at IS NULL
                 AND ((v.qk_income IS NOT NULL AND si.id IS NULL)
                   OR (v.qk_outgo IS NOT NULL AND so.id IS NULL))"#;

/// 委托交易凭证 OUT（下单扣可售）INSERT 模板；`{title_col}` = 交易对象列
const COM_VOUCHER_OUT_INSERT_SQL: &str = r#"INSERT INTO "isahl"."zc_id_stat-com-voucher"
               (id, code, notice, comments, {title_col}, "fk_subj-storage", "fk_obj-storage",
                qk_outgo, "ck_sto-title", dk_scene, dk_factor, dk_function, _t_, created_by_id)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $5, $6,
                       (SELECT id FROM "isahl"."zc_id_cate-sto-title" WHERE code = 'STO-SHELF' LIMIT 1),
                       $7, $8, $9, $10, $11)
               ON CONFLICT (code) WHERE deleted_at IS NULL DO NOTHING
               RETURNING id"#;

/// 委托交易凭证 IN（履约入池）INSERT 模板；`{title_col}` = 交易对象列
const COM_VOUCHER_IN_INSERT_SQL: &str = r#"INSERT INTO "isahl"."zc_id_stat-com-voucher"
               (id, code, notice, comments, {title_col}, "fk_subj-storage", "fk_obj-storage",
                qk_income, "ck_sto-title", dk_scene, dk_factor, dk_function, _t_, created_by_id)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $5, $6,
                       (SELECT id FROM "isahl"."zc_id_cate-sto-title" WHERE code = 'STO-FULFILL' LIMIT 1),
                       $7, $8, $9, $10, $11)
               ON CONFLICT (code) WHERE deleted_at IS NULL DO NOTHING"#;

/// 下单绑合同前置校验（fix-wz-contract-order-product-chain G3）：
/// ① 合同存在且未删（父表 `zc_id_contract`，PG 继承覆盖叶表）；② 有当前状态桥时
/// `stus-contract.code` 须 ∈ {active, executing}（无桥 = legacy/手工数据放行——真实写径
/// `contract-writer::insert_contract_row_tx` 恒写 draft 桥）；③ 下单客户主体须在合同方桥
/// （`rr_party.ref_right`，与 provider-contracts 候选过滤同口径）。失败即 400。
///
/// 本函数 = after-sales-writer 的复用单源，语义 MUST NOT 变；委托创建的授权执行主体
/// 匹配（有效期/区域/批次收窄）走 `enforce_contract_party_authorization_tx`。
pub async fn ensure_order_contract_valid_tx(
    conn: &mut sqlx::PgConnection,
    contract_id: i64,
    customer_subject_id: i64,
) -> Result<(), WriterError> {
    ensure_order_contract_basics_tx(conn, contract_id).await?;
    let in_parties: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "isahl"."zc_id_contract_rr_party"
       WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL)"#,
    )
    .bind(contract_id)
    .bind(customer_subject_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(WriterError::from_sqlx)?;
    if !in_parties {
        return Err(WriterError::BadRequest(format!(
            "下单客户主体 {customer_subject_id} 非合同 {contract_id} 的合同方"
        )));
    }
    Ok(())
}

/// G3 ①②（存在 / 状态）——create_full 与 after-sales 共用；③ 合同方语义因路径而异：
/// after-sales 走 `ensure_order_contract_valid_tx` 的 rr_party 任意角色口径；
/// 委托创建走授权执行主体匹配（签约方直通 / PARTY-EXEC 授权 / 批次收窄）。
pub async fn ensure_order_contract_basics_tx(
    conn: &mut sqlx::PgConnection,
    contract_id: i64,
) -> Result<(), WriterError> {
    let exists: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "isahl"."zc_id_contract" WHERE id = $1 AND deleted_at IS NULL)"#,
    )
    .bind(contract_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(WriterError::from_sqlx)?;
    if !exists {
        return Err(WriterError::BadRequest(format!(
            "合同 {contract_id} 不存在或已删除"
        )));
    }
    if let Some(st) =
        common::status::current_status_opt(&mut *conn, contract_id, "zc_id_stus-contract").await?
    {
        if st != "active" && st != "executing" {
            return Err(WriterError::BadRequest(format!(
                "合同 {contract_id} 当前状态 {st} 不可绑单（须 active/executing）"
            )));
        }
    }
    Ok(())
}

// ── 授权执行主体匹配（add-wz-framework-party-matching）────────────────────
//
// 规则（用户裁定 2026-12-18：writer 内联 / 硬阻断+意见例外 / 合同侧区域标记）：
// - 签约方（委托绑定合同上角色非 PARTY-EXEC 的合同方行，含 NULL 角色 legacy 行）直通；
// - 授权名单取链上**最近**一份 PARTY-EXEC 名单：批次合同有自有名单 ⇒ 只有批次名单参与
//   （批次收窄——框架授权 S1 不延伸到只授权 S2 的批次）；批次无名单 ⇒ 回退框架名单；
// - 名单内：有效期（qk_period segm-date，空 = 开放）→ 区域（授权行 comments `region=R`，
//   空 = 全部区域；订单区域 = 链上最近合同的 comments `region=R` 标记）→ 区域专属优先；
// - 未授权 / 过期 / 区域不匹配 ⇒ 硬阻断（400）+ `zc_id_deta-opinion` 主体例外记录；
//   链上无任何 PARTY-EXEC 名单 ⇒ 保持 G3 legacy「非合同方」错误，不记例外。

/// comments 结构化标记解析（与 3.5/4.4 价格快照同通道：`key=value;...` 分号段）。
fn comments_marker(comments: Option<&str>, key: &str) -> Option<String> {
    comments.and_then(|c| {
        c.split(';')
            .find_map(|part| part.strip_prefix(key).map(str::to_string))
            .filter(|v| !v.is_empty())
    })
}

/// 客户方行查询结果：(rel_id, contract_id, 角色 code, 有效期起, 有效期止, comments)。
type PartyRow = (
    i64,
    i64,
    Option<String>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<String>,
);

/// 授权决策输入（有效期由 DB 外壳按当日预算好；区域标记已解析）。
#[derive(Debug, Clone)]
struct ExecRow {
    rel_id: i64,
    contract_id: i64,
    region: Option<String>,
    valid: bool,
}

#[derive(Debug, PartialEq)]
enum PartyMatchDecision {
    Signatory,
    /// 链上无 PARTY-EXEC 名单 → G3 legacy「非合同方」
    NoAuthorizationMode,
    Matched(PartyAuthorization),
    Rejected(&'static str),
}

fn decide_party_match(
    chain: &[(i64, Option<String>)],
    signatory_on_root: bool,
    list_contract: Option<i64>,
    customer_exec_rows: &[ExecRow],
) -> PartyMatchDecision {
    if signatory_on_root {
        return PartyMatchDecision::Signatory;
    }
    let Some(list_id) = list_contract else {
        return PartyMatchDecision::NoAuthorizationMode;
    };
    let rows: Vec<&ExecRow> = customer_exec_rows
        .iter()
        .filter(|r| r.contract_id == list_id)
        .collect();
    if rows.is_empty() {
        return PartyMatchDecision::Rejected("未授权");
    }
    let valid: Vec<&&ExecRow> = rows.iter().filter(|r| r.valid).collect();
    if valid.is_empty() {
        return PartyMatchDecision::Rejected("授权已过期或未生效");
    }
    let order_region = chain
        .iter()
        .find_map(|(_, comments)| comments_marker(comments.as_deref(), "region="));
    let applicable: Vec<&&&ExecRow> = valid
        .iter()
        .filter(|r| r.region.is_none() || r.region == order_region)
        .collect();
    if applicable.is_empty() {
        return PartyMatchDecision::Rejected("授权区域与合同区域不匹配");
    }
    // 区域专属优先于全区域；同优先级按授权行 id 确定性取首（不猜测主体——主体已显式）。
    let chosen = applicable
        .iter()
        .min_by_key(|r| (usize::from(r.region.is_none()), r.rel_id))
        .expect("applicable 非空");
    let kind = if list_id == chain[0].0 && chain.len() > 1 {
        PartyAuthorizationKind::Batch
    } else {
        PartyAuthorizationKind::Framework
    };
    PartyMatchDecision::Matched(PartyAuthorization {
        authorization_id: chosen.rel_id,
        source_contract_id: list_id,
        kind,
    })
}

/// 委托创建的授权执行主体匹配（create_full Step 0b 的唯一调用点；规则见上）。
/// 返回授权来源供快照回写；签约方直通 = None。
pub async fn enforce_contract_party_authorization_tx(
    conn: &mut PgConnection,
    ctx: &WriteContext,
    contract_id: i64,
) -> Result<Option<PartyAuthorization>, WriterError> {
    // 合同链：绑定合同（depth 0）+ 经 rr_agreement code='batch' 上溯框架（环防护 + 深度上限）
    let chain: Vec<(i64, Option<String>)> = sqlx::query_as(
        r#"WITH RECURSIVE up AS (
             SELECT c.id, 0 AS depth, c.comments, ARRAY[c.id] AS path, false AS is_cycle
             FROM "isahl"."zc_id_contract" c WHERE c.id = $1 AND c.deleted_at IS NULL
             UNION ALL
             SELECT p.id, up.depth + 1, p.comments, up.path || p.id, p.id = ANY(up.path)
             FROM "isahl"."zc_id_contract_rr_agreement" a
             JOIN "isahl"."zc_id_contract" p ON p.id = a.ref_left AND p.deleted_at IS NULL
             JOIN up ON a.ref_right = up.id
             WHERE a.deleted_at IS NULL AND a.code = 'batch'
               AND up.depth < 8 AND NOT up.is_cycle
           )
           SELECT id, comments FROM up WHERE NOT is_cycle ORDER BY depth"#,
    )
    .bind(contract_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(WriterError::from_sqlx)?;
    let chain_ids: Vec<i64> = chain.iter().map(|(id, _)| *id).collect();

    // 委托方在链上的全部合同方行（LEFT JOIN 角色字典——NULL 角色 = legacy 签约方行）
    let party_rows: Vec<PartyRow> = sqlx::query_as(
        r#"SELECT rp.id, rp.ref_left, cr.code, sd.date_st, sd.date_ed, rp.comments
           FROM "isahl"."zc_id_contract_rr_party" rp
           LEFT JOIN "isahl"."zc_id_cate-contact_role" cr ON cr.id = rp.ck_contract_role AND cr.deleted_at IS NULL
           LEFT JOIN "isahl"."zc_id_segm-date" sd ON sd.id = rp.qk_period AND sd.deleted_at IS NULL
           WHERE rp.ref_left = ANY($1) AND rp.ref_right = $2 AND rp.deleted_at IS NULL"#,
    )
    .bind(&chain_ids)
    .bind(ctx.customer_subject_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(WriterError::from_sqlx)?;

    // 链上各合同的 PARTY-EXEC 名单规模（判定授权模式 + 批次收窄的名单选择）
    let list_rows: Vec<(i64,)> = sqlx::query_as(
        r#"SELECT rp.ref_left
           FROM "isahl"."zc_id_contract_rr_party" rp
           JOIN "isahl"."zc_id_cate-contact_role" cr
             ON cr.id = rp.ck_contract_role AND cr.code = 'PARTY-EXEC' AND cr.deleted_at IS NULL
           WHERE rp.ref_left = ANY($1) AND rp.deleted_at IS NULL
           GROUP BY rp.ref_left"#,
    )
    .bind(&chain_ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(WriterError::from_sqlx)?;
    let list_contract = chain
        .iter()
        .map(|(id, _)| *id)
        .find(|id| list_rows.iter().any(|(c,)| c == id));

    let root_id = chain.first().map(|(id, _)| *id).unwrap_or(contract_id);
    let signatory_on_root = party_rows.iter().any(|(_, ref_left, role, ..)| {
        *ref_left == root_id && role.as_deref() != Some("PARTY-EXEC")
    });
    let today = chrono::Utc::now().date_naive();
    let exec_rows: Vec<ExecRow> = party_rows
        .iter()
        .filter(|(_, _, role, ..)| role.as_deref() == Some("PARTY-EXEC"))
        .map(|(rel_id, ref_left, _, st, ed, comments)| ExecRow {
            rel_id: *rel_id,
            contract_id: *ref_left,
            region: comments_marker(comments.as_deref(), "region="),
            valid: st.map(|d| d.date_naive() <= today).unwrap_or(true)
                && ed.map(|d| d.date_naive() >= today).unwrap_or(true),
        })
        .collect();

    match decide_party_match(&chain, signatory_on_root, list_contract, &exec_rows) {
        PartyMatchDecision::Signatory => Ok(None),
        PartyMatchDecision::NoAuthorizationMode => Err(WriterError::BadRequest(format!(
            "下单客户主体 {} 非合同 {contract_id} 的合同方",
            ctx.customer_subject_id
        ))),
        PartyMatchDecision::Matched(auth) => Ok(Some(auth)),
        PartyMatchDecision::Rejected(reason) => {
            // 硬阻断 + 主体例外记录（意见设施复用 transition.rs 同构写法；同事务回滚即撤销）
            let (dk_scene, dk_factor, dk_function) =
                ontology_binding::resolve_conn(conn, ("JC", "FTA", "↓_NC")).await?;
            let notice = format!(
                "主体例外：合同 {contract_id} / 主体 {} — {reason}",
                ctx.customer_subject_id
            );
            let opinion = serde_json::json!({
                "kind": "party-authorization",
                "contractId": contract_id.to_string(),
                "subjectId": ctx.customer_subject_id.to_string(),
                "reason": reason,
                "date": today.to_string(),
            })
            .to_string();
            sqlx::query(
                "INSERT INTO \"isahl\".\"zc_id_deta-opinion\" \
                 (notice, opinion, fk_list, fk_biller, created_at, created_by_id, \
                  dk_scene, dk_factor, dk_function) \
                 VALUES ($1, $2, $3, $4, NOW(), $4, $5, $6, $7)",
            )
            .bind(notice)
            .bind(opinion)
            .bind(contract_id)
            .bind(ctx.actor_user_id)
            .bind(dk_scene)
            .bind(dk_factor)
            .bind(dk_function)
            .execute(&mut *conn)
            .await
            .map_err(WriterError::from_sqlx)?;
            Err(WriterError::BadRequest(format!(
                "主体 {} 未通过合同 {contract_id} 授权执行主体匹配：{reason}",
                ctx.customer_subject_id
            )))
        }
    }
}

/// 同一客户主体串行化“风险/授信校验 + 委托创建”（跨平台/门户共用同一锁键）。
///
/// 必须在委托创建事务内调用：`pg_advisory_xact_lock` 随事务提交/回滚释放。
/// 锁内调用方负责重新读取授信/负面清单，避免并发请求在读与写之间互相穿透。
pub async fn lock_customer_create(
    conn: &mut PgConnection,
    customer_subject_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("consignment-create:{customer_subject_id}"))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// 创建正式委托（单事务内全链写入；调用方管理 commit/rollback）。
/// 行为与迁移前 dispatch `create_consignment_inner` 逐表一致（含坐标 "GC"/"FJA"/"↓_BE"、
/// voucher 守卫原语、NOT EXISTS/ON CONFLICT 幂等、comments 人类可读摘要、重量 ROUND 取整）。
pub async fn create_full(
    conn: &mut PgConnection,
    ctx: &WriteContext,
    req: &CreateConsignmentInput,
) -> Result<CreateConsignmentOutput, WriterError> {
    // 族（运输方式）：决定委托 / 产品 / 镜像订单叶表。边界已白名单校验；未知值按公路兜底。
    let family = req.family.as_str();

    // ── Step 0: 校验货描标签全部有效 ──
    if !req.goods_tag_ids.is_empty() {
        let valid_count: (i64,) = sqlx::query_as(
            r#"SELECT COUNT(*) FROM "isahl"."zc_id_tags-retail-description"
               WHERE id = ANY($1) AND deleted_at IS NULL"#,
        )
        .bind(&req.goods_tag_ids)
        .fetch_one(&mut *conn)
        .await?;
        if valid_count.0 as usize != req.goods_tag_ids.len() {
            return Err(WriterError::BadRequest("部分货描标签不存在或已删除".into()));
        }
        let distinct: (i64,) =
            sqlx::query_as(r#"SELECT COUNT(DISTINCT id) FROM unnest($1::bigint[]) AS id"#)
                .bind(&req.goods_tag_ids)
                .fetch_one(&mut *conn)
                .await?;
        if distinct.0 as usize != req.goods_tag_ids.len() {
            return Err(WriterError::BadRequest("货描标签含有重复ID".into()));
        }
    }

    // ── Step 0b: 合同前置校验（fix-wz-contract-order-product-chain G3 +
    // add-wz-framework-party-matching 授权执行主体匹配）──
    // 前端候选过滤（provider-contracts）不是服务端守卫：存在性/状态在此断言；
    // 合同方语义 = 签约方直通或 PARTY-EXEC 授权匹配（有效期/区域/批次收窄），
    // 未授权/过期/区域不匹配硬阻断并落主体例外记录。
    let mut party_authorization = None;
    if let Some(contract_id) = req.contract_id {
        ensure_order_contract_basics_tx(conn, contract_id).await?;
        party_authorization =
            enforce_contract_party_authorization_tx(conn, ctx, contract_id).await?;
    }

    // ── Step 0c: 承运商引用守卫 ──
    // 创建写路把 `carrier_id` 直落产品 `"fk_subj-provider"`，而该列**无外键约束**
    // （库内 `pg_constraint` 实测 0 条 FK）⇒ 非法引用静默入库后，读侧解析不到主体会按
    // COALESCE 链回落到另一主体（错误不可见）。此处与编辑写路 `apply_carrier_tx` 同语义拒绝。
    if let Some(carrier_id) = req.carrier_id {
        let carrier_ok: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM "isahl"."zc_id_subjects" WHERE id = $1 AND deleted_at IS NULL)"#,
        )
        .bind(carrier_id)
        .fetch_one(&mut *conn)
        .await?;
        if !carrier_ok {
            return Err(WriterError::BadRequest(format!(
                "承运商主体 {carrier_id} 不存在或已删除"
            )));
        }
    }

    // ── Step 1: 查 TrafficLine 校验线路存在 ──
    let _line_name: String = sqlx::query_scalar(
        r#"SELECT notice
           FROM "isahl"."zc_id_stor-traffic_line"
           WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(req.traffic_line_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(|_| WriterError::NotFound(format!("TrafficLine {} not found", req.traffic_line_id)))?;

    // ── Step 2: 创建标量 (weight + volume + amount) ──
    // 货量按入参原值落库：`zc_id_scal-weight.mark` = numeric(30,10)，小数货量是常态
    // （取整会篡改委托货量，并与同一标量 notice 的原文自相矛盾）；金额按分保留两位。
    let weight_scale_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_scal-weight" (id, code, notice, mark, created_by_id)
           VALUES (isahl.gen_next_uid(572), $1, $2, $3::numeric, $4)
           RETURNING id"#,
    )
    .bind(format!("WT-{}", chrono::Utc::now().timestamp()))
    .bind(format!("{}吨", req.weight_ton))
    .bind(req.weight_ton)
    .bind(ctx.actor_user_id)
    .fetch_one(&mut *conn)
    .await?;

    // 体积 m³ → 明细 `qk_v_qty` → `zc_id_scal-volume`（码前缀 `VOL-`，同编辑写路
    // `DETAIL_SCALAR_VOLUME` 口径）。入参 0 = 未填体积 → 不建标量（读侧 NULL → 前端占位）。
    // 原实现只把体积拼进 `comments` 摘要而不落结构载体 ⇒ 读侧（`logi-consignment`
    // consignment-detail 的 `SUM(qk_v_qty)`）恒 NULL（批注 0f6e74d2：委托填了体积却不显示）。
    let volume_scale_id: Option<i64> = if req.volume_cbm > 0.0 {
        Some(
            sqlx::query_scalar(
                r#"INSERT INTO "isahl"."zc_id_scal-volume" (id, code, notice, mark, created_by_id)
                   VALUES (isahl.gen_next_uid(571), $1, $2, $3::numeric, $4)
                   RETURNING id"#,
            )
            .bind(format!("VOL-{}", chrono::Utc::now().timestamp()))
            .bind(format!("{} m³", req.volume_cbm))
            .bind(req.volume_cbm)
            .bind(ctx.actor_user_id)
            .fetch_one(&mut *conn)
            .await?,
        )
    } else {
        None
    };

    // 金额口径（按合同，2026-10-26）：带合同费率（**含 0 价**，用户 2026-12-09）⇒ 金额 = 费率 × 吨数
    // （权威值）；未带费率（None）⇒ 沿用请求金额（并由下方单价段告警）。MUST NOT 用金额反推单价。
    let amount_value = match req.expected_price {
        Some(rate) if rate >= 0.0 && req.weight_ton > 0.0 => rate * req.weight_ton,
        _ => req.price_amount,
    };
    let amount_scale_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_scal-amount" (id, code, notice, mark, precision_, created_by_id)
           VALUES (isahl.gen_next_uid(551), $1, $2, ROUND($3::numeric, 2), 2, $4)
           RETURNING id"#,
    )
    .bind(format!("AMT-{}", chrono::Utc::now().timestamp()))
    .bind(format!("¥{:.2}", amount_value))
    .bind(amount_value)
    .bind(ctx.actor_user_id)
    .fetch_one(&mut *conn)
    .await?;

    // ── Step 3: 创建委托单 (orde-land) ──
    // 双层双方（D1）：fk_subject=委托方 A、fk_object=运营组织 B（ctx 注入）。
    // 单号：`code_override` 优先（拆分小委托 `{大委托code}-S{n}`，D6），否则既有 `CNS-{ts}` 硬生成；
    // 兜底码**同秒防撞**（2026-10-25 实证：套件同秒两单 PRD-CNS-{ts} 相撞 PRODUCT_CODE_TAKEN，
    // 生产同秒并发同类）——按 `-2`/`-3`… 顺延至双表产品码（PRD-{code}）不占用；
    // 探针 = contract_writer::is_product_code_taken_tx（与落库查重同口径）。显式 override
    // 撞码仍报错，不走顺延（调用方显式语义 MUST NOT 被静默改号）。
    let consign_code = match req.code_override.as_deref() {
        Some(c) if !c.trim().is_empty() => c.trim().to_string(),
        _ => {
            let base = format!(
                "CNS-{}",
                chrono::Utc::now()
                    .with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).expect("+08"))
                    .format("%Y%m%d-%H%M%S")
            );
            let mut candidate = base.clone();
            let mut n = 1;
            while contract_writer::is_product_code_taken_tx(&mut *conn, &format!("PRD-{candidate}"))
                .await?
            {
                n += 1;
                candidate = format!("{base}-{n}");
            }
            candidate
        }
    };
    // 起讫名称解析（notice；id 无效回退原串——fail-visible，与 rr_stop 桥语义一致）
    let origin_name: String = sqlx::query_scalar(
        r#"SELECT notice FROM "isahl"."zc_id_place" WHERE id = $1::bigint AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(req.origin.parse::<i64>().ok())
    .fetch_optional(&mut *conn)
    .await?
    .flatten()
    .unwrap_or_else(|| req.origin.clone());
    let dest_name: String = sqlx::query_scalar(
        r#"SELECT notice FROM "isahl"."zc_id_place" WHERE id = $1::bigint AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(req.dest.parse::<i64>().ok())
    .fetch_optional(&mut *conn)
    .await?
    .flatten()
    .unwrap_or_else(|| req.dest.clone());
    // 矩阵 #2（用户裁决 2026-09-11）：订单驱动 → 单据与产品形态均为 实现·实例；
    // 由单一派生源 derive_form_type 取值后参数绑定（禁字面量对）
    let (trade_form, trade_tier) = WriterDk::ConsignmentTrade.form_type();
    // notice = 货描纯文本（name 字段语义；2026-09-14 用户更正：运输内容列只应显示货描）。
    // 起讫/线路已有结构化家园（rr_stop 桥 / fk_line），不再重复拼进名称——旧格式
    // 「起点→讫点 货描」让门户运输内容列出现冗余前缀（讫点为空时更退化为「京唐港→ 煤」）。
    // 富摘要（起讫+货描+体积）仍落 comments，读侧 cargo 解析（extract_cargo_name）不受影响。
    let consign_notice = req.cargo_desc.clone();
    let consign_comments = if req.volume_cbm > 0.0 {
        format!(
            "{}→{} {}（体积 {} m³）",
            origin_name, dest_name, req.cargo_desc, req.volume_cbm
        )
    } else {
        format!("{}→{} {}", origin_name, dest_name, req.cargo_desc)
    };
    let consignment_id: i64 = {
        // 叶表坐标（§6.12）：订单行 dk 经静态绑定解析（禁硬编码 ZUID）
        let (order_dk_scene, order_dk_factor, order_dk_function) =
            resolve_coords(conn, WriterDk::OrderDocument).await?;
        let id = sqlx::query_scalar(order_insert_sql(family))
            .bind(&consign_code)
            .bind(&consign_notice)
            .bind(ctx.customer_subject_id)
            .bind(ctx.operator_org_id)
            .bind(req.contract_id)
            .bind(&consign_comments)
            .bind(ctx.actor_user_id)
            .bind(trade_form)
            .bind(trade_tier)
            .bind(order_dk_scene)
            .bind(order_dk_factor)
            .bind(order_dk_function)
            // 行级权属（D5）：当前操作者 uid 落 ak_permit_user/ak_access_user，读侧口径
            // `ak_permit_user @> ARRAY[uid]`（scenes.rs / AP list_outgo_waybills）。
            .bind(ctx.actor_user_id)
            .fetch_one(&mut *conn)
            .await?;
        // 合同 junction 落库（m2m 规范载体；NOT EXISTS 幂等）
        if let Some(ct_id) = req.contract_id {
            sqlx::query(
                r#"INSERT INTO "isahl"."zc_id_order_rr_contract"
                   (id, code, notice, ref_left, ref_right, created_by_id)
                   SELECT isahl.gen_next_uid(616), $1, $2, $3, $4, $5
                   WHERE NOT EXISTS (
                     SELECT 1 FROM "isahl"."zc_id_order_rr_contract"
                     WHERE ref_left = $3 AND ref_right = $4 AND deleted_at IS NULL)"#,
            )
            .bind(format!("ORC-{}", consign_code))
            .bind(format!("{} 销售合同挂接", consign_code))
            .bind(id)
            .bind(ct_id)
            .bind(ctx.actor_user_id)
            .execute(&mut *conn)
            .await?;
        }
        id
    };

    // ── 初始状态桥（2026-09-14 用户更正：初始状态应为「待受理」语义）──
    // 创建即落 ST-NEW（新委托 = 待受理族；status_mapper 中 ST-NEW/ST-ORDERED/ST-PREPARING
    // 与缺省均 → pending_review）。缺桥会让门户「我的委托」状态列 LEFT JOIN 得 NULL 显示「—」。
    // 范式同 transport-dispatch dispatch_core 受理链（INSERT..SELECT + NOT EXISTS，
    // UNIQUE(ref_left) 覆盖软删行）；字典缺行 fail-visible（同 procure.rs draft 状态处置）。
    let st_new_id: Option<i64> = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_lifecycle_r_primary-status" (ref_left, ref_right, id, code)
           SELECT $1, s.id, isahl.gen_next_uid(317), 'ST-NEW'
           FROM (SELECT id FROM "isahl"."zc_id_stus-trade" WHERE code = 'ST-NEW' AND deleted_at IS NULL ORDER BY id LIMIT 1) s
           WHERE NOT EXISTS (
             SELECT 1 FROM "isahl"."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1)
           RETURNING ref_right"#,
    )
    .bind(consignment_id)
    .fetch_optional(&mut *conn)
    .await?;
    if st_new_id.is_none() {
        return Err(WriterError::Internal(
            "委托状态字典缺 ST-NEW 行——zc_id_stus-trade 归模型级种子（Framework/seed/seed-standard-dicts.sql），请确认模型级种子已重放"
                .into(),
        ));
    }

    // ── 下单不派生合同（用户裁决 2026-09-14：「委托是委托，合同是合同，创建订单不用创合同」）──
    // 原「下单合同对」（诉求合同 `CT-{code}-REQ` + 销售合同 `CT-{code}` 及其一式两份镜像 +
    // `zc_id_order_rr_contract` 四行桥）整段移除；委托与合同的关联只走**用户下单时已选合同**
    // （`fk_contract` + `order_rr_contract` 幂等桥，见上方 `req.contract_id` 分支）。
    // 镜像委托行同样只关联主委托所关联合同的**镜像合同**（见下方镜像写入，经 MIR 桥解析）。

    // ── 一式两份镜像订单（矩阵 #2，用户裁决 2026-09-11）──
    // 同表同类别、甲/乙主体互换（fk_subject↔fk_object）、code=`{code}-R`；
    // 互链走**叶子**桥 `zc_id_lifecycle_rr_form`（非叶 `zc_id_lifecycle_rr_non_self` 82 子表不可直插）。
    // 镜像行 + 桥统一经 `mirror::insert_order_mirror_tx` 单源（与派车运单链同实现）；
    // 镜像行内已补 ak_permit_user/ak_access_user（同源真实操作者；读侧行级权属可见）；主行已有状态时镜像即时同位。
    // 镜像合同（用户裁决 2026-09-14「创合同时已经有镜像的，镜像委托关联上镜像合同」）：
    // 主委托 `fk_contract` 的镜像合同经 **MIR 桥**解析（`contract-writer::mirror::resolve_mirror_ids_tx`
    // 单源，禁第二份同语义 SQL）；主委托未关联合同 / 该合同无镜像行 → NULL（不造值）。
    let mirror_contract_id: Option<i64> = match req.contract_id {
        Some(main_contract_id) => {
            contract_writer::mirror::resolve_mirror_ids_tx(conn, main_contract_id)
                .await?
                .into_iter()
                .next()
        }
        None => None,
    };

    let mirror_consignment_id: i64 = insert_order_mirror_family_tx(
        conn,
        consignment_id,
        &OrderMirrorInput {
            code: &format!("{}-R", consign_code),
            notice: &format!("{}（镜像）", consign_notice),
            comments: &consign_comments,
            subject: Some(ctx.operator_org_id),
            object: Some(ctx.customer_subject_id),
            qk_date: None,
            fk_contract: mirror_contract_id,
            fn_code: "↓_BE",
            kind_label: "订单",
            user_id: ctx.actor_user_id,
        },
        family,
    )
    .await?;

    // ── Step 4: 创建产品 (freight_road-sales)，线路用 fk_line、起讫地经 rr_stop 桥接 ──
    // 属权（D4）：fk_subj-demand=委托方 A、fk_subj-provider=卖方 B；形态 = 实现·实例（↓_BE 派生）
    let (dk_scene_id, dk_factor_id, dk_function_id) =
        resolve_coords(conn, WriterDk::ConsignmentTrade).await?;
    // 矩阵 #2（用户裁决 2026-09-11）：订单驱动产品 = 实现·实例；`_f_`/`_t_` 双绑（上式派生，
    // 单一派生源 derive_form_type；DB 无形态触发器）
    // 预计提货/预计到达落独立时间段表 zc_id_segm-date（date_st=预计出发/date_ed=预计到达）
    let parse_local = |s: &str| {
        let t = s.trim();
        chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M")
            .or_else(|_| {
                chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d")
                    .map(|d| d.and_time(chrono::NaiveTime::MIN))
            })
            .ok()
            .map(|n| n.and_utc() - chrono::Duration::hours(8))
    };
    let pickup_ts = req.pickup_time.as_deref().and_then(parse_local);
    let eta_ts = req.eta.as_deref().and_then(parse_local);
    let eta_seg_id: Option<i64> = match req.period_id.filter(|pid| *pid > 0) {
        // 继承既有时间段行（拆单小委托自大委托产品 `qk_period` 带值）：同一批货共用一个
        // `zc_id_segm-date` 行，不复制日期行；非正 id 视为未给（宁缺勿脏引用）。
        Some(inherited) => Some(inherited),
        None => match (pickup_ts, eta_ts) {
            (None, None) => None,
            (p, e) => Some(
                sqlx::query_scalar(
                    r#"INSERT INTO "isahl"."zc_id_segm-date"
                   (id, code, notice, date_st, date_ed, created_by_id)
                   VALUES (isahl.gen_next_uid(578), $1, $2, $3, $4, $5)
                   RETURNING id"#,
                )
                .bind(format!("PERIOD-{}", consign_code))
                .bind("预计提货-预计送达")
                .bind(p)
                .bind(e)
                .bind(ctx.actor_user_id)
                .fetch_one(&mut *conn)
                .await?,
            ),
        },
    };
    // 成交单价标量（元/吨）——**单价口径 = 合同费率**（`expected_price`，下拉选合同，不可改）。
    // MUST NOT 由「金额 ÷ 吨数」反推（2026-10-26 线上实证 CNS-20261026-105626：误按反推
    // 生成单价 0.28 元/吨 + 金额 280 元，与合同 280 元/吨差 1000 倍）。
    // 显式 0 价 ⇒ 写 0 单价（用户 2026-12-09：0 价也要落单据）；未带费率（None）⇒ 不写单价
    // （NULL + 告警），由调用方补齐合同费率。
    let prd_price_id: Option<i64> = match req.expected_price {
        Some(rate) if rate >= 0.0 => Some(
            sqlx::query_scalar(
                r#"INSERT INTO "isahl"."zc_id_scal-price" (id, code, notice, mark, precision_, created_by_id)
                   VALUES (isahl.gen_next_uid(568), $1, $2, $3, 2, $4)
                   RETURNING id"#,
            )
            .bind(format!("PRC-PRD-{}", consign_code))
            .bind(format!("{} 成交单价（合同费率）", consign_code))
            .bind(
                rust_decimal::Decimal::try_from(rate)
                    .unwrap_or_default()
                    .round_dp(2),
            )
            .bind(ctx.actor_user_id)
            .fetch_one(&mut *conn)
            .await?,
        ),
        // None = 未带费率；Some(负数) = 非法值（上游应已拦截）——两者都不写单价并告警
        _ => {
            common::telemetry::warn!(
                "委托建单未带有效合同费率（expected_price），成交单价留空: consign={consign_code}"
            );
            None
        }
    };

    // ── Step 4: 产品对（一式两份，矩阵 #2）──
    // 主：销售实例（`fk_previous` = 委托）——下游派车解析线路（dispatch_core Step 0a）、起讫 stop 归属、
    //     委托矩阵聚合、OA 侧对称写入均依赖该桥；缺失则派车报「委托无线路信息」。
    // 镜像：采购族（方向相反、`PRD-{code}-R`、`fk_previous` = 镜像订单）；同一买卖主体对/线路/标量。
    // 两者统一经 `contract-writer::insert_product_pair_tx` 单份实现（形态由职能码派生，禁字面量对）。
    let (product_id, mirror_product_id) = contract_writer::insert_product_pair_family_tx(
        conn,
        &contract_writer::ProductPairInput {
            is_sales: true,
            code: &format!("PRD-{}", consign_code),
            notice: &format!("{}→{} 干线", origin_name, dest_name),
            comments: &format!("委托销售实例 线路 {}", req.traffic_line_id),
            mirror_notice: Some(&format!("{}→{} 干线（镜像）", origin_name, dest_name)),
            mirror_comments: Some(&format!("镜像采购实例 线路 {}", req.traffic_line_id)),
            demand_subject: ctx.customer_subject_id,
            // 物流服务商（承运商）——显式选择优先，未选回退运营组织
            provider_subject: req.carrier_id.unwrap_or(ctx.operator_org_id),
            line_id: Some(req.traffic_line_id),
            vehicle_form_id: req.vehicle_type_id,
            price_id: prd_price_id,
            weight_id: None,
            period_id: eta_seg_id,
            previous_main: Some(consignment_id),
            // 镜像产品挂**镜像订单**（矩阵 #2：镜像行与主行同等待遇）——小委托亦已建镜像单，
            // 与主委托路径同口径（镜像采购族 `fk_previous` = `{code}-R` 镜像单 id）。
            previous_mirror: Some(mirror_consignment_id),
            fn_code: "↓_BE",
            scene_code: "GC",
            factor_code: "FJA",
            user_id: ctx.actor_user_id,
        },
        family,
    )
    .await?;

    // ── Step 4c: 物化委托方 A 的 request 实例（{code}-REQ）+ prod-request_rr_prod-sales 桥 ──
    // 小委托裁剪（D6）：MUST NOT 建自动 `{code}-REQ`——它不是询价（询价由 `procure::create_inquiry`
    // 以 `INQ-*` 承载），且会以 `fk_previous`=本单武装 `AWARD_NOT_CONFIRMED` 发单门禁
    //（`consignment_inquiry_award_confirmed` 按 `request.fk_previous` 统计未确认询盘）。
    // 故 `request_id = None`（明细 `fk_demand` 落 NULL）。
    let request_id: Option<i64> = if req.sub_consignment {
        None
    } else {
        let req_price_id: Option<i64> = match req.expected_price {
            Some(ep) if ep >= 0.0 => Some(
                sqlx::query_scalar(
                    r#"INSERT INTO "isahl"."zc_id_scal-price" (id, code, notice, mark, created_by_id)
                       VALUES (isahl.gen_next_uid(568), $1, $2, $3::numeric, $4)
                       RETURNING id"#,
                )
                .bind(format!("PRC-REQ-{}", consign_code))
                .bind(format!("{} 询盘预期价", consign_code))
                .bind(ep)
                .bind(ctx.actor_user_id)
                .fetch_one(&mut *conn)
                .await?,
            ),
            _ => None,
        };
        let request_id: i64 = sqlx::query_scalar(request_insert_sql(family))
            .bind(format!("{}-REQ", consign_code))
            .bind(format!("{}→{} 客户诉求", origin_name, dest_name))
            .bind(format!("客户诉求 线路 {}", req.traffic_line_id))
            .bind(ctx.customer_subject_id)
            .bind(ctx.operator_org_id)
            .bind(req.traffic_line_id)
            .bind(weight_scale_id)
            .bind(dk_scene_id)
            .bind(dk_factor_id)
            .bind(dk_function_id)
            .bind(req_price_id)
            .bind(trade_form)
            .bind(trade_tier)
            .bind(ctx.actor_user_id)
            // fk_previous = 本委托 id：委托派生的询价（`{委托code}-REQ`）必须直连委托，
            // 否则「询价管理」按 consignmentId（= request.fk_previous）过滤时**看不到该委托的询单**
            // （用户批注 11ef1b6c「新建的委托询单数据全没」，2026-09-12 实测：该列此前为 NULL，
            //  只能靠 code 前缀约定关联；对照 waybill-writer 同型插入是带 fk_previous 的）。
            .bind(consignment_id)
            .fetch_one(&mut *conn)
            .await?;
        // 起讫 stop 桥（对齐平台询盘 INQ-STOP over-seq 1/2——平台询价列表经 rr_stop 读起讫地）
        for (_tag, place_raw, seq) in [("O", &req.origin, 1i16), ("D", &req.dest, 2i16)] {
            let place_id = place_raw.parse::<i64>().ok();
            let stop_code = format!("INQ-STOP-{request_id}-{seq}");
            // 起讫 stop 为询价展示增强——失败仅丢起讫信息，不阻断委托创建。
            // MUST 经 SAVEPOINT 隔离：裸 INSERT 一失败即终止整个事务（PG 事务 aborted 后
            // 后续语句全部报「当前事务被终止」→ 委托创建整体 500，实测 dest 侧 stop 插入
            // 失败即整链失败，错误信息被 abort 掩盖）。先例：approval/handlers/publish.rs
            // `update_flow_lifecycle_status_tx` 审计写入的 SAVEPOINT 隔离。
            sqlx::query(r#"SAVEPOINT inquiry_stop"#)
                .execute(&mut *conn)
                .await?;
            let stop_res = sqlx::query(
                r#"INSERT INTO "isahl"."zc_id_prod-transport_rr_stop"
                   (id, code, notice, ref_left, ref_right, created_by_id, "over-seq")
                   VALUES (isahl.gen_next_uid(364), $1, $2, $3, $4, $5, $6)"#,
            )
            .bind(&stop_code)
            .bind(format!("询盘起讫点 {seq}"))
            .bind(request_id)
            .bind(place_id)
            .bind(ctx.actor_user_id)
            .bind(seq)
            .execute(&mut *conn)
            .await;
            match stop_res {
                Ok(_) => {
                    sqlx::query(r#"RELEASE SAVEPOINT inquiry_stop"#)
                        .execute(&mut *conn)
                        .await?;
                }
                Err(e) => {
                    sqlx::query(r#"ROLLBACK TO SAVEPOINT inquiry_stop"#)
                        .execute(&mut *conn)
                        .await?;
                    log::warn!("询盘起讫 stop 写入失败（{stop_code}，降级继续）: {e}");
                }
            }
        }
        sqlx::query(
            r#"INSERT INTO "isahl"."zc_id_prod-request_rr_prod-sales"
               (code, notice, ref_left, ref_right, created_by_id)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind(format!("REL-RS-{}-{}", request_id, product_id))
        .bind("诉求→销售应答")
        .bind(request_id)
        .bind(product_id)
        .bind(ctx.actor_user_id)
        .execute(&mut *conn)
        .await?;
        Some(request_id)
    };

    // ── Step 4d: 线路销售范例（CAP-SALE，B 可售池）——委托明细 fk_goods 引用；无则 NULL ──
    // 载体迁移（用户裁决 2026-09-21，报缺产物 R6）：容量池关系行原写读在声明语义
    // 「关联-文件↔URL」的桥表上（挪用）；合法载体 = `zc_id_prod-payload_rr_stor-container`
    // （关联-载荷↔容器，⊂ `zc_id_production_rr_storage`；mv_inventory 读父表故照常可见）。
    let pool_product: Option<i64> = sqlx::query_scalar::<_, Option<i64>>(pool_product_sql(family))
        .bind(req.traffic_line_id)
        .fetch_optional(&mut *conn)
        .await?
        .flatten();

    // ── Step 4a: 起讫地桥接（rr_stop：ref_left=产品, ref_right=场所 id, ck_category=出发/到达）──
    // 产品对（主 sales + 镜像 purchase）同起讫；写件单源 contract_writer::insert_product_stops_tx
    // （合同驱动/询价成交各链共用，禁第二份同语义 SQL）。起讫 id 非法即跳过（不阻断委托创建）。
    for (prd, prd_code) in [
        (product_id, format!("PRD-{}", consign_code)),
        (mirror_product_id, format!("PRD-{}-R", consign_code)),
    ] {
        contract_writer::insert_product_stops_tx(
            conn,
            prd,
            &prd_code,
            req.origin.parse::<i64>().ok(),
            req.dest.parse::<i64>().ok(),
            ctx.actor_user_id,
        )
        .await?;
    }

    // ── Step 4b: 创建装载包装产品 (prod-loading) ──
    // `fk_previous` = 本委托 id：全部读侧（`transport-operations` 运单详情的货描标签/轨迹链、
    // `logi-consignment` 委托读侧的 `ldg.fk_previous = o.id`）都以此为「装载包装 ↔ 订单」的
    // 唯一结构链（派车写路 `waybill-writer/dispatch.rs` 同式落 `wb_id`）。原实现漏绑 ⇒ 链恒断：
    // 批注 66405902「运输性质没显示」——货描标签 `GT-COAL` 已挂在装载产品上，但读侧按
    // `fk_previous = o.id` 反查不到装载行 ⇒ `goods_tag_group` NULL ⇒ 运输性质恒 '—'。
    // 坐标三元组（§6.12/§4.3.3）：装载包装 dk 经静态绑定解析（禁硬编码 ZUID）
    let (ldg_dk_scene, ldg_dk_factor, ldg_dk_function) =
        resolve_coords(conn, WriterDk::LoadingPackage).await?;
    let loading_product_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_prod-loading-request"
           (id, code, notice, fk_previous, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7)
           RETURNING id"#,
    )
    .bind(format!("LDG-{}", consign_code))
    .bind(&req.cargo_desc)
    .bind(consignment_id)
    .bind(ctx.actor_user_id)
    .bind(ldg_dk_scene)
    .bind(ldg_dk_factor)
    .bind(ldg_dk_function)
    .fetch_one(&mut *conn)
    .await?;

    // ── Step 5: 创建委托运力占用记录（`zc_id_prod-payload_rr_stor-container`，⊂ production_rr_storage），
    // qk_qty = 委托重量 ──
    // 载体迁移（用户裁决 2026-09-21，报缺产物 R6）：委托运力占用原落声明语义「关联-文件↔URL」
    // 的桥表（挪用）；合法载体 = 关联-载荷↔容器；id 走载体自身 uid 段（模型默认 517，原借用为 335）。
    // 小委托裁剪（D6）：同一批货量大委托下单时已扣运力占用，MUST NOT 重复扣减 → inventory_id = 0。
    let inventory_id: i64 = if req.sub_consignment {
        0
    } else {
        sqlx::query_scalar(
            r#"INSERT INTO "isahl"."zc_id_prod-payload_rr_stor-container"
               (id, code, notice, comments, ref_left, ref_right, qk_qty, created_by_id)
               VALUES (isahl.gen_next_uid(498), $1, $2, $3, $4, $5, $6, $7)
               RETURNING id"#,
        )
        .bind(format!("ORD-INV-{}", consign_code))
        .bind(format!(
            "{}→{} 运力占用 {}吨",
            req.origin, req.dest, req.weight_ton
        ))
        .bind("委托运力占用")
        .bind(product_id)
        .bind(req.traffic_line_id)
        .bind(weight_scale_id)
        .bind(ctx.actor_user_id)
        .fetch_one(&mut *conn)
        .await?
    };

    // ── Step 5b: 委托交易凭证（com-voucher）——销售货架范例↓ → 履约范例↑ ──
    // 线路未配置容量池时跳过（无库存可扣，凭证流为附加事实）；
    // 小委托裁剪（D6）：可售凭证已由大委托下单扣减，MUST NOT 重复扣。
    if let (Some(pool_pid), false) = (pool_product, req.sub_consignment) {
        // 交易对象列（凭证族「物/货」列）运行期探测——本块三处（损坏防御读、com-voucher
        // 两条写入、守卫 rec 键）同取该列名：新模型 `fk_payload`，旧模型回落 `fk_production`。
        let title_col = trigger_registry::stock_materialization::voucher_title_column(&mut *conn)
            .await
            .map_err(|e| WriterError::Internal(format!("凭证交易对象列探测失败: {e}")))?;
        // 损坏凭证防御（qk_income/qk_outgo 标量引用不可解析 → 硬拒绝）
        let corrupt: (i64,) = sqlx::query_as(sqlx::AssertSqlSafe(
            CORRUPT_VOUCHER_COUNT_SQL.replace("{title_col}", title_col),
        ))
        .bind(pool_pid)
        .fetch_one(&mut *conn)
        .await?;
        if corrupt.0 > 0 {
            return Err(WriterError::BadRequest(format!(
                "容量池产品 {} 存在损坏凭证（qk_income/qk_outgo 引用无效），拒绝创建委托以防超卖",
                pool_pid
            )));
        }
        let (dk_scene_id, dk_factor_id, dk_function_id) =
            resolve_coords(conn, WriterDk::TspTemplateLeg).await?;
        let (_, leg_tier) = WriterDk::TspTemplateLeg.form_type();
        let ts = format!("COM-{}", consign_code);
        if let Err(e) =
            trigger_registry::stock_materialization::ensure_voucher_idempotency_tx(conn).await
        {
            log::warn!("voucher idempotency 惰性自愈失败（降级继续）: {e}");
        }
        // 源池行（qk_outgo，STO-SHELF 货架↓）——出库凭证（下单扣可售）
        let comments_out = format!("委托交易 {} OUT（sales）", consign_code);
        let voucher_out_id: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(
            COM_VOUCHER_OUT_INSERT_SQL.replace("{title_col}", title_col),
        ))
        .bind(format!("{}-OUT", ts))
        .bind(format!("委托交易 {} OUT", consign_code))
        .bind(&comments_out)
        .bind(pool_pid)
        .bind(req.traffic_line_id)
        .bind(weight_scale_id)
        .bind(dk_scene_id)
        .bind(dk_factor_id)
        .bind(dk_function_id)
        .bind(leg_tier)
        .bind(ctx.actor_user_id)
        .fetch_optional(&mut *conn)
        .await?;
        // 目标池行（qk_income，STO-FULFILL 履约↑）
        let comments_in = format!("委托交易 {} IN（sales）", consign_code);
        sqlx::query(sqlx::AssertSqlSafe(
            COM_VOUCHER_IN_INSERT_SQL.replace("{title_col}", title_col),
        ))
        .bind(format!("{}-IN", ts))
        .bind(format!("委托交易 {} IN", consign_code))
        .bind(&comments_in)
        .bind(pool_pid)
        .bind(req.traffic_line_id)
        .bind(weight_scale_id)
        .bind(dk_scene_id)
        .bind(dk_factor_id)
        .bind(dk_function_id)
        .bind(leg_tier)
        .bind(ctx.actor_user_id)
        .execute(&mut *conn)
        .await?;
        // 守卫原语物化（锁内链尾判定）——只应用 OUT 行。
        // 不传 `__min`/`__max`：按用户口径「报量即容量」——承运商/线路自报的容量不作拒绝依据，
        // 下单不因线路容量池可售余量不足而失败（超卖下界已移除）。
        if let Some(voucher_out_id) = voucher_out_id {
            let mut rec = std::collections::HashMap::new();
            rec.insert("id".to_string(), serde_json::json!(voucher_out_id));
            // 物理列名即 HashMap 键（与 INSERT/链尾判定同列；守卫侧 get_title_id 兼容两键）
            rec.insert(title_col.to_string(), serde_json::json!(pool_pid));
            rec.insert("qk_outgo".to_string(), serde_json::json!(weight_scale_id));
            rec.insert(
                "fk_subj-storage".to_string(),
                serde_json::json!(req.traffic_line_id),
            );
            rec.insert(
                "__code".to_string(),
                serde_json::json!(format!("{}-OUT", ts)),
            );
            if let Err(e) =
                trigger_registry::stock_materialization::apply_guarded_voucher_tx(conn, &rec).await
            {
                return Err(WriterError::Internal(format!("出库凭证物化失败: {e}")));
            }
        }
    }

    // ── Step 5: 创建运输明细行 (deta-trade_order) ──
    // 五 FK 接线（契约 #3）：fk_demand=A 的 REQ、fk_deal=B 的 sales 实例（PRD）、
    // fk_biller=B、fk_counterparty=A；fk_goods=B 的 sales **范例**——优先 = 合同产品
    // （fix-wz-contract-order-product-chain G1：`PRD-{合同code}` 经 contract-writer 单源解析，
    // 契约 #3 范例语义的精确化），无合同/合同无产品桥 → 线路容量池（现状兜底）→ NULL。
    // 坐标三元组（§6.12）：明细行 dk 经静态绑定解析一次，本步骤两条 INSERT 复用（禁硬编码 ZUID）
    let goods_product: Option<i64> = match req.contract_id {
        Some(cid) => contract_writer::resolve_contract_sales_product_tx(&mut *conn, cid).await?,
        None => None,
    }
    .or(pool_product);
    let (dtl_dk_scene, dtl_dk_factor, dtl_dk_function) =
        resolve_coords(conn, WriterDk::TradeOrderDetail).await?;
    sqlx::query(
        r#"INSERT INTO "isahl"."zc_id_deta-trade_order"
           (id, code, notice, comments, qk_qty, qk_amount, qk_w_qty, qk_v_qty, qk_price, fk_list, fk_goods, fk_deal, fk_demand,
            fk_biller, fk_counterparty, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, 1, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)"#,
    )
    .bind(format!("DTL-{}", consign_code))
    .bind(format!("{} {}吨", req.cargo_desc, req.weight_ton))
    .bind(req.cargo_desc.clone())
    .bind(amount_scale_id)
    .bind(weight_scale_id)
    .bind(volume_scale_id)
    .bind(prd_price_id)
    .bind(consignment_id)
    .bind(goods_product)
    .bind(product_id)
    .bind(request_id)
    .bind(ctx.operator_org_id)
    .bind(ctx.customer_subject_id)
    .bind(ctx.actor_user_id)
    .bind(dtl_dk_scene)
    .bind(dtl_dk_factor)
    .bind(dtl_dk_function)
    .execute(&mut *conn)
    .await?;

    // ── Step 5b: 创建装载包装明细行（fk_deal NULL 仅指向销售实例；fk_goods=装载产品）──
    // 体积与货量/金额同式挂同标量：读侧聚合「有主明细则排除 DTL-LDG，仅 DTL-LDG 时保留」
    // （`waybill_detail.rs` / `consignment_detail` / `dispatch_core.rs` 同守卫）⇒ 双挂不重复计数，
    // 主明细缺失时装载行仍能承载体积真值。
    sqlx::query(
        r#"INSERT INTO "isahl"."zc_id_deta-trade_order"
           (id, code, notice, fk_list, fk_goods, qk_w_qty, qk_amount, qk_v_qty, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"#,
    )
    .bind(format!("DTL-LDG-{}", consign_code))
    .bind(format!("{} 装载包装", req.cargo_desc))
    .bind(consignment_id)
    .bind(loading_product_id)
    .bind(weight_scale_id)
    .bind(amount_scale_id)
    .bind(volume_scale_id)
    .bind(ctx.actor_user_id)
    .bind(dtl_dk_scene)
    .bind(dtl_dk_factor)
    .bind(dtl_dk_function)
    .execute(&mut *conn)
    .await?;

    // ── Step 5c: 关联货描标签到装载包装产品
    for tag_id in &req.goods_tag_ids {
        sqlx::query(
            r#"INSERT INTO "isahl"."zc_id_prod-loading_r_description"
               (id, code, ref_left, ref_right, created_by_id)
               VALUES (isahl.gen_next_uid(356), $1, $2, $3, $4)"#,
        )
        .bind(format!("GT-{}-{}", consign_code, tag_id))
        .bind(loading_product_id)
        .bind(tag_id)
        .bind(ctx.actor_user_id)
        .execute(&mut *conn)
        .await?;
    }

    // ── Step 5d: 父子桥（zc_id_order_rr_demand）——`ref_left`=本单 / `ref_right`=父委托 ──
    // 拆分小委托（D6）挂大委托（总单守卫只禁 `ref_right` 以 `WB-` 开头 ⇒ CNS 小委托天然放行）；
    // 幂等：唯一键 (ref_left, ref_right, COALESCE(qk_period,-1)) 且本写 qk_period=NULL——
    // 已存在同 (ref_left, ref_right) 即跳过（NOT EXISTS + ON CONFLICT 双保险）。
    if let Some(parent_id) = req.parent_consignment_id {
        let parent_code: Option<String> = sqlx::query_scalar(
            r#"SELECT code FROM "isahl"."zc_id_orde-land"
               WHERE id = $1 AND deleted_at IS NULL LIMIT 1"#,
        )
        .bind(parent_id)
        .fetch_optional(&mut *conn)
        .await?
        .flatten();
        let parent_code = parent_code.ok_or_else(|| {
            WriterError::NotFound(format!("父委托 {parent_id} 不存在或已删除，无法挂父子桥"))
        })?;
        sqlx::query(
            r#"INSERT INTO "isahl"."zc_id_order_rr_demand"
               (id, code, notice, ref_left, ref_right, created_by_id, updated_by_id)
               SELECT isahl.gen_next_uid(619), $1, $2, $3, $4, $5, $5
               WHERE NOT EXISTS (
                 SELECT 1 FROM "isahl"."zc_id_order_rr_demand"
                 WHERE ref_left = $3 AND ref_right = $4 AND deleted_at IS NULL)
               ON CONFLICT DO NOTHING"#,
        )
        .bind(format!("SPL-{}-{}", consign_code, parent_code))
        .bind(format!("拆分单 {} 挂总单 {}", consign_code, parent_code))
        .bind(consignment_id)
        .bind(parent_id)
        .bind(ctx.actor_user_id)
        .execute(&mut *conn)
        .await?;
    }

    // 委托创建审计（canonical outbox；与源数据同事务，零丢失）
    let event = crud::audit_outbox::OutboxEvent::for_table(
        "isahl.zc_id_orde-land",
        consignment_id,
        crud::audit_outbox::AuditAction::Insert,
    )
    .with_user(ctx.actor_user_id);
    crud::audit_outbox::enqueue_conn(conn, &event).await?;

    Ok(CreateConsignmentOutput {
        consignment_id,
        product_id,
        loading_product_id,
        inventory_id,
        code: consign_code,
        party_authorization,
    })
}

// ═══════════════════════════════════════════════════════════════════════════════
// 编辑结构写路（change: migrate-consignment-fields-to-structures T10）
//
// 读侧已切结构（`logi-consignment/repositories/tasks.rs`：货物 ← 明细行、起讫 ← 停靠桥、
// 时段 ← `segm-date`、体积/货量/金额 ← 明细标量），`comments` 摘要**不再被解析**。
// 委托编辑（`PUT /service/isahl-db/consignments/{id}`）的业务字段 MUST 落结构载体，
// 否则保存即"写进无人读的列"。本段 = 该写路的**单一写件**（产品行经
// `contract_writer::insert_product_row_tx`，停靠桥形态同本文件 Step 4a 与
// `contract_writer::insert_product_stops_tx`，明细/标量形态同 Step 2/5）。
// ═══════════════════════════════════════════════════════════════════════════════

/// 编辑保存的结构字段（与 `identity-org` 的 `UpdateConsignmentRequest` 同形；
/// 全 `None` = 无结构写，调用方直接跳过）。
#[derive(Debug, Clone, Default)]
pub struct UpdateStructuresInput {
    /// 货物描述 → 明细主行 `notice`+`comments`（OA/读侧口径 `COALESCE(comments, notice)`）
    pub cargo: Option<String>,
    /// 体积 m³ → 明细 `qk_v_qty` → `zc_id_scal-volume`
    pub cbm: Option<f64>,
    /// 成交单价（元/吨）→ 明细 `qk_price` → `zc_id_scal-price`
    pub price: Option<f64>,
    /// 起运地（`zc_id_place` id 或名称首匹配）→ 停靠桥 `ST-DEPART` / `"over-seq"`=1
    pub origin: Option<String>,
    /// 目的地 → 停靠桥 `ST-ARRIVE` / `"over-seq"`=2
    pub dest: Option<String>,
    /// 预计提货（`YYYY-MM-DD` / `YYYY-MM-DDTHH:MM`，+08）→ 产品 `qk_period.date_st`
    pub pickup_time: Option<String>,
    /// 预计送达 → `date_ed`
    pub eta: Option<String>,
    /// 承运商（`zc_id_subjects` id 或名称首匹配）→ 产品 `"fk_subj-provider"`
    pub carrier: Option<String>,
    /// 货量（吨）→ 明细 `qk_w_qty` → `zc_id_scal-weight`（按入参原值落库，MUST NOT 取整）
    pub weight_ton: Option<f64>,
    /// 运费金额（元）→ 明细 `qk_amount` → `zc_id_scal-amount`（按分保留两位，同建单口径）
    pub amount: Option<f64>,
}

impl UpdateStructuresInput {
    /// 是否有任何结构字段（空 = 调用方零结构写，仍只走主表 `comments` 备注）
    pub fn is_empty(&self) -> bool {
        let blank = |v: &Option<String>| v.as_deref().map(str::trim).is_none_or(str::is_empty);
        self.cargo
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
            && self.cbm.is_none()
            && self.price.is_none()
            && self.weight_ton.is_none()
            && self.amount.is_none()
            && blank(&self.origin)
            && blank(&self.dest)
            && blank(&self.pickup_time)
            && blank(&self.eta)
            && blank(&self.carrier)
    }
}

/// 停靠侧（`"over-seq"` 1 = 起 / 2 = 讫；`ck_category` = ST-DEPART / ST-ARRIVE）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopSide {
    Origin,
    Dest,
}

impl StopSide {
    fn tag(self) -> &'static str {
        match self {
            Self::Origin => "D",
            Self::Dest => "A",
        }
    }
    fn notice(self) -> &'static str {
        match self {
            Self::Origin => "起点",
            Self::Dest => "终点",
        }
    }
    fn cate_code(self) -> &'static str {
        match self {
            Self::Origin => "ST-DEPART",
            Self::Dest => "ST-ARRIVE",
        }
    }
    fn over_seq(self) -> i16 {
        match self {
            Self::Origin => 1,
            Self::Dest => 2,
        }
    }
    fn field(self) -> &'static str {
        match self {
            Self::Origin => "origin",
            Self::Dest => "dest",
        }
    }
}

/// 委托行码（行码派生用）；无 code 回落 `ORD-{id}`
async fn consignment_code_tx(conn: &mut PgConnection, id: i64) -> Result<String, AliothError> {
    let code: Option<String> = sqlx::query_scalar(
        r#"SELECT code FROM "isahl"."zc_id_orde-land" WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?
    .flatten();
    Ok(code
        .filter(|c| !c.trim().is_empty())
        .unwrap_or_else(|| format!("ORD-{id}")))
}

/// 该委托的运输产品 id：明细 `fk_deal` 优先 → `fk_previous` 反查兜底——**与读侧
/// `tasks.rs` 起讫/时段取产品的 COALESCE 同序**（产品是停靠桥与时段的家园）。
async fn find_product_row_tx(
    conn: &mut PgConnection,
    consignment_id: i64,
) -> Result<Option<i64>, AliothError> {
    let found: Option<i64> = sqlx::query_scalar(
        r#"SELECT COALESCE(
             (SELECT fp.id FROM "isahl"."zc_id_deta-trade_order" d
                JOIN "isahl"."zc_id_prod-freight_road-sales" fp
                  ON fp.id = d.fk_deal AND fp.deleted_at IS NULL
               WHERE d.fk_list = $1 AND d.deleted_at IS NULL
               ORDER BY CASE WHEN d.code LIKE 'DTL-LDG-%' THEN 1 ELSE 0 END, d.id LIMIT 1),
             (SELECT fpc.id FROM "isahl"."zc_id_prod-freight_road-sales" fpc
               WHERE fpc.fk_previous = $1 AND fpc.deleted_at IS NULL
               ORDER BY fpc.id LIMIT 1))"#,
    )
    .bind(consignment_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?
    .flatten();
    Ok(found)
}

/// 委托产品（缺失则经 `contract_writer::insert_product_row_tx` 单一写件补建：
/// `code = PRD-{委托code}`、`fk_previous` = 委托，同 Step 4 创建期形态）。
async fn ensure_product_row_tx(
    conn: &mut PgConnection,
    consignment_id: i64,
    user_id: i64,
) -> Result<i64, AliothError> {
    if let Some(existing) = find_product_row_tx(&mut *conn, consignment_id).await? {
        return Ok(existing);
    }
    let code = consignment_code_tx(&mut *conn, consignment_id).await?;
    let product_code = format!("PRD-{code}");
    // 同码产品已存在（软删不计）：复用而非撞唯一性校验
    if let Some(existing) = sqlx::query_scalar::<_, i64>(
        r#"SELECT id FROM "isahl"."zc_id_prod-freight_road-sales"
           WHERE code = $1 AND deleted_at IS NULL ORDER BY id LIMIT 1"#,
    )
    .bind(&product_code)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?
    {
        return Ok(existing);
    }
    // 主体对：买方 = 委托客户（fk_subject）、卖方 = 运营组织（fk_object）——
    // 均缺失时显式失败（无主体无法成行，静默丢产品会让起讫/时段无处可落）
    let subjects: Option<(i64, i64)> = sqlx::query_as(
        r#"SELECT COALESCE(fk_subject, 0), COALESCE(fk_object, 0)
           FROM "isahl"."zc_id_orde-land" WHERE id = $1"#,
    )
    .bind(consignment_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;
    let (demand_subject, provider_subject) = match subjects {
        Some((d, p)) if d > 0 && p > 0 => (d, p),
        _ => {
            return Err(AliothError::Validation {
                field: "carrier".into(),
                message: format!(
                    "委托 {code} 缺客户/运营主体（fk_subject/fk_object）——无法补建运输产品以承载起讫/时段"
                ),
            })
        }
    };

    contract_writer::insert_product_row_tx(
        &mut *conn,
        &contract_writer::ProductRowInput {
            is_sales: true,
            code: &product_code,
            notice: &format!("委托 {code} 运输产品"),
            comments: "委托编辑补建（结构写路）",
            demand_subject,
            provider_subject,
            line_id: None,
            vehicle_form_id: None,
            price_id: None,
            weight_id: None,
            period_id: None,
            previous_id: Some(consignment_id),
            // 委托链坐标（本文件头注 "GC"/"FJA"/"↓_BE"）
            fn_code: "↓_BE",
            scene_code: "GC",
            factor_code: "FJA",
            user_id,
        },
    )
    .await
}

/// 该委托主明细行（读侧 `cargo` 取首条非 `DTL-LDG-%`）；缺失则按 Step 5 形态补建。
async fn ensure_detail_row_tx(
    conn: &mut PgConnection,
    consignment_id: i64,
    user_id: i64,
) -> Result<i64, AliothError> {
    if let Some(existing) = sqlx::query_scalar::<_, i64>(
        r#"SELECT id FROM "isahl"."zc_id_deta-trade_order"
           WHERE fk_list = $1 AND deleted_at IS NULL
           ORDER BY CASE WHEN code LIKE 'DTL-LDG-%' THEN 1 ELSE 0 END, id LIMIT 1"#,
    )
    .bind(consignment_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?
    {
        return Ok(existing);
    }
    let code = consignment_code_tx(&mut *conn, consignment_id).await?;
    let product_id = find_product_row_tx(&mut *conn, consignment_id).await?;
    let (dk_scene, dk_factor, dk_function) =
        resolve_coords(&mut *conn, WriterDk::TradeOrderDetail).await?;
    sqlx::query_scalar::<_, i64>(
        r#"INSERT INTO "isahl"."zc_id_deta-trade_order"
           (code, notice, qk_qty, fk_list, fk_goods, fk_deal, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, 1, $3, $4, $4, $5, $6, $7, $8)
           RETURNING id"#,
    )
    .bind(format!("DTL-{code}"))
    .bind(format!("委托 {code} 货物明细"))
    .bind(consignment_id)
    .bind(product_id)
    .bind(user_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)
}

/// 明细标量族静态 SQL（编译期固化：列名与表名均为字面量，正文单一来源）
struct DetailScalarSql {
    select_ref: &'static str,
    update_scalar: &'static str,
    insert_scalar: &'static str,
    set_column: &'static str,
}

macro_rules! detail_scalar_sql {
    ($column:literal, $scalar_table:literal) => {
        DetailScalarSql {
            select_ref: concat!(
                "SELECT ", $column, " FROM \"isahl\".\"zc_id_deta-trade_order\" WHERE id = $1"
            ),
            update_scalar: concat!(
                "UPDATE \"isahl\".\"", $scalar_table,
                "\" SET mark = $1, notice = $2, updated_by_id = $3, updated_at = NOW() WHERE id = $4"
            ),
            insert_scalar: concat!(
                "INSERT INTO \"isahl\".\"", $scalar_table,
                "\" (code, notice, mark, created_by_id) VALUES ($1, $2, $3, $4) RETURNING id"
            ),
            set_column: concat!(
                "UPDATE \"isahl\".\"zc_id_deta-trade_order\" SET ", $column,
                " = $1, updated_by_id = $2, updated_at = NOW() WHERE id = $3"
            ),
        }
    };
}

/// 体积（`qk_v_qty` → `zc_id_scal-volume`，码前缀 `VOL-`）
const DETAIL_SCALAR_VOLUME: DetailScalarSql = detail_scalar_sql!("qk_v_qty", "zc_id_scal-volume");
/// 单价（`qk_price` → `zc_id_scal-price`，码前缀 `PRC-`）
const DETAIL_SCALAR_PRICE: DetailScalarSql = detail_scalar_sql!("qk_price", "zc_id_scal-price");
/// 货量（`qk_w_qty` → `zc_id_scal-weight`，码前缀 `WT-`）
const DETAIL_SCALAR_WEIGHT: DetailScalarSql = detail_scalar_sql!("qk_w_qty", "zc_id_scal-weight");
/// 金额（`qk_amount` → `zc_id_scal-amount`，码前缀 `AMT-`）
const DETAIL_SCALAR_AMOUNT: DetailScalarSql = detail_scalar_sql!("qk_amount", "zc_id_scal-amount");

/// 明细标量落值（`qk_v_qty` / `qk_price` 同形）：空引用 → 建标量并回挂；有引用 → 更新标量真值。
/// 表名/列名由 [`DetailScalarSql`] 编译期固化（本文件静态字面量，非用户输入）。
async fn apply_detail_scalar_tx(
    conn: &mut PgConnection,
    consignment_id: i64,
    user_id: i64,
    sqls: &'static DetailScalarSql,
    scalar_prefix: &'static str,
    notice: String,
    mark: f64,
) -> Result<(), AliothError> {
    let detail_id = ensure_detail_row_tx(&mut *conn, consignment_id, user_id).await?;
    let cur: Option<i64> = sqlx::query_scalar(sqls.select_ref)
        .bind(detail_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?
        .flatten();

    match cur {
        Some(scale_id) => {
            sqlx::query(sqls.update_scalar)
                .bind(mark)
                .bind(notice)
                .bind(user_id)
                .bind(scale_id)
                .execute(&mut *conn)
                .await
                .map_err(AliothError::from_sqlx)?;
        }
        None => {
            let code = consignment_code_tx(&mut *conn, consignment_id).await?;
            let scale_id: i64 = sqlx::query_scalar(sqls.insert_scalar)
                .bind(format!("{scalar_prefix}{code}"))
                .bind(notice)
                .bind(mark)
                .bind(user_id)
                .fetch_one(&mut *conn)
                .await
                .map_err(AliothError::from_sqlx)?;
            sqlx::query(sqls.set_column)
                .bind(scale_id)
                .bind(user_id)
                .bind(detail_id)
                .execute(&mut *conn)
                .await
                .map_err(AliothError::from_sqlx)?;
        }
    }
    Ok(())
}

/// 地点解析：`zc_id_place` id（数字直取）或名称首匹配；未命中 → `Validation`（fail-visible）。
async fn resolve_place_tx(
    conn: &mut PgConnection,
    spec: &str,
    field: &str,
) -> Result<i64, AliothError> {
    let raw = spec.trim();
    if let Ok(id) = raw.parse::<i64>() {
        if id > 0 {
            let exists: Option<i64> = sqlx::query_scalar(
                r#"SELECT id FROM "isahl"."zc_id_place" WHERE id = $1 AND deleted_at IS NULL LIMIT 1"#,
            )
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
            return exists.ok_or_else(|| AliothError::Validation {
                field: field.into(),
                message: format!("{field}: 地点 id {id} 不存在"),
            });
        }
    }
    let found: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM "isahl"."zc_id_place"
           WHERE notice = $1 AND deleted_at IS NULL ORDER BY id LIMIT 1"#,
    )
    .bind(raw)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;
    found.ok_or_else(|| AliothError::Validation {
        field: field.into(),
        message: format!("{field}: 找不到停靠行「{raw}」（zc_id_place 无同名地点）"),
    })
}

/// 起讫 → 停靠桥 `zc_id_prod-transport_rr_stop`（`ref_left` = 委托产品、`ref_right` = 停靠行、
/// `ck_category` = ST-DEPART/ST-ARRIVE、`"over-seq"` = 1/2）。
///
/// 唯一键 `uq_zc_id_prod-transport_rr_stop_ref_left_ref_right_qk_period`
/// = (`ref_left`, `ref_right`, COALESCE(`qk_period`,-1)) **不含 `ck_category`** ⇒
/// 同一产品上「地点」只能出现一行，「起讫同址」时两侧共用一行——故写入次序为
/// **地点优先**（先认领/复用该地点已占用的行并改判据，再清掉本侧指向旧地点的陈旧行），
/// 否则「把讫点改成起点」会撞唯一键（真库探针实测 23505，端点 500）。
/// 保证每侧至多一行（读侧按 `ck_category` 取值，多行会取到任意一行）。
async fn apply_stop_tx(
    conn: &mut PgConnection,
    consignment_id: i64,
    user_id: i64,
    side: StopSide,
    spec: &str,
) -> Result<(), AliothError> {
    let product_id = ensure_product_row_tx(&mut *conn, consignment_id, user_id).await?;
    let place_id = resolve_place_tx(&mut *conn, spec, side.field()).await?;
    let cate_id: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM "isahl"."zc_id_cate-traffic" WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(side.cate_code())
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;
    let cate_id = cate_id.ok_or_else(|| {
        AliothError::Internal(format!(
            "停靠类别缺失（zc_id_cate-traffic {}）——无法落起讫停靠桥",
            side.cate_code()
        ))
    })?;

    let own: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM "isahl"."zc_id_prod-transport_rr_stop"
           WHERE ref_left = $1 AND ck_category = $2 AND deleted_at IS NULL ORDER BY id LIMIT 1"#,
    )
    .bind(product_id)
    .bind(cate_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;

    let occupied: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM "isahl"."zc_id_prod-transport_rr_stop"
           WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL ORDER BY id LIMIT 1"#,
    )
    .bind(product_id)
    .bind(place_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;

    match (occupied, own) {
        // ① 地点已有行 → 认领（改判据为本侧）；本侧另有行指向旧地点则软删（防同侧双行）
        (Some(row_id), own) => {
            sqlx::query(
                r#"UPDATE "isahl"."zc_id_prod-transport_rr_stop"
                   SET ck_category = $1, ref_right = $2, notice = $3, "over-seq" = $4,
                       deleted_at = NULL, deleted_by_id = NULL,
                       updated_by_id = $5, updated_at = NOW()
                   WHERE id = $6"#,
            )
            .bind(cate_id)
            .bind(place_id)
            .bind(side.notice())
            .bind(side.over_seq())
            .bind(user_id)
            .bind(row_id)
            .execute(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
            if let Some(own_id) = own.filter(|own_id| *own_id != row_id) {
                sqlx::query(
                    r#"UPDATE "isahl"."zc_id_prod-transport_rr_stop"
                       SET deleted_at = NOW(), deleted_by_id = $1, updated_at = NOW() WHERE id = $2"#,
                )
                .bind(user_id)
                .bind(own_id)
                .execute(&mut *conn)
                .await
                .map_err(AliothError::from_sqlx)?;
            }
        }
        // ② 地点无行、本侧有行 → 改指向新地点
        (None, Some(own_id)) => {
            sqlx::query(
                r#"UPDATE "isahl"."zc_id_prod-transport_rr_stop"
                   SET ref_right = $1, notice = $2, "over-seq" = $3, updated_by_id = $4, updated_at = NOW()
                   WHERE id = $5"#,
            )
            .bind(place_id)
            .bind(side.notice())
            .bind(side.over_seq())
            .bind(user_id)
            .bind(own_id)
            .execute(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        }
        // ③ 全无 → 补建桥行（行码同 contract-writer `STOP-{product_code}-{D|A}`）
        (None, None) => {
            let code = consignment_code_tx(&mut *conn, consignment_id).await?;
            sqlx::query(
                r#"INSERT INTO "isahl"."zc_id_prod-transport_rr_stop"
                   (code, notice, ref_left, ref_right, ck_category, "over-seq", created_by_id)
                   VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING"#,
            )
            .bind(format!("STOP-PRD-{code}-{}", side.tag()))
            .bind(side.notice())
            .bind(product_id)
            .bind(place_id)
            .bind(cate_id)
            .bind(side.over_seq())
            .bind(user_id)
            .execute(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        }
    }
    Ok(())
}

/// 时间入参解析（+08 本地 → UTC），同本文件 `create_full` 的 `parse_local`
fn parse_local_ts(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let t = s.trim();
    chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M")
        .or_else(|_| {
            chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d")
                .map(|d| d.and_time(chrono::NaiveTime::MIN))
        })
        .ok()
        .map(|n| n.and_utc() - chrono::Duration::hours(8))
}

/// 预计提货/送达 → 委托产品 `qk_period` → `zc_id_segm-date.date_st`/`date_ed`
/// （读侧 `pickup_display`/`eta_display` 取该时段）。只覆盖**传入**的一侧。
async fn apply_period_tx(
    conn: &mut PgConnection,
    consignment_id: i64,
    user_id: i64,
    pickup_time: Option<&str>,
    eta: Option<&str>,
) -> Result<(), AliothError> {
    let pickup_ts = pickup_time
        .filter(|s| !s.trim().is_empty())
        .map(parse_local_ts);
    let eta_ts = eta.filter(|s| !s.trim().is_empty()).map(parse_local_ts);
    if matches!(pickup_ts, Some(None)) {
        return Err(AliothError::Validation {
            field: "pickup_time".into(),
            message: "预计提货格式非法（接受 YYYY-MM-DD 或 YYYY-MM-DDTHH:MM）".into(),
        });
    }
    if matches!(eta_ts, Some(None)) {
        return Err(AliothError::Validation {
            field: "eta".into(),
            message: "预计送达格式非法（接受 YYYY-MM-DD 或 YYYY-MM-DDTHH:MM）".into(),
        });
    }
    let (pickup_ts, eta_ts) = (pickup_ts.flatten(), eta_ts.flatten());
    if pickup_ts.is_none() && eta_ts.is_none() {
        return Ok(());
    }

    let product_id = ensure_product_row_tx(&mut *conn, consignment_id, user_id).await?;
    let cur: Option<i64> = sqlx::query_scalar(
        r#"SELECT qk_period FROM "isahl"."zc_id_prod-freight_road-sales" WHERE id = $1"#,
    )
    .bind(product_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?
    .flatten();

    match cur {
        Some(seg_id) => {
            sqlx::query(
                r#"UPDATE "isahl"."zc_id_segm-date"
                   SET date_st = COALESCE($1, date_st), date_ed = COALESCE($2, date_ed),
                       updated_by_id = $3, updated_at = NOW()
                   WHERE id = $4"#,
            )
            .bind(pickup_ts)
            .bind(eta_ts)
            .bind(user_id)
            .bind(seg_id)
            .execute(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        }
        None => {
            let code = consignment_code_tx(&mut *conn, consignment_id).await?;
            let seg_id: i64 = sqlx::query_scalar(
                r#"INSERT INTO "isahl"."zc_id_segm-date" (code, notice, date_st, date_ed, created_by_id)
                   VALUES ($1, $2, $3, $4, $5) RETURNING id"#,
            )
            .bind(format!("PERIOD-{code}"))
            .bind("预计提货-预计送达")
            .bind(pickup_ts)
            .bind(eta_ts)
            .bind(user_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
            sqlx::query(
                r#"UPDATE "isahl"."zc_id_prod-freight_road-sales"
                   SET qk_period = $1, updated_by_id = $2, updated_at = NOW() WHERE id = $3"#,
            )
            .bind(seg_id)
            .bind(user_id)
            .bind(product_id)
            .execute(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        }
    }
    Ok(())
}

/// 承运商 → 委托产品 `"fk_subj-provider"`（读侧 `carrier_name` 的唯一结构来源）。
async fn apply_carrier_tx(
    conn: &mut PgConnection,
    consignment_id: i64,
    user_id: i64,
    spec: &str,
) -> Result<(), AliothError> {
    let raw = spec.trim();
    let subject_id: Option<i64> = match raw.parse::<i64>() {
        Ok(id) if id > 0 => sqlx::query_scalar(
            r#"SELECT id FROM "isahl"."zc_id_subjects" WHERE id = $1 AND deleted_at IS NULL LIMIT 1"#,
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?,
        _ => sqlx::query_scalar(
            r#"SELECT id FROM "isahl"."zc_id_subjects"
               WHERE notice = $1 AND deleted_at IS NULL ORDER BY id LIMIT 1"#,
        )
        .bind(raw)
        .fetch_optional(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?,
    };
    let subject_id = subject_id.ok_or_else(|| AliothError::Validation {
        field: "carrier".into(),
        message: format!("carrier: 找不到承运商主体「{raw}」"),
    })?;
    let product_id = ensure_product_row_tx(&mut *conn, consignment_id, user_id).await?;
    sqlx::query(
        r#"UPDATE "isahl"."zc_id_prod-freight_road-sales"
           SET "fk_subj-provider" = $1, updated_by_id = $2, updated_at = NOW() WHERE id = $3"#,
    )
    .bind(subject_id)
    .bind(user_id)
    .bind(product_id)
    .execute(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(())
}

/// **委托编辑的结构写路单一实现**（`PUT /service/transport-dispatch/consignments/{id}`）：
/// 把编辑表单的业务字段落到结构载体（明细 / 停靠桥 / 时段 / 标量），`comments` 仅存展示摘要。
///
/// 事务由调用方管理（同 `create_full` 约定）；`input.is_empty()` 由调用方短路。
/// 幂等：全部「先查后写」，重复保存不增生结构行；前置缺失显式失败（fail-visible）。
pub async fn update_consignment_structures_tx(
    conn: &mut PgConnection,
    consignment_id: i64,
    input: &UpdateStructuresInput,
    user_id: i64,
) -> Result<(), AliothError> {
    // 主表存在性（不存在即 404 语义，与其他字段写路一致）
    let exists: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "isahl"."zc_id_orde-land" WHERE id = $1 AND deleted_at IS NULL)"#,
    )
    .bind(consignment_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;
    if !exists {
        return Err(AliothError::NotFound(format!(
            "委托 {consignment_id} 不存在或已删除"
        )));
    }

    if let Some(cargo) = input
        .cargo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let detail_id = ensure_detail_row_tx(&mut *conn, consignment_id, user_id).await?;
        sqlx::query(
            r#"UPDATE "isahl"."zc_id_deta-trade_order"
               SET notice = $1, comments = $1, updated_by_id = $2, updated_at = NOW()
               WHERE id = $3"#,
        )
        .bind(cargo)
        .bind(user_id)
        .bind(detail_id)
        .execute(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?;
    }
    if let Some(cbm) = input.cbm {
        apply_detail_scalar_tx(
            &mut *conn,
            consignment_id,
            user_id,
            &DETAIL_SCALAR_VOLUME,
            "VOL-",
            format!("{cbm} m³"),
            cbm,
        )
        .await?;
    }
    if let Some(price) = input.price {
        apply_detail_scalar_tx(
            &mut *conn,
            consignment_id,
            user_id,
            &DETAIL_SCALAR_PRICE,
            "PRC-",
            format!("{price} 元/吨"),
            price,
        )
        .await?;
    }
    // 货量（吨）：结构真值按**入参原值**落库（MUST NOT 取整——`mark` 为 numeric(30,10)，
    // 旧 `identity-org` 旁路的 `ROUND` 会篡改货量并与 notice 原文自相矛盾）
    if let Some(weight_ton) = input.weight_ton {
        apply_detail_scalar_tx(
            &mut *conn,
            consignment_id,
            user_id,
            &DETAIL_SCALAR_WEIGHT,
            "WT-",
            format!("{weight_ton}吨"),
            weight_ton,
        )
        .await?;
    }
    // 金额（元）：按分保留两位（与建单写路 `create_full` 同口径）
    if let Some(amount) = input.amount {
        let amount = (amount * 100.0).round() / 100.0;
        apply_detail_scalar_tx(
            &mut *conn,
            consignment_id,
            user_id,
            &DETAIL_SCALAR_AMOUNT,
            "AMT-",
            format!("¥{amount:.2}"),
            amount,
        )
        .await?;
    }
    if let Some(origin) = input
        .origin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        apply_stop_tx(
            &mut *conn,
            consignment_id,
            user_id,
            StopSide::Origin,
            origin,
        )
        .await?;
    }
    if let Some(dest) = input
        .dest
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        apply_stop_tx(&mut *conn, consignment_id, user_id, StopSide::Dest, dest).await?;
    }
    if input.pickup_time.is_some() || input.eta.is_some() {
        apply_period_tx(
            &mut *conn,
            consignment_id,
            user_id,
            input.pickup_time.as_deref(),
            input.eta.as_deref(),
        )
        .await?;
    }
    if let Some(carrier) = input
        .carrier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        apply_carrier_tx(&mut *conn, consignment_id, user_id, carrier).await?;
    }

    // 大委托编辑 → 小委托共享字段同步：拆分出来的小委托继承货描/起讫/时段；
    // 货量/单价/金额是分配口径，MUST NOT 覆盖（各子单独立）。
    sync_child_consignments_shared_tx(&mut *conn, consignment_id, input, user_id).await?;
    Ok(())
}

/// 同步大委托 → 子委托（`SPL-%` 父子桥，递归）的共享字段。
///
/// 只同步货描 / 起讫 / 服务时段；货量、单价、金额、承运商不同步。
async fn sync_child_consignments_shared_tx(
    conn: &mut PgConnection,
    parent_id: i64,
    input: &UpdateStructuresInput,
    user_id: i64,
) -> Result<(), AliothError> {
    let children: Vec<i64> = sqlx::query_scalar(
        r#"WITH RECURSIVE ch AS (
               SELECT d.ref_left AS id
               FROM "isahl"."zc_id_order_rr_demand" d
               WHERE d.ref_right = $1 AND d.deleted_at IS NULL AND d.code LIKE 'SPL-%'
               UNION ALL
               SELECT d2.ref_left
               FROM "isahl"."zc_id_order_rr_demand" d2
               JOIN ch ON d2.ref_right = ch.id
               WHERE d2.deleted_at IS NULL AND d2.code LIKE 'SPL-%'
           )
           SELECT id FROM ch"#,
    )
    .bind(parent_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)?;
    if children.is_empty() {
        return Ok(());
    }

    if let Some(cargo) = input
        .cargo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        for child in &children {
            let detail_id = ensure_detail_row_tx(&mut *conn, *child, user_id).await?;
            sqlx::query(
                r#"UPDATE "isahl"."zc_id_deta-trade_order"
                   SET notice = $1, comments = $1, updated_by_id = $2, updated_at = NOW()
                   WHERE id = $3"#,
            )
            .bind(cargo)
            .bind(user_id)
            .bind(detail_id)
            .execute(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        }
    }
    if let Some(origin) = input
        .origin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        for child in &children {
            apply_stop_tx(&mut *conn, *child, user_id, StopSide::Origin, origin).await?;
        }
    }
    if let Some(dest) = input
        .dest
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        for child in &children {
            apply_stop_tx(&mut *conn, *child, user_id, StopSide::Dest, dest).await?;
        }
    }
    if input.pickup_time.is_some() || input.eta.is_some() {
        // 时段与大委托同源：子委托产品直接复用大委托产品的 `qk_period` 行
        // （拆单时即如此；编辑后继续指向同一行，避免同源日期多行漂移）。
        let parent_period: Option<i64> = sqlx::query_scalar(
            r#"SELECT qk_period FROM "isahl"."zc_id_prod-freight_road-sales"
               WHERE fk_previous = $1 AND deleted_at IS NULL AND code LIKE 'PRD-%'
                 AND qk_period IS NOT NULL
               ORDER BY id LIMIT 1"#,
        )
        .bind(parent_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?
        .flatten();
        if let Some(period_id) = parent_period {
            sqlx::query(
                r#"UPDATE "isahl"."zc_id_prod-freight_road-sales"
                   SET qk_period = $1, updated_by_id = $2, updated_at = NOW()
                   WHERE fk_previous = ANY($3) AND deleted_at IS NULL AND code LIKE 'PRD-%'"#,
            )
            .bind(period_id)
            .bind(user_id)
            .bind(&children)
            .execute(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        }
    }
    Ok(())
}

/// 给**任意锚点**挂「装载包装产品 + 货描标签」链（用户 2026-10-13 裁决：货物描述挂链、不以 `comments`
/// 等自由文本列承载）。与委托创建链（Step 4b/5c）**同表同跳**，仅装载包装产品的 `fk_previous` 锚点不同：
///
/// - `anchor_id`：装载包装产品 `fk_previous`（委托单 id 或**合同 id**）
/// - `code` / `notice`：装载包装产品码与展示名（合同侧 = `LDG-CT-{合同码}` / 建单所选货描名）
/// - `tag_id`：货描标签 id（`zc_id_tags-retail-description.id`）
///
/// 约束：
/// - 坐标三元组经 `coords::resolve_coords(WriterDk::LoadingPackage)` 静态绑定解析（§6.12/§4.3.3，禁硬编码 ZUID）；
/// - 装载包装属**交易域（GC/FJA）**⇒ 该轴的 resolve 只在平台 writer 内进行（ns 服务不得自行解析该轴，
///   判据 ns 服务粒度：service 只能 resolve 其声明表所属轴）——故合同侧建链经本函数单源落地；
/// - `anchor_id` 的表属语义由调用方保证（委托链传委托 id、合同链传合同 id），本函数不做锚点校验。
pub async fn write_goods_tag_chain_tx(
    conn: &mut sqlx::PgConnection,
    anchor_id: i64,
    code: &str,
    notice: &str,
    tag_id: i64,
    actor_user_id: i64,
) -> Result<i64, sqlx::Error> {
    let (dk_scene, dk_factor, dk_function) =
        crate::coords::resolve_coords(conn, crate::coords::WriterDk::LoadingPackage).await?;
    let loading_product_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_prod-loading-request"
           (id, code, notice, fk_previous, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7)
           RETURNING id"#,
    )
    .bind(code)
    .bind(notice)
    .bind(anchor_id)
    .bind(actor_user_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query(
        r#"INSERT INTO "isahl"."zc_id_prod-loading_r_description"
           (id, code, ref_left, ref_right, created_by_id)
           VALUES (isahl.gen_next_uid(356), $1, $2, $3, $4)"#,
    )
    .bind(format!("GT-{code}-{tag_id}"))
    .bind(loading_product_id)
    .bind(tag_id)
    .bind(actor_user_id)
    .execute(&mut *conn)
    .await?;
    Ok(loading_product_id)
}

#[cfg(test)]
mod party_match_tests {
    use super::*;

    fn row(rel_id: i64, contract_id: i64, region: Option<&str>, valid: bool) -> ExecRow {
        ExecRow {
            rel_id,
            contract_id,
            region: region.map(str::to_string),
            valid,
        }
    }

    #[test]
    fn region_marker_parses_semicolon_segments() {
        assert_eq!(
            comments_marker(Some("region=CN-EAST;price=88.5"), "region="),
            Some("CN-EAST".to_string())
        );
        assert_eq!(comments_marker(Some("price=1"), "region="), None);
        assert_eq!(comments_marker(Some("region="), "region="), None);
        assert_eq!(comments_marker(None, "region="), None);
    }

    #[test]
    fn signatory_short_circuits_even_with_exec_list() {
        let chain = vec![(1, None)];
        let d = decide_party_match(&chain, true, Some(1), &[]);
        assert_eq!(d, PartyMatchDecision::Signatory);
    }

    #[test]
    fn no_exec_list_is_legacy_non_party() {
        let chain = vec![(1, None)];
        let d = decide_party_match(&chain, false, None, &[]);
        assert_eq!(d, PartyMatchDecision::NoAuthorizationMode);
    }

    #[test]
    fn unauthorized_and_expired_and_region_mismatch_reasons() {
        let chain = vec![(1, None)];
        assert_eq!(
            decide_party_match(&chain, false, Some(1), &[]),
            PartyMatchDecision::Rejected("未授权")
        );
        assert_eq!(
            decide_party_match(&chain, false, Some(1), &[row(9, 1, None, false)]),
            PartyMatchDecision::Rejected("授权已过期或未生效")
        );
        // 授权行 region=R，订单（合同）无区域标记 → 区域专属授权不适用
        assert_eq!(
            decide_party_match(&chain, false, Some(1), &[row(9, 1, Some("R"), true)]),
            PartyMatchDecision::Rejected("授权区域与合同区域不匹配")
        );
    }

    #[test]
    fn batch_list_narrows_framework_authorization() {
        // 批次 2 挂框架 1；批次只授权 S2（行 20），框架授权 S1（行 10）。
        // S1 在批次下单：批次有自有名单 ⇒ 框架行不参与 ⇒ 未授权（spec 批次收窄场景）。
        let chain = vec![(2, None), (1, None)];
        let rows = vec![row(10, 1, None, true)];
        assert_eq!(
            decide_party_match(&chain, false, Some(2), &rows),
            PartyMatchDecision::Rejected("未授权")
        );
        // S2：批次行命中 ⇒ kind=batch
        let rows = vec![row(10, 1, None, true), row(20, 2, None, true)];
        let d = decide_party_match(&chain, false, Some(2), &rows);
        match d {
            PartyMatchDecision::Matched(a) => {
                assert_eq!(a.authorization_id, 20);
                assert_eq!(a.kind, PartyAuthorizationKind::Batch);
            }
            other => panic!("应命中批次授权: {other:?}"),
        }
        // 批次无名单 ⇒ 回退框架 ⇒ kind=framework
        let d = decide_party_match(&chain, false, Some(1), &rows);
        match d {
            PartyMatchDecision::Matched(a) => {
                assert_eq!(a.authorization_id, 10);
                assert_eq!(a.kind, PartyAuthorizationKind::Framework);
            }
            other => panic!("应回退框架授权: {other:?}"),
        }
    }

    #[test]
    fn region_specific_beats_all_region() {
        let chain = vec![(1, Some("region=R".to_string()))];
        let rows = vec![row(10, 1, None, true), row(11, 1, Some("R"), true)];
        match decide_party_match(&chain, false, Some(1), &rows) {
            PartyMatchDecision::Matched(a) => {
                assert_eq!(a.authorization_id, 11, "区域专属授权 MUST 优先");
                assert_eq!(a.kind, PartyAuthorizationKind::Framework);
            }
            other => panic!("应命中区域专属授权: {other:?}"),
        }
        // 订单区域不同 ⇒ 区域专属行不适用，回落全区域行
        let chain = vec![(1, Some("region=S".to_string()))];
        match decide_party_match(&chain, false, Some(1), &rows) {
            PartyMatchDecision::Matched(a) => assert_eq!(a.authorization_id, 10),
            other => panic!("应回落全区域授权: {other:?}"),
        }
    }
}
