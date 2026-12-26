//! Stock Materialization — 库存时空伴随物化库
//!
//! 库存基础逻辑（通用后端数据逻辑）承载于 Framework（ADR D-018）。
//! 本模块提供库函数，由业务 Service 在写路径上显式调用（方案：显式调用，
//! 不依赖触发器注册；框架内部亦可复用）。
//!
//! ## 凭证守卫原语
//!
//! `apply_guarded_voucher_tx` / `ensure_voucher_idempotency`（守卫参数 `__code`/`__min`/`__max`、
//! 链尾余额边界判定、幂等索引自愈）语义唯一正本 = `openspec/specs/stock-materialization-guard`。
//!
//! ## 时空伴随规范（严格）
//!
//! 库存是时空伴随的统计值：
//! 1. **关系生效期**：`zc_id_production_rr_storage.qk_period` → `zc_id_segm-date`
//!    标识「货 ⇲ 箱/位」关系的生效时间；**关系提取（统计/查询）必须过滤时间段**：
//!    仅统计 `now()` 落在 `[date_st, date_ed]` 内的生效关系（date_ed 为空 = 开放）
//! 2. **货 stock in/out**：`zc_id_stat-sto-voucher` 是货与箱/位的伴随事实（净变）
//! 3. **储元嵌套**：`zc_id_storage_rr_stock-in` 行存在即「置入」，嵌套同样带时段
//! 4. 物化载体 = `rr_storage.qk_qty` 指向 `zc_id_scal-common.mark`（标量引用模型）
//! 5. **多计量形式**（2026-08-20 用户定稿）：同一库存可同时具备 计数/重量/体积/金额
//!    四计量——`qk_qty`/`qk_w_qty`/`qk_v_qty`/`qk_amount` 独立标量（金额落 `zc_id_scal-amount`，
//!    其余落 `zc_id_scal-common`），互不换算；凭证表达主计量，附加计量由维度原语
//!    （`apply_stock_delta_dim_tx` 等）同事务物化；`mv_inventory` 物化四列（qty/w_qty/v_qty/amount），
//!    标量解析统一 JOIN 父表 `zc_id_scale`（子表查询对父表直插行不可见——实测坑）
//!
//! ## 物权语义（2026-09-07 用户定稿）
//!
//! 系统不设独立的「物权所属」实体登记——**物权以库存的方式表达**（维度字典：
//! 库存 = 实体对象「对各种可数货的持有物权的统计」）：
//! 1. **初始物权 = 编制入库凭证**：货的权属起点是一张单边 IN 入库凭证
//!    （`qk_income` + `fk_obj-storage`=库位 + 交易对象列=货 + 基类
//!    `fk_subject`=物权人、`ck_sto-title`=物权类别），落库即经本模块原语物化
//!    → 库存自动计算——物权确立与库存记账为同一动作，不另设登记通道
//! 2. **物权快速查看 = 库存相关视图**：`isahl.mv_title_ownership` 物化视图按
//!    (物权人 `fk_subject`, 物 = 交易对象列) 粒度聚合凭证净变
//!    （Σincome − Σoutgo，标量真值），快速检索主体与物的属权关系——
//!    Rust 自愈落地（`ensure_mv_title_ownership`）+ 周期刷新，只读不另建账
//!
//! 统计口径（当前快照）：
//! ```text
//! 库存(产品 P, 储元 S) = Σ_{v ∈ voucher(P,S)} (income − outgo)   -- 伴随事实
//!                      + Σ_{盘点校正(P,S)}                         -- 盘点校正
//!                      + Σ_{子储元 T : 当前嵌套于 S} 库存(P, T)    -- 嵌套 rollup
//! 仅统计 rr_storage.qk_period 覆盖 now() 的生效关系行
//! ```

use common::sql_dispatch::{DynamicSql, Ident, SqlPart};
use runtime_contract::refinement::{
    BalanceTransition, MaterializationCertificate, RollupCertificate,
    StocktakeCalibrationCertificate, StocktakeCertificate,
};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use serde_json::Value;
use sqlx::PgPool;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

// ============================================
// isahl.mv_inventory 物化视图（用户定稿命名 + dev 基准）
// ============================================

/// `isahl.mv_inventory` 物化视图 DDL（内嵌幂等——单源防漂移，用户 2026-08-07 定稿）。
///
/// 定义按 `stock_stat` statistics 查询物化（无过滤参数版）：
/// - 基表 `zc_id_production_rr_storage`（ref_left→production_id / ref_right→storage_id）
/// - `qk_qty` 标量 JOIN `zc_id_scal-common.mark` 取真值（物化列 qty = 实际库存）
/// - `qk_p_capacity` 标量 JOIN `zc_id_scal-common.mark` 取真值（物化列 capacity = 品容）
/// - 物化列 `qty/capacity/...` 由标量行解析；`unit_pricing`（**计价单位**）直出模型列 **`sk_unit-pricing`**
///   （因子 `unit-pricing` → `zc_id_unit-pricing`；legacy `sk_unit` 非本关系声明面）
/// - LATERAL 最近盘点（`zc_id_deta-counting` 实盘截止值 last_counted_qty / variance）
/// - 过滤 deleted_at + qk_period 时空伴随（`zc_id_segm-date` 生效期覆盖 now()）
/// - 物化为快照（REFRESH 时点求值）；读侧 StockStat 仍实时 JOIN（视图为可选读优化载体）
///
/// 冻结边界（`db-schema-boundary.isahl-schema-frozen` + `ALIOTH_ONTOLOGY_SPEC §8.1`）：
/// isahl schema 允许「CREATE VIEW / MATERIALIZED VIEW / FUNCTION / INDEX」，禁止
/// 「CREATE TABLE 族 / DROP TABLE / ALTER TABLE 加列、删列、列改类型、改名」，
/// 本 DDL 仅创建物化视图与索引，合规。
pub const MV_INVENTORY_DDL: &[&str] = &[
    r#"CREATE MATERIALIZED VIEW IF NOT EXISTS isahl.mv_inventory AS
        SELECT
            r.id,
            r.ref_left AS production_id,
            r.ref_right AS storage_id,
            COALESCE(sm.mark, 0) AS qty,
            COALESCE(wm.mark, 0) AS w_qty,
            COALESCE(vm.mark, 0) AS v_qty,
            COALESCE(am.mark, 0) AS amount,
            COALESCE(cap.mark, 0) AS capacity,
            -- 计价单位 = 模型因子 `unit-pricing`（local_key `sk_unit-pricing` → `zc_id_unit-pricing`）。
            -- 列名含连字符 ⇒ MUST 双引号；legacy `sk_unit`（unit-common）不是本关系的模型声明面。
            r."sk_unit-pricing" AS unit_pricing,
            cnt.counted_mark AS last_counted_qty,
            (cnt.counted_mark - COALESCE(sm.mark, 0)) AS variance,
            r.created_at,
            r.updated_at
        FROM isahl."zc_id_production_rr_storage" r
        -- 标量解析统一 JOIN 父表 zc_id_scale（覆盖 scal-common/scal-amount/直插行；
        -- 子表查询对父表直插行不可见——fix-wz-capacity-unified-inventory 实测坑）
        LEFT JOIN isahl."zc_id_scale" sm ON sm.id = r.qk_qty
        LEFT JOIN isahl."zc_id_scale" wm ON wm.id = r.qk_w_qty
        LEFT JOIN isahl."zc_id_scale" vm ON vm.id = r.qk_v_qty
        LEFT JOIN isahl."zc_id_scale" am ON am.id = r.qk_amount
        LEFT JOIN isahl."zc_id_scale" cap ON cap.id = r.qk_p_capacity
        LEFT JOIN isahl."zc_id_segm-date" pd ON pd.id = r.qk_period
        LEFT JOIN LATERAL (
            SELECT sc.mark AS counted_mark
            FROM isahl."zc_id_deta-counting" d
            LEFT JOIN isahl."zc_id_scale" sc ON sc.id = d.qk_qty
            LEFT JOIN isahl."zc_id_scal-date" sd ON sd.id = d.qk_date
            WHERE d.fk_production = r.ref_left AND d.fk_storage = r.ref_right
              AND d.deleted_at IS NULL
            ORDER BY sd.date DESC NULLS LAST, d.id DESC
            LIMIT 1
        ) cnt ON TRUE
        WHERE r.deleted_at IS NULL
          AND (r.qk_period IS NULL OR pd.date_st IS NULL OR pd.date_ed IS NULL
               OR now() BETWEEN pd.date_st AND pd.date_ed)"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_mv_inventory_id
       ON isahl.mv_inventory (id)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_mv_inventory_prod_storage
       ON isahl.mv_inventory (production_id, storage_id)"#,
];

/// `isahl.mv_title_ownership` 物化视图 DDL（幂等——单源防漂移，2026-09-07 用户定稿）。
///
/// 主体×物属权关系快速检索载体（物权语义第 2 条读径落点）：
/// - 粒度 `(fk_subject, fk_payload)`——「谁拥有什么」；「货在哪」由 mv_inventory
///   回答，两视图正交。`fk_payload` = 凭证「交易对象」（货 = 卖方销售产品，
///   声明目标 `zc_id_prod-sales` 销售子树，见 [`voucher_title_column`]）
/// - 源 = `zc_id_stat-sto-voucher` 父表查询（PG 继承覆盖全部叶表 + 父表直插行）
/// - 净属权 = Σ(income 标量真值) − Σ(outgo 标量真值)；标量解析统一 JOIN 父表
///   `zc_id_scale`（子表查询对父表直插行不可见——同 MV_INVENTORY_DDL 实测坑）
/// - 过滤：deleted_at 为空 + fk_subject/fk_payload 均非空（无主体凭证 = 库存
///   位移，非属权关系）；净额为零行保留（历史属权可追溯，同 mv_inventory 口径）
/// - 冻结边界同 mv_inventory：仅视图/索引 DDL，经 Rust 自愈执行（非手工 DDL 通道）
pub const MV_TITLE_OWNERSHIP_DDL: &[&str] = &[
    r#"CREATE MATERIALIZED VIEW IF NOT EXISTS isahl.mv_title_ownership AS
        SELECT
            v.fk_subject AS subject_id,
            v.fk_payload AS production_id,
            COALESCE(SUM(COALESCE(im.mark, 0)), 0) AS income_total,
            COALESCE(SUM(COALESCE(om.mark, 0)), 0) AS outgo_total,
            COALESCE(SUM(COALESCE(im.mark, 0)), 0)
              - COALESCE(SUM(COALESCE(om.mark, 0)), 0) AS net_qty,
            COUNT(*) AS voucher_count,
            MIN(v.created_at) AS first_voucher_at,
            MAX(v.created_at) AS last_voucher_at
        FROM isahl."zc_id_stat-sto-voucher" v
        -- 标量解析统一 JOIN 父表 zc_id_scale（覆盖 scal-common 及父表直插行）
        LEFT JOIN isahl."zc_id_scale" im ON im.id = v.qk_income
        LEFT JOIN isahl."zc_id_scale" om ON om.id = v.qk_outgo
        WHERE v.deleted_at IS NULL
          AND v.fk_subject IS NOT NULL
          AND v.fk_payload IS NOT NULL
        GROUP BY v.fk_subject, v.fk_payload"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_mv_title_ownership_subj_prod
       ON isahl.mv_title_ownership (subject_id, production_id)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_mv_title_ownership_prod
       ON isahl.mv_title_ownership (production_id)"#,
];

/// 物化视图**声明列**（与上方 DDL SELECT 别名逐字同源）。
///
/// 三面同轴校验（门禁 `scripts/check/check-view-declaration-consistency.ts`）：
/// **DDL 文本 ↔ 本常量 ↔ 库内列**——任一不一致即漂移；运行期 `ensure_*` 以本常量判就绪，
/// 失配即 DROP（CASCADE）后按 DDL 重建（「及时修正视图 DDL」的落地通道）。
pub const MV_INVENTORY_COLUMNS: &[&str] = &[
    "id",
    "production_id",
    "storage_id",
    "qty",
    "w_qty",
    "v_qty",
    "amount",
    "capacity",
    "unit_pricing",
    "last_counted_qty",
    "variance",
    "created_at",
    "updated_at",
];

/// `mv_inventory` 声明读取的**基表源列**（模型同步面）。
///
/// 模型未同步到本库时基表可能缺列（2026-10-20 实证：`sk_unit-pricing` 已入
/// `isahl_meta.meta_fields`，ns 库未下发）——自愈 MUST 先探测，缺列即降级
/// （warn + Ok，不阻断启动、不动既有视图；模型同步后下次自愈自动升级）。
pub const MV_INVENTORY_BASE_COLUMNS: &[&str] = &[
    "id",
    "ref_left",
    "ref_right",
    "qk_qty",
    "qk_w_qty",
    "qk_v_qty",
    "qk_amount",
    "qk_p_capacity",
    "qk_period",
    "sk_unit-pricing",
    "deleted_at",
    "created_at",
    "updated_at",
];

/// `mv_title_ownership` 声明列（同上语义）。
pub const MV_TITLE_OWNERSHIP_COLUMNS: &[&str] = &[
    "subject_id",
    "production_id",
    "income_total",
    "outgo_total",
    "net_qty",
    "voucher_count",
    "first_voucher_at",
    "last_voucher_at",
];

/// 库内视图列集与声明完全一致（列名 + 顺序；缺失/多余/改名均 false）。
async fn matview_matches_declared<'e, E>(
    ex: E,
    view: &str,
    expected: &[&str],
) -> Result<bool, String>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let actual: Vec<String> = sqlx::query_scalar(
        "SELECT a.attname::text FROM pg_attribute a \
         JOIN pg_class c ON c.oid = a.attrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'isahl' AND c.relname = $1 AND a.attnum > 0 AND NOT a.attisdropped \
         ORDER BY a.attnum",
    )
    .bind(view)
    .fetch_all(ex)
    .await
    .map_err(|e| format!("{view} 列校验失败: {e}"))?;
    Ok(actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected.iter())
            .all(|(a, b)| a.as_str() == *b))
}

/// `isahl."zc_id_production_rr_storage"` 缺哪些[`MV_INVENTORY_BASE_COLUMNS`]（按声明顺序）。
///
/// 空 Vec = 声明源列齐全；非空 = 模型未同步到本库的降级态（调用方 MUST 降级而非报错）。
pub async fn mv_inventory_missing_base_columns(pool: &PgPool) -> Result<Vec<String>, String> {
    let actual: Vec<String> = sqlx::query_scalar(
        "SELECT a.attname::text FROM pg_attribute a \
         JOIN pg_class c ON c.oid = a.attrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'isahl' AND c.relname = 'zc_id_production_rr_storage' \
           AND a.attnum > 0 AND NOT a.attisdropped",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| format!("mv_inventory 基表列探测失败: {e}"))?;
    Ok(MV_INVENTORY_BASE_COLUMNS
        .iter()
        .filter(|col| !actual.iter().any(|a| a == *col))
        .map(|col| (*col).to_string())
        .collect())
}

/// 凭证「物」（交易对象 = 货）列的库内实际列名——物权写径与视图自愈共用，保证读/写同列。
///
/// 模型侧 `zc_id_stat-sto-voucher` 的「交易对象」列 = `fk_payload`——货（卖方销售产品），
/// 声明目标 `zc_id_prod-sales` 销售子树；模型未同步的库仍是 `fk_production`。按库内实际列选择，
/// 探测方式同 [`voucher_balance_table_tx`]（按凭证 id 探测族表）——列名恒为本函数枚举
/// 的两个编译期字面量（非用户输入），拼接结果仍经 `AssertSqlSafe` 执行。
///
/// ## 调用方统一模式（凭证族「物/货」列，全仓一致）
///
/// 1. 取列名：池上 `voucher_title_column(&pool)`；事务内 `voucher_title_column(&mut *tx)`。
/// 2. 静态 SQL 写 `{title_col}` 占位，运行期 `sql.replace("{title_col}", col)` 后
///    `sqlx::query(sqlx::AssertSqlSafe(sql))`（`query_scalar`/`query_as` 同型）。
/// 3. 以物理列名构造给物化原语的 `HashMap` 记录：键用探测列名；物化侧
///    `get_title_id` 同时识别 `fk_payload` / `fk_production` 两键。
/// 4. 延迟执行路径（`SideEffect::RawSql`，无 pool 的纯函数）：SQL 里写 `{title_col}`，
///    由 `executor::SideEffectExecutor` 在执行时解析。
///
/// 仅适用于凭证族（`zc_id_stat-sto-voucher` 及其 `whs/com/tsp/slf/bok/smt` 子表）；
/// 其它表的同名 `fk_production` 列（如 `zc_id_deta-counting`、`zc_id_stat-smt-bank`）
/// 语义不同，MUST NOT 套用。
pub async fn voucher_title_column<'e, E>(ex: E) -> Result<&'static str, String>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let has_payload: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_attribute a \
         JOIN pg_class c ON c.oid = a.attrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'isahl' AND c.relname = 'zc_id_stat-sto-voucher' \
           AND a.attname = 'fk_payload' AND a.attnum > 0 AND NOT a.attisdropped)",
    )
    .fetch_one(ex)
    .await
    .map_err(|e| format!("凭证「物」列探测失败: {e}"))?;
    Ok(if has_payload {
        "fk_payload"
    } else {
        "fk_production"
    })
}

/// [`MV_TITLE_OWNERSHIP_DDL`] 的「物」列名取值（新模型）——自愈只在库内含该列时创建/重建。
const TITLE_COLUMN_CURRENT: &str = "fk_payload";

// ============================================
// 辅助：祖先链（存在型嵌套，深度防护）
// ============================================

/// 储元当前祖先链（行存在=置入；depth<50 防环）
pub async fn storage_ancestors(pool: &PgPool, child: i64) -> Result<Vec<i64>, String> {
    let rows: Vec<(i64,)> = sqlx::query_as(
        r#"
        WITH RECURSIVE chain AS (
            SELECT n.ref_left AS parent, 1 AS depth
            FROM isahl."zc_id_storage_rr_stock-in" n
            WHERE n.ref_right = $1 AND n.deleted_at IS NULL
            UNION ALL
            SELECT n.ref_left, c.depth + 1
            FROM isahl."zc_id_storage_rr_stock-in" n
            JOIN chain c ON c.parent = n.ref_right AND c.depth < 50
            WHERE n.deleted_at IS NULL
        )
        SELECT parent FROM chain
        "#,
    )
    .bind(child)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("ancestors: {}", e))?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

// ============================================
// 辅助：当前嵌套判定（行存在=置入）
// ============================================

/// (parent, child) 当前是否嵌套（存在未删除行）
pub async fn is_currently_nested(pool: &PgPool, parent: i64, child: i64) -> Result<bool, String> {
    let exists: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(SELECT 1 FROM isahl."zc_id_storage_rr_stock-in"
           WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL)"#,
    )
    .bind(parent)
    .bind(child)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("is_currently_nested: {}", e))?;
    Ok(exists)
}

/// (parent, child) 当前是否嵌套（排除指定行 id）
pub async fn is_currently_nested_excl(
    pool: &PgPool,
    parent: i64,
    child: i64,
    excl_id: i64,
) -> Result<bool, String> {
    let exists: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(SELECT 1 FROM isahl."zc_id_storage_rr_stock-in"
           WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL AND id <> $3)"#,
    )
    .bind(parent)
    .bind(child)
    .bind(excl_id)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("is_currently_nested_excl: {}", e))?;
    Ok(exists)
}

// ============================================
// 辅助：标量行确保 + 增量
// ============================================

/// 确保 (产品, 储元) 的 rr_storage 行 + 标量行存在，返回标量行 id
pub async fn ensure_stock_row(pool: &PgPool, prod: i64, storage: i64) -> Result<i64, String> {
    let rel: Option<(i64, Option<i64>)> = sqlx::query_as(
        r#"SELECT id, qk_qty FROM isahl."zc_id_production_rr_storage"
           WHERE ref_left = $1 AND ref_right IS NOT DISTINCT FROM $2 AND deleted_at IS NULL
           FOR UPDATE"#,
    )
    .bind(prod)
    .bind(storage)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("ensure rel: {}", e))?;

    let (rel_id, scalar_id) = match rel {
        Some(r) => r,
        None => {
            // 载体迁移（用户裁决 2026-09-21，报缺产物 R6）：库存/履约实例（产品↔储元）原写在
            // 声明语义「关联-文件↔URL」的桥表上 = **挪用**；合法载体 =
            // `zc_id_prod-payload_rr_stor-container`（关联-载荷↔容器），实测 ⊂ `zc_id_production_rr_storage`
            // ⇒ mv_inventory（FROM 父表）经 PG 继承照常可见，故本函数对父表的 SELECT/UPDATE 保持不动。
            let id: i64 = sqlx::query_scalar(
                r#"INSERT INTO isahl."zc_id_prod-payload_rr_stor-container" (ref_left, ref_right)
                   VALUES ($1, $2) RETURNING id"#,
            )
            .bind(prod)
            .bind(storage)
            .fetch_one(pool)
            .await
            .map_err(|e| format!("insert rel: {}", e))?;
            (id, None)
        }
    };

    if let Some(sid) = scalar_id {
        return Ok(sid);
    }

    let sid: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-common" (mark) VALUES (0) RETURNING id"#,
    )
    .fetch_one(pool)
    .await
    .map_err(|e| format!("insert scalar: {}", e))?;

    sqlx::query(r#"UPDATE isahl."zc_id_production_rr_storage" SET qk_qty = $1 WHERE id = $2"#)
        .bind(sid)
        .bind(rel_id)
        .execute(pool)
        .await
        .map_err(|e| format!("backfill scalar: {}", e))?;

    Ok(sid)
}

/// 对 (产品, 储元) 累加 delta 并沿当前祖先链传播（物化 mark）
pub async fn apply_stock_delta(
    pool: &PgPool,
    prod: i64,
    storage: i64,
    delta: f64,
) -> Result<(), String> {
    if delta == 0.0 {
        return Ok(());
    }
    let mut targets = vec![storage];
    targets.extend(storage_ancestors(pool, storage).await?);

    for s in targets {
        let sid = ensure_stock_row(pool, prod, s).await?;
        sqlx::query(
            r#"UPDATE isahl."zc_id_scal-common" SET mark = COALESCE(mark, 0) + $1 WHERE id = $2"#,
        )
        .bind(rust_decimal::Decimal::from_f64(delta).unwrap_or_default())
        .bind(sid)
        .execute(pool)
        .await
        .map_err(|e| format!("apply delta: {}", e))?;
    }
    Ok(())
}

/// 当前物化 mark：(产品, 储元)
pub async fn stock_mark(pool: &PgPool, prod: i64, storage: i64) -> Result<f64, String> {
    let mark: Option<f64> = sqlx::query_scalar(
        r#"SELECT CAST(COALESCE(sm.mark, 0) AS float8)
           FROM isahl."zc_id_production_rr_storage" r
           LEFT JOIN isahl."zc_id_scal-common" sm ON sm.id = r.qk_qty
           WHERE r.ref_left = $1 AND r.ref_right IS NOT DISTINCT FROM $2 AND r.deleted_at IS NULL"#,
    )
    .bind(prod)
    .bind(storage)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("stock_mark: {}", e))?;
    Ok(mark.unwrap_or(0.0))
}

/// 子储元下全部有库存的产品及总量（嵌套 rollup 用）
pub async fn products_with_stock(pool: &PgPool, child: i64) -> Result<Vec<(i64, f64)>, String> {
    let rows: Vec<(i64, f64)> = sqlx::query_as(
        r#"SELECT r.ref_left, CAST(COALESCE(sm.mark, 0) AS float8)
           FROM isahl."zc_id_production_rr_storage" r
           JOIN isahl."zc_id_scal-common" sm ON sm.id = r.qk_qty
           WHERE r.ref_right = $1 AND r.deleted_at IS NULL
             AND COALESCE(sm.mark, 0) <> 0"#,
    )
    .bind(child)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("products_with_stock: {}", e))?;
    Ok(rows)
}

// ============================================
// 标量引用读写（qk_* 均为标量引用：bigint 存标量 ID，非数值）
// ============================================

/// 读标量行真值（mark）
///
/// 经父表 `zc_id_scale` 解析（继承覆盖 scal-common/scal-weight/scal-amount 等全部
/// 子表）——凭证 qk_income/qk_outgo 允许引用类型化标量行；子表查询对兄弟子表行
/// 不可见（fix-wz-capacity-unified-inventory 实测坑，同 MV_INVENTORY_DDL 注记）。
pub async fn scalar_mark(pool: &PgPool, scalar_id: i64) -> Result<f64, String> {
    let mark: Option<f64> = sqlx::query_scalar(
        r#"SELECT CAST(COALESCE(mark, 0) AS float8) FROM isahl."zc_id_scale" WHERE id = $1"#,
    )
    .bind(scalar_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("scalar_mark: {}", e))?;
    Ok(mark.unwrap_or(0.0))
}

/// 确保数值对应的标量行存在（find_or_create by mark），返回标量 ID
pub async fn ensure_scalar(pool: &PgPool, value: f64) -> Result<i64, String> {
    let existing: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_scal-common" WHERE mark = $1 ORDER BY id LIMIT 1"#,
    )
    .bind(value)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("ensure_scalar find: {}", e))?;
    if let Some(id) = existing {
        return Ok(id);
    }
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-common" (mark) VALUES ($1) RETURNING id"#,
    )
    .bind(value)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("ensure_scalar insert: {}", e))?;
    Ok(id)
}

/// 确保日期对应的日期标量行存在（find_or_create by date），返回标量 ID
/// （qk_date → zc_id_scal-date.date）
pub async fn ensure_date_scalar(pool: &PgPool, value: &str) -> Result<i64, String> {
    let existing: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_scal-date" WHERE date = $1 ORDER BY id LIMIT 1"#,
    )
    .bind(value)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("ensure_date_scalar find: {}", e))?;
    if let Some(id) = existing {
        return Ok(id);
    }
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-date" (date) VALUES ($1) RETURNING id"#,
    )
    .bind(value)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("ensure_date_scalar insert: {}", e))?;
    Ok(id)
}

// ============================================
// 业务入口（Service 写路径显式调用）
// ============================================

/// Voucher 净变：old → 冲销，new → 应用（fk_production/fk_obj-storage/fk_subj-storage
/// 及 qk_income/qk_outgo/qk_qty 以物理列名传入 HashMap；缺省记录传 None）
pub async fn apply_voucher(
    pool: &PgPool,
    old: Option<&HashMap<String, Value>>,
    new: Option<&HashMap<String, Value>>,
) -> Result<(), String> {
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| format!("apply voucher acquire: {e}"))?;
    apply_voucher_tx(&mut conn, old, new).await
}

// ═══════════════════════════════════════════════════════
// 事务内变体（&mut PgConnection）——业务 Service 在写事务内调用，
// 与凭证/关系行写入同一事务（原子：回滚即全部回滚）。
// 语义与 &PgPool 版完全一致（同一 SQL 体）。
// ═══════════════════════════════════════════════════════
// ═══════════════════════════════════════════════════════
// 多计量维度（用户定稿：库存 = (时间段, 储元, 商品/服务) → 数量，
// 同一库存可同时具备 计数/重量/体积/金额 多个计量形式）
// ═══════════════════════════════════════════════════════

/// 库存计量维度：rr_storage 目标列 + 标量族静态映射（编译期白名单，无动态 SQL 注入面）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StockDim {
    /// 计数（qk_qty → zc_id_scal-common）
    Qty,
    /// 重量（qk_w_qty → zc_id_scal-common）
    Weight,
    /// 体积（qk_v_qty → zc_id_scal-common）
    Volume,
    /// 金额（qk_amount → zc_id_scal-amount）
    Amount,
}

impl StockDim {
    /// 计量维度 → 静态 SQL 集（编译期固化：表名与列名均为字面量，正文单一来源）
    pub fn sql(self) -> &'static StockDimSql {
        match self {
            StockDim::Qty => &DIM_QTY,
            StockDim::Weight => &DIM_WEIGHT,
            StockDim::Volume => &DIM_VOLUME,
            StockDim::Amount => &DIM_AMOUNT,
        }
    }

    /// rr_storage 目标列名（静态白名单）
    pub fn column(self) -> &'static str {
        self.sql().column
    }
}

/// 单计量维度的静态 SQL 集：金额维度落 `zc_id_scal-amount`，其余落 `zc_id_scal-common`
/// （两者均为 `zc_id_scale` 子表）；维度集合 = [`StockDim`] 闭式枚举。
pub struct StockDimSql {
    pub column: &'static str,
    select_rel: &'static str,
    insert_scalar: &'static str,
    backfill_rel: &'static str,
    add_delta: &'static str,
    mark_decimal: &'static str,
}

macro_rules! stock_dim_sql {
    ($scal_table:literal, $col:literal) => {
        StockDimSql {
            column: $col,
            select_rel: concat!(
                "SELECT id, ",
                $col,
                " FROM isahl.\"zc_id_production_rr_storage\" \
                 WHERE ref_left = $1 AND ref_right IS NOT DISTINCT FROM $2 AND deleted_at IS NULL FOR UPDATE"
            ),
            insert_scalar: concat!(
                "INSERT INTO isahl.\"",
                $scal_table,
                "\" (mark) VALUES (0) RETURNING id"
            ),
            backfill_rel: concat!(
                "UPDATE isahl.\"zc_id_production_rr_storage\" SET ",
                $col,
                " = $1 WHERE id = $2"
            ),
            // 更新/读取走父表 `zc_id_scale`：PG 继承 UPDATE 父表覆盖全部子叶，亦覆盖历史直插父表行；
            // 子表-only UPDATE 对父表直插行影响 0 行且不报错（2026-12-20 实测）。
            add_delta: "UPDATE isahl.\"zc_id_scale\" SET mark = COALESCE(mark, 0) + $1 WHERE id = $2",
            mark_decimal: concat!(
                "SELECT COALESCE(sm.mark, 0) \
                 FROM isahl.\"zc_id_production_rr_storage\" r \
                 LEFT JOIN isahl.\"zc_id_scale\" sm ON sm.id = r.",
                $col,
                " \
                 WHERE r.ref_left = $1 AND r.ref_right IS NOT DISTINCT FROM $2 AND r.deleted_at IS NULL"
            ),
        }
    };
}

const DIM_QTY: StockDimSql = stock_dim_sql!("zc_id_scal-common", "qk_qty");
const DIM_WEIGHT: StockDimSql = stock_dim_sql!("zc_id_scal-common", "qk_w_qty");
const DIM_VOLUME: StockDimSql = stock_dim_sql!("zc_id_scal-common", "qk_v_qty");
const DIM_AMOUNT: StockDimSql = stock_dim_sql!("zc_id_scal-amount", "qk_amount");

/// 事务版：储元当前祖先链（行存在=置入；depth<50 防环）
pub async fn storage_ancestors_tx(
    conn: &mut sqlx::PgConnection,
    child: i64,
) -> Result<Vec<i64>, String> {
    let rows: Vec<(i64,)> = sqlx::query_as(
        r#"
        WITH RECURSIVE chain AS (
            SELECT n.ref_left AS parent, 1 AS depth
            FROM isahl."zc_id_storage_rr_stock-in" n
            WHERE n.ref_right = $1 AND n.deleted_at IS NULL
            UNION ALL
            SELECT n.ref_left, c.depth + 1
            FROM isahl."zc_id_storage_rr_stock-in" n
            JOIN chain c ON c.parent = n.ref_right AND c.depth < 50
            WHERE n.deleted_at IS NULL
        )
        SELECT parent FROM chain
        "#,
    )
    .bind(child)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| format!("ancestors_tx: {}", e))?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

/// 事务版：确保 (产品, 储元) 的 rr_storage 行 + 指定计量列标量行存在，返回标量行 id
///
/// 多计量维度（用户定稿：计数/重量/体积/金额独立标量）；金额维度落 `zc_id_scal-amount`，
/// 其余落 `zc_id_scal-common`。行不存在时创建（ref_left/ref_right）。
pub async fn ensure_stock_row_dim_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
    dim: StockDim,
) -> Result<i64, String> {
    Ok(ensure_stock_row_dim_tx_opt(conn, prod, Some(storage), dim)
        .await?
        .1)
}

/// 事务版（可空储元）：NULL = 未分配桶（`IS NOT DISTINCT FROM` 寻址）。
/// 返回 `(关系行 id, 标量行 id)`——关系行供调用方回写有效期/计价单位。
pub async fn ensure_stock_row_dim_tx_opt(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: Option<i64>,
    dim: StockDim,
) -> Result<(i64, i64), String> {
    let dim_sql = dim.sql();
    let rel: Option<(i64, Option<i64>)> = sqlx::query_as(dim_sql.select_rel)
        .bind(prod)
        .bind(storage)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| format!("ensure rel dim tx: {}", e))?;

    let (rel_id, scalar_id) = match rel {
        Some(r) => r,
        None => {
            // 载体迁移（2026-09-21 裁决，同 `ensure_stock_row`）：库存/履约实例原落声明语义
            // 「关联-文件↔URL」的桥表（挪用）→ 改落 `zc_id_prod-payload_rr_stor-container`
            // （⊂ `zc_id_production_rr_storage`），父表读/写径经 PG 继承照常覆盖。
            let id: i64 = sqlx::query_scalar(
                r#"INSERT INTO isahl."zc_id_prod-payload_rr_stor-container" (ref_left, ref_right)
                   VALUES ($1, $2) RETURNING id"#,
            )
            .bind(prod)
            .bind(storage)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| format!("insert rel dim tx: {}", e))?;
            (id, None)
        }
    };

    if let Some(sid) = scalar_id {
        // 历史/异常数据可能留下悬空标量引用（qk_* 非空但 zc_id_scale 无对应行）：
        // 不能直接把 0 行更新当作成功（apply_stock_delta 会静默不动物化），
        // 判定不存在则新建叶标量并回填关系行。
        let scalar_exists: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_scale" WHERE id = $1)"#,
        )
        .bind(sid)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| format!("probe scalar dim tx: {}", e))?;
        if scalar_exists {
            return Ok((rel_id, sid));
        }
    }

    let sid: i64 = sqlx::query_scalar(dim_sql.insert_scalar)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| format!("insert scalar dim tx: {}", e))?;

    sqlx::query(dim_sql.backfill_rel)
        .bind(sid)
        .bind(rel_id)
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("backfill scalar dim tx: {}", e))?;

    Ok((rel_id, sid))
}

/// 事务版：确保 (产品, 储元) 的 rr_storage 行 + 计数（qk_qty）标量行存在，返回标量行 id
/// （单计量兼容入口，委托 Qty 维度）
pub async fn ensure_stock_row_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
) -> Result<i64, String> {
    ensure_stock_row_dim_tx(conn, prod, storage, StockDim::Qty).await
}

/// 事务版：对 (产品, 储元) 的指定计量维度累加 delta 并沿当前祖先链传播（物化 mark）
pub async fn apply_stock_delta_dim_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
    dim: StockDim,
    delta: f64,
) -> Result<(), String> {
    apply_stock_delta_dim_tx_opt(conn, prod, Some(storage), dim, delta).await
}

/// 事务版（可空储元）：NULL = 未分配桶，不参与祖先链传播。
pub async fn apply_stock_delta_dim_tx_opt(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: Option<i64>,
    dim: StockDim,
    delta: f64,
) -> Result<(), String> {
    let delta =
        Decimal::from_f64(delta).ok_or_else(|| "apply delta dim tx: delta 非有限".to_owned())?;
    apply_stock_delta_dim_decimal_tx_opt(conn, prod, storage, dim, delta).await
}

pub async fn apply_stock_delta_dim_decimal_tx_opt(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: Option<i64>,
    dim: StockDim,
    delta: Decimal,
) -> Result<(), String> {
    if delta.is_zero() {
        return Ok(());
    }
    let mut targets: Vec<Option<i64>> = vec![storage];
    if let Some(child) = storage {
        targets.extend(
            storage_ancestors_tx(conn, child)
                .await?
                .into_iter()
                .map(Some),
        );
    }

    let dim_sql = dim.sql();
    for s in targets {
        let sid = ensure_stock_row_dim_tx_opt(conn, prod, s, dim).await?.1;
        let affected = sqlx::query(dim_sql.add_delta)
            .bind(delta)
            .bind(sid)
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("apply delta dim tx: {}", e))?
            .rows_affected();
        if affected == 0 {
            return Err(format!("apply delta dim tx: 标量行不存在 id={sid}"));
        }
    }
    Ok(())
}

/// 事务版：对 (产品, 储元) 累加 delta（计数维度，单计量兼容入口）
pub async fn apply_stock_delta_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
    delta: f64,
) -> Result<(), String> {
    apply_stock_delta_dim_tx(conn, prod, storage, StockDim::Qty, delta).await
}

async fn apply_stock_delta_decimal_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
    delta: Decimal,
) -> Result<(), String> {
    apply_stock_delta_dim_decimal_tx_opt(conn, prod, Some(storage), StockDim::Qty, delta).await
}

/// 事务版：当前物化 mark：(产品, 储元, 计量维度)
pub async fn stock_mark_dim_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
    dim: StockDim,
) -> Result<f64, String> {
    stock_mark_dim_tx_opt(conn, prod, Some(storage), dim).await
}

/// 事务版（可空储元）：NULL = 未分配桶。
pub async fn stock_mark_dim_tx_opt(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: Option<i64>,
    dim: StockDim,
) -> Result<f64, String> {
    stock_mark_decimal_dim_tx_opt(conn, prod, storage, dim)
        .await?
        .to_f64()
        .ok_or_else(|| "stock_mark_dim_tx: 数值超出 f64 表示范围".to_owned())
}

/// Decimal 多计量读取：与写入共用 StockDim 静态映射，不经 float8。
pub async fn stock_mark_decimal_dim_tx_opt(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: Option<i64>,
    dim: StockDim,
) -> Result<Decimal, String> {
    let mark: Option<Option<Decimal>> = sqlx::query_scalar(dim.sql().mark_decimal)
        .bind(prod)
        .bind(storage)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| format!("stock_mark_decimal_dim_tx: {e}"))?;
    Ok(mark.flatten().unwrap_or_default())
}

/// 事务版：当前物化 mark：(产品, 储元) 计数维度（单计量兼容入口）
pub async fn stock_mark_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
) -> Result<f64, String> {
    stock_mark_dim_tx(conn, prod, storage, StockDim::Qty).await
}

async fn stock_mark_decimal_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
) -> Result<Decimal, String> {
    let mark: Option<Decimal> = sqlx::query_scalar(
        r#"SELECT COALESCE(sm.mark, 0)
           FROM isahl."zc_id_production_rr_storage" r
           LEFT JOIN isahl."zc_id_scale" sm ON sm.id = r.qk_qty
           WHERE r.ref_left = $1 AND r.ref_right = $2 AND r.deleted_at IS NULL"#,
    )
    .bind(prod)
    .bind(storage)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("stock_mark_decimal_tx: {e}"))?;
    Ok(mark.unwrap_or_default())
}

/// 已引用标量必须存在且 mark 非 NULL；只有未引用的可选腿才由调用方解释为零。
async fn scalar_mark_decimal_tx(
    conn: &mut sqlx::PgConnection,
    scalar_id: i64,
) -> Result<Decimal, String> {
    let mark: Option<Option<Decimal>> =
        sqlx::query_scalar(r#"SELECT mark FROM isahl."zc_id_scale" WHERE id = $1"#)
            .bind(scalar_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| format!("scalar_mark_decimal_tx: {e}"))?;
    match mark {
        Some(Some(mark)) => Ok(mark),
        Some(None) => Err(format!(
            "scalar_mark_decimal_tx: mark 为 NULL id={scalar_id}"
        )),
        None => Err(format!(
            "scalar_mark_decimal_tx: 标量行不存在 id={scalar_id}"
        )),
    }
}

async fn scalar_mark_tx(conn: &mut sqlx::PgConnection, scalar_id: i64) -> Result<f64, String> {
    scalar_mark_decimal_tx(conn, scalar_id)
        .await?
        .to_f64()
        .ok_or_else(|| format!("scalar_mark_tx: 数值超出 f64 表示范围 id={scalar_id}"))
}

/// 事务版：确保数值对应的标量行存在（find_or_create by mark），返回标量 ID
async fn ensure_scalar_tx(conn: &mut sqlx::PgConnection, value: Decimal) -> Result<i64, String> {
    let existing: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_scal-common" WHERE mark = $1 ORDER BY id LIMIT 1"#,
    )
    .bind(value)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("ensure_scalar find tx: {}", e))?;
    if let Some(id) = existing {
        return Ok(id);
    }
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-common" (mark) VALUES ($1) RETURNING id"#,
    )
    .bind(value)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("ensure_scalar insert tx: {}", e))?;
    Ok(id)
}

/// 事务版：Voucher 净变（old → 冲销，new → 应用）；语义与 apply_voucher 一致，
/// 在调用方事务内执行（凭证行与物化原子）。
pub async fn apply_voucher_tx(
    conn: &mut sqlx::PgConnection,
    old: Option<&HashMap<String, Value>>,
    new: Option<&HashMap<String, Value>>,
) -> Result<(), String> {
    if let Some(old) = old {
        if let Some(prod) = get_title_id(old) {
            let income = match get_id(old, "qk_income").or_else(|| get_id(old, "qk_qty")) {
                Some(sid) => scalar_mark_decimal_tx(conn, sid).await?,
                None => Decimal::ZERO,
            };
            let outgo = match get_id(old, "qk_outgo").or_else(|| get_id(old, "qk_qty")) {
                Some(sid) => scalar_mark_decimal_tx(conn, sid).await?,
                None => Decimal::ZERO,
            };
            if let Some(obj) = get_id(old, "fk_obj-storage") {
                apply_stock_delta_decimal_tx(conn, prod, obj, -income).await?;
            }
            if let Some(subj) = get_id(old, "fk_subj-storage") {
                apply_stock_delta_decimal_tx(conn, prod, subj, outgo).await?;
            }
        }
    }
    if let Some(new) = new {
        if let Some(prod) = get_title_id(new) {
            let income = match get_id(new, "qk_income").or_else(|| get_id(new, "qk_qty")) {
                Some(sid) => scalar_mark_decimal_tx(conn, sid).await?,
                None => Decimal::ZERO,
            };
            let outgo = match get_id(new, "qk_outgo").or_else(|| get_id(new, "qk_qty")) {
                Some(sid) => scalar_mark_decimal_tx(conn, sid).await?,
                None => Decimal::ZERO,
            };
            let obj_storage = get_id(new, "fk_obj-storage");
            let subj_storage = get_id(new, "fk_subj-storage");
            if let Some(obj) = obj_storage {
                apply_stock_delta_decimal_tx(conn, prod, obj, income).await?;
            }
            if let Some(subj) = subj_storage {
                apply_stock_delta_decimal_tx(conn, prod, subj, -outgo).await?;
            }
            if let Some(id) = get_id(new, "id") {
                let main = obj_storage.or(subj_storage);
                if let Some(storage) = main {
                    let after = stock_mark_decimal_tx(conn, prod, storage).await?;
                    backfill_voucher_balance_decimal_leg_tx(
                        conn,
                        id,
                        income,
                        outgo,
                        after,
                        VoucherBalanceLeg::for_storages(obj_storage, subj_storage),
                    )
                    .await?;
                }
            }
        }
    }
    Ok(())
}

/// 凭证族表静态 SQL 集（编译期固化：表名是字面量，正文单一来源）。
/// 族成员新增 = 在此加一行；`chain_tail` 保留 `{title_col}` 列占位
/// （凭证族统一列占位模式，见 [`voucher_title_column`]——列名亦为编译期枚举的字面量）。
struct VoucherFamilySql {
    probe: &'static str,
    backfill: &'static str,
    dup_code: &'static str,
    soft_delete: &'static str,
    chain_tail: &'static str,
}

macro_rules! voucher_family_sql {
    ($table:literal) => {
        VoucherFamilySql {
            probe: concat!(
                "SELECT EXISTS (SELECT 1 FROM isahl.\"",
                $table,
                "\" WHERE id = $1)"
            ),
            backfill: concat!(
                "UPDATE isahl.\"",
                $table,
                "\" \
                 SET qk_pre_balance = $1, qk_balance = $2, updated_at = NOW() WHERE id = $3"
            ),
            dup_code: concat!(
                "SELECT EXISTS (SELECT 1 FROM isahl.\"",
                $table,
                "\" v \
                 WHERE v.code = $1 AND v.deleted_at IS NULL \
                   AND ($2::bigint IS NULL OR v.id <> $2))"
            ),
            soft_delete: concat!(
                "UPDATE isahl.\"",
                $table,
                "\" \
                 SET deleted_at = NOW(), updated_at = NOW() WHERE id = $1"
            ),
            chain_tail: concat!(
                "SELECT CAST(COALESCE(sm.mark, 0) AS float8) \
                 FROM isahl.\"",
                $table,
                "\" v \
                 JOIN isahl.\"zc_id_scale\" sm ON sm.id = v.qk_balance \
                 WHERE v.{title_col} = $1 \
                   AND (v.\"fk_obj-storage\" = $2 OR v.\"fk_subj-storage\" = $2) \
                   AND v.qk_balance IS NOT NULL AND v.deleted_at IS NULL \
                 ORDER BY v.id DESC LIMIT 1"
            ),
        }
    };
}

const VOUCHER_FAMILIES: &[VoucherFamilySql] = &[
    voucher_family_sql!("zc_id_stat-sto-voucher"),
    voucher_family_sql!("zc_id_stat-com-voucher"),
    voucher_family_sql!("zc_id_stat-tsp-voucher"),
    voucher_family_sql!("zc_id_stat-slf-voucher"),
    voucher_family_sql!("zc_id_stat-whs-voucher"),
];

/// 缺省族（探测未命中 / 调用方未传 id 时的既有回落口径 = sto）
const DEFAULT_VOUCHER_FAMILY: &VoucherFamilySql = &VOUCHER_FAMILIES[0];

/// 凭证余额回填目标表探测（fix-wz-capacity-calculation：余额链表感知）——
/// 返回持有该凭证 id 的凭证族（编译期固化 SQL 集内匹配，无注入面）。
/// 此前硬编码 stat-sto-voucher：对 com/tsp/slf 凭证恒 0 行匹配，余额链静默失明。
async fn voucher_balance_table_tx(
    conn: &mut sqlx::PgConnection,
    id: i64,
) -> Result<Option<&'static VoucherFamilySql>, String> {
    for fam in VOUCHER_FAMILIES {
        let hit: bool = sqlx::query_scalar(fam.probe)
            .bind(id)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| format!("voucher table probe: {e}"))?;
        if hit {
            return Ok(Some(fam));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, Copy)]
enum VoucherBalanceLeg {
    Net,
    Income,
    Outgo,
}

impl VoucherBalanceLeg {
    fn for_storages(obj: Option<i64>, subj: Option<i64>) -> Self {
        match (obj, subj) {
            (Some(obj), Some(subj)) if obj == subj => Self::Net,
            (Some(_), _) => Self::Income,
            (None, Some(_)) => Self::Outgo,
            (None, None) => Self::Net,
        }
    }

    fn effective_amounts(self, income: Decimal, outgo: Decimal) -> (Decimal, Decimal) {
        match self {
            Self::Net => (income, outgo),
            Self::Income => (income, Decimal::ZERO),
            Self::Outgo => (Decimal::ZERO, outgo),
        }
    }
}

/// 余额链回填（表感知）：qk_pre_balance/qk_balance 写回凭证所在表；链首判定同表。
/// 公开兼容入口按单账户净额 before = after − income + outgo 反推；
/// 双边写径使用内部腿感知入口，避免目标储元重复扣减来源储元的 outgo。
///
/// 公开给平台 position module 复用：调用方已算好 `after` 与进出量，本函数只做
/// 族探测 + 标量行创建 + 回写。族不在 [`VOUCHER_FAMILIES`] 内 ⇒ 诚实跳过。
pub async fn backfill_voucher_balance_tx(
    conn: &mut sqlx::PgConnection,
    voucher_id: i64,
    income: f64,
    outgo: f64,
    after: f64,
) -> Result<(), String> {
    let transition = BalanceTransition::try_from_after_f64(after, income, outgo)
        .map_err(|e| format!("balance backfill tx: {e}"))?;
    persist_balance_transition_tx(conn, voucher_id, transition).await
}

/// Decimal 原生余额回填入口（与旧 f64 入口同语义，单账户净额 `Net` 腿）：
/// 调用方已用 `Decimal` 算好 `after` 与进出量，避免经 f64 舍入/精度损失。
pub async fn backfill_voucher_balance_decimal_tx(
    conn: &mut sqlx::PgConnection,
    voucher_id: i64,
    income: Decimal,
    outgo: Decimal,
    after: Decimal,
) -> Result<(), String> {
    backfill_voucher_balance_decimal_leg_tx(
        conn,
        voucher_id,
        income,
        outgo,
        after,
        VoucherBalanceLeg::Net,
    )
    .await
}

async fn backfill_voucher_balance_decimal_leg_tx(
    conn: &mut sqlx::PgConnection,
    voucher_id: i64,
    income: Decimal,
    outgo: Decimal,
    after: Decimal,
    leg: VoucherBalanceLeg,
) -> Result<(), String> {
    let (income, outgo) = leg.effective_amounts(income, outgo);
    let transition = BalanceTransition::try_from_after(after, income, outgo)
        .ok_or_else(|| "balance backfill tx: Decimal 溢出".to_string())?;
    persist_balance_transition_tx(conn, voucher_id, transition).await
}

async fn persist_balance_transition_tx(
    conn: &mut sqlx::PgConnection,
    voucher_id: i64,
    transition: BalanceTransition,
) -> Result<(), String> {
    let Some(fam) = voucher_balance_table_tx(conn, voucher_id).await? else {
        return Ok(()); // 凭证 id 不在族表——诚实跳过，不伪造余额
    };
    // fix-wz-capacity-concurrency：期初统一反推 before = after − income + outgo——
    // 原「链起点期初=0」是纯凭证世界（库存从 0 起链）的约定；容量池存在未凭证化
    // 基线（种子/手工上架）时首个凭证期初被错记为 0（pre/bal 对内部不一致）。
    // 证书计算使用 Decimal，非有限 f64 不得经 unwrap_or_default 静默变为零。
    let pre_id = ensure_scalar_tx(conn, transition.before).await?;
    let bal_id = ensure_scalar_tx(conn, transition.after).await?;
    sqlx::query(fam.backfill)
        .bind(pre_id)
        .bind(bal_id)
        .bind(voucher_id)
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("balance backfill tx: {e}"))?;
    Ok(())
}

fn voucher_materialization_recompute_sql(title_col: &str) -> Result<DynamicSql, String> {
    let title_ident = Ident::parse(title_col).map_err(|e| format!("voucher title column: {e}"))?;
    DynamicSql::build(
        r#"SELECT COALESCE(SUM(
             CASE WHEN v."fk_obj-storage" = $2 THEN COALESCE(im.mark, 0) ELSE 0 END
             - CASE WHEN v."fk_subj-storage" = $2 THEN COALESCE(om.mark, 0) ELSE 0 END
           ), 0),
           COUNT(*) FILTER (
             WHERE (v."fk_obj-storage" = $2
                    AND COALESCE(v.qk_income, v.qk_qty) IS NOT NULL
                    AND (im.id IS NULL OR im.mark IS NULL))
                OR (v."fk_subj-storage" = $2
                    AND COALESCE(v.qk_outgo, v.qk_qty) IS NOT NULL
                    AND (om.id IS NULL OR om.mark IS NULL))
           )
           FROM isahl."zc_id_stat-sto-voucher" v
           LEFT JOIN isahl."zc_id_scale" im ON im.id = COALESCE(v.qk_income, v.qk_qty)
           LEFT JOIN isahl."zc_id_scale" om ON om.id = COALESCE(v.qk_outgo, v.qk_qty)
           WHERE v.{} = $1 AND v.deleted_at IS NULL"#,
        &[SqlPart::Ident(title_ident)],
    )
    .map_err(|e| format!("voucher materialization audit: 构造重算 SQL 失败: {e}"))
}

async fn materialized_qty_decimal_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
) -> Result<Decimal, String> {
    let materialized: Option<(Option<i64>, Option<Decimal>)> = sqlx::query_as(
        r#"SELECT r.qk_qty, sm.mark
           FROM isahl."zc_id_production_rr_storage" r
           LEFT JOIN isahl."zc_id_scale" sm ON sm.id = r.qk_qty
           WHERE r.ref_left = $1 AND r.ref_right = $2 AND r.deleted_at IS NULL"#,
    )
    .bind(prod)
    .bind(storage)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("voucher materialization audit: 读取物化值失败: {e}"))?;
    match materialized {
        None => Err("voucher materialization audit: 有效 rr_storage 行缺失".into()),
        Some((None, _)) => Err("voucher materialization audit: qk_qty 缺失".into()),
        Some((Some(scalar_id), None)) => Err(format!(
            "voucher materialization audit: 标量缺失或 mark 为 NULL id={scalar_id}"
        )),
        Some((Some(_), Some(mark))) => Ok(mark),
    }
}

async fn recompute_direct_voucher_qty_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
) -> Result<Decimal, String> {
    let title_col = voucher_title_column(&mut *conn).await?;
    let recompute = voucher_materialization_recompute_sql(title_col)?;
    let (recomputed, missing_source_values): (Decimal, i64) = sqlx::query_as(recompute.sql_safe())
        .bind(prod)
        .bind(storage)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| format!("voucher materialization audit: 全量重算失败: {e}"))?;
    if missing_source_values > 0 {
        return Err(format!(
            "voucher materialization audit: {missing_source_values} 条相关凭证引用缺失或 NULL 标量"
        ));
    }
    Ok(recomputed)
}

/// 对指定 (产品, 直接储元) 的 Qty 物化值与有效凭证事实全量重算对账。
///
/// expected 独立于 `rr_storage.qk_qty`：目标储元收入为正、来源储元支出为负，
/// 同一储元同时位于两侧时取净额；软删凭证不参与。未凭证化基线/盘点/嵌套
/// 不在本证书范围，若存在会作为 drift 披露，不自动修数。
pub async fn audit_voucher_materialization_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
) -> Result<MaterializationCertificate, String> {
    let incremental = materialized_qty_decimal_tx(conn, prod, storage).await?;
    let fully_recomputed = recompute_direct_voucher_qty_tx(conn, prod, storage).await?;
    Ok(MaterializationCertificate {
        incremental,
        fully_recomputed,
    })
}

/// 独立递归重算嵌套 Qty：每节点直接凭证净变 + 直接子节点的完整重算值。
fn audit_rollup_node_tx<'a>(
    conn: &'a mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
    ancestors: Vec<i64>,
) -> std::pin::Pin<Box<dyn Future<Output = Result<RollupCertificate, String>> + Send + 'a>> {
    Box::pin(async move {
        if ancestors.len() >= 50 {
            return Err("rollup materialization audit: 嵌套深度超过 50".into());
        }
        if ancestors.contains(&storage) {
            return Err(format!(
                "rollup materialization audit: 检测到嵌套环 storage={storage}"
            ));
        }
        let incremental = materialized_qty_decimal_tx(conn, prod, storage).await?;
        let direct = recompute_direct_voucher_qty_tx(conn, prod, storage).await?;
        let child_ids: Vec<i64> = sqlx::query_scalar(
            r#"SELECT ref_right FROM isahl."zc_id_storage_rr_stock-in"
               WHERE ref_left = $1 AND ref_right IS NOT NULL AND deleted_at IS NULL
               ORDER BY ref_right, id"#,
        )
        .bind(storage)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| format!("rollup materialization audit: 子储元读取失败: {e}"))?;
        let mut path = ancestors;
        path.push(storage);
        let mut children = Vec::with_capacity(child_ids.len());
        let mut descendants_valid = true;
        for child in child_ids {
            let certificate = audit_rollup_node_tx(&mut *conn, prod, child, path.clone()).await?;
            descendants_valid &= certificate.is_valid();
            let subtotal = certificate.try_fully_recomputed().ok_or_else(|| {
                format!("rollup materialization audit: 子节点汇总 Decimal 溢出 child={child}")
            })?;
            children.push(subtotal);
        }
        Ok(RollupCertificate::new(
            incremental,
            direct,
            children,
            descendants_valid,
        ))
    })
}

/// 对指定根储元执行嵌套 Qty 物化与源面递归重算对账；不自动修数。
pub async fn audit_rollup_materialization_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
) -> Result<RollupCertificate, String> {
    audit_rollup_node_tx(conn, prod, storage, Vec::new()).await
}

async fn latest_stocktake_counted_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
) -> Result<Decimal, String> {
    let source: Option<(Option<i64>, Option<Decimal>)> = sqlx::query_as(
        r#"SELECT d.qk_qty, sc.mark
           FROM isahl."zc_id_deta-counting" d
           LEFT JOIN isahl."zc_id_scale" sc ON sc.id = d.qk_qty
           LEFT JOIN isahl."zc_id_scal-date" sd ON sd.id = d.qk_date
           WHERE d.fk_production = $1 AND d.fk_storage = $2 AND d.deleted_at IS NULL
           ORDER BY sd.date DESC NULLS LAST, d.id DESC LIMIT 1"#,
    )
    .bind(prod)
    .bind(storage)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("stocktake projection audit: 实盘源读取失败: {e}"))?;
    match source {
        None => Err("stocktake projection audit: 有效盘点明细缺失".into()),
        Some((None, _)) => Err("stocktake projection audit: qk_qty 缺失".into()),
        Some((Some(scalar_id), None)) => Err(format!(
            "stocktake projection audit: 实盘标量缺失或 mark 为 NULL id={scalar_id}"
        )),
        Some((Some(_), Some(counted))) => Ok(counted),
    }
}

/// 对账最新有效盘点明细、账面 Qty 与 mv_inventory 的实盘/variance 投影。
pub async fn audit_stocktake_projection_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
) -> Result<StocktakeCertificate, String> {
    let book = materialized_qty_decimal_tx(conn, prod, storage).await?;
    let counted = latest_stocktake_counted_tx(conn, prod, storage).await?;
    let projected: Option<(Option<Decimal>, Option<Decimal>)> = sqlx::query_as(
        "SELECT last_counted_qty, variance FROM isahl.mv_inventory \
         WHERE production_id = $1 AND storage_id = $2",
    )
    .bind(prod)
    .bind(storage)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("stocktake projection audit: MV 投影读取失败: {e}"))?;
    let Some((projected_counted, projected_variance)) = projected else {
        return Err("stocktake projection audit: mv_inventory 对应行缺失".into());
    };
    Ok(StocktakeCertificate::new(
        book,
        counted,
        projected_counted,
        projected_variance,
    ))
}

fn stocktake_calibration_insert_sql(title_col: &str) -> Result<DynamicSql, String> {
    let title = Ident::parse(title_col).map_err(|e| format!("stocktake calibration title: {e}"))?;
    DynamicSql::build(
        r#"INSERT INTO isahl."zc_id_stat-whs-voucher"
           (id, code, notice, {}, "fk_obj-storage", "fk_subj-storage", qk_income, qk_outgo,
            _t_, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '盘点校准', $2, $3, $4, $5, $6,
                   '实例', $7, $8, $9, $10) RETURNING id"#,
        &[SqlPart::Ident(title)],
    )
    .map_err(|e| format!("stocktake calibration: 构造凭证 SQL 失败: {e}"))
}

/// 以最新有效实盘值编制单边校准凭证；同 code 由事务 advisory lock + 判重保证幂等。
/// 返回 None 表示同 code 已应用；零差额返回有效证书但不写凭证。
pub async fn apply_stocktake_calibration_tx(
    conn: &mut sqlx::PgConnection,
    prod: i64,
    storage: i64,
    code: &str,
    dk: (Option<i64>, Option<i64>, Option<i64>),
    user_id: i64,
) -> Result<Option<StocktakeCalibrationCertificate>, String> {
    let isolation: String = sqlx::query_scalar("SHOW transaction_isolation")
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| format!("stocktake calibration: 隔离级读取失败: {e}"))?;
    if isolation != "read committed" {
        return Err(format!(
            "stocktake calibration: 需要 READ COMMITTED，当前为 {isolation}；禁止旧快照过校准"
        ));
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(code)
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("stocktake calibration: 幂等锁失败: {e}"))?;
    let existing: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_stat-sto-voucher"
           WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(code)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("stocktake calibration: 幂等判重失败: {e}"))?;
    if existing.is_some() {
        return Ok(None);
    }
    let locked_row: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_production_rr_storage"
           WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL FOR UPDATE"#,
    )
    .bind(prod)
    .bind(storage)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("stocktake calibration: 库存行锁失败: {e}"))?;
    if locked_row.is_none() {
        return Err("stocktake calibration: 有效 rr_storage 行缺失".into());
    }
    let book_before = materialized_qty_decimal_tx(conn, prod, storage).await?;
    let counted = latest_stocktake_counted_tx(conn, prod, storage).await?;
    let delta = counted - book_before;
    if delta.is_zero() {
        return Ok(Some(StocktakeCalibrationCertificate::new(
            book_before,
            counted,
            Decimal::ZERO,
            book_before,
        )));
    }
    let scalar: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-common" (code, notice, mark)
           VALUES ($1, '盘点校准数量', $2) RETURNING id"#,
    )
    .bind(format!("{code}:qty"))
    .bind(delta.abs())
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("stocktake calibration: 数量标量写入失败: {e}"))?;
    let (obj, subj, income, outgo) = if delta.is_sign_positive() {
        (Some(storage), None, Some(scalar), None)
    } else {
        (None, Some(storage), None, Some(scalar))
    };
    let title_col = voucher_title_column(&mut *conn).await?;
    let insert = stocktake_calibration_insert_sql(title_col)?;
    let voucher_id: i64 = sqlx::query_scalar(insert.sql_safe())
        .bind(code)
        .bind(prod)
        .bind(obj)
        .bind(subj)
        .bind(income)
        .bind(outgo)
        .bind(user_id)
        .bind(dk.0)
        .bind(dk.1)
        .bind(dk.2)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| format!("stocktake calibration: 凭证写入失败: {e}"))?;
    let mut record = HashMap::new();
    record.insert("id".into(), Value::from(voucher_id));
    record.insert(title_col.into(), Value::from(prod));
    if let Some(storage) = obj {
        record.insert("fk_obj-storage".into(), Value::from(storage));
        record.insert("qk_income".into(), Value::from(scalar));
    }
    if let Some(storage) = subj {
        record.insert("fk_subj-storage".into(), Value::from(storage));
        record.insert("qk_outgo".into(), Value::from(scalar));
    }
    apply_voucher_tx(conn, None, Some(&record)).await?;
    let book_after = materialized_qty_decimal_tx(conn, prod, storage).await?;
    let certificate = StocktakeCalibrationCertificate::new(book_before, counted, delta, book_after);
    if !certificate.is_valid() {
        return Err(format!(
            "stocktake calibration: 校正后账面未收敛到实盘: {certificate:?}；调用方必须回滚"
        ));
    }
    Ok(Some(certificate))
}

/// 嵌套置入/取出 rollup：before/after 状态迁移（行存在=置入；删除/软删=取出）
pub async fn apply_nest(
    pool: &PgPool,
    old: Option<&HashMap<String, Value>>,
    new: Option<&HashMap<String, Value>>,
) -> Result<(), String> {
    let (old_parent, old_child, old_deleted) = match old {
        Some(o) => (
            get_id(o, "ref_left"),
            get_id(o, "ref_right"),
            o.get("deleted_at").map(|v| !v.is_null()).unwrap_or(false),
        ),
        None => (None, None, false),
    };
    let (new_parent, new_child, new_id) = match new {
        Some(n) => (
            get_id(n, "ref_left"),
            get_id(n, "ref_right"),
            get_id(n, "id"),
        ),
        None => (None, None, None),
    };

    let old_before = old_parent.is_some() && old_child.is_some() && !old_deleted;
    let old_after = match (old_parent, old_child) {
        (Some(p), Some(c)) => is_currently_nested(pool, p, c).await?,
        _ => false,
    };
    let new_before = match (new_parent, new_child, new_id) {
        (Some(p), Some(c), Some(id)) => is_currently_nested_excl(pool, p, c, id).await?,
        _ => false,
    };
    let new_after = match (new_parent, new_child) {
        (Some(p), Some(c)) => is_currently_nested(pool, p, c).await?,
        _ => false,
    };

    if old_before && !old_after {
        if let (Some(parent), Some(child)) = (old_parent, old_child) {
            for (prod, total) in products_with_stock(pool, child).await? {
                apply_stock_delta(pool, prod, parent, -total).await?;
            }
        }
    }
    if !new_before && new_after {
        if let (Some(parent), Some(child)) = (new_parent, new_child) {
            for (prod, total) in products_with_stock(pool, child).await? {
                apply_stock_delta(pool, prod, parent, total).await?;
            }
        }
    }
    Ok(())
}

/// 嵌套环/冗余校验（写入前调用；返回 Err 阻断写入）
pub async fn validate_nest(
    pool: &PgPool,
    new: Option<&HashMap<String, Value>>,
) -> Result<(), String> {
    let new = match new {
        Some(n) => n,
        None => return Ok(()),
    };
    let parent = match get_id(new, "ref_left") {
        Some(p) => p,
        None => return Ok(()),
    };
    let child = match get_id(new, "ref_right") {
        Some(c) => c,
        None => return Ok(()),
    };
    if parent == child {
        return Err("storage nest: ref_left cannot equal ref_right".to_string());
    }
    // 检查 A：新父的祖先链含新子（真环）
    for anc in storage_ancestors(pool, parent).await? {
        if anc == child {
            return Err(format!(
                "storage nest cycle detected (child {} under parent {})",
                child, parent
            ));
        }
    }
    // 检查 B：新父是新子的非直接祖先（冗余置入防双重 rollup）
    if !is_currently_nested(pool, parent, child).await? {
        for anc in storage_ancestors(pool, child).await? {
            if anc == parent {
                return Err(format!(
                    "storage nest redundant containment (child {} already under parent {})",
                    child, parent
                ));
            }
        }
    }
    Ok(())
}

/// 从记录取 id 字段（兼容 number 与 string 序列化）
fn get_id(record: &HashMap<String, Value>, field: &str) -> Option<i64> {
    record.get(field).and_then(|v| match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    })
}

/// 从凭证记录取「物/交易对象」列值（列名随模型演进：`fk_payload` 优先，旧调用方
/// 仍传 `fk_production`）——调用方以自己落库时的物理列名构造 HashMap，两种键都识别，
/// 两态（模型同步前后）调用方无需同步升级即可正确物化。
fn get_title_id(record: &HashMap<String, Value>) -> Option<i64> {
    get_id(record, TITLE_COLUMN_CURRENT).or_else(|| get_id(record, "fk_production"))
}

// ============================================
// isahl.mv_inventory 自检自愈（用户定稿：视图落地 = Rust 自愈，非手工 DDL）
// ============================================

/// `mv_inventory` 可观测状态（交接单 §2）：启动自愈与周期刷新之外的统一只读探测。
///
/// `state` 枚举（稳定字符串，健康面/告警可对齐）：
/// - `ready`：视图存在、列集与声明一致且 `ispopulated=true`
/// - `unpopulated`：视图存在且列集一致但 `ispopulated=false`（PG 55000 / CT 409 对应态）
/// - `definition_drift`：视图列集 ≠ 声明 `MV_INVENTORY_COLUMNS`
/// - `missing`：视图不存在
/// - `missing_base_columns`：基表缺声明源列（附缺失列清单；模型未同步降级态）
/// - `missing_base_table`：基表不存在（旧模型降级态）
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MvInventoryStatus {
    pub ready: bool,
    pub populated: bool,
    pub state: &'static str,
    pub missing_base_columns: Vec<String>,
}

impl MvInventoryStatus {
    fn degraded(state: &'static str, missing_base_columns: Vec<String>) -> Self {
        Self {
            ready: false,
            populated: false,
            state,
            missing_base_columns,
        }
    }
}

/// 探测 `isahl.mv_inventory` 当前可观测状态（只读；不执行 DDL/REFRESH）。
pub async fn mv_inventory_status(pool: &PgPool) -> Result<MvInventoryStatus, String> {
    let base: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.tables WHERE table_schema = 'isahl' AND table_name = 'zc_id_production_rr_storage')",
    )
    .fetch_one(pool)
    .await
    .map_err(|e| format!("mv_inventory 状态基表探测失败: {e}"))?;
    if !base {
        return Ok(MvInventoryStatus::degraded(
            "missing_base_table",
            Vec::new(),
        ));
    }

    let missing = mv_inventory_missing_base_columns(pool).await?;
    if !missing.is_empty() {
        return Ok(MvInventoryStatus::degraded("missing_base_columns", missing));
    }

    let populated: Option<bool> = sqlx::query_scalar(
        "SELECT ispopulated FROM pg_matviews WHERE schemaname = 'isahl' AND matviewname = 'mv_inventory'",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("mv_inventory 状态视图探测失败: {e}"))?;
    let Some(populated) = populated else {
        return Ok(MvInventoryStatus::degraded("missing", Vec::new()));
    };

    let matches = matview_matches_declared(pool, "mv_inventory", MV_INVENTORY_COLUMNS).await?;
    if !matches {
        return Ok(MvInventoryStatus {
            ready: false,
            populated,
            state: "definition_drift",
            missing_base_columns: Vec::new(),
        });
    }

    Ok(MvInventoryStatus {
        ready: populated,
        populated,
        state: if populated { "ready" } else { "unpopulated" },
        missing_base_columns: Vec::new(),
    })
}

/// 自检自愈：确保 `isahl.mv_inventory` 物化视图存在（启动时调用，幂等）。
///
/// 自检：`pg_matviews` 探测 `isahl.mv_inventory`——已存在直接返回 Ok（零副作用）。
/// 自愈：基表 `zc_id_production_rr_storage` 存在且**声明读取的源列齐全**时执行内嵌幂等 DDL
/// （`MV_INVENTORY_DDL`：CREATE MATERIALIZED VIEW IF NOT EXISTS + 索引）+ 初始 REFRESH。
/// 降级两态（均 `log::warn` + Ok，不阻断启动；视图留待模型对齐后由自愈自动落地）：
/// - 基表缺失（pre/prod 旧模型无此表）；
/// - 基表缺声明源列（`MV_INVENTORY_BASE_COLUMNS`，如模型已声明但 ns 库未下发 `sk_unit-pricing`）
///   —— MUST NOT 执行 DDL、MUST NOT DROP 既有视图（保留最后可用定义），模型同步后下一次自愈自动升级。
///
/// 失败返回 Err（由调用方 fail-fast 或周期重试兜底，仿 evo_agent::ensure_schema）。
///
/// DDL 为本模块编译期常量数组（非用户输入）——`AssertSqlSafe` 审计标注放行
/// （先例：`executor.rs` SideEffect::RawSql 同模式）。
pub async fn ensure_mv_inventory(pool: &PgPool) -> Result<(), String> {
    // 基表探测：pre/prod 无 zc_id_production_rr_storage → 降级跳过（不阻断启动）
    let base: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.tables WHERE table_schema = 'isahl' AND table_name = 'zc_id_production_rr_storage')",
    )
    .fetch_one(pool)
    .await
    .map_err(|e| format!("mv_inventory 基表探测失败: {e}"))?;
    if !base {
        log::warn!(
            "isahl.zc_id_production_rr_storage 不存在——mv_inventory 自愈跳过（环境模型未含库存基表）"
        );
        return Ok(());
    }

    // 源列预检（模型同步面）：声明读取的基表列缺任一 ⇒ 降级（warn + Ok）。
    // 判据放在视图存在性/漂移重建**之前**——缺列时绝不 DROP 既有视图（2026-10-20 事故：
    // 模型声明 `sk_unit-pricing` 已入 meta_fields、ns 库未下发 ⇒ 旧逻辑先 DROP 再 CREATE 失败，
    // 视图被摧毁且启动链 fail-fast 崩溃重启）。
    let missing = mv_inventory_missing_base_columns(pool).await?;
    if !missing.is_empty() {
        log::warn!(
            "isahl.mv_inventory 自愈跳过：基表 zc_id_production_rr_storage 缺声明列 {:?}（模型未同步到本库；同步后下次自愈自动落地）",
            missing
        );
        return Ok(());
    }

    // 自检：视图列集与**声明**（`MV_INVENTORY_COLUMNS`）完全一致（列名 + 顺序）→ 幂等返回；
    // 缺失/多余/列名漂移 → DROP（CASCADE）后按内嵌 DDL 重建（自愈升级）。
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_matviews WHERE schemaname = 'isahl' AND matviewname = 'mv_inventory')",
    )
    .fetch_one(pool)
    .await
    .map_err(|e| format!("mv_inventory 自检失败: {e}"))?;
    if exists {
        let ready = matview_matches_declared(pool, "mv_inventory", MV_INVENTORY_COLUMNS).await?;
        if ready {
            // 定义就绪——幂等返回前补一次刷新（启动自愈：覆盖快照滞后——reset/重启后
            // 视图存在但数据为旧时点或空）。
            // 批注 555ca3ab 复现链：schema 重放仅建 mv 不填充（ispopulated=false）时，
            // CONCURRENTLY 报「不能用于物化视图未被产生之前」且永不自行恢复（死锁）——
            // 未填充（f）先做非并发 REFRESH（初始填充），已填充（t）才 CONCURRENTLY。
            if let Err(e) = crate::mv_refinement::refresh_mv_inventory_autocommit(pool).await {
                log::warn!("isahl.mv_inventory 启动刷新失败（周期任务兜底）: {e}");
            }
            return Ok(()); // 定义就绪——幂等返回
        }
        // 定义漂移：列集 ≠ 声明 → DROP 重建（后续走自愈 DDL）
        log::warn!("isahl.mv_inventory 定义漂移（库内列集 ≠ 声明 MV_INVENTORY_COLUMNS）——重建视图");
        sqlx::query(sqlx::AssertSqlSafe(
            "DROP MATERIALIZED VIEW IF EXISTS isahl.mv_inventory CASCADE",
        ))
        .execute(pool)
        .await
        .map_err(|e| format!("mv_inventory 漂移重建 DROP 失败: {e}"))?;
    }

    // 自愈：执行内嵌 DDL（编译期常量数组）
    for &ddl in MV_INVENTORY_DDL {
        sqlx::query(sqlx::AssertSqlSafe(ddl))
            .execute(pool)
            .await
            .map_err(|e| format!("mv_inventory 自愈 DDL 失败: {e}"))?;
    }
    // 初始 REFRESH（空视图或存量数据物化）
    crate::mv_refinement::refresh_mv_inventory_autocommit(pool)
        .await
        .map_err(|e| format!("mv_inventory 初始 REFRESH 失败: {e}"))?;
    log::info!("isahl.mv_inventory 物化视图已自愈创建（DDL + 索引 + 初始 REFRESH）");
    Ok(())
}

// ═══════════════════════════════════════════════════════
// isahl.mv_title_ownership 自检自愈（模式同 ensure_mv_inventory）
// ═══════════════════════════════════════════════════════

/// 自检自愈：确保 `isahl.mv_title_ownership` 物化视图存在（启动时调用，幂等）。
///
/// 模式同 [`ensure_mv_inventory`]：视图存在且 `net_qty` 列就绪 → 幂等返回（补一次
/// 刷新覆盖快照滞后）；定义漂移 → DROP 后按内嵌 DDL 重建；基表
/// `zc_id_stat-sto-voucher` 缺失（pre/prod 旧模型）→ 降级 `log::warn` 返回 Ok
/// 不阻断启动；其余失败返回 Err（调用方 fail-fast）。
///
/// 「物」列就位判据（[`voucher_title_column`]）：库内无 `fk_payload`（模型未同步）时，
/// 内嵌 DDL 既不能创建也不能重建——既有视图定义原样保留，仅照常刷新
/// （物权写径后的补刷依赖此分支）。
pub async fn ensure_mv_title_ownership(pool: &PgPool) -> Result<(), String> {
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| format!("mv_title_ownership 连接获取失败: {e}"))?;
    crate::mv_refinement::lock_mv_title_ownership_refresh_session(&mut conn).await?;
    let outcome = ensure_mv_title_ownership_locked(&mut conn).await;
    let unlock = crate::mv_refinement::unlock_mv_title_ownership_refresh_session(&mut conn).await;
    crate::mv_refinement::finish_refresh_session(conn, unlock, outcome).await
}

/// title 会话 advisory lock 内的自愈主体（探测 / DROP 重建 / DDL / 初始 REFRESH / 既有视图刷新）。
async fn ensure_mv_title_ownership_locked(conn: &mut sqlx::PgConnection) -> Result<(), String> {
    // 1. 基表探测：无 zc_id_stat-sto-voucher → 降级跳过（不阻断启动）
    let base: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.tables WHERE table_schema = 'isahl' AND table_name = 'zc_id_stat-sto-voucher')",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("mv_title_ownership 基表探测失败: {e}"))?;
    if !base {
        log::warn!(
            "isahl.zc_id_stat-sto-voucher 不存在——mv_title_ownership 自愈跳过（环境模型未含凭证基表）"
        );
        return Ok(());
    }

    // 2. 「物」列探测：库内是否已同步到当前模型列（fk_payload）
    let title_col = voucher_title_column(&mut *conn).await?;
    let current_model = title_col == TITLE_COLUMN_CURRENT;

    // 3. 视图就绪判据：net_qty 列就绪 ∧ 定义引用当前「物」列
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_matviews WHERE schemaname = 'isahl' AND matviewname = 'mv_title_ownership')",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("mv_title_ownership 自检失败: {e}"))?;
    if exists {
        // 列集判据 = 与声明（`MV_TITLE_OWNERSHIP_COLUMNS`）完全一致（列名 + 顺序）
        let columns_ok =
            matview_matches_declared(&mut *conn, "mv_title_ownership", MV_TITLE_OWNERSHIP_COLUMNS)
                .await?;
        // 定义引用判据：既有定义必须引用当前「物」列（引用旧列 fk_production → 漂移重建）
        let def_current: bool = columns_ok
            && sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_matviews WHERE schemaname = 'isahl' \
                 AND matviewname = 'mv_title_ownership' AND definition LIKE '%' || $1 || '%')",
            )
            .bind(TITLE_COLUMN_CURRENT)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| format!("mv_title_ownership 定义判据失败: {e}"))?;
        if def_current {
            crate::mv_refinement::refresh_mv_title_ownership_existing_conn(&mut *conn).await?;
            return Ok(()); // 定义就绪——刷新后幂等返回
        }
        if !current_model {
            // 旧模型：既有定义即其模型定义（不判漂移）→ 保持定义，仅刷新
            log::warn!(
                "isahl.mv_title_ownership 库内「物」列 = {}（模型未同步）——保持既有视图定义并刷新",
                title_col
            );
            crate::mv_refinement::refresh_mv_title_ownership_existing_conn(&mut *conn).await?;
            return Ok(());
        }
        // 定义漂移：旧版缺 net_qty 列，或定义未引用当前「物」列 → DROP 重建（后续走自愈 DDL）
        log::warn!(
            "isahl.mv_title_ownership 定义漂移（缺 net_qty 列或未引用 {}）——重建视图",
            TITLE_COLUMN_CURRENT
        );
        sqlx::query(sqlx::AssertSqlSafe(
            "DROP MATERIALIZED VIEW IF EXISTS isahl.mv_title_ownership CASCADE",
        ))
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("mv_title_ownership 漂移重建 DROP 失败: {e}"))?;
    } else if !current_model {
        log::warn!(
            "isahl.mv_title_ownership 缺失且库内「物」列 = {}（模型未同步）——无法按当前模型列创建，跳过",
            title_col
        );
        return Ok(());
    }

    // 自愈：执行内嵌 DDL（编译期常量数组）+ 初始 REFRESH
    for &ddl in MV_TITLE_OWNERSHIP_DDL {
        sqlx::query(sqlx::AssertSqlSafe(ddl))
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("mv_title_ownership 自愈 DDL 失败: {e}"))?;
    }
    sqlx::query(sqlx::AssertSqlSafe(
        "REFRESH MATERIALIZED VIEW isahl.mv_title_ownership",
    ))
    .execute(&mut *conn)
    .await
    .map_err(|e| format!("mv_title_ownership 初始 REFRESH 失败: {e}"))?;
    log::info!("isahl.mv_title_ownership 物化视图已自愈创建（DDL + 索引 + 初始 REFRESH）");
    Ok(())
}

// ═══════════════════════════════════════════════════════
// 初始物权凭证原语（add-subject-certificate-title）
// ═══════════════════════════════════════════════════════

/// 初始物权凭证 INSERT 模板：`{title_col}` = 库内当前「物」列（[`voucher_title_column`]）。
///
/// 占位替换值恒为该函数的两个编译期字面量之一，替换结果经 `AssertSqlSafe` 执行
/// （同 [`voucher_balance_table_tx`] 表感知分支的既有写法）。
const TITLE_VOUCHER_INSERT_SQL: &str = r#"INSERT INTO isahl."zc_id_stat-whs-voucher"
           (id, code, notice, fk_subject, {title_col}, qk_income,
            dk_scene, dk_factor, dk_function, created_by_id)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7, $8, $9)
           RETURNING id"#;

/// 编制初始物权凭证（主体取得物）——事务内库函数。
///
/// 物权语义写径原语：主体（`fk_subject`）取得物（交易对象列，如证书实体）时
/// 编制单边 IN 凭证（落仓储凭证叶 `zc_id_stat-whs-voucher`，标量 `qk_income`=份数），
/// `mv_title_ownership` 刷新后自动生成 (主体, 物) 关联项。授权/资产取得同构复用。
/// 物列取库内当前「物」列（[`voucher_title_column`]），与视图读列同源。
///
/// - 幂等：同 `code` 未删除凭证已存在 → 跳过返回 `Ok(None)`
/// - 类列形态 1（§4.3.3）：`dk_*` 由调用方经 `ontology_binding::resolve` 解析传入，
///   `_f_/_t_` 由触发器从 `dk_function.code` 前缀派生，本函数不手写类列
/// - 不物化库存：物权凭证只确立属权关联（走 mv_title_ownership 口径），
///   需要 (物, 储元) 库存记账时由调用方另行调用 apply_* 原语
pub async fn create_title_voucher_tx(
    tx: &mut sqlx::PgConnection,
    subject_id: i64,
    production_id: i64,
    code: &str,
    qty: f64,
    dk: (Option<i64>, Option<i64>, Option<i64>),
    user_id: i64,
) -> Result<Option<i64>, String> {
    // 幂等判重：同 code 未删除凭证已存在 → 跳过
    let dup: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_stat-whs-voucher"
           WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(code)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| format!("title voucher 幂等判重失败: {e}"))?;
    if dup.is_some() {
        return Ok(None);
    }

    // 份数标量行（qk_income 标量引用）
    let scalar_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-common" (id, code, notice, mark, created_by_id)
           VALUES (isahl.gen_next_uid(554), $1, '物权份数', $2::numeric, $3) RETURNING id"#,
    )
    .bind(code)
    .bind(rust_decimal::Decimal::from_f64(qty).unwrap_or_default())
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| format!("title voucher 标量行失败: {e}"))?;

    // 单边 IN 凭证：交易对象列 = 库内当前「物」列（与 mv_title_ownership 读列同源，
    // 模型同步前后两态一致）；dk 派生形态——类列由触发器推导
    let title_col = voucher_title_column(&mut *tx).await?;
    let insert_sql = TITLE_VOUCHER_INSERT_SQL.replace("{title_col}", title_col);
    let voucher_id: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(insert_sql))
        .bind(code)
        .bind(format!(
            "主体物权取得 subject={subject_id} production={production_id}"
        ))
        .bind(subject_id)
        .bind(production_id)
        .bind(scalar_id)
        .bind(dk.0)
        .bind(dk.1)
        .bind(dk.2)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| format!("title voucher 凭证落库失败: {e}"))?;
    Ok(Some(voucher_id))
}

// ═══════════════════════════════════════════════════════
// 库存判定守卫（fix-wz-capacity-inventory-guard）
// 锁内链尾余额判定 + 边界校验 + code 幂等退化（外源/断链凭证）
// ═══════════════════════════════════════════════════════

/// 守卫应用结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoucherApply {
    /// 凭证已物化（判定通过）
    Applied,
    /// 同 code 凭证已存在——幂等跳过（未物化）
    SkippedDuplicate,
}

/// 守卫原语错误：区分业务性拒绝（边界越界）与内部失败
#[derive(Debug, Clone, PartialEq)]
pub enum GuardError {
    /// 边界拒绝（after 越界）——业务性失败（超卖/重复回补），调用方应映射为业务错误
    BoundRejected {
        product: i64,
        storage: i64,
        after: f64,
        min: Option<f64>,
        max: Option<f64>,
    },
    /// 数据库/内部失败
    Db(String),
}

impl std::fmt::Display for GuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GuardError::BoundRejected {
                product,
                storage,
                after,
                min,
                max,
            } => write!(
                f,
                "库存边界拒绝: (product={product}, storage={storage}) after={after} min={:?} max={:?}",
                min, max
            ),
            GuardError::Db(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for GuardError {}

/// 从记录取 f64 守卫参数（`__min`/`__max`；兼容 number 与 numeric string）
fn get_f64(record: &HashMap<String, Value>, field: &str) -> Option<f64> {
    record.get(field).and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    })
}

/// 从记录取字符串守卫参数（`__code`）
fn get_str(record: &HashMap<String, Value>, field: &str) -> Option<String> {
    record.get(field).and_then(|v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

/// 库存判定守卫：锁内链尾余额判定 + 边界校验 + code 幂等退化。
///
/// `rec` 约定键（均缺省可选；无 `__code` 时行为与 `apply_voucher_tx` 完全一致）：
/// - `__code`: 凭证确定性 code。同 code 凭证已存在 → `SkippedDuplicate`（幂等跳过，不物化）。
/// - `__min` / `__max`: 边界校验（after = 当前值 ± 本凭证净变；越界 `GuardError::BoundRejected`）。
///   **回补路径（IN，如签收/取消回补）MUST NOT 传 `__max`**——回补是修正语义（把已扣减量还回），
///   被上界拒绝会阻断业务（货已送达却签收失败）；账漂移由净额核算/对账暴露（fix-tms-voucher-ledger-guards）。
///   `__max` 仅用于扣减侧（下单/出库）防超容。
///
/// 判定顺序（同一 FOR UPDATE 容量行锁内，与物化串行）：
/// 1. code 幂等检查（同 code 非本次凭证已存在 → 重放/并发重提幂等跳过）；
/// 2. 链尾判定：该 (product, storage) 最近 `qk_balance IS NOT NULL` 凭证余额为当前值；
///    链尾不可用（外源导入/断链：全 NULL 或无凭证）→ 物化 mark（COALESCE 0 兜底）为当前值；
/// 3. 边界校验（`__min`/`__max` 越界 → BoundRejected，调用方事务回滚，本凭证不落库）；
/// 4. 物化 + balance 回填（复用 `apply_voucher_tx`）。
///
/// 跨 action 双回补（如围栏入库后签收释放，code 不同）由边界校验拦截：链尾当前值已含
/// 首次回补，第二次 after 超 `__max` 拒绝。
pub async fn apply_guarded_voucher_tx(
    conn: &mut sqlx::PgConnection,
    rec: &HashMap<String, Value>,
) -> Result<VoucherApply, GuardError> {
    // 幂等索引惰性自愈（进程内 once，fix-dispatch-inventory-reconciliation D6）：
    // 不依赖 Gateway 启动时序——reset-db 重放后首个守卫写路径补齐索引，杜绝 42P10。
    if let Err(e) = ensure_voucher_idempotency_tx(conn).await {
        log::warn!("voucher idempotency 惰性自愈失败（降级继续，下次写路径重试）: {e}");
    }
    let Some(code) = get_str(rec, "__code") else {
        // 无守卫参数 → 纯物化（存量语义零变化）
        apply_voucher_tx(conn, None, Some(rec))
            .await
            .map_err(GuardError::Db)?;
        return Ok(VoucherApply::Applied);
    };
    let min = get_f64(rec, "__min");
    let max = get_f64(rec, "__max");

    let prod = get_title_id(rec)
        .ok_or_else(|| GuardError::Db("guarded voucher: 交易对象列缺失".to_string()))?;
    let storage = get_id(rec, "fk_obj-storage")
        .or_else(|| get_id(rec, "fk_subj-storage"))
        .ok_or_else(|| {
            GuardError::Db(
                "guarded voucher: 主储元（fk_obj-storage/fk_subj-storage）缺失".to_string(),
            )
        })?;
    let income = match get_id(rec, "qk_income").or_else(|| get_id(rec, "qk_qty")) {
        Some(sid) => scalar_mark_tx(conn, sid).await.map_err(GuardError::Db)?,
        None => 0.0,
    };
    let outgo = match get_id(rec, "qk_outgo").or_else(|| get_id(rec, "qk_qty")) {
        Some(sid) => scalar_mark_tx(conn, sid).await.map_err(GuardError::Db)?,
        None => 0.0,
    };
    let delta = income - outgo;
    let self_id = get_id(rec, "id");

    // 1. 锁容量行（与物化同锁：串行化同 (product, storage) 的判定+物化）
    ensure_stock_row_dim_tx(conn, prod, storage, StockDim::Qty)
        .await
        .map_err(GuardError::Db)?;
    // fix-wz-capacity-concurrency：判定侧表跟随——dup/软删/链尾三处查询此前写死
    // stat-sto-voucher，对 com/tsp/slf 凭证族恒空转（dup 仅靠 INSERT 唯一索引兜底、
    // 软删恒 no-op、链尾恒 None 退物化 mark）。按凭证 id 探测族表，缺省回落 sto。
    let family: &'static VoucherFamilySql = match self_id {
        Some(id) => voucher_balance_table_tx(conn, id)
            .await
            .map_err(GuardError::Db)?
            .unwrap_or(DEFAULT_VOUCHER_FAMILY),
        None => DEFAULT_VOUCHER_FAMILY,
    };

    // 2. code 幂等检查（同 code 非本次凭证已存在 → 重放/并发重提，幂等跳过）
    let dup: bool = sqlx::query_scalar(family.dup_code)
        .bind(&code)
        .bind(self_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| GuardError::Db(format!("guarded voucher code 幂等检查失败: {e}")))?;
    if dup {
        // 本次凭证（调用方已 INSERT）为重复——软删清理（审计事实不留重复行）；
        // 调用方未传 id 时无法软删，仅返回跳过（凭证残留由调用方负责）。
        if let Some(self_id) = self_id {
            sqlx::query(family.soft_delete)
                .bind(self_id)
                .execute(&mut *conn)
                .await
                .map_err(|e| GuardError::Db(format!("guarded voucher 重复凭证软删失败: {e}")))?;
        }
        return Ok(VoucherApply::SkippedDuplicate);
    }

    // 3. 链尾余额判定（表感知 + 交易对象列感知 + OUT 方向入链：fk_obj-storage OR fk_subj-storage——
    // 单方向凭证（如 COM-OUT 只有 subj 储元）此前即使表对了也进不了链）
    let title_col = voucher_title_column(&mut *conn)
        .await
        .map_err(GuardError::Db)?;
    let chain_tail_sql = family.chain_tail.replace("{title_col}", title_col);
    let chain_tail: Option<f64> = sqlx::query_scalar(sqlx::AssertSqlSafe(chain_tail_sql))
        .bind(prod)
        .bind(storage)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| GuardError::Db(format!("guarded voucher 链尾判定失败: {e}")))?;

    let cur = match chain_tail {
        Some(b) => b,
        // 退化分支：外源/断链（balance 全 NULL 或无凭证）→ 物化 mark 兜底
        None => stock_mark_tx(conn, prod, storage)
            .await
            .map_err(GuardError::Db)?,
    };
    let after = cur + delta;
    if let Some(mx) = max {
        if after > mx {
            return Err(GuardError::BoundRejected {
                product: prod,
                storage,
                after,
                min,
                max,
            });
        }
    }
    if let Some(mn) = min {
        if after < mn {
            return Err(GuardError::BoundRejected {
                product: prod,
                storage,
                after,
                min,
                max,
            });
        }
    }

    // 4. 物化 + balance 回填（复用既有原语，锁内重入无害）
    apply_voucher_tx(conn, None, Some(rec))
        .await
        .map_err(GuardError::Db)?;

    // 5. 库存物化视图刷新（校准：守卫判定与 UI 展示同源——mv_inventory 快照滞后
    //    会导致"判定可售但列表显示旧值"分叉；CONCURRENTLY 刷新，失败 warn 不阻断
    //    业务（周期自动刷新兜底，见 MvInventoryRefreshHandler））
    //    批注 555ca3ab：mv 首建/重建后 ispopulated=false——CONCURRENTLY 对空视图报错；
    //    且任何刷新错误若不在 savepoint 内会毒化整个业务事务（后续语句全报
    //    "当前事务被终止"）。整个刷新块以 SAVEPOINT 隔离：失败 ROLLBACK TO SAVEPOINT
    //    并仅 warn，外层业务仍可提交；未填充视图跳过而不发起非并发全锁刷新。
    match crate::mv_refinement::refresh_mv_inventory_guarded_tx(conn).await {
        Ok(crate::mv_refinement::MvRefreshOutcome::Refreshed) => {}
        Ok(outcome) => log::warn!("guarded voucher: mv_inventory 跳过刷新（{outcome}）"),
        Err(e) => log::warn!(
            "guarded voucher: mv_inventory 刷新失败（已回滚 savepoint，周期任务兜底）: {e}"
        ),
    }
    Ok(VoucherApply::Applied)
}

/// 凭证幂等唯一索引名（与 `VOUCHER_IDEMPOTENCY_DDL` 一一对应，自愈探测用）
pub const VOUCHER_IDEMPOTENCY_INDEXES: &[&str] = &[
    "uq_zc_id_stat-tsp-voucher_code_active",
    "uq_zc_id_stat-com-voucher_code_active",
];

/// INVALID 残留清理 DDL（与 `VOUCHER_IDEMPOTENCY_DDL` 一一对应）。
///
/// 为什么是静态常量而非 `format!` 拼名：sqlx 0.9 的 `raw_sql` 参数 trait `SqlSafeStr` 只对
/// `&'static str` 实现（`&String` / `&str` 运行期值均不满足）⇒ 动态字符串无法编译通过；
/// 静态常量同时消除注入面。
pub const VOUCHER_IDEMPOTENCY_INVALID_DROP_DDL: &[&str] = &[
    r#"DROP INDEX IF EXISTS isahl."uq_zc_id_stat-tsp-voucher_code_active""#,
    r#"DROP INDEX IF EXISTS isahl."uq_zc_id_stat-com-voucher_code_active""#,
];

/// 凭证幂等唯一索引 DDL（编译期常量——AssertSqlSafe 审计标注放行，仿 MV_INVENTORY_DDL）
///
/// 部分唯一索引：`(code) WHERE deleted_at IS NULL`——同 code 未删除凭证唯一，
/// 并发重放/重提由 DB 硬拦截，配合守卫原语 code 幂等检查形成双保险。
///
/// **MUST 用 `CONCURRENTLY`**：目标表是 PG **继承父表**（`zc_id_stat-com-voucher` /
/// `-tsp-voucher`），非并发建索引取 ShareLock 会**波及继承子表** ⇒ 与在线业务写（子表
/// `UPDATE` / `INSERT` / `DELETE`）必然死锁。2026-09-13~28 的 PG 日志实测 **1688 条**
/// 「检测到死锁」，其中 `CREATE UNIQUE INDEX` 出现 **75 次**为绝对主角
/// （对 `DELETE FROM` 41 / `UPDATE …sto-voucher` 7）。`CONCURRENTLY` 只取轻量锁，不阻塞并发写。
///
/// **约束**：`CONCURRENTLY` 不能在事务块内执行 ⇒ 本 DDL 只在**启动期 autocommit 单语句**
/// 上下文（`ensure_voucher_idempotency(pool)`）执行；MUST NOT 在业务事务内执行。
pub const VOUCHER_IDEMPOTENCY_DDL: &[&str] = &[
    r#"CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS "uq_zc_id_stat-tsp-voucher_code_active"
       ON isahl."zc_id_stat-tsp-voucher" (code) WHERE deleted_at IS NULL"#,
    r#"CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS "uq_zc_id_stat-com-voucher_code_active"
       ON isahl."zc_id_stat-com-voucher" (code) WHERE deleted_at IS NULL"#,
];

/// 凭证幂等唯一索引自愈（仿 ensure_mv_inventory 模式）：探测已存在 → 幂等返回；
/// 缺失 → 执行内嵌幂等 DDL；DDL 失败 warn 降级返回 Ok（索引缺失仅弱化并发兜底，
/// 不阻断启动——业务判定仍由守卫原语边界校验兜底）。
pub async fn ensure_voucher_idempotency(pool: &PgPool) -> Result<(), String> {
    for ((ddl, drop_ddl), index_name) in VOUCHER_IDEMPOTENCY_DDL
        .iter()
        .zip(VOUCHER_IDEMPOTENCY_INVALID_DROP_DDL.iter())
        .zip(VOUCHER_IDEMPOTENCY_INDEXES.iter())
    {
        // 探测含**有效性**：`CONCURRENTLY` 中途失败会留下 INVALID 索引，而 `IF NOT EXISTS`
        // 会跳过它 ⇒ 必须显式识别并先 DROP，否则该索引永远修不好（唯一约束长期缺位）。
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_index i \
             JOIN pg_class c ON c.oid = i.indexrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'isahl' AND c.relname = $1 AND i.indisvalid)",
        )
        .bind(index_name)
        .fetch_one(pool)
        .await
        .map_err(|e| format!("voucher 幂等索引自检失败: {e}"))?;
        if valid {
            continue;
        }
        // INVALID 残留（或表重建后的同名残留）先清，再走 `CONCURRENTLY` 建（静态 DDL，零注入面）。
        let _ = sqlx::raw_sql(*drop_ddl).execute(pool).await;
        // **MUST 用 `raw_sql`（simple query protocol）**：`CONCURRENTLY` 在 extended protocol 的
        // 隐式事务内会被 PG 拒绝（`CREATE INDEX CONCURRENTLY cannot run inside a transaction block`）。
        match sqlx::raw_sql(*ddl).execute(pool).await {
            Ok(_) => log::info!("voucher 幂等唯一索引已自愈创建: {index_name}"),
            Err(e) => log::warn!("voucher 幂等唯一索引创建失败（降级继续）: {e}"),
        }
    }
    Ok(())
}

/// 进程级惰性自愈标志：仅 ensure 成功后置位（失败 warn 降级、下次写路径重试）。
static VOUCHER_IDEMPOTENCY_ENSURED: AtomicBool = AtomicBool::new(false);

/// 连接内**只读探测**（守卫原语只持有事务连接，不持有 pool）：
/// 索引齐全且有效 ⇒ 置位进程级标志并 `Ok`；缺失/无效 ⇒ `Err`（调用方 `warn` 降级继续）。
///
/// **MUST NOT 在本函数（业务事务内）执行 DDL**（2026-09-29 实证，替代原「连接内变体」写法）：
/// ① 目标表是 PG **继承父表**（`zc_id_stat-com-voucher` / `-tsp-voucher`）⇒
///    `CREATE UNIQUE INDEX` 取的 ShareLock **波及继承子表**，与并发子表写
///    （`UPDATE`/`INSERT`/`DELETE`）**必然死锁** —— PG 日志实测 1688 条「检测到死锁」中
///    `CREATE UNIQUE INDEX` 出现 **75 次**为绝对主角；
/// ② DDL 是**事务性**的 ⇒ 外层业务事务回滚会连带回滚索引创建 ⇒ 索引建不上、标志不置位
///    ⇒ 下一次写路径重试 ⇒ **反复死锁**。
///
/// 补建**唯一通道** = 启动期 `ensure_voucher_idempotency(pool)`（autocommit 单语句 +
/// `CONCURRENTLY`，不取排他锁）。运行期探测到缺失仅告警不阻断：缺失会弱化并发兜底
/// （`ON CONFLICT (code)` 可能报 42P10），恢复方式 = 重启 Gateway 触发启动期自愈。
pub async fn ensure_voucher_idempotency_tx(conn: &mut sqlx::PgConnection) -> Result<(), String> {
    if VOUCHER_IDEMPOTENCY_ENSURED.load(Ordering::Relaxed) {
        return Ok(());
    }
    for index_name in VOUCHER_IDEMPOTENCY_INDEXES {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_index i \
             JOIN pg_class c ON c.oid = i.indexrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'isahl' AND c.relname = $1 AND i.indisvalid)",
        )
        .bind(index_name)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| format!("voucher 幂等索引探测失败: {e}"))?;
        if !valid {
            return Err(format!(
                "voucher 幂等唯一索引缺失或无效: {index_name}（补建通道 = 启动期 \
                 ensure_voucher_idempotency；MUST NOT 在业务事务内建——继承父表 DDL 会与子表写死锁、且随事务回滚）"
            ));
        }
    }
    VOUCHER_IDEMPOTENCY_ENSURED.store(true, Ordering::Relaxed);
    Ok(())
}
