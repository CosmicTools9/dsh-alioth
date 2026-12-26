//! 运输产品行写件（`zc_id_prod-freight_road-{sales,purchase}`）。
//!
//! 主产品与镜像产品同构——族由 `is_sales` 定，主体对由调用方给定（镜像 = 相反族 + **互换后的主体对**）；
//! 业务组装（标量创建、合同桥路由、业务校验）留在 ns；起讫桥 `rr_stop` 由本 crate 的
//! `insert_product_stops_tx` 单源承载（各链共用，禁第二份同语义 SQL）。

use sqlx::PgConnection;

use common::AliothError;
use trigger_registry::lifecycle::derive_form_type;

use crate::models::{ContractProductInput, ProductPairInput, ProductRowInput};

/// 产品叶表族（编译期固化；族码由调用方白名单校验）
fn product_insert_sql(family: &str, is_sales: bool) -> &'static str {
    match (family, is_sales) {
        ("rail", true) => SALES_INSERT_RAIL,
        ("rail", false) => PURCHASE_INSERT_RAIL,
        (_, true) => SALES_INSERT_ROAD,
        (_, false) => PURCHASE_INSERT_ROAD,
    }
}

const SALES_INSERT_ROAD: &str = r#"INSERT INTO "isahl"."zc_id_prod-freight_road-sales"
   (id, code, notice, comments, "fk_subj-demand", "fk_subj-provider",
    fk_line, "ck_vehicle-form", fk_previous, dk_scene, dk_factor, dk_function,
    qk_price, qk_w_lading, qk_period, "_f_", "_t_", created_by_id,
    ak_permit_user, ak_access_user)
   VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7, $8,
           (SELECT id FROM "isahl"."zc_id_scene" WHERE code = $9 LIMIT 1),
           (SELECT id FROM "isahl"."zc_id_factor" WHERE code = $10 LIMIT 1),
           (SELECT id FROM "isahl"."zc_id_function" WHERE code = $11 LIMIT 1),
           $12, $13, $14, $15, $16, $17, ARRAY[$17]::bigint[], ARRAY[$17]::bigint[])
   RETURNING id"#;

const SALES_INSERT_RAIL: &str = r#"INSERT INTO "isahl"."zc_id_prod-freight_rail-sales"
   (id, code, notice, comments, "fk_subj-demand", "fk_subj-provider",
    fk_line, "ck_vehicle-form", fk_previous, dk_scene, dk_factor, dk_function,
    qk_price, qk_w_lading, qk_period, "_f_", "_t_", created_by_id,
    ak_permit_user, ak_access_user)
   VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7, $8,
           (SELECT id FROM "isahl"."zc_id_scene" WHERE code = $9 LIMIT 1),
           (SELECT id FROM "isahl"."zc_id_factor" WHERE code = $10 LIMIT 1),
           (SELECT id FROM "isahl"."zc_id_function" WHERE code = $11 LIMIT 1),
           $12, $13, $14, $15, $16, $17, ARRAY[$17]::bigint[], ARRAY[$17]::bigint[])
   RETURNING id"#;

const PURCHASE_INSERT_ROAD: &str = r#"INSERT INTO "isahl"."zc_id_prod-freight_road-purchase"
   (id, code, notice, comments, "fk_subj-demand", "fk_subj-provider",
    fk_line, "ck_vehicle-form", fk_previous, dk_scene, dk_factor, dk_function,
    qk_price, qk_w_lading, qk_period, "_f_", "_t_", created_by_id,
    ak_permit_user, ak_access_user)
   VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7, $8,
           (SELECT id FROM "isahl"."zc_id_scene" WHERE code = $9 LIMIT 1),
           (SELECT id FROM "isahl"."zc_id_factor" WHERE code = $10 LIMIT 1),
           (SELECT id FROM "isahl"."zc_id_function" WHERE code = $11 LIMIT 1),
           $12, $13, $14, $15, $16, $17, ARRAY[$17]::bigint[], ARRAY[$17]::bigint[])
   RETURNING id"#;

const PURCHASE_INSERT_RAIL: &str = r#"INSERT INTO "isahl"."zc_id_prod-freight_rail-purchase"
   (id, code, notice, comments, "fk_subj-demand", "fk_subj-provider",
    fk_line, "ck_vehicle-form", fk_previous, dk_scene, dk_factor, dk_function,
    qk_price, qk_w_lading, qk_period, "_f_", "_t_", created_by_id,
    ak_permit_user, ak_access_user)
   VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7, $8,
           (SELECT id FROM "isahl"."zc_id_scene" WHERE code = $9 LIMIT 1),
           (SELECT id FROM "isahl"."zc_id_factor" WHERE code = $10 LIMIT 1),
           (SELECT id FROM "isahl"."zc_id_function" WHERE code = $11 LIMIT 1),
           $12, $13, $14, $15, $16, $17, ARRAY[$17]::bigint[], ARRAY[$17]::bigint[])
   RETURNING id"#;

/// 产品编号唯一性（软删不计；两个产品叶表并查）。
///
/// `code` 是 `resolve_contract_product_ids_tx`（删除级联）与 `sync_auto_product_code_tx`（改号同步）
/// 的**身份键**——同叶表出现同码产品会让解析命中错行/多行，故与合约 code 同口径：应用层查重、
/// 软删不计、DB 无唯一索引（模型中心通道）。
/// 占用探针（bool 形态）：同查重口径，供调用方在撞码前顺延判别（consignment-writer 兜底单号防撞）。
pub async fn is_product_code_taken_tx(
    conn: &mut PgConnection,
    code: &str,
) -> Result<bool, AliothError> {
    sqlx::query_scalar(
        r#"SELECT EXISTS (
             SELECT 1 FROM "isahl"."zc_id_prod-freight_road-sales"
              WHERE code = $1 AND deleted_at IS NULL
             UNION ALL
             SELECT 1 FROM "isahl"."zc_id_prod-freight_road-purchase"
              WHERE code = $1 AND deleted_at IS NULL
             UNION ALL
             SELECT 1 FROM "isahl"."zc_id_prod-freight_rail-sales"
              WHERE code = $1 AND deleted_at IS NULL
             UNION ALL
             SELECT 1 FROM "isahl"."zc_id_prod-freight_rail-purchase"
              WHERE code = $1 AND deleted_at IS NULL
           )"#,
    )
    .bind(code)
    .fetch_one(&mut *conn)
    .await
    .map_err(AliothError::from_sqlx)
}

async fn ensure_product_code_unique_tx(
    conn: &mut PgConnection,
    code: &str,
) -> Result<(), AliothError> {
    if is_product_code_taken_tx(conn, code).await? {
        return Err(AliothError::Validation {
            field: "code".into(),
            message: format!("PRODUCT_CODE_TAKEN: 产品编号 {code} 已存在"),
        });
    }
    Ok(())
}

/// 单张产品行落库。返回产品 id。
///
/// `_f_`/`_t_` 经 `derive_form_type` 从 `fn_code` 派生绑定（单一派生源，调用方不传形态字面量）；
/// 写入前按 `code` 查重（[`ensure_product_code_unique_tx`]）。
pub async fn insert_product_row_tx(
    conn: &mut PgConnection,
    input: &ProductRowInput<'_>,
) -> Result<i64, AliothError> {
    insert_product_row_family_tx(conn, input, "road").await
}

/// 同 [`insert_product_row_tx`]，但按族落叶表（`road` / `rail`）。
///
/// 族只决定叶表名；列集合与形态派生完全一致。调用方 MUST 先白名单校验族码。
pub async fn insert_product_row_family_tx(
    conn: &mut PgConnection,
    input: &ProductRowInput<'_>,
    family: &str,
) -> Result<i64, AliothError> {
    ensure_product_code_unique_tx(conn, input.code).await?;
    let (form, tier) = derive_form_type(input.fn_code).ok_or_else(|| AliothError::Validation {
        field: "fnCode".into(),
        message: format!(
            "职能码 {} 无法派生 _f_/_t_（须为 !./!_/↑./↑_/↓./↓_ 六前缀之一）",
            input.fn_code
        ),
    })?;

    let sql = product_insert_sql(family, input.is_sales);
    let id: i64 = sqlx::query_scalar(sql)
        .bind(input.code)
        .bind(input.notice)
        .bind(input.comments)
        .bind(input.demand_subject)
        .bind(input.provider_subject)
        .bind(input.line_id)
        .bind(input.vehicle_form_id)
        .bind(input.previous_id)
        .bind(input.scene_code)
        .bind(input.factor_code)
        .bind(input.fn_code)
        .bind(input.price_id)
        .bind(input.weight_id)
        .bind(input.period_id)
        .bind(form)
        .bind(tier)
        .bind(input.user_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(id)
}

/// 合同驱动的运输产品**组装写件**（单一实现）：产品行 + 起讫桥 ×2 + 合同桥（按方向/形态路由）。
///
/// 业务校验（地点存在性）、标量创建与时段派生留在调用方；本函数只承载可静态判定的写件，
/// 保证产品 `code` 约定、起讫桥形态与桥路由在跨 ns 单源。
pub async fn create_contract_transport_product_tx(
    conn: &mut PgConnection,
    input: &ContractProductInput<'_>,
) -> Result<i64, AliothError> {
    let product_code = format!("PRD-{}", input.contract_code);
    let product_id = insert_product_row_tx(
        conn,
        &ProductRowInput {
            is_sales: input.is_sales,
            code: &product_code,
            notice: input.notice,
            comments: input.comments,
            demand_subject: input.demand_subject,
            provider_subject: input.provider_subject,
            line_id: Some(input.line_id),
            vehicle_form_id: input.vehicle_form_id,
            price_id: input.price_id,
            weight_id: input.weight_id,
            period_id: input.period_id,
            previous_id: None,
            fn_code: input.fn_code,
            scene_code: input.scene_code,
            factor_code: input.factor_code,
            user_id: input.user_id,
        },
    )
    .await?;

    // 起讫桥（rr_stop：ref_left=产品, ref_right=场所, ck_category=出发/到达）
    insert_product_stops_tx(
        conn,
        product_id,
        &product_code,
        Some(input.origin_place_id),
        Some(input.dest_place_id),
        input.user_id,
    )
    .await?;

    // 合同桥挂接（销售 framework→goods / 销售 order→deal / 采购→demand）
    let bridge_sql = if input.is_sales && !input.is_order {
        BRIDGE_GOODS
    } else if input.is_sales {
        BRIDGE_DEAL
    } else {
        BRIDGE_DEMAND
    };
    sqlx::query(bridge_sql)
        .bind(input.contract_id)
        .bind(product_id)
        .bind(input.user_id)
        // 桥行金额回写：价 = 产品单价标量、量 = 产品货量标量（可能为 None）
        .bind(input.price_id)
        .bind(input.weight_id)
        .bind(input.valid_segm_id)
        .execute(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?;

    Ok(product_id)
}

const STOP_INSERT: &str = r#"INSERT INTO "isahl"."zc_id_prod-transport_rr_stop"
   (id, code, ref_left, ref_right, ck_category, created_by_id)
   SELECT isahl.gen_next_uid(364), $1, $2, $3,
          (SELECT id FROM "isahl"."zc_id_cate-traffic" WHERE code = $4 LIMIT 1),
          $5
   ON CONFLICT DO NOTHING"#;

/// 本产品既有起讫停靠活行现状（`ck_category` 短码 + 地点 id）——判「是否需要重写」用。
const STOP_CURRENT: &str = r#"SELECT ct.code, s.ref_right
   FROM "isahl"."zc_id_prod-transport_rr_stop" s
   JOIN "isahl"."zc_id_cate-traffic" ct ON ct.id = s.ck_category
  WHERE s.ref_left = $1 AND s.deleted_at IS NULL
    AND ct.code IN ('ST-DEPART', 'ST-ARRIVE')"#;

/// 软删本产品**目标类别**的既有起讫停靠活行（重写前置；部分唯一索引 `WHERE deleted_at IS NULL`
/// ⇒ 软删后重插不撞键）。**只限目标类别**：调用方只给起点时 MUST NOT 顺带删掉既有讫点行。
/// 未出现在目标类别集合的历史行（异常数据）一律不动。
const STOP_RETIRE: &str = r#"UPDATE "isahl"."zc_id_prod-transport_rr_stop"
   SET deleted_at = NOW(), deleted_by_id = $2
   WHERE ref_left = $1 AND deleted_at IS NULL
     AND ck_category IN (SELECT id FROM "isahl"."zc_id_cate-traffic" WHERE code = ANY($3))"#;

/// 为运输产品写起讫停靠桥 ×2（起 = `ST-DEPART` / 讫 = `ST-ARRIVE`）。
///
/// 产品写件单源——合同驱动（`create_contract_transport_product_tx`）、委托富链
/// （`consignment-writer`）、询价/报价/成交（`transport-dispatch procure`）共用；
/// 桥 `code` 由产品 code 派生（`STOP-{product_code}-D/-A`，与既有 `STOP-PRD-*` 约定同构），
/// 各 ns MUST NOT 保留同语义的第二份 SQL（`REUSE_FIRST_SPEC`）。
/// 地点缺失（`None` / 非正）即跳过、不报错（对齐既有「无站点则跳过」风格）。
///
/// **幂等 = 按类别 upsert**（2026-09-27，fix-inquiry-reentry-upsert）：目标集与现状不一致时，
/// 先软删本产品既有起讫活行再按目标集重写 —— 同 `(ref_left, ck_category)` 恒至多一行**活行**
/// 且指向新地点（改起讫即生效，条数不变）；目标集与现状一致时不写（零 churn）。
/// 旧实现只有 `ON CONFLICT DO NOTHING`（唯一键
/// `uq_zc_id_prod-transport_rr_stop_ref_left_ref_right_qk_period` = (ref_left, ref_right,
/// COALESCE(qk_period,-1))，**不含 ck_category**）⇒ 重放/改地点时**静默保留旧值**，调用方误以为已改。
/// 同址（origin == dest）仍只留 1 行：第二条 INSERT 撞唯一键由 `ON CONFLICT DO NOTHING` 吞并
/// （直发/委托链从 `over-seq` 全 NULL 的产品停靠桥解析起讫时实测同址）。
pub async fn insert_product_stops_tx(
    conn: &mut PgConnection,
    product_id: i64,
    product_code: &str,
    origin_place_id: Option<i64>,
    dest_place_id: Option<i64>,
    user_id: i64,
) -> Result<(), AliothError> {
    let targets: Vec<(&str, &str, i64)> = [
        ("D", "ST-DEPART", origin_place_id),
        ("A", "ST-ARRIVE", dest_place_id),
    ]
    .into_iter()
    .filter_map(|(suffix, cate, place)| place.filter(|pid| *pid > 0).map(|pid| (suffix, cate, pid)))
    .collect();
    if targets.is_empty() {
        return Ok(());
    }
    let current: Vec<(String, Option<i64>)> = sqlx::query_as(STOP_CURRENT)
        .bind(product_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?;
    // 变更判据 = **目标类别**的值变了或缺行；非目标类别的既有行既不参与判定也不被删
    // （「只给起点」的调用 MUST NOT 动既有讫点行——见 `wz-transport-stop-bridge::stop-bridge-writer-upsert` 场景）。
    let changed = targets.iter().any(|(_, cate, place)| {
        match current.iter().find(|(code, _)| code == cate) {
            Some((_, cur)) => *cur != Some(*place),
            None => true,
        }
    });
    if !changed {
        return Ok(());
    }
    let retire_cates: Vec<String> = targets.iter().map(|(_, c, _)| (*c).to_string()).collect();
    sqlx::query(STOP_RETIRE)
        .bind(product_id)
        .bind(user_id)
        .bind(&retire_cates)
        .execute(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?;
    for (suffix, cate_code, place_id) in targets {
        sqlx::query(STOP_INSERT)
            .bind(format!("STOP-{product_code}-{suffix}"))
            .bind(product_id)
            .bind(place_id)
            .bind(cate_code)
            .bind(user_id)
            .execute(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
    }
    Ok(())
}

// 桥行金额回写（2026-09-14）：`qk_price`/`qk_qty` = 产品 `qk_price` / `qk_w_lading` 标量 id。
// 台账总额口径 = `SUM(rr_matter.qk_qty × qk_price)`，桥行两列为空会使「仅自动产品」的合同金额恒 0
// （实测：产品价 ¥230 而合同总额 ¥0）；回写后两条读径同源自洽。
const BRIDGE_GOODS: &str = r#"INSERT INTO "isahl"."zc_id_contract_rr_goods"
   (ref_left, ref_right, code, notice, qk_price, qk_qty, qk_period, created_by_id)
   VALUES ($1, $2, 'GOODS', '标的产品（自动创建）', $4, $5, $6, $3)"#;

const BRIDGE_DEAL: &str = r#"INSERT INTO "isahl"."zc_id_contract_rr_deal"
   (ref_left, ref_right, code, notice, qk_price, qk_qty, qk_period, created_by_id)
   VALUES ($1, $2, 'DEAL', '成交产品（自动创建）', $4, $5, $6, $3)"#;

const BRIDGE_DEMAND: &str = r#"INSERT INTO "isahl"."zc_id_contract_rr_demand"
   (ref_left, ref_right, code, notice, qk_price, qk_qty, qk_period, created_by_id)
   VALUES ($1, $2, 'DEMAND', '规范需求（自动创建）', $4, $5, $6, $3)"#;

/// 运输产品**成对**落库（一式两份）：主产品（`is_sales` 定族）+ 镜像产品（相反族、`{code}-R`），
/// **买卖主体对不互换**（同交易双账本，2026-09-17 裁决）、同线路/标量，各自 `fk_previous` 挂各自单据。返回 `(主产品 id, 镜像产品 id)`。
pub async fn insert_product_pair_tx(
    conn: &mut PgConnection,
    input: &ProductPairInput<'_>,
) -> Result<(i64, i64), AliothError> {
    insert_product_pair_family_tx(conn, input, "road").await
}

/// 同 [`insert_product_pair_tx`]，按族落叶表（`road` / `rail`）。
///
/// 主/镜像两行同族（方向相反）；调用方 MUST 先白名单校验族码。
pub async fn insert_product_pair_family_tx(
    conn: &mut PgConnection,
    input: &ProductPairInput<'_>,
    family: &str,
) -> Result<(i64, i64), AliothError> {
    let main_id = insert_product_row_family_tx(
        conn,
        &ProductRowInput {
            is_sales: input.is_sales,
            code: input.code,
            notice: input.notice,
            comments: input.comments,
            demand_subject: input.demand_subject,
            provider_subject: input.provider_subject,
            line_id: input.line_id,
            vehicle_form_id: input.vehicle_form_id,
            price_id: input.price_id,
            weight_id: input.weight_id,
            period_id: input.period_id,
            previous_id: input.previous_main,
            fn_code: input.fn_code,
            scene_code: input.scene_code,
            factor_code: input.factor_code,
            user_id: input.user_id,
        },
        family,
    )
    .await?;

    let mirror_code = format!("{}-R", input.code);
    let mirror_id = insert_product_row_family_tx(
        conn,
        &ProductRowInput {
            is_sales: !input.is_sales,
            code: &mirror_code,
            notice: input.mirror_notice.unwrap_or(input.notice),
            comments: input.mirror_comments.unwrap_or(input.comments),
            // 同交易双账本（2026-09-17 裁决）：产品主体对**不互换**——镜像产品 = 同一交易
            // 的对方账本产品行（买/卖主体与正本一致），取代旧「demand↔provider 互换」。
            demand_subject: input.demand_subject,
            provider_subject: input.provider_subject,
            line_id: input.line_id,
            vehicle_form_id: input.vehicle_form_id,
            price_id: input.price_id,
            weight_id: input.weight_id,
            period_id: input.period_id,
            previous_id: input.previous_mirror,
            fn_code: input.fn_code,
            scene_code: input.scene_code,
            factor_code: input.factor_code,
            user_id: input.user_id,
        },
        family,
    )
    .await?;

    Ok((main_id, mirror_id))
}

/// 解析合同**销售族**自动产品 id（`PRD-{合同code}`，挂 `rr_goods`/`rr_deal` 标的关系族桥）——
/// 订单明细 `fk_goods` 优先绑定来源（fix-wz-contract-order-product-chain G1）。
///
/// 识别口径与 [`crate::mirror::resolve_contract_product_ids_tx`] 同源（`code` 约定 +
/// `zc_id_contract_rr_matter` 族桥成员；父表 SELECT 经 PG 继承覆盖 `rr_goods`/`rr_deal` 叶桥），
/// 特化 = 销售叶 + 单行（择一规则：`id` 升序首条，防御同码多行——`code` 唯一性由
/// [`ensure_product_code_unique_tx`] 应用层保证，DB 无唯一索引）。无命中 → `None`（调用方回落）。
pub async fn resolve_contract_sales_product_tx(
    conn: &mut PgConnection,
    contract_id: i64,
) -> Result<Option<i64>, AliothError> {
    sqlx::query_scalar::<_, Option<i64>>(
        r#"SELECT p.id FROM "isahl"."zc_id_prod-freight_road-sales" p
           WHERE p.code = 'PRD-' || (SELECT code FROM "isahl"."zc_id_contract" WHERE id = $1)
             AND p.deleted_at IS NULL
             AND p.id IN (
               SELECT ref_right FROM "isahl"."zc_id_contract_rr_matter"
               WHERE ref_left = $1 AND deleted_at IS NULL
             )
           ORDER BY p.id LIMIT 1"#,
    )
    .bind(contract_id)
    .fetch_optional(&mut *conn)
    .await
    .map(|opt| opt.flatten())
    .map_err(AliothError::from_sqlx)
}

/// 产品↔项目桥的叶表角色（父 `zc_id_production_rr_project` 为继承父，直插违规）。
///
/// 桥行 MUST 落「产品在该项目上下文中的角色」对应叶表；写件只接受本枚举，
/// 5 个叶表各持静态 INSERT 常量（可枚举集合 ⇒ 禁拼表名，叶表铁律 §8.5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductProjectBridge {
    /// 项目内容
    Content,
    /// 项目数据
    Data,
    /// 项目采购
    Purchase,
    /// 项目诉求
    Request,
    /// 项目需求
    Demand,
}

impl ProductProjectBridge {
    /// 幂等关联 SQL（同 (product, project) 活动行已存在则跳过）。
    const fn link_sql(self) -> &'static str {
        match self {
            Self::Content => {
                r#"INSERT INTO "isahl"."zc_id_prod-made_rr_project"
                     (ref_left, ref_right, notice, created_by_id, updated_by_id)
                   SELECT $1, $2, '项目关联', $3, $3
                   WHERE NOT EXISTS (
                     SELECT 1 FROM "isahl"."zc_id_prod-made_rr_project" x
                     WHERE x.ref_left = $1 AND x.ref_right = $2 AND x.deleted_at IS NULL
                   )"#
            }
            Self::Data => {
                r#"INSERT INTO "isahl"."zc_id_prod-prj_data_rr_project"
                     (ref_left, ref_right, notice, created_by_id, updated_by_id)
                   SELECT $1, $2, '项目关联', $3, $3
                   WHERE NOT EXISTS (
                     SELECT 1 FROM "isahl"."zc_id_prod-prj_data_rr_project" x
                     WHERE x.ref_left = $1 AND x.ref_right = $2 AND x.deleted_at IS NULL
                   )"#
            }
            Self::Purchase => {
                r#"INSERT INTO "isahl"."zc_id_prod-purchase_rr_project"
                     (ref_left, ref_right, notice, created_by_id, updated_by_id)
                   SELECT $1, $2, '项目关联', $3, $3
                   WHERE NOT EXISTS (
                     SELECT 1 FROM "isahl"."zc_id_prod-purchase_rr_project" x
                     WHERE x.ref_left = $1 AND x.ref_right = $2 AND x.deleted_at IS NULL
                   )"#
            }
            Self::Request => {
                r#"INSERT INTO "isahl"."zc_id_prod-request_rr_project"
                     (ref_left, ref_right, notice, created_by_id, updated_by_id)
                   SELECT $1, $2, '项目关联', $3, $3
                   WHERE NOT EXISTS (
                     SELECT 1 FROM "isahl"."zc_id_prod-request_rr_project" x
                     WHERE x.ref_left = $1 AND x.ref_right = $2 AND x.deleted_at IS NULL
                   )"#
            }
            Self::Demand => {
                r#"INSERT INTO "isahl"."zc_id_prod-sales_rr_project"
                     (ref_left, ref_right, notice, created_by_id, updated_by_id)
                   SELECT $1, $2, '项目关联', $3, $3
                   WHERE NOT EXISTS (
                     SELECT 1 FROM "isahl"."zc_id_prod-sales_rr_project" x
                     WHERE x.ref_left = $1 AND x.ref_right = $2 AND x.deleted_at IS NULL
                   )"#
            }
        }
    }

    const fn unlink_sql(self) -> &'static str {
        match self {
            Self::Content => {
                r#"UPDATE "isahl"."zc_id_prod-made_rr_project"
                   SET deleted_at = now(), updated_at = now()
                   WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#
            }
            Self::Data => {
                r#"UPDATE "isahl"."zc_id_prod-prj_data_rr_project"
                   SET deleted_at = now(), updated_at = now()
                   WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#
            }
            Self::Purchase => {
                r#"UPDATE "isahl"."zc_id_prod-purchase_rr_project"
                   SET deleted_at = now(), updated_at = now()
                   WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#
            }
            Self::Request => {
                r#"UPDATE "isahl"."zc_id_prod-request_rr_project"
                   SET deleted_at = now(), updated_at = now()
                   WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#
            }
            Self::Demand => {
                r#"UPDATE "isahl"."zc_id_prod-sales_rr_project"
                   SET deleted_at = now(), updated_at = now()
                   WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#
            }
        }
    }
}

/// 产品↔项目桥（项目关联合同/委托的最小写径）。
/// 幂等：同一 (production, project) 活动行已存在则跳过。
pub async fn link_product_project_tx(
    tx: &mut sqlx::PgConnection,
    bridge: ProductProjectBridge,
    production_id: i64,
    project_id: i64,
    user_id: i64,
) -> Result<(), common::AliothError> {
    sqlx::query(bridge.link_sql())
        .bind(production_id)
        .bind(project_id)
        .bind(user_id)
        .execute(tx)
        .await
        .map_err(common::AliothError::from_sqlx)?;
    Ok(())
}

/// 解除产品↔项目桥（软删）。
pub async fn unlink_product_project_tx(
    tx: &mut sqlx::PgConnection,
    bridge: ProductProjectBridge,
    production_id: i64,
    project_id: i64,
) -> Result<(), common::AliothError> {
    sqlx::query(bridge.unlink_sql())
        .bind(production_id)
        .bind(project_id)
        .execute(tx)
        .await
        .map_err(common::AliothError::from_sqlx)?;
    Ok(())
}
