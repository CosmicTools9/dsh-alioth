//! ngac_org — 组织任职体系 ↔ NGAC 认知派生链**唯一实现**（B-0 收编）
//!
//! 认知/委托派生系（add-ngac-cognition-derived-ua / add-ngac-delegation）单一定义
//! 落位本模块：推导 CTE [`COGNITION_CTE`] / [`DELEGATED_CTE`]、幂等物化
//! [`ensure_cognition_uas`]、存量实例码 UA association 迁移
//! [`migrate_legacy_position_associations`]（B-1 配套，调用方 D-2/Phase C）、
//! 持有者反解 [`cognition_derived_user_holders`] /
//! [`cognition_derived_holders_batch`]。
//!
//! 消费方（SSO `ngac/pip.rs`、`/auth/me` 矩阵、`permissions.rs` 决策、Gateway
//! `resolve_user_permissions`、本模块成员解析）MUST 引用常量 / 调用函数，
//! **禁止复制 SQL**（NGAC_SPEC §2.2.3/§2.2.4 消费同源义务）。
//!
//! 推导链：user → empl-agent/empl-natural(fk_user) →
//! `zc_id_subj-post_rr_employee`(ref_left=岗位, ref_right=雇员) → position；
//! 全部边 `deleted_at IS NULL`。
//!
//! 语义收敛（integrate-framework-cognition-ua）：审批/通知成员解析目标可为
//! ① 认知派生名（`position:{类别code}` / `view:{code}`，任职桥持有者；
//!    类别 = 岗位 `ck_category` 指向的 `zc_id_category` **基表行或 zc_id_cate-position 叶表行** code）、
//! ② 岗位标识（id / code / notice，直管 fk_user ∪ 任职桥持有者）、
//! ③ 指派型 UA 名（`ngac_user_rr_attribute` 物化成员，兼容既有角色配置）。
//! 三者并集去重——岗位任职（读侧派生）与指派 UA 不再双轨分叉。
//!
//! org 资源行级 OA heal（cover-org-resources-ngac B-2，M221 收编）：岗位
//! `positions` / 部门 `departments` 行级 object attribute 幂等 ensure
//! （[`heal_position_scope`] / [`heal_department_scope`]，含部门子集 OA 树
//! ancestor 闭包与集合 OA 兜底）单一定义落位本模块——identity-org
//! `ngac_org_ensure` 自 M221 起为薄转发，**禁止第二份实现**（消费同源义务）。
//! 语义同 [`ensure_cognition_uas`]：失败仅 warn、绝不阻断 org 主写。
//!
//! 另持**行级可见集解析单源**（openspec add-ai-agent-relation-search D1-A，自 SSO
//! `ngac/pip.rs` + `ngac/pdp/list.rs` 移入）：[`inherited_user_attributes`]（有效 UA 行）、
//! [`accessible_resource_ids`]（逐资源 deny-overrides 判定集）、[`resolve_visible_ids`]
//! （bootstrap/admin/密级上限编排）——SSO `/api/ngac/pdp/list` 与 ai-agent 宿主作用域解析
//! 一律消费本模块，MUST NOT 复制判定 SQL（门禁 `check-ngac-decision-chain-single-source`）。

use crate::sql_dispatch::{DynamicSql, SqlFragment, SqlPart, StaticSql};
use crate::AliothError;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};

/// 属权/创建者派生点查的 type→物理表解析面（组合根注册表快照单源；见
/// `ngac_host::ownership_tables`）。下游与测试经本重导出消费，MUST NOT 各自复制映射。
pub use ngac_host::{ownership_table_for, register_ownership_tables, resolve_ownership_table};

/// 委托派生 CTE（add-ngac-delegation D2，B-0 收编）——与认知派生同构：被委托人
/// 的有效 UA 集并入 active 且时间窗内的委托 UA。委托源在 SSO 侧（PEP 侧上下文
/// 提示不含委托派生）。消费方 MUST 引用本常量，禁止复制。参数约定：`$1` = 被委托人。
///
/// **授权方活跃判据**（harden-ngac-delegation-dead-principal）：委托行除自身
/// `status='active'` + 时间窗外，其授权方账号（`fk_delegator`）`auth_users.is_active`
/// MUST 为真——禁用账号 MUST NOT 经委托链持续向被委托人供权（与 `COGNITION_CTE` 语义
/// 变体的 is_active 过滤同向，见 `ngac_org.rs` 认知/通知变体）。只读账号态，MUST NOT
/// 改写委托行 `status`（重新启用即恢复供给）。
pub const DELEGATED_CTE: &str = r#"
delegated_ua AS (
    SELECT ua.id
    FROM isahl_auth.ngac_delegation d
    JOIN isahl_auth.ngac_user_attribute ua ON ua.id = d.fk_user_attribute AND ua.deleted_at IS NULL
    JOIN isahl_auth.auth_users du ON du.id = d.fk_delegator AND du.is_active = TRUE
    WHERE d.fk_delegatee = $1 AND d.status = 'active' AND d.deleted_at IS NULL
      AND d.date_st <= NOW() AND d.date_ed > NOW()
)
"#;

/// 组织节点集合单一 SQL 片段（`zc_id_subj-org` 父表）。
///
/// 承载规约：`openspec/specs/consolidation-platform-support/spec.md`。
///
/// PG 表继承语义下对父表查询自动覆盖全部组织叶表（department / legal /
/// non-banking-legal / bank-commercial 等）与中间表行；模型扩展组织叶无需改代码。
/// 消费方 MUST 经 `DynamicSql::build(..., SqlPart::Static(StaticSql::new(ORG_NODE_SQL)))`
/// 复用本片段，MUST NOT 维护闭式叶表白名单。
pub const ORG_NODE_SQL: &str = r#"isahl."zc_id_subj-org""#;

fn org_node_sql_error(e: impl std::fmt::Display) -> sqlx::Error {
    sqlx::Error::Protocol(format!("ORG_NODE_SQL 装配失败: {e}"))
}

/// 组织节点存在性（`zc_id_subj-org` 继承面，未删除）。
pub async fn org_node_exists(pool: &PgPool, id: i64) -> Result<bool, sqlx::Error> {
    let sql = DynamicSql::build(
        r#"SELECT EXISTS (SELECT 1 FROM {} WHERE id = $1 AND deleted_at IS NULL)"#,
        &[SqlPart::Static(StaticSql::new(ORG_NODE_SQL))],
    )
    .map_err(org_node_sql_error)?;
    sqlx::query_scalar(sql.sql_safe())
        .bind(id)
        .fetch_one(pool)
        .await
}

/// 组织子树（根自身 level 0；沿 `org_rr_subordinate` 下钻，深度上限 64 防脏数据环）。
///
/// `ORG_NODE_SQL` 单一节点片段同时用于根与每层子节点，覆盖全部 `zc_id_subj-org` 继承面。
pub async fn org_subtree(
    pool: &PgPool,
    root_id: i64,
) -> Result<Vec<(i64, String, i32)>, sqlx::Error> {
    let sql = DynamicSql::build(
        r#"WITH RECURSIVE subtree AS (
            SELECT o.id, COALESCE(o.notice, '') AS notice, 0 AS level
            FROM {} o
            WHERE o.id = $1 AND o.deleted_at IS NULL
            UNION ALL
            SELECT n.id, COALESCE(n.notice, ''), s.level + 1
            FROM subtree s
            JOIN isahl."zc_id_subj-org_rr_subordinate" r ON r.ref_left = s.id AND r.deleted_at IS NULL
            JOIN {} n ON n.id = r.ref_right AND n.deleted_at IS NULL
            WHERE s.level < 64
        )
        SELECT id, notice, level FROM subtree ORDER BY level, id"#,
        &[
            SqlPart::Static(StaticSql::new(ORG_NODE_SQL)),
            SqlPart::Static(StaticSql::new(ORG_NODE_SQL)),
        ],
    )
    .map_err(org_node_sql_error)?;
    sqlx::query_as(sql.sql_safe())
        .bind(root_id)
        .fetch_all(pool)
        .await
}

/// 认知链推导 CTE（add-ngac-cognition-derived-ua D3，B-0 收编）——推导链唯一实现。
/// 消费方（SSO `ngac/pip.rs`、`/auth/me` 矩阵、`permissions.rs` 决策、Gateway
/// `resolve_user_permissions`、`ensure_cognition_uas`）MUST 引用本常量拼装，禁止复制
/// （NGAC_SPEC §2.2.3/§2.2.4 消费同源义务）。
/// 推导链与 `/auth/me` 主体认知同构：
/// user → empl-agent/empl-natural(fk_user) → post_rr_employee(ref_left=岗位, ref_right=雇员)
///      → position；岗位 → 视角关联行（`zc_id_subj-post_rr_view`）→ relation-post_view_r_tags
///      → tags-post_view。全部边 deleted_at IS NULL。
/// `position:` 派生名取岗位 `ck_category` → `zc_id_category` 继承面的类别 code；
/// 类别行须为基表行或岗位类目叶表 `zc_id_cate-position`（`tableoid IN (...)`）——
/// 其他子族字典与空 `ck_category` 均不派生（B-1 align-cognition-ua-category）。
/// 岗位行 `code` 仅作业务标识，不参与派生命名。参数约定：CTE 内引用 `$1` = fk_user。
pub const COGNITION_CTE: &str = r#"
my_positions AS (
    SELECT sp.id, sp.code, c.code AS category_code
    FROM isahl."zc_id_empl-agent" ea
    JOIN isahl."zc_id_subj-post_rr_employee" spre
        ON spre.ref_right = ea.id AND spre.deleted_at IS NULL
    JOIN isahl."zc_id_subj-position" sp
        ON sp.id = spre.ref_left AND sp.deleted_at IS NULL
    LEFT JOIN isahl.zc_id_category c
        ON c.id = sp.ck_category AND c.tableoid IN ('isahl.zc_id_category'::regclass, 'isahl.zc_id_cate-position'::regclass)
        AND c.deleted_at IS NULL
    WHERE ea.fk_user = $1 AND ea.deleted_at IS NULL
    UNION
    SELECT sp.id, sp.code, c.code AS category_code
    FROM isahl."zc_id_empl-natural" en
    JOIN isahl."zc_id_subj-post_rr_employee" spre
        ON spre.ref_right = en.id AND spre.deleted_at IS NULL
    JOIN isahl."zc_id_subj-position" sp
        ON sp.id = spre.ref_left AND sp.deleted_at IS NULL
    LEFT JOIN isahl.zc_id_category c
        ON c.id = sp.ck_category AND c.tableoid IN ('isahl.zc_id_category'::regclass, 'isahl.zc_id_cate-position'::regclass)
        AND c.deleted_at IS NULL
    WHERE en.fk_user = $1 AND en.deleted_at IS NULL
),
cognition_ua_names AS (
    SELECT 'position:' || mp.category_code AS o_name
    FROM my_positions mp
    WHERE mp.category_code IS NOT NULL AND mp.category_code <> ''
    UNION
    SELECT 'view:' || vt.code
    FROM my_positions mp
    JOIN isahl."zc_id_subj-post_rr_view" v
        ON v.ref_left = mp.id AND v.deleted_at IS NULL
    JOIN isahl."zc_id_relation-post_view_r_tags" r
        ON r.ref_left = v.id AND r.deleted_at IS NULL
    JOIN isahl."zc_id_tags-post_view" vt
        ON vt.id = r.ref_right AND vt.deleted_at IS NULL
    WHERE vt.code IS NOT NULL AND vt.code <> ''
)
"#;

// conditions 求值器（`ConditionContext` / `evaluate_conditions`）唯一实现已上移
// `ngac-decision` crate（openspec extract-ngac-decision-core）：消费方直接
// `use ngac_decision::{...}`，本模块不再持有副本。

/// 认知派生 UA 自动确保（add-ngac-cognition-derived-ua D2，B-0 收编）：
/// 首次遇到未物化的 `position:{类别code}` / `view:{code}` 名时幂等创建 UA 行，
/// 供管理面对其建立 association。先幂等 upsert `default` 策略类
/// （`fk_policy_class` NOT NULL + FK，实测 2026-08-26）。
///
/// - 冲突目标 = 部分唯一索引 `(o_name, fk_policy_class) WHERE deleted_at IS NULL`
/// - 失败仅告警不阻断：UA 缺席 = 无关联授予，语义天然 fail-closed
/// - 不触发策略版本 bump（ngac_user_attribute 无版本触发器，UA 不入 PolicyGraph）、
///   不写策略审计日志（系统派生节点，非用户策略编辑）
/// - isahl_auth 扩展表自愈 ensure 语义同源：与 SSO `ngac/ensure.rs` 运行时幂等
///   ensure 先例一致——缺对象幂等创建，绝不因派生物化失败阻断决策主路径
pub async fn ensure_cognition_uas(pool: &PgPool, fk_user: i64) {
    let sql = DynamicSql::build(
        r#"
        WITH {},
        pc_ins AS (
            INSERT INTO isahl_auth.ngac_policy_class (o_name, description)
            VALUES ('default', 'Default policy class')
            ON CONFLICT (o_name) DO NOTHING
            RETURNING id
        ),
        default_pc AS (
            SELECT id FROM pc_ins
            UNION ALL
            SELECT id FROM isahl_auth.ngac_policy_class WHERE o_name = 'default'
            LIMIT 1
        )
        INSERT INTO isahl_auth.ngac_user_attribute (o_name, fk_policy_class, property)
        SELECT cn.o_name, dp.id,
               jsonb_build_object(
                   'derived_from', 'cognition',
                   'source_kind', split_part(cn.o_name, ':', 1),
                   'source_code', split_part(cn.o_name, ':', 2)
               )
        FROM cognition_ua_names cn
        CROSS JOIN default_pc dp
        ON CONFLICT (o_name, fk_policy_class) WHERE deleted_at IS NULL DO NOTHING
        "#,
        &[SqlPart::Static(StaticSql::new(COGNITION_CTE))],
    )
    .expect("模板与实参恒配平（单槽静态片段构造恒不失败）");
    // SQL 由编译期常量 COGNITION_CTE 拼装（无用户输入），经受控静态片段装配（无逃逸）
    if let Err(e) = sqlx::query(sql.sql_safe())
        .bind(fk_user)
        .execute(pool)
        .await
    {
        log::warn!(
            "ensure_cognition_uas: user {} ensure failed: {}",
            fk_user,
            e
        );
    }
}

/// 存量实例码 `position:{岗位code}` UA → 类别码 `position:{类别code}` UA 的
/// association 幂等迁移（B-1 align-cognition-ua-category 配套）。
///
/// B-1 前认知派生命名取岗位**实例 code**（`position:{实例code}`），B-1 起取岗位
/// `ck_category` 指向的 `zc_id_category` **基表行或 zc_id_cate-position 叶表行** code
/// （与 [`COGNITION_CTE`] 同源，其他子族字典与空 `ck_category` 均不派生）。存量实例码 UA 上由管理面配置的
/// association 若不迁移将随 D-2 遗留清理而丢失——本函数在删除前把**仍存活**
/// （`deleted_at IS NULL`）的 association 复制到对应类别 UA。
///
/// - 存量 UA 识别：`position:` 前缀且（`property.derived_from='cognition'`
///   ——B-1 前 ensure 物化标记；或名字不在类别派生名集合内——任何存活岗位的
///   基表类别 code 派生名以外的 `position:` 名）
/// - 对应类别 UA：UA 名后缀 = 岗位实例 code → 该岗位 `ck_category` 基表类别行
///   code；仅当目标类别 UA 存在且该 (UA, OA, policy class) 三元组在目标上不存在
///   才插入 —— `NOT EXISTS`（语义判活）+ `ON CONFLICT … DO NOTHING`
///   （软删残留三元组防撞）双保险，**重复调用恒幂等**
/// - 纯读 + `INSERT … SELECT`：不删除存量 UA/association（遗留清理归调用方），
///   不写策略审计日志（系统迁移非用户策略编辑）；association 版本触发器正常
///   bump（复制即真实策略变更）
///
/// 调用方 = D-2/Phase C 收束任务（本模块不接调用点）。失败经 `sqlx::Result`
/// 上抛、返回本次实际复制行数——迁移中断不得静默，调用方须确认复制成功后方可
/// 处置存量 UA。
pub async fn migrate_legacy_position_associations(pool: &PgPool) -> sqlx::Result<i64> {
    sqlx::query_scalar(concat!(
        r#"
        WITH
        cat_names AS (
            -- 类别派生名集合（B-1 语义，同 COGNITION_CTE 基表行约束）：任一存活
            -- 岗位 ck_category 指向的基表类别 code 派生名，非实例码名
            SELECT DISTINCT 'position:' || c.code AS o_name
            FROM isahl."zc_id_subj-position" sp
            JOIN isahl.zc_id_category c
                ON c.id = sp.ck_category
               AND c.tableoid IN ('isahl.zc_id_category'::regclass, 'isahl.zc_id_cate-position'::regclass)
               AND c.deleted_at IS NULL
            WHERE sp.deleted_at IS NULL AND "#,
        crate::real_position_row!(sp),
        r#" AND c.code IS NOT NULL AND c.code <> ''
        ),
        legacy_ua AS (
            -- 存量实例码 UA：position: 前缀且（B-1 前 ensure 物化标记 或 非类别派生名）
            SELECT ua.id AS src_ua_id, split_part(ua.o_name, ':', 2) AS inst_code
            FROM isahl_auth.ngac_user_attribute ua
            WHERE ua.deleted_at IS NULL
              AND ua.o_name LIKE 'position:%'
              AND (ua.property ->> 'derived_from' = 'cognition'
                   OR NOT EXISTS (SELECT 1 FROM cat_names cn WHERE cn.o_name = ua.o_name))
        ),
        mapped AS (
            -- 实例 code → 类别 code 映射：命中存活岗位且类别为基表行
            SELECT DISTINCT lug.src_ua_id,
                   'position:' || c.code AS dst_o_name
            FROM legacy_ua lug
            JOIN isahl."zc_id_subj-position" sp
                ON sp.code = lug.inst_code AND sp.deleted_at IS NULL AND "#,
        crate::real_position_row!(sp),
        r#"
            JOIN isahl.zc_id_category c
                ON c.id = sp.ck_category
               AND c.tableoid IN ('isahl.zc_id_category'::regclass, 'isahl.zc_id_cate-position'::regclass)
               AND c.deleted_at IS NULL
            WHERE c.code IS NOT NULL AND c.code <> ''
        ),
        dst AS (
            -- 目标类别 UA 必须已物化（deleted_at IS NULL）
            SELECT m.src_ua_id, ua.id AS dst_ua_id
            FROM mapped m
            JOIN isahl_auth.ngac_user_attribute ua
                ON ua.o_name = m.dst_o_name AND ua.deleted_at IS NULL
        ),
        ins AS (
            INSERT INTO isahl_auth.ngac_association
                (fk_user_attribute, fk_object_attribute, ak_access_rights,
                 fk_policy_class, conditions)
            SELECT d.dst_ua_id, a.fk_object_attribute, a.ak_access_rights,
                   a.fk_policy_class, a.conditions
            FROM dst d
            JOIN isahl_auth.ngac_association a
                ON a.fk_user_attribute = d.src_ua_id AND a.deleted_at IS NULL
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_association t
                WHERE t.fk_user_attribute = d.dst_ua_id
                  AND t.fk_object_attribute = a.fk_object_attribute
                  AND t.fk_policy_class = a.fk_policy_class
                  AND t.deleted_at IS NULL
            )
            ON CONFLICT (fk_user_attribute, fk_object_attribute, fk_policy_class)
                DO NOTHING
            RETURNING id
        )
        SELECT COUNT(*) FROM ins
        "#,
    ))
    .fetch_one(pool)
    .await
}

/// 认知派生 UA 的持有者反向解析（add-ngac-cognition-derived-ua D3，评审采纳选项 b；
/// B-0 收编）——`position:{类别code}` / `view:{code}` UA 的持有者（用户 → 雇员 →
/// 岗位类别/标签 code）。供 review/resource 成员清单与后续「岗位成员查询」端点共用
/// ——**唯一实现，禁止第二份**。非认知前缀的 o_name 返回空集。返回 (user_id, username)。
pub async fn cognition_derived_user_holders(
    pool: &PgPool,
    o_name: &str,
) -> sqlx::Result<Vec<(i64, Option<String>)>> {
    if !o_name.starts_with("position:") && !o_name.starts_with("view:") {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, (i64, Option<String>)>(
        r#"
        WITH pos AS (
            SELECT ea.fk_user, sp.id AS position_id, c.code AS category_code
            FROM isahl."zc_id_empl-agent" ea
            JOIN isahl."zc_id_subj-post_rr_employee" spre
                ON spre.ref_right = ea.id AND spre.deleted_at IS NULL
            JOIN isahl."zc_id_subj-position" sp
                ON sp.id = spre.ref_left AND sp.deleted_at IS NULL
            LEFT JOIN isahl.zc_id_category c
                ON c.id = sp.ck_category AND c.tableoid IN ('isahl.zc_id_category'::regclass, 'isahl.zc_id_cate-position'::regclass)
                AND c.deleted_at IS NULL
            WHERE ea.deleted_at IS NULL
            UNION ALL
            SELECT en.fk_user, sp.id, c.code
            FROM isahl."zc_id_empl-natural" en
            JOIN isahl."zc_id_subj-post_rr_employee" spre
                ON spre.ref_right = en.id AND spre.deleted_at IS NULL
            JOIN isahl."zc_id_subj-position" sp
                ON sp.id = spre.ref_left AND sp.deleted_at IS NULL
            LEFT JOIN isahl.zc_id_category c
                ON c.id = sp.ck_category AND c.tableoid IN ('isahl.zc_id_category'::regclass, 'isahl.zc_id_cate-position'::regclass)
                AND c.deleted_at IS NULL
            WHERE en.deleted_at IS NULL
        ),
        holders AS (
            SELECT fk_user FROM pos
            WHERE category_code IS NOT NULL AND 'position:' || category_code = $1
            UNION
            SELECT p.fk_user FROM pos p
            JOIN isahl."zc_id_subj-post_rr_view" v
                ON v.ref_left = p.position_id AND v.deleted_at IS NULL
            JOIN isahl."zc_id_relation-post_view_r_tags" r
                ON r.ref_left = v.id AND r.deleted_at IS NULL
            JOIN isahl."zc_id_tags-post_view" vt
                ON vt.id = r.ref_right AND vt.deleted_at IS NULL
            WHERE vt.code IS NOT NULL AND 'view:' || vt.code = $1
        )
        SELECT DISTINCT u.id, u.username
        FROM holders h
        JOIN isahl_auth.auth_users u ON u.id = h.fk_user
        ORDER BY u.id
        "#,
    )
    .bind(o_name)
    .fetch_all(pool)
    .await
}

/// 属权派生 UA 持有者反向解析（NGAC_SPEC §2.2.6，2026-09-30）。
///
/// 语义：对**指定资源行**（`resource_type` + `fk_resource`）由 `ngac_ownership_policy` 派生
/// 出 `ua_id` 的用户集合——owner（`created_by_id`）/ benefit（`ak_benefit_user`）/
/// permit（`ak_permit_user`）/ access（`ak_access_user`）四路，`op.enabled = TRUE` 且
/// 目标属性 id 命中该路。返回 (user_id, username)。
///
/// 与 [`cognition_derived_user_holders`] 同构：**反向解析**（不是正向派生），供访问审查把
/// 「属权派生持有者」并入 UA 成员清单（否则审查会漏报属权授予）。属权随资源行变化 ⇒
/// MUST 传具体 `fk_resource`；集合级（`fk_resource = 0`）无属权派生（无对应 `zc_id_lifecycle` 行）。
pub async fn ownership_derived_user_holders(
    pool: &PgPool,
    resource_type: &str,
    fk_resource: i64,
    ua_id: i64,
) -> sqlx::Result<Vec<(i64, Option<String>)>> {
    if fk_resource == 0 {
        return Ok(Vec::new());
    }
    let resource_table = ngac_host::resolve_ownership_table(resource_type, None);
    sqlx::query_as::<_, (i64, Option<String>)>(
        r#"
        WITH own AS (
            SELECT r.created_by_id, r.ak_benefit_user, r.ak_permit_user, r.ak_access_user
            FROM isahl_auth.lifecycle_own_res($2, $4) r
        ),
        ownership_users AS (
            SELECT r.created_by_id AS fk_user
            FROM isahl_auth.ngac_ownership_policy op, own r
            WHERE op.resource_type = $1 AND op.enabled = TRUE
              AND op.owner_attr_id = $3

            UNION

            SELECT bu AS fk_user
            FROM isahl_auth.ngac_ownership_policy op, own r,
                 unnest(r.ak_benefit_user) AS bu
            WHERE op.resource_type = $1 AND op.enabled = TRUE
              AND op.benefit_attr_id = $3

            UNION

            SELECT pu
            FROM isahl_auth.ngac_ownership_policy op, own r,
                 unnest(r.ak_permit_user) AS pu
            WHERE op.resource_type = $1 AND op.enabled = TRUE
              AND op.permit_attr_id = $3

            UNION

            SELECT au
            FROM isahl_auth.ngac_ownership_policy op, own r,
                 unnest(r.ak_access_user) AS au
            WHERE op.resource_type = $1 AND op.enabled = TRUE
              AND op.access_attr_id = $3
        )
        SELECT DISTINCT u.id, u.username
        FROM ownership_users ou
        JOIN isahl_auth.auth_users u ON u.id = ou.fk_user
        ORDER BY u.id
        "#,
    )
    .bind(resource_type)
    .bind(fk_resource)
    .bind(ua_id)
    .bind(resource_table)
    .fetch_all(pool)
    .await
}

/// 认知派生 UA 持有者批量反向解析（refactor-ngac-admin-nl-graph D7；B-0 收编）：
/// 全部 `position:`/`view:` UA 名 → 持有者集合，供图快照（`ngac/graph.rs`）一次取全。
/// 推导链与 [`cognition_derived_user_holders`] 同构（本模块唯一实现，仅去单个
/// o_name 过滤、按名分组）。返回 (o_name, user_id, username)。
pub async fn cognition_derived_holders_batch(
    pool: &PgPool,
) -> sqlx::Result<Vec<(String, i64, Option<String>)>> {
    sqlx::query_as::<_, (String, i64, Option<String>)>(
        r#"
        WITH pos AS (
            SELECT ea.fk_user, sp.id AS position_id, c.code AS category_code
            FROM isahl."zc_id_empl-agent" ea
            JOIN isahl."zc_id_subj-post_rr_employee" spre
                ON spre.ref_right = ea.id AND spre.deleted_at IS NULL
            JOIN isahl."zc_id_subj-position" sp
                ON sp.id = spre.ref_left AND sp.deleted_at IS NULL
            LEFT JOIN isahl.zc_id_category c
                ON c.id = sp.ck_category AND c.tableoid IN ('isahl.zc_id_category'::regclass, 'isahl.zc_id_cate-position'::regclass)
                AND c.deleted_at IS NULL
            WHERE ea.deleted_at IS NULL
            UNION ALL
            SELECT en.fk_user, sp.id, c.code
            FROM isahl."zc_id_empl-natural" en
            JOIN isahl."zc_id_subj-post_rr_employee" spre
                ON spre.ref_right = en.id AND spre.deleted_at IS NULL
            JOIN isahl."zc_id_subj-position" sp
                ON sp.id = spre.ref_left AND sp.deleted_at IS NULL
            LEFT JOIN isahl.zc_id_category c
                ON c.id = sp.ck_category AND c.tableoid IN ('isahl.zc_id_category'::regclass, 'isahl.zc_id_cate-position'::regclass)
                AND c.deleted_at IS NULL
            WHERE en.deleted_at IS NULL
        ),
        holders AS (
            SELECT 'position:' || pos.category_code AS o_name, pos.fk_user
            FROM pos
            WHERE pos.category_code IS NOT NULL AND pos.category_code <> ''
            UNION
            SELECT 'view:' || vt.code, p.fk_user
            FROM pos p
            JOIN isahl."zc_id_subj-post_rr_view" v
                ON v.ref_left = p.position_id AND v.deleted_at IS NULL
            JOIN isahl."zc_id_relation-post_view_r_tags" r
                ON r.ref_left = v.id AND r.deleted_at IS NULL
            JOIN isahl."zc_id_tags-post_view" vt
                ON vt.id = r.ref_right AND vt.deleted_at IS NULL
            WHERE vt.code IS NOT NULL AND vt.code <> ''
        )
        SELECT DISTINCT h.o_name, u.id, u.username
        FROM holders h
        JOIN isahl_auth.auth_users u ON u.id = h.fk_user
        ORDER BY h.o_name, u.id
        "#,
    )
    .fetch_all(pool)
    .await
}

/// 认知派生名（`position:` / `view:` 前缀）的**活跃用户**持有者反解——本模块内
/// 通知/审批语义变体（`is_active = TRUE` 过滤、仅返回 user id），推导链与
/// [`cognition_derived_user_holders`] 同构同源；SSO 侧 review 清单用全量版。
/// 限前缀名；非前缀返回空集。
async fn cognition_holders(conn: &mut PgConnection, o_name: &str) -> Result<Vec<i64>, sqlx::Error> {
    if !o_name.starts_with("position:") && !o_name.starts_with("view:") {
        return Ok(Vec::new());
    }
    sqlx::query_scalar(
        r#"
        WITH pos AS (
            SELECT ea.fk_user, sp.id AS position_id, c.code AS category_code
            FROM isahl."zc_id_empl-agent" ea
            JOIN isahl."zc_id_subj-post_rr_employee" spre
                ON spre.ref_right = ea.id AND spre.deleted_at IS NULL
            JOIN isahl."zc_id_subj-position" sp
                ON sp.id = spre.ref_left AND sp.deleted_at IS NULL
            LEFT JOIN isahl.zc_id_category c
                ON c.id = sp.ck_category AND c.tableoid IN ('isahl.zc_id_category'::regclass, 'isahl.zc_id_cate-position'::regclass)
                AND c.deleted_at IS NULL
            WHERE ea.deleted_at IS NULL
            UNION ALL
            SELECT en.fk_user, sp.id, c.code
            FROM isahl."zc_id_empl-natural" en
            JOIN isahl."zc_id_subj-post_rr_employee" spre
                ON spre.ref_right = en.id AND spre.deleted_at IS NULL
            JOIN isahl."zc_id_subj-position" sp
                ON sp.id = spre.ref_left AND sp.deleted_at IS NULL
            LEFT JOIN isahl.zc_id_category c
                ON c.id = sp.ck_category AND c.tableoid IN ('isahl.zc_id_category'::regclass, 'isahl.zc_id_cate-position'::regclass)
                AND c.deleted_at IS NULL
            WHERE en.deleted_at IS NULL
        ),
        holders AS (
            SELECT fk_user FROM pos
            WHERE category_code IS NOT NULL AND 'position:' || category_code = $1
            UNION
            SELECT p.fk_user FROM pos p
            JOIN isahl."zc_id_subj-post_rr_view" v
                ON v.ref_left = p.position_id AND v.deleted_at IS NULL
            JOIN isahl."zc_id_relation-post_view_r_tags" r
                ON r.ref_left = v.id AND r.deleted_at IS NULL
            JOIN isahl."zc_id_tags-post_view" vt
                ON vt.id = r.ref_right AND vt.deleted_at IS NULL
            WHERE vt.code IS NOT NULL AND 'view:' || vt.code = $1
        )
        SELECT DISTINCT u.id
        FROM holders h
        JOIN isahl_auth.auth_users u ON u.id = h.fk_user
        WHERE u.is_active = TRUE
        ORDER BY u.id
        "#,
    )
    .bind(o_name)
    .fetch_all(conn)
    .await
}

/// 「岗位**任职账号**」SQL 片段（自包含 `SELECT pos_id, uid`；可作 CTE 体、派生表或
/// `EXISTS` 子查询体，无参数）。
///
/// 语义（唯一实现，`openspec/specs/approval-designer#审批人字段提供岗位/员工级联下拉` 与
/// `approval-node-model#approval-node-model-tables` 的落地）：
/// `uid ∈ { 岗位行标量 fk_user } ∪ { 桥 zc_id_subj-post_rr_employee(ref_left=岗位) 派生的
/// zc_id_empl-agent/empl-natural.fk_user }`，去重且仅保留 `is_active` 账号；岗位侧限**真实岗位**
/// （排除 `_t_='范例'` 编制范例行，判据 = [`real_position_row!`]）。
///
/// **为何不是「仅标量」**：任职关系的模型权威载体是任职桥（`POST /positions/{id}/employees`
/// 只写桥、岗位读投影 `employees` 亦读桥），标量 `fk_user` 只是直配旧径（seed / 建岗表单可写）；
/// 仅用标量会把「有桥任职人的岗位」在审批候选与待办解析中静默排除
/// （2026-09-23 实证：AVIC 13 个真实岗位仅 4 个有标量，CCB 成员/系统管理员等有账号任职人却不可选）。
///
/// **为何只算账号**：待办与桥接均以 auth user 为单位（`zc_id_oper-approve.fk_operator`、
/// `zc_id_operation_rr_approve` 落岗位再解析账号），无账号任职主体无法审批。
///
/// 消费方 MUST 引用本宏拼装、MUST NOT 复制等价 SQL（NGAC_SPEC §2.2.3 消费同源义务）：
/// vote 源成员解析（[`position_members`]）、authority 岗位候选、approval 发布期解析 /
/// 运行时待办（`node_meta::resolve_node_assign`）/ 实例可见性（`enriched_instance`）。
///
/// 以**宏**（而非 `const`）承载：`concat!` 只接受字面量，宏展开可让调用点沿用
/// `concat!` 编译期拼接（零运行期插值 ⇒ 满足 `openspec/specs/proc-align` 的
/// 「列位插值新增即失败」静态 SQL 要求）。
#[macro_export]
macro_rules! position_incumbent_accounts_sql {
    () => {
        concat!(
            "SELECT ac.pos_id, ac.uid FROM (",
            "SELECT p0.id AS pos_id, p0.fk_user AS uid FROM isahl.\"zc_id_subj-position\" p0 ",
            "WHERE p0.deleted_at IS NULL AND p0.fk_user IS NOT NULL",
            " UNION SELECT b.ref_left AS pos_id, ea.fk_user AS uid ",
            "FROM isahl.\"zc_id_subj-post_rr_employee\" b ",
            "JOIN isahl.\"zc_id_empl-agent\" ea ON ea.id = b.ref_right AND ea.deleted_at IS NULL ",
            "WHERE b.deleted_at IS NULL AND ea.fk_user IS NOT NULL",
            " UNION SELECT b.ref_left AS pos_id, en.fk_user AS uid ",
            "FROM isahl.\"zc_id_subj-post_rr_employee\" b ",
            "JOIN isahl.\"zc_id_empl-natural\" en ON en.id = b.ref_right AND en.deleted_at IS NULL ",
            "WHERE b.deleted_at IS NULL AND en.fk_user IS NOT NULL",
            ") ac JOIN isahl.\"zc_id_subj-position\" p ",
            "ON p.id = ac.pos_id AND p.deleted_at IS NULL AND ",
            $crate::real_position_row!(p),
            " JOIN isahl_auth.auth_users u ON u.id = ac.uid AND u.is_active = TRUE"
        )
    };
}

/// 岗位标识（id / code / notice）的成员：直管 `fk_user` ∪ 任职桥持有者
/// （实现 = [`position_incumbent_accounts_sql!`] 唯一片段）。
async fn position_members(
    conn: &mut PgConnection,
    val: &str,
    limit: i64,
) -> Result<Vec<i64>, sqlx::Error> {
    // 岗位标识（id/code/notice）→ 任职账号集合（唯一实现 = 上述宏；静态拼接无插值）
    let sql = concat!(
        r#"
        WITH target AS (
            SELECT id FROM isahl."zc_id_subj-position"
            WHERE deleted_at IS NULL
              AND (id::text = $1 OR code = $1 OR notice = $1)
            LIMIT 1
        )
        SELECT DISTINCT inc.uid
        FROM target t
        JOIN ("#,
        crate::position_incumbent_accounts_sql!(),
        r#") inc ON inc.pos_id = t.id
        ORDER BY inc.uid
        LIMIT $2
        "#
    );
    sqlx::query_scalar(sql)
        .bind(val)
        .bind(limit)
        .fetch_all(conn)
        .await
}

/// 指派型 UA 名（`ngac_user_rr_attribute` 物化成员）——legacy 角色路径。
async fn assigned_ua_members(
    conn: &mut PgConnection,
    ua_name: &str,
    limit: i64,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        r#"SELECT u.id FROM isahl_auth.auth_users u
           JOIN isahl_auth.ngac_user_rr_attribute rel
             ON rel.fk_user = u.id AND rel.deleted_at IS NULL
             AND (rel.expires_at IS NULL OR rel.expires_at > NOW())
           JOIN isahl_auth.ngac_user_attribute ua
             ON ua.id = rel.fk_user_attribute AND ua.deleted_at IS NULL
           WHERE ua.o_name = $1 AND u.is_active = TRUE
           ORDER BY u.id
           LIMIT $2"#,
    )
    .bind(ua_name)
    .bind(limit)
    .fetch_all(conn)
    .await
}

/// 收敛成员解析（详见模块头三路并集语义）。
///
/// - `val` 以 `position:`/`view:` 前缀 → 仅认知持有者
/// - 裸值 → 认知派生名不适用：指派 UA 成员 ∪ 岗位标识成员（id/code/notice）
///
/// 任何单路失败降级其他路（warn 由调用方语义兜底：空集 → 不投递/不建单）。
pub async fn resolve_member_user_ids(conn: &mut PgConnection, val: &str, limit: i64) -> Vec<i64> {
    if val.is_empty() {
        return Vec::new();
    }
    if val.starts_with("position:") || val.starts_with("view:") {
        return cognition_holders(conn, val).await.unwrap_or_default();
    }
    let mut acc: Vec<i64> = Vec::new();
    if let Ok(ua) = assigned_ua_members(conn, val, limit).await {
        acc.extend(ua);
    }
    if let Ok(pos) = position_members(conn, val, limit).await {
        acc.extend(pos);
    }
    acc.sort_unstable();
    acc.dedup();
    acc.truncate(limit as usize);
    acc
}

/// 部门树主链爬升深度上限（防脏数据环死循环；PDP 递归闭包自身限深 10 层，
/// 本上限仅防桥表脏数据导致的无限爬升）。
const DEPTH_CAP: usize = 32;

/// isahl_auth schema 不存在（未启用 NGAC 的部署）→ heal 跳过且不告警。
async fn ngac_enabled(pool: &PgPool) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM information_schema.schemata WHERE schema_name = 'isahl_auth')",
    )
    .fetch_one(pool)
    .await
    .unwrap_or(false)
}

/// org 行业务标识 best-effort（notice → code；两 org 叶表合并解析；
/// 行不存在/已软删 → None；均空 → Some("") 由调用方按 '{rt}-{id}' 兜底）。
async fn org_identifier(pool: &PgPool, org_id: i64) -> Result<Option<String>, sqlx::Error> {
    let sql = DynamicSql::build(
        r#"SELECT COALESCE(NULLIF(notice::text, ''), NULLIF(code::text, ''), '')
           FROM {} WHERE id = $1 AND deleted_at IS NULL LIMIT 1"#,
        &[SqlPart::Static(StaticSql::new(ORG_NODE_SQL))],
    )
    .map_err(org_node_sql_error)?;
    sqlx::query_scalar(sql.sql_safe())
        .bind(org_id)
        .fetch_optional(pool)
        .await
}

/// 岗位行业务标识 best-effort（notice → code；不存在/已软删 → None）。
async fn position_identifier(
    pool: &PgPool,
    position_id: i64,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"SELECT COALESCE(NULLIF(notice::text, ''), NULLIF(code::text, ''), '')
           FROM isahl."zc_id_subj-position" WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(position_id)
    .fetch_optional(pool)
    .await
}

/// 集合 OA id（fk_resource=0；Gateway ngac_seed 预置）。
async fn collection_oa_id(pool: &PgPool, resource_type: &str) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_object_attribute \
         WHERE resource_type = $1 AND fk_resource = 0 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(resource_type)
    .fetch_optional(pool)
    .await
}

/// 直接上级 org id（org_rr_subordinate 主链：多父取最小桥 id，与 DEPARTMENT_SELECT
/// 一致；上级须存活于 `ORG_NODE_SQL` 组织节点集合，否则视作根）。ref_left=上级 / ref_right=下属。
async fn parent_org_id(pool: &PgPool, org_id: i64) -> Result<Option<i64>, sqlx::Error> {
    let sql = DynamicSql::build(
        r#"SELECT r.ref_left FROM isahl."zc_id_subj-org_rr_subordinate" r
           WHERE r.ref_right = $1 AND r.deleted_at IS NULL
             AND EXISTS (
                 SELECT 1 FROM {} d
                 WHERE d.id = r.ref_left AND d.deleted_at IS NULL
             )
           ORDER BY r.id LIMIT 1"#,
        &[SqlPart::Static(StaticSql::new(ORG_NODE_SQL))],
    )
    .map_err(org_node_sql_error)?;
    sqlx::query_scalar(sql.sql_safe())
        .bind(org_id)
        .fetch_optional(pool)
        .await
}

/// 行级 OA upsert（仿 Gateway crud::handler::register_created_resource_ngac：
/// o_name `{rt}-{id}`、首个 policy class、resource_identifier；created_by_id=NULL=
/// 系统 ensure）。返回 OA id；唯一键被软删幽灵行占据等退化场景 → None（放弃本次，
/// 留待 Phase C 清理）。
async fn ensure_row_oa(
    pool: &PgPool,
    resource_type: &str,
    row_id: i64,
    identifier: &str,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_object_attribute
           (o_name, fk_policy_class, resource_type, fk_resource, resource_identifier, created_by_id)
           VALUES ($1, (SELECT id FROM isahl_auth.ngac_policy_class LIMIT 1), $2, $3, $4, NULL)
           ON CONFLICT (resource_type, fk_resource) DO NOTHING"#,
    )
    .bind(format!("{resource_type}-{row_id}"))
    .bind(resource_type)
    .bind(row_id)
    .bind(identifier)
    .execute(pool)
    .await?;
    sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_object_attribute \
         WHERE resource_type = $1 AND fk_resource = $2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(resource_type)
    .bind(row_id)
    .fetch_optional(pool)
    .await
}

/// ancestor_ids 差量回填（`IS DISTINCT FROM` 免写；软删行不触碰）。
async fn set_ancestors(pool: &PgPool, oa_id: i64, ancestors: &[i64]) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"UPDATE isahl_auth.ngac_object_attribute
           SET ancestor_ids = $2::bigint[], updated_at = NOW()
           WHERE id = $1 AND deleted_at IS NULL
             AND ancestor_ids IS DISTINCT FROM $2::bigint[]"#,
    )
    .bind(oa_id)
    .bind(ancestors)
    .execute(pool)
    .await?;
    Ok(())
}

/// 部门子集 OA 树 ensure：自底向上沿 org_rr_subordinate 主链收集节点（含自身），
/// 自上而下逐节点保证行 OA 存在并回填 ancestor_ids（根挂 departments:0 集合 OA id；
/// 集合缺失 → 空祖先，warn 说明）。返回本节点 OA id（节点不可达 → None）。
async fn ensure_department_chain(pool: &PgPool, org_id: i64) -> Result<Option<i64>, sqlx::Error> {
    let mut chain: Vec<i64> = vec![org_id];
    let mut cur = org_id;
    for _ in 0..DEPTH_CAP {
        match parent_org_id(pool, cur).await? {
            Some(parent) => {
                chain.push(parent);
                cur = parent;
            }
            None => break,
        }
    }
    let collection_oa = collection_oa_id(pool, "departments").await?;
    if collection_oa.is_none() {
        // Gateway 通用层种子未就绪（启动竞态/降级部署）——行 OA 树暂孤立，
        // 根节点空祖先（fail-closed），seed 自愈后由后续 heal 收敛。
        log::warn!(
            "ngac_org: departments:0 集合 OA 缺失（Gateway ngac_seed 未自愈）——部门子集树暂挂空祖先"
        );
    }
    // chain 逆序 = 顶层（根）→ 本节点；parent_anchor 跟踪上一级（更近根）OA id
    let mut parent_anchor: Option<i64> = collection_oa;
    let mut own_oa: Option<i64> = None;
    for &node in chain.iter().rev() {
        let node_oa = match org_identifier(pool, node).await? {
            Some(ident) => ensure_row_oa(pool, "departments", node, &ident).await?,
            None => None, // 节点已删/不存在：跳过，子级视作根续挂
        };
        if let Some(oa) = node_oa {
            let ancestors: Vec<i64> = parent_anchor.into_iter().collect();
            set_ancestors(pool, oa, &ancestors).await?;
            parent_anchor = node_oa;
            own_oa = node_oa;
        }
    }
    Ok(own_oa)
}

/// 岗位行 OA + 层级 ensure：行 OA 存在 → ancestor_ids = 在任分配部门 OA 列表
/// （多部门并存 = 多父，各域闭包独立放行）；未分配 → positions:0 集合 OA id。
async fn ensure_position_scope(pool: &PgPool, position_id: i64) -> Result<(), sqlx::Error> {
    let Some(identifier) = position_identifier(pool, position_id).await? else {
        return Ok(()); // 岗位不存在/已软删：heal 无对象（主写已在别处处理）
    };
    let Some(oa_id) = ensure_row_oa(pool, "positions", position_id, &identifier).await? else {
        return Ok(()); // 退化场景（唯一键被幽灵行占据）：放弃本次，Phase C 清理
    };
    let dept_ids: Vec<i64> = sqlx::query_scalar(
        r#"SELECT ref_left FROM isahl."zc_id_subj-org_rr_position"
           WHERE ref_right = $1 AND deleted_at IS NULL ORDER BY id"#,
    )
    .bind(position_id)
    .fetch_all(pool)
    .await?;
    let mut ancestors: Vec<i64> = Vec::new();
    for dept_id in dept_ids {
        if let Some(dept_oa) = ensure_department_chain(pool, dept_id).await? {
            ancestors.push(dept_oa);
        }
    }
    if ancestors.is_empty() {
        // 未分配部门（或分配部门均不可达）→ 挂 positions:0 集合（B-2 兜底）；
        // 集合缺失时保持空祖先（fail-closed），由 seed 自愈后的 heal 收敛。
        match collection_oa_id(pool, "positions").await? {
            Some(coll) => ancestors.push(coll),
            None => log::warn!("ngac_org: positions:0 集合 OA 缺失——岗位 {position_id} 暂挂空祖先"),
        }
    }
    set_ancestors(pool, oa_id, &ancestors).await?;
    Ok(())
}

/// 岗位 heal 入口（事务外幂等）：行 OA + 在任分配部门闭包 + 集合兜底。
/// NGAC 未启用/任何失败 → 仅 warn（对齐 [`ensure_cognition_uas`] 容错语义），
/// 绝不阻断 org 主写；可安全重放。
pub async fn heal_position_scope(pool: &PgPool, position_id: i64) {
    if !ngac_enabled(pool).await {
        return;
    }
    if let Err(e) = ensure_position_scope(pool, position_id).await {
        log::warn!("ngac_org: 岗位 {position_id} 行 OA ensure 失败: {e}");
    }
}

/// 部门 heal 入口（事务外幂等）：部门/org 树节点行 OA + 部门子集 OA 树链。
/// NGAC 未启用/任何失败 → 仅 warn（对齐 [`ensure_cognition_uas`] 容错语义），
/// 绝不阻断 org 主写；可安全重放。
pub async fn heal_department_scope(pool: &PgPool, org_id: i64) {
    if !ngac_enabled(pool).await {
        return;
    }
    if let Err(e) = ensure_department_chain(pool, org_id).await {
        log::warn!("ngac_org: 部门 {org_id} 子集 OA ensure 失败: {e}");
    }
}

// 策略图装载（`load_policy_graph`）与 OA 闭包（`oa_closure_rows`）已迁 `ngac-host`
// （openspec extract-ngac-decision-host）：消费方直接 `use ngac_host::{...}`。

// ─────────────────────────────────────────────────────────────────────────────
// 行级可见集解析（RLS / PEP list）——判定语义单源
// （openspec add-ai-agent-relation-search D1-A）：整段自 SSO
// `ngac/pip.rs::PostgresPip::{get_inherited_user_attributes, get_accessible_resource_ids}`
// 与 `ngac/pdp/list.rs::{list_resource_access 判定分支, ceiling_list_response,
// ceiling_only_visible_ids}` 移入（移动非复制）；SSO 侧改薄转发。
// 消费方（SSO `/api/ngac/pdp/list`、ai-agent 宿主作用域解析）MUST 调用本模块函数，
// MUST NOT 复制判定 SQL（门禁 `check-ngac-decision-chain-single-source`）。
// ─────────────────────────────────────────────────────────────────────────────

/// PG 空 `bigint[]` 字面量——设施模板里 `{}` 是槽位标记，故经 [`StaticSql`] 槽注入。
const EMPTY_BIGINT_ARRAY: &str = "'{}'::bigint[]";
/// PG 空 `text[]` 字面量。
const EMPTY_TEXT_ARRAY: &str = "'{}'::text[]";

/// 用户继承有效 UA 行（直派 ∪ 认知派生 ∪ 委托派生 ∪ 祖先闭包）——结构化行面
/// （原 SSO `pip.rs::NgacUserAttribute` 的行型；SSO 侧薄转发时映射回其本地结构体）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct InheritedUserAttribute {
    pub id: i64,
    pub o_name: String,
    pub fk_policy_class: Option<i64>,
    pub ancestor_ids: Vec<i64>,
    pub children_ids: Vec<i64>,
    /// jsonb NULLABLE（DB 真值）——按 Option 解码（NULL ⇒ None，勿拒整行）。
    pub property: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
}

/// 用户继承有效 UA 行解析（**唯一实现**；整段自
/// `SSO/backend/src/ngac/pip.rs::PostgresPip::get_inherited_user_attributes` 移入，
/// 该处与 `pdp/mod.rs` 义务上下文、`pdp/review.rs`、`ngac/delegation.rs` 一律薄转发）。
///
/// 语义 = 直派（`deleted_at IS NULL` 且 `expires_at` 未过期）∪ 认知派生 ∪ 委托派生 ∪
/// 祖先闭包——闭包 SQL 单源 = [`COGNITION_CTE`] / [`DELEGATED_CTE`]（NGAC_SPEC
/// §2.2.3/§2.2.4 消费同源义务）。认知派生 UA 先物化（幂等）。
/// **指派级 `conditions` 时间窗不在本函数过滤面**（与 SSO 既有语义一致；时间窗过滤
/// 仅存在于 `isahl_auth.effective_ua_ids` 函数与 `ngac_decision::evaluate_conditions`）。
pub async fn inherited_user_attributes(
    pool: &PgPool,
    fk_user: i64,
) -> sqlx::Result<Vec<InheritedUserAttribute>> {
    // 认知派生 UA 先物化（幂等），再参与有效 UA 集解析（design D1/D2）
    ensure_cognition_uas(pool, fk_user).await;
    let sql = DynamicSql::build(
        r#"
        WITH RECURSIVE {},
        {},
        user_attr_inheritance AS (
            SELECT ua.id, ua.o_name, ua.fk_policy_class, ua.ancestor_ids, ua.children_ids, ua.property, ua.created_at
            FROM isahl_auth.ngac_user_attribute ua
            INNER JOIN isahl_auth.ngac_user_rr_attribute ura ON ua.id = ura.fk_user_attribute
            WHERE ura.fk_user = $1
              AND ura.deleted_at IS NULL
              AND (ura.expires_at IS NULL OR ura.expires_at > NOW())
              AND ua.deleted_at IS NULL

            UNION ALL

            -- 认知派生 UA（岗位 position:{code} / 视角标签 view:{code}）
            SELECT ua.id, ua.o_name, ua.fk_policy_class, ua.ancestor_ids, ua.children_ids, ua.property, ua.created_at
            FROM isahl_auth.ngac_user_attribute ua
            INNER JOIN cognition_ua_names cn ON cn.o_name = ua.o_name
            WHERE ua.deleted_at IS NULL

            UNION ALL

            -- 委托派生 UA（add-ngac-delegation D2：active + 时间窗内）
            SELECT ua.id, ua.o_name, ua.fk_policy_class, ua.ancestor_ids, ua.children_ids, ua.property, ua.created_at
            FROM isahl_auth.ngac_user_attribute ua
            INNER JOIN delegated_ua du ON du.id = ua.id
            WHERE ua.deleted_at IS NULL

            UNION ALL

            SELECT parent.id, parent.o_name, parent.fk_policy_class, parent.ancestor_ids, parent.children_ids, parent.property, parent.created_at
            FROM isahl_auth.ngac_user_attribute parent
            INNER JOIN user_attr_inheritance child ON parent.id = ANY(child.ancestor_ids)
            WHERE parent.deleted_at IS NULL
        )
        SELECT DISTINCT id, o_name, fk_policy_class, ancestor_ids, children_ids, property, created_at
        FROM user_attr_inheritance
        ORDER BY id
        "#,
        &[
            SqlPart::Static(StaticSql::new(COGNITION_CTE)),
            SqlPart::Static(StaticSql::new(DELEGATED_CTE)),
        ],
    )
    .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    sqlx::query_as::<_, InheritedUserAttribute>(sql.sql_safe())
        .bind(fk_user)
        .fetch_all(pool)
        .await
}

/// 密级白名单资源类型上的**可见 id 集**（NGAC_SPEC §2.7）——供「全量不过滤」短路前置使用
/// （整段自 `SSO/ngac/pdp/list.rs::ceiling_only_visible_ids` 移入）。
///
/// 返回 `Ok(None)` = 该资源类型不在白名单内 ⇒ 调用方维持 §6.2 的「全量不过滤」语义；
/// 返回 `Ok(Some(ids))` = 白名单内 ⇒ 只能看到标签等级 ≤ 自身 clearance 的行（**缺 clearance
/// ⇒ rank 0 ⇒ 只见无标签行**，fail-closed）。成本：仅白名单类型才会枚举该类型行（零数据面下
/// 不发生；opt-in 语义）。
async fn ceiling_only_visible_ids(
    pool: &PgPool,
    user_id: i64,
    resource_type: &str,
) -> sqlx::Result<Option<Vec<i64>>> {
    let whitelisted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM isahl_auth.org_policy_class c \
          WHERE c.deleted_at IS NULL AND c.state = 'active' AND c.scope IS NOT NULL \
            AND c.scope -> 'resource_types' @> to_jsonb($1::text))",
    )
    .bind(resource_type)
    .fetch_one(pool)
    .await?;
    if !whitelisted {
        return Ok(None);
    }
    let subj_rank: Option<i32> = sqlx::query_scalar(
        "SELECT MAX(l.rank) FROM isahl_auth.ngac_user_attribute ua \
           JOIN isahl_auth.org_policy_label l \
             ON l.code = (ua.property ->> 'clearance') AND l.deleted_at IS NULL AND l.is_active \
          WHERE ua.deleted_at IS NULL \
            AND ua.id IN (SELECT ua_id FROM isahl_auth.effective_ua_ids($1))",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT oa.fk_resource FROM isahl_auth.ngac_object_attribute oa \
           LEFT JOIN isahl_auth.org_policy_label l \
             ON l.code = (oa.property ->> 'label') AND l.deleted_at IS NULL AND l.is_active \
          WHERE oa.resource_type = $1 AND oa.deleted_at IS NULL AND oa.fk_resource IS NOT NULL \
            AND (l.rank IS NULL OR l.rank <= COALESCE($2, 0)) \
          ORDER BY oa.fk_resource",
    )
    .bind(resource_type)
    .bind(subj_rank)
    .fetch_all(pool)
    .await?;
    Ok(Some(ids))
}

/// RLS 可见行解析（deny-overrides 同源化，fix-ngac-decision-consistency D2）：
/// 逐资源判定集（整段自 `SSO/ngac/pip.rs::PostgresPip::get_accessible_resource_ids` 移入，
/// SSO `Pip` 实现改薄转发）——**不含** bootstrap / admin / 密级「全量」捷径
/// （那是 [`resolve_visible_ids`] 的编排语义）。
///
/// 两段式——SQL 收敛候选超集（用户有效 UA 闭包 + 闭包内任一 association 触及的
/// 行 OA），Rust 侧对每行跑索引化求值原语（UA 闭包 × 行 OA 闭包，
/// deny-overrides + conditions fail-closed），与单条 decide 严格同一语义；
/// prohibition 命中的行 MUST NOT 出现在结果。禁止第二份授权逻辑。
pub async fn accessible_resource_ids(
    pool: &PgPool,
    fk_user: i64,
    resource_type: &str,
    action: &str,
) -> sqlx::Result<Vec<i64>> {
    accessible_resource_ids_scoped(pool, fk_user, resource_type, action, None).await
}

/// 同 [`accessible_resource_ids`]，可将属权查询收窄到资源所属物理表。
pub async fn accessible_resource_ids_scoped(
    pool: &PgPool,
    fk_user: i64,
    resource_type: &str,
    action: &str,
    resource_table: Option<&str>,
) -> sqlx::Result<Vec<i64>> {
    // 认知派生 UA 先物化（幂等），再参与可见 ID 解析（design D1/D2/D3）
    ensure_cognition_uas(pool, fk_user).await;

    // 用户有效 UA 闭包（直接指派 ∪ 认知派生 ∪ 委托派生 ∪ 祖先闭包）：id + 名
    let ua_sql = DynamicSql::build(
        r#"
        WITH RECURSIVE {},
        {},
        user_attrs AS (
            SELECT fk_user_attribute AS ua_id, 0 AS depth
            FROM isahl_auth.ngac_user_rr_attribute
            WHERE fk_user = $1
              AND deleted_at IS NULL
              AND (expires_at IS NULL OR expires_at > NOW())
            UNION ALL
            SELECT ua.id, 0
            FROM isahl_auth.ngac_user_attribute ua
            INNER JOIN cognition_ua_names cn ON cn.o_name = ua.o_name
            WHERE ua.deleted_at IS NULL
            UNION ALL
            SELECT du.id, 0
            FROM delegated_ua du
            UNION ALL
            SELECT unnest(ua.ancestor_ids)::BIGINT, depth + 1
            FROM isahl_auth.ngac_user_attribute ua
            INNER JOIN user_attrs AS ua_cte ON ua.id = ua_cte.ua_id
            WHERE depth < 10
        )
        SELECT DISTINCT ua.id, ua.o_name
        FROM user_attrs c
        JOIN isahl_auth.ngac_user_attribute ua ON ua.id = c.ua_id
        WHERE ua.deleted_at IS NULL
        "#,
        &[
            SqlPart::Static(StaticSql::new(COGNITION_CTE)),
            SqlPart::Static(StaticSql::new(DELEGATED_CTE)),
        ],
    )
    .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    let user_attrs: Vec<(i64, String)> = sqlx::query_as(ua_sql.sql_safe())
        .bind(fk_user)
        .fetch_all(pool)
        .await?;

    // 候选行 OA 超集：行 OA 闭包（自身 ∪ ancestor_ids）内存在用户 UA 闭包
    // 的任一 association（rights/conditions 不限——Rust 侧精确求值收敛）
    // 属权派生（资源受限）：把 `ownership_cte()` 的 $2/$3 绑定到外层行表达式后嵌入 LATERAL
    // 子查询（单源用法二，见 `ngac_host::ownership_cte` 文档；禁复制 SQL）。
    // LATERAL 结构 = `WITH {ownership_cte()} SELECT (ua_ids 子查询), (ua_names 子查询),
    // ({CREATOR_DERIVED_EXISTS_OA}) AS creator_ua`——creator 判定与 own_res 同层求值
    // （视图单次枚举；MUST NOT 移回外层 WHERE，见该常量文档）。
    // 属权 UA 随资源行变化 ⇒ MUST 逐行解析，MUST NOT 并入全局 `effective_ua_ids`。
    let ownership_row_cte = ngac_host::ownership_cte()
        .replace("$2", "oa.resource_type")
        .replace("$3", "oa.fk_resource");
    // 运行期来源：ngac_host::ownership_cte() 的 $2/$3 替换为外层行表达式后嵌入 LATERAL（非用户输入）
    let cand_sql = DynamicSql::build(
        r#"
        WITH RECURSIVE {},
        {},
        user_attrs AS (
            SELECT fk_user_attribute AS ua_id, 0 AS depth
            FROM isahl_auth.ngac_user_rr_attribute
            WHERE fk_user = $1
              AND deleted_at IS NULL
              AND (expires_at IS NULL OR expires_at > NOW())
            UNION ALL
            SELECT ua.id, 0
            FROM isahl_auth.ngac_user_attribute ua
            INNER JOIN cognition_ua_names cn ON cn.o_name = ua.o_name
            WHERE ua.deleted_at IS NULL
            UNION ALL
            SELECT du.id, 0
            FROM delegated_ua du
            UNION ALL
            SELECT unnest(ua.ancestor_ids)::BIGINT, depth + 1
            FROM isahl_auth.ngac_user_attribute ua
            INNER JOIN user_attrs AS ua_cte ON ua.id = ua_cte.ua_id
            WHERE depth < 10
        )
        SELECT DISTINCT oa.id, oa.fk_resource,
               COALESCE(own.ua_ids, {}) AS own_ua_ids,
               COALESCE(own.ua_names, {}) AS own_ua_names,
               (oa.property ->> 'label') AS label_code,
               COALESCE(own.creator_ua, false) AS creator_ua
        FROM isahl_auth.ngac_object_attribute oa
        LEFT JOIN LATERAL (
            WITH {}
            SELECT
                (SELECT array_agg(DISTINCT ua.id)
                   FROM ownership_ua ou
                   INNER JOIN isahl_auth.ngac_user_attribute ua
                           ON ua.id = ou.ua_id AND ua.deleted_at IS NULL) AS ua_ids,
                (SELECT array_agg(DISTINCT ua.o_name)
                   FROM ownership_ua ou
                   INNER JOIN isahl_auth.ngac_user_attribute ua
                           ON ua.id = ou.ua_id AND ua.deleted_at IS NULL) AS ua_names,
                ({}) AS creator_ua
        ) own ON TRUE
        WHERE oa.resource_type = $2
          AND oa.deleted_at IS NULL
          AND (EXISTS (
              SELECT 1
              FROM isahl_auth.ngac_association a
              WHERE a.deleted_at IS NULL
                AND a.fk_object_attribute = ANY(oa.id || COALESCE(oa.ancestor_ids, {}))
                AND (a.fk_user_attribute IN (SELECT c.ua_id FROM user_attrs c)
                     OR a.fk_user_attribute = ANY(COALESCE(own.ua_ids, {})))
          )
          OR own.creator_ua)
        "#,
        &[
            SqlPart::Static(StaticSql::new(COGNITION_CTE)),
            SqlPart::Static(StaticSql::new(DELEGATED_CTE)),
            SqlPart::Static(StaticSql::new(EMPTY_BIGINT_ARRAY)),
            SqlPart::Static(StaticSql::new(EMPTY_TEXT_ARRAY)),
            SqlPart::Fragment(SqlFragment::runtime(ownership_row_cte)),
            SqlPart::Static(StaticSql::new(ngac_host::CREATOR_DERIVED_EXISTS_OA)),
            SqlPart::Static(StaticSql::new(EMPTY_BIGINT_ARRAY)),
            SqlPart::Static(StaticSql::new(EMPTY_BIGINT_ARRAY)),
        ],
    )
    .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    // 行型别名（clippy::type_complexity：6 元组过复杂，具名承载）
    type CandidateRow = (i64, i64, Vec<i64>, Vec<String>, Option<String>, bool);
    // 表参解析：显式 resource_table → 进程级 type→table 注册表 → resource_type 表名回退；
    // 解析不出表 ⇒ DB 函数空集 fail-closed（MUST NOT 回退全继承族扫描）。
    let resolved_table = ngac_host::resolve_ownership_table(resource_type, resource_table);
    let candidates: Vec<CandidateRow> = sqlx::query_as(cand_sql.sql_safe())
        .bind(fk_user)
        .bind(resource_type)
        .bind(None::<i64>)
        .bind(resolved_table)
        .fetch_all(pool)
        .await?;

    // 该 resource_type 全部 OA（闭包解析与 conditions 的 object_attr_in 求值用）
    let oas: Vec<(i64, String, Vec<i64>)> = sqlx::query_as(
        r#"
        SELECT id, o_name, COALESCE(ancestor_ids, '{}'::bigint[])
        FROM isahl_auth.ngac_object_attribute
        WHERE resource_type = $1 AND deleted_at IS NULL
        "#,
    )
    .bind(resource_type)
    .fetch_all(pool)
    .await?;

    // 策略图确保加载（版本信号驱动；失败 fail-closed 上抛）——唯一容器 = ngac_host::Evaluator
    // （SSO `Pdp` 为其薄委托，策略图实例进程内唯一）。
    let evaluator = ngac_host::Evaluator::global();
    evaluator
        .ensure_policy_loaded(pool)
        .await
        .map_err(|e| sqlx::Error::Protocol(format!("policy load failed: {e}")))?;
    let pg = evaluator.policy_graph();

    // 索引化求值原语（indexed-evaluation-primitive）：一次建索引、逐行求值，
    // 替代原先逐行自写的 deny-overrides 合并循环（唯一实现 = ngac-decision crate）。
    let indexed = ngac_decision::IndexedPolicyGraph::from(&pg);

    let oa_index: std::collections::HashMap<i64, (String, Vec<i64>)> = oas
        .into_iter()
        .map(|(id, name, ancestors)| (id, (name, ancestors)))
        .collect();
    let ua_ids: Vec<i64> = user_attrs.iter().map(|(id, _)| *id).collect();
    let ua_names: Vec<String> = user_attrs.iter().map(|(_, n)| n.clone()).collect();
    let now = Utc::now();

    // 分级（密级）上限预取（NGAC_SPEC §2.7）：白名单 / 标签等级 / UA clearance 等级。
    // 逐行 N+1 不可接受 ⇒ 一次取全、逐行按同一规则（`ngac_host::label_clearance_denies_rule`）
    // 收敛。非白名单 ⇒ 完全不查（零成本）。表缺失（ns 库未 ensure）⇒ 视为无数据 + 告警。
    let label_whitelisted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM isahl_auth.org_policy_class c \
          WHERE c.deleted_at IS NULL AND c.state = 'active' AND c.scope IS NOT NULL \
            AND c.scope -> 'resource_types' @> to_jsonb($1::text))",
    )
    .bind(resource_type)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| {
        log::warn!("label ceiling unavailable (whitelist query), skipping: {e}");
        false
    });
    let label_ranks: std::collections::HashMap<String, i32> = if label_whitelisted {
        sqlx::query_as::<_, (String, i32)>(
            "SELECT code, rank FROM isahl_auth.org_policy_label WHERE deleted_at IS NULL AND is_active",
        )
        .fetch_all(pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
    } else {
        std::collections::HashMap::new()
    };
    let ua_clearance: std::collections::HashMap<i64, i32> = if label_whitelisted {
        sqlx::query_as::<_, (i64, i32)>(
            "SELECT ua.id, l.rank FROM isahl_auth.ngac_user_attribute ua \
             JOIN isahl_auth.org_policy_label l \
               ON l.code = (ua.property ->> 'clearance') AND l.deleted_at IS NULL AND l.is_active \
             WHERE ua.deleted_at IS NULL",
        )
        .fetch_all(pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
    } else {
        std::collections::HashMap::new()
    };

    let mut visible: Vec<i64> = Vec::new();
    for (oa_id, fk_resource, own_ua_ids, own_ua_names, label_code, creator_ua) in candidates {
        // 行 OA 祖先闭包（含自身；ancestor_ids 为直接父边，迭代求可达集）
        let mut closure: Vec<i64> = Vec::new();
        let mut seen: std::collections::HashSet<i64> = std::collections::HashSet::new();
        let mut stack = vec![oa_id];
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            closure.push(id);
            if let Some((_, ancestors)) = oa_index.get(&id) {
                stack.extend(ancestors.iter().copied());
            }
        }
        // 属权派生（资源受限）并入本行求值：UA id 集与条件求值的 UA 名集
        // （`user_attr_in` 需含属权派生名，§2.4 一致性义务）。
        let mut row_ua_ids: Vec<i64> = ua_ids.clone();
        row_ua_ids.extend(own_ua_ids.iter().copied());
        let mut row_ua_names: Vec<String> = ua_names.clone();
        row_ua_names.extend(own_ua_names.iter().cloned());
        // 分级（密级）上限（NGAC_SPEC §2.7）：白名单资源上 clearance < 标签等级 ⇒ 该行不可见。
        // 规则实现单源 = `ngac_host::label_clearance_denies_rule`（与单条 decide 同规则）。
        // **主体 clearance 只取全局有效 UA 集**（密级 = 主体属性）：MUST NOT 并入本行的
        // 属权派生 UA（`own_ua_ids`，资源级授权）——后者是「对该资源的操作权」，不是主体的密级。
        if label_whitelisted {
            let res_rank = label_code
                .as_deref()
                .and_then(|c| label_ranks.get(c))
                .copied();
            let subj_rank = ua_ids
                .iter()
                .filter_map(|id| ua_clearance.get(id))
                .copied()
                .max();
            if ngac_host::label_clearance_denies_rule(true, res_rank, subj_rank) {
                continue;
            }
        }
        let ctx = ngac_decision::ConditionContext {
            now,
            user_ua_names: row_ua_names.clone(),
            oa_closure_names: closure
                .iter()
                .filter_map(|id| oa_index.get(id).map(|(n, _)| n.clone()))
                .collect(),
            // 切片 B：RLS 列表与真决策**同源消费** `{"rhai": …}` 条件（逐行资源上下文，
            // 主体 = 本请求用户）——否则「列表不可见而详情可读」的分叉。
            rhai_eval: Some(ngac_host::rhai_condition_evaluator(
                fk_user,
                format!("{resource_type}:{fk_resource}"),
                action.to_string(),
            )),
        };
        // deny-overrides 合并走唯一实现（ngac-decision 索引原语；不构建轨迹 + Deny 短路）。
        let pair_decision = indexed.evaluate_decision(&row_ua_ids, &closure, action, &ctx, false);
        let denied = pair_decision == ngac_decision::Decision::Deny;
        let saw_permit = pair_decision == ngac_decision::Decision::Permit;
        // 派生命中同样受 deny-overrides（denied 即排除）与密级上限（上方 continue）约束；
        // 与单条 decide 同序：物理 Permit OR 派生命中。
        if !denied && (saw_permit || creator_ua) {
            visible.push(fk_resource);
        }
    }
    visible.sort_unstable();
    visible.dedup();
    Ok(visible)
}

/// 行级可见集解析结果（`/api/ngac/pdp/list` 判定语义载体）。
///
/// 契约：`visible_ids = None` = admin/bootstrap 全量不过滤；`Some(ids)` = 过滤集；
/// `Some([])` = 无权限（fail-closed）；`permitted = false` = 无可见资源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleScope {
    pub permitted: bool,
    pub visible_ids: Option<Vec<i64>>,
    pub reason: String,
}

/// 行级可见集解析（**判定语义整段唯一实现**；openspec add-ai-agent-relation-search D1-A）。
///
/// 原实现 = SSO `ngac/pdp/list.rs::list_resource_access` 的判定分支（bootstrap 守卫 +
/// admin 豁免 + 密级上限前置 + 逐资源闭包判定），本函数 = 整段移入（移动非复制）；
/// SSO 端点退化为薄壳（`enforce_decision_subject` + 1:1 映射 `PdpListResponse`）。
///
/// 判定序（与 SSO 现状逐字对齐，MUST NOT 重排）：
/// 1. bootstrap 守卫——`ngac_association` 零行 ⇒ `visible_ids = None`（全量）。密级白名单
///    资源类型**先于**该短路（NGAC_SPEC §2.7：白名单上即便 bootstrap 也 MUST NOT 以全量
///    返回高于自身密级的行），上限基础设施不可用 ⇒ 告警 + 维持既有语义（降级）；
/// 2. admin 豁免——持有 admin UA（含继承）⇒ `visible_ids = None`（全量）；同样先过密级上限；
///    admin 属性解析失败 ⇒ **不豁免**（继续走 association 判定，fail-closed）；
/// 3. 常规——[`accessible_resource_ids`] 逐资源判定（deny-overrides + creator 派生 +
///    §2.7 逐行上限）⇒ `Some(ids)`；空集 = 无权限（`permitted = false`，fail-closed）。
///
/// 失败语义：`Err` = 判定面 DB 失败（策略图装载/查询），调用方 MUST fail-closed。错误载荷 =
/// SSO 既有 500 `reason` 文本（`Database error: …`）；bootstrap 判据查询失败返回
/// [`AliothError::Database`]、其余返回 [`AliothError::Internal`]——变体差异**仅**为让 SSO 薄壳
/// 逐字段保留两条 500 分支的历史响应体形状（bootstrap 失败分支历史上无 `visible_ids` 键），
/// 其他消费方（ai-agent 等）按 `Err` 统一 fail-closed 即可，MUST NOT 依赖该变体语义。
///
/// 本函数**不**判断「`isahl_auth` schema 是否存在」（NGAC 未部署 ⇒ 表缺失即 `Err`）；
/// 「未部署跳过」是 `permissions::require_resource_access` 的消费方语义，各调用方按自身口径
/// 处理。SSO 端点侧的进程级扩展表自愈仍由 SSO 薄壳在调用本函数前执行。
pub async fn resolve_visible_ids(
    pool: &PgPool,
    user_id: i64,
    resource_type: &str,
    action: &str,
) -> Result<VisibleScope, AliothError> {
    resolve_visible_ids_scoped(pool, user_id, resource_type, action, None).await
}

/// 同 [`resolve_visible_ids`]，可将属权查询收窄到资源所属物理表。
pub async fn resolve_visible_ids_scoped(
    pool: &PgPool,
    user_id: i64,
    resource_type: &str,
    action: &str,
    resource_table: Option<&str>,
) -> Result<VisibleScope, AliothError> {
    // Bootstrap guard: check if any associations exist
    let has_policies: (bool,) = match sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM isahl_auth.ngac_association WHERE deleted_at IS NULL)",
    )
    .fetch_one(pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            log::error!("Failed to check bootstrap status: {}", e);
            return Err(AliothError::Database(format!("Database error: {}", e)));
        }
    };

    // Bootstrap phase: no policies configured, return all resources
    // 分级（密级）上限（NGAC_SPEC §2.7）：**先于 bootstrap 全量短路**——白名单资源类型上即便处于
    // bootstrap（零 association）MUST NOT 以 `None`（全量）返回高于密级的行（与 Framework 内层门/
    // `decide_access` 的「上限先于 bootstrap」同序）。
    if !has_policies.0 {
        match ceiling_only_visible_ids(pool, user_id, resource_type).await {
            Ok(Some(ids)) => {
                return Ok(VisibleScope {
                    permitted: true,
                    reason: format!("Label ceiling: {} rows within clearance", ids.len()),
                    visible_ids: Some(ids),
                });
            }
            Ok(None) => {}
            Err(e) => {
                // 降级（§2.7）：基础设施不可用 ⇒ 不介入 + 告警，维持既有全量语义
                log::warn!("label ceiling unavailable, skipping: {e}");
            }
        }
        return Ok(VisibleScope {
            permitted: true,
            reason: "Bootstrap phase — no policies configured, all resources visible".to_string(),
            visible_ids: None,
        });
    }
    // Admin 豁免：拥有 admin user_attribute（含继承）的用户看到全部资源。
    // 与 NGAC_SPEC §6.2「visible_ids = None → admin 用户，不过滤」一致，
    // 避免 admin 被 association 过滤导致列表端点 403（WZ logi-tasks 等页面加载失败根因）。
    match inherited_user_attributes(pool, user_id).await {
        Ok(attrs)
            if ngac_host::attr_names_include_admin(attrs.iter().map(|a| a.o_name.as_str())) =>
        {
            // 分级（密级）上限对 admin 同样生效（NGAC_SPEC §2.7，与 prohibition 同族）：白名单资源类型
            // MUST NOT 用 `visible_ids = None`（全量不过滤）规避上限——否则 `decide` 拒绝而列表仍返回
            // 该行数据（读取旁路）。命中白名单 ⇒ 显式可见集；非白名单 ⇒ 维持 §6.2 全量语义（None）。
            match ceiling_only_visible_ids(pool, user_id, resource_type).await {
                Ok(Some(ids)) => {
                    return Ok(VisibleScope {
                        permitted: true,
                        reason: format!("Label ceiling: {} rows within clearance", ids.len()),
                        visible_ids: Some(ids),
                    });
                }
                Ok(None) => {}
                Err(e) => {
                    // 降级（§2.7）：同 bootstrap 分支
                    log::warn!("label ceiling unavailable, skipping: {e}");
                }
            }
            return Ok(VisibleScope {
                permitted: true,
                reason: "Admin user — all resources visible".to_string(),
                visible_ids: None,
            });
        }
        Ok(_) => {}
        Err(e) => {
            log::error!("Failed to get user attributes for admin check: {}", e);
            // 不因 admin 检查失败而放行——继续走 association 判定（fail-closed）
        }
    }

    // Get visible resource IDs via PIP
    match accessible_resource_ids_scoped(pool, user_id, resource_type, action, resource_table).await
    {
        Ok(ids) => {
            if ids.is_empty() {
                Ok(VisibleScope {
                    permitted: false,
                    reason: "No accessible resources found".to_string(),
                    visible_ids: Some(vec![]),
                })
            } else {
                Ok(VisibleScope {
                    permitted: true,
                    reason: format!("{} accessible resources", ids.len()),
                    visible_ids: Some(ids),
                })
            }
        }
        Err(e) => {
            log::error!("Failed to get accessible resource IDs: {}", e);
            Err(AliothError::Internal(format!("Database error: {}", e)))
        }
    }
}
