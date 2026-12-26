//! identity-org 组织管理集成测试（consolidate-org-management-identity-org 5.1）
//!
//! 覆盖：position 双桥全量替换 / parent_id 环检测 / 组织树挂接与环拒绝 /
//! 任职主体路由（empl-natural / empl-agent）/ group 成员桥。
//! 直接执行与 org_tree.rs handler 相同的 SQL 语义（handler DTO 字段私有，
//! 外部 crate 不可构造；SQL 即 handler 行为，测试防回归漂移）。
//!
//! 依赖：test 库存在 isahl.zc_id_subj-position / zc_id_subj-org_rr_position /
//! zc_id_subj-post_rr_subordinate / zc_id_subj-org_rr_subordinate /
//! zc_id_subj-post_rr_employee / zc_id_subj-org_rr_employee /
//! zc_id_subj-group_rr_member / zc_id_subj-group / zc_id_orga-department /
//! zc_id_orga-non-banking-legal / zc_id_empl-natural / zc_id_empl-agent。

use common::sql_dispatch::{DynamicSql, SqlPart, StaticSql};
use sqlx::PgPool;

async fn test_pool() -> PgPool {
    common::testing::connect_test_db().await
}

/// 动态测试 id 段（进程+纳秒派生，跨运行不冲突；测试不清理数据）
fn tid(base: i64) -> i64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    ((nanos % 1_000_000) as i64) * 100 + base
}

async fn ensure_org(pool: &PgPool, id: i64, notice: &str) {
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("TX", "FJA", "↓_GG"))
        .await
        .expect("resolve org coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_orga-department" (id, notice, code, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING"#,
    )
    .bind(id)
    .bind(notice)
    .bind(format!("T-ORG-{id}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .expect("ensure org");
}

async fn ensure_position(pool: &PgPool, id: i64, notice: &str, parent_id: Option<i64>) {
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("TX", "FJA", "↓_GG"))
        .await
        .expect("resolve position coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-position" (id, notice, code, fk_parent, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING"#,
    )
    .bind(id)
    .bind(notice)
    .bind(format!("T-POS-{id}"))
    .bind(parent_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .expect("ensure position");
}

/// 桥表幂等挂接 SQL（表名编译期固化；夹具多处复用）
macro_rules! bridge_insert_sql {
    ($t:literal) => {
        concat!(
            r#"INSERT INTO isahl.""#,
            $t,
            r#"" (ref_left, ref_right) VALUES ($1, $2) ON CONFLICT DO NOTHING"#
        )
    };
}

/// 桥行计数（未删除）
async fn bridge_count(pool: &PgPool, table: &str, left: i64, right: i64) -> i64 {
    // 桥表静态计数 SQL（白名单闭式：夹具仅用这 6 张桥表；表名编译期固化）
    macro_rules! count_sql {
        ($t:literal) => {
            concat!(
                r#"SELECT COUNT(*) FROM isahl.""#,
                $t,
                r#"" WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#
            )
        };
    }
    let sql = match table {
        "zc_id_subj-post_rr_subordinate" => count_sql!("zc_id_subj-post_rr_subordinate"),
        "zc_id_subj-org_rr_position" => count_sql!("zc_id_subj-org_rr_position"),
        "zc_id_subj-org_rr_subordinate" => count_sql!("zc_id_subj-org_rr_subordinate"),
        "zc_id_subj-post_rr_employee" => count_sql!("zc_id_subj-post_rr_employee"),
        "zc_id_subj-org_rr_employee" => count_sql!("zc_id_subj-org_rr_employee"),
        "zc_id_subj-group_rr_member" => count_sql!("zc_id_subj-group_rr_member"),
        other => panic!("未知桥表: {other}"),
    };
    sqlx::query_scalar(sql)
        .bind(left)
        .bind(right)
        .fetch_one(pool)
        .await
        .expect("bridge count")
}

/// 双桥全量替换：软删旧关联 + 插新关联（write_position_bridges 同语义）
#[tokio::test]
async fn position_bridges_replace_soft_deleted_old() {
    let pool = test_pool().await;
    let pos = tid(1);
    let org_a = tid(11);
    let org_b = tid(12);
    let sub_a = tid(21);
    let sub_b = tid(22);
    ensure_position(&pool, pos, "双桥测试岗位", None).await;
    ensure_org(&pool, org_a, "双桥组织A").await;
    ensure_org(&pool, org_b, "双桥组织B").await;
    ensure_org(&pool, sub_a, "双桥下辖A").await;
    ensure_org(&pool, sub_b, "双桥下辖B").await;

    // 事务内：软删旧桥 + 插新桥（org_rr_position ×2、post_rr_subordinate ×2）
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-org_rr_position" (ref_left, ref_right)
           VALUES ($1, $2), ($3, $2)"#,
    )
    .bind(org_a)
    .bind(pos)
    .bind(org_b)
    .execute(&mut *tx)
    .await
    .expect("insert old org bridge");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-post_rr_subordinate" (ref_left, ref_right)
           VALUES ($1, $2), ($1, $3)"#,
    )
    .bind(pos)
    .bind(sub_a)
    .bind(sub_b)
    .execute(&mut *tx)
    .await
    .expect("insert old sub bridge");
    tx.commit().await.expect("commit");

    // 全量替换：只保留 org_a + sub_a
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query(
        r#"UPDATE isahl."zc_id_subj-org_rr_position"
           SET deleted_at = now() WHERE ref_right = $1 AND deleted_at IS NULL"#,
    )
    .bind(pos)
    .execute(&mut *tx)
    .await
    .expect("soft delete org bridge");
    // 复活同键软删行（唯一约束含 qk_period 表达式无法 ON CONFLICT 推断）+ 幂等插入
    sqlx::query(
        r#"UPDATE isahl."zc_id_subj-org_rr_position" SET deleted_at = NULL, deleted_by_id = NULL
           WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NOT NULL"#,
    )
    .bind(org_a)
    .bind(pos)
    .execute(&mut *tx)
    .await
    .expect("revive org bridge");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-org_rr_position" (ref_left, ref_right) VALUES ($1, $2)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(org_a)
    .bind(pos)
    .execute(&mut *tx)
    .await
    .expect("insert new org bridge");
    sqlx::query(
        r#"UPDATE isahl."zc_id_subj-post_rr_subordinate"
           SET deleted_at = now() WHERE ref_left = $1 AND deleted_at IS NULL"#,
    )
    .bind(pos)
    .execute(&mut *tx)
    .await
    .expect("soft delete sub bridge");
    sqlx::query(
        r#"UPDATE isahl."zc_id_subj-post_rr_subordinate" SET deleted_at = NULL, deleted_by_id = NULL
           WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NOT NULL"#,
    )
    .bind(pos)
    .bind(sub_a)
    .execute(&mut *tx)
    .await
    .expect("revive sub bridge");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-post_rr_subordinate" (ref_left, ref_right) VALUES ($1, $2)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(pos)
    .bind(sub_a)
    .execute(&mut *tx)
    .await
    .expect("insert new sub bridge");
    tx.commit().await.expect("commit");

    assert_eq!(
        bridge_count(&pool, "zc_id_subj-org_rr_position", org_a, pos).await,
        1
    );
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-org_rr_position", org_b, pos).await,
        0,
        "旧 org 桥应软删"
    );
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-post_rr_subordinate", pos, sub_a).await,
        1
    );
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-post_rr_subordinate", pos, sub_b).await,
        0,
        "旧 sub 桥应软删"
    );
}

/// fk_parent 环检测（check_parent_cycle 同 CTE）：A→B、B→A 时以 B 为新上级查 A 命中
#[tokio::test]
async fn position_parent_cycle_rejected() {
    let pool = test_pool().await;
    let a = tid(31);
    let b = tid(32);
    ensure_position(&pool, a, "环岗位A", Some(b)).await;
    ensure_position(&pool, b, "环岗位B", Some(a)).await;

    // CTE：anc 从新上级 B 上溯（B→A→B 去重），查是否含当前岗位 A
    let cycle: Option<i32> = sqlx::query_scalar(
        r#"WITH RECURSIVE anc AS (
            SELECT id, fk_parent FROM isahl."zc_id_subj-position" WHERE id = $1
            UNION
            SELECT p.id, p.fk_parent FROM isahl."zc_id_subj-position" p JOIN anc a ON a.fk_parent = p.id
        ) SELECT 1 FROM anc WHERE id = $2"#,
    )
    .bind(b)
    .bind(a)
    .fetch_optional(&pool)
    .await
    .expect("cycle check");
    assert!(cycle.is_some(), "A 的祖先链（经 B）应含 A 自身 → 成环");

    // 非环对照：C 无父，B 以 C 为新上级不命中
    let c = tid(33);
    ensure_position(&pool, c, "环岗位C", None).await;
    let cycle2: Option<i32> = sqlx::query_scalar(
        r#"WITH RECURSIVE anc AS (
            SELECT id, fk_parent FROM isahl."zc_id_subj-position" WHERE id = $1
            UNION
            SELECT p.id, p.fk_parent FROM isahl."zc_id_subj-position" p JOIN anc a ON a.fk_parent = p.id
        ) SELECT 1 FROM anc WHERE id = $2"#,
    )
    .bind(c)
    .bind(b)
    .fetch_optional(&pool)
    .await
    .expect("cycle check 2");
    assert!(cycle2.is_none(), "B 的祖先链（经 C）不应含 B");
}

/// 组织树：挂接 + 环拒绝（check_org_tree_cycle 同 around CTE）+ 子树下钻
#[tokio::test]
async fn org_tree_attach_detach_and_cycle() {
    let pool = test_pool().await;
    let root = tid(41);
    let child = tid(42);
    let grand = tid(43);
    let legal = tid(44);
    ensure_org(&pool, root, "树根").await;
    ensure_org(&pool, child, "树子").await;
    ensure_org(&pool, grand, "树孙").await;
    // 非旧白名单组织叶（zc_id_orga-legal 子叶 zc_id_orga-non-profit-legal）——验证节点集合走 zc_id_subj-org 继承面
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("TX", "FJA", "↓_GG"))
            .await
            .expect("resolve legal coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_orga-non-profit-legal" (id, notice, code, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING"#,
    )
    .bind(legal)
    .bind("法人类组织")
    .bind(format!("T-ORG-LEGAL-{legal}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&pool)
    .await
    .expect("ensure legal org");

    // 挂接 root→child、child→grand、root→legal
    for (l, r) in [(root, child), (child, grand), (root, legal)] {
        sqlx::query(
            r#"UPDATE isahl."zc_id_subj-org_rr_subordinate" SET deleted_at = NULL, deleted_by_id = NULL
               WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NOT NULL"#,
        )
        .bind(l)
        .bind(r)
        .execute(&pool)
        .await
        .expect("revive attach");
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_subj-org_rr_subordinate" (ref_left, ref_right)
               VALUES ($1, $2) ON CONFLICT DO NOTHING"#,
        )
        .bind(l)
        .bind(r)
        .execute(&pool)
        .await
        .expect("attach");
    }
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-org_rr_subordinate", root, child).await,
        1
    );

    // 环检测：root 挂到 grand 下（root 已是 grand 的祖先）→ 单向上溯 anc(grand) 含 root
    let cycle: Option<i32> = sqlx::query_scalar(
        r#"WITH RECURSIVE anc AS (
            SELECT ref_left AS node FROM isahl."zc_id_subj-org_rr_subordinate" WHERE ref_right = $1 AND deleted_at IS NULL
            UNION ALL
            SELECT r.ref_left FROM isahl."zc_id_subj-org_rr_subordinate" r
            JOIN anc a ON a.node = r.ref_right WHERE r.deleted_at IS NULL
        )
        SELECT 1 FROM anc WHERE node = $2 LIMIT 1"#,
    )
    .bind(grand)
    .bind(root)
    .fetch_optional(&pool)
    .await
    .expect("tree cycle check");
    assert!(cycle.is_some(), "anc(grand) 应含 root → 成环");
    // 对照：root 挂 child 不环（child 非 root 祖先）
    let ok: Option<i32> = sqlx::query_scalar(
        r#"WITH RECURSIVE anc AS (
            SELECT ref_left AS node FROM isahl."zc_id_subj-org_rr_subordinate" WHERE ref_right = $1 AND deleted_at IS NULL
            UNION ALL
            SELECT r.ref_left FROM isahl."zc_id_subj-org_rr_subordinate" r
            JOIN anc a ON a.node = r.ref_right WHERE r.deleted_at IS NULL
        )
        SELECT 1 FROM anc WHERE node = $2 LIMIT 1"#,
    )
    .bind(root)
    .bind(child)
    .fetch_optional(&pool)
    .await
    .expect("tree cycle check ok");
    assert!(ok.is_none(), "anc(root) 不应含 child");

    // 子树下钻（common::ngac_org::org_subtree 单一实现）：root 下应含 child、grand 与 legal
    let rows = common::ngac_org::org_subtree(&pool, root)
        .await
        .expect("subtree");
    let ids: Vec<i64> = rows.iter().map(|(id, _, _)| *id).collect();
    assert!(ids.contains(&child), "子树应含 child");
    assert!(ids.contains(&grand), "子树应含 grand");
    assert!(
        ids.contains(&legal),
        "子树应含非旧白名单组织叶 zc_id_orga-non-profit-legal"
    );

    // 解除挂接（软删）后子树不含 child
    sqlx::query(
        r#"UPDATE isahl."zc_id_subj-org_rr_subordinate"
           SET deleted_at = now() WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#,
    )
    .bind(root)
    .bind(child)
    .execute(&pool)
    .await
    .expect("detach");
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-org_rr_subordinate", root, child).await,
        0
    );
}

/// 任职主体路由（route_employee_subject 同语义）：empl-natural / empl-agent 识别 + 桥挂接
#[tokio::test]
async fn employment_subject_routing_and_bridge() {
    let pool = test_pool().await;
    let natural = tid(51);
    let agent = tid(52);
    let unknown = tid(53);
    let pos = tid(54);
    let org = tid(55);

    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("TX", "FJA", "↓_GG"))
            .await
            .expect("resolve natural coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_empl-natural" (id, notice, code, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4, $5, $6)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(natural)
    .bind("自然人")
    .bind(format!("T-NAT-{natural}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&pool)
    .await
    .expect("ensure natural");
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("ZJ", "LNC", "↓_EH"))
            .await
            .expect("resolve agent coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_empl-agent" (id, notice, code, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4, $5, $6)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(agent)
    .bind("智能体")
    .bind(format!("T-AGT-{agent}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&pool)
    .await
    .expect("ensure agent");
    ensure_position(&pool, pos, "任职岗位", None).await;
    ensure_org(&pool, org, "任职组织").await;

    // 路由判断（与 route_employee_subject 相同两查询）
    let in_natural: bool = sqlx::query_scalar(
        "SELECT COUNT(*) > 0 FROM isahl.\"zc_id_empl-natural\" WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(natural)
    .fetch_one(&pool)
    .await
    .expect("natural check");
    assert!(in_natural, "自然人在 empl-natural 命中");
    let in_natural_agent: bool = sqlx::query_scalar(
        "SELECT COUNT(*) > 0 FROM isahl.\"zc_id_empl-natural\" WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(agent)
    .fetch_one(&pool)
    .await
    .expect("agent natural check");
    assert!(!in_natural_agent, "智能体不在 empl-natural");
    let in_agent: bool = sqlx::query_scalar(
        "SELECT COUNT(*) > 0 FROM isahl.\"zc_id_empl-agent\" WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(agent)
    .fetch_one(&pool)
    .await
    .expect("agent check");
    assert!(in_agent, "智能体在 empl-agent 命中");

    // 桥挂接：岗位任职 + 组织雇员
    for (sql, left) in [
        (bridge_insert_sql!("zc_id_subj-post_rr_employee"), pos),
        (bridge_insert_sql!("zc_id_subj-org_rr_employee"), org),
    ] {
        sqlx::query(sql)
            .bind(left)
            .bind(natural)
            .execute(&pool)
            .await
            .expect("insert employment bridge");
    }
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-post_rr_employee", pos, natural).await,
        1
    );
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-org_rr_employee", org, natural).await,
        1
    );

    // 未知主体：两叶表皆无 → 路由拒绝（模拟 handler 的 400 分支）
    let in_nat_unknown: bool = sqlx::query_scalar(
        "SELECT COUNT(*) > 0 FROM isahl.\"zc_id_empl-natural\" WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(unknown)
    .fetch_one(&pool)
    .await
    .expect("unknown natural");
    let in_agt_unknown: bool = sqlx::query_scalar(
        "SELECT COUNT(*) > 0 FROM isahl.\"zc_id_empl-agent\" WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(unknown)
    .fetch_one(&pool)
    .await
    .expect("unknown agent");
    assert!(
        !in_nat_unknown && !in_agt_unknown,
        "未知主体两叶表皆不命中 → handler 400 分支触发"
    );

    // 通讯录联系人：employee-list「员工=通讯录」语义（fix-avic-employee-assignment-contacts），
    // route_employee_subject 第三分支命中 → 桥可挂接
    let contact = tid(56);
    // 类契约：坐标形态（trigger-registry entity.rs 通讯联系触发器同款）——
    // 按维度 notice 解析 ZUID 注入 dk_scene/dk_factor/dk_function，_f_/_t_ 由派生层处理
    let dk_scene: Option<i64> =
        sqlx::query_scalar("SELECT id FROM isahl.zc_id_scene WHERE notice = '通讯联络' LIMIT 1")
            .fetch_one(&pool)
            .await
            .ok();
    let dk_factor: Option<i64> =
        sqlx::query_scalar("SELECT id FROM isahl.zc_id_factor WHERE notice = '通讯主体' LIMIT 1")
            .fetch_one(&pool)
            .await
            .ok();
    let dk_function: Option<i64> =
        sqlx::query_scalar("SELECT id FROM isahl.zc_id_function WHERE notice = '通讯联系' LIMIT 1")
            .fetch_one(&pool)
            .await
            .ok();
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_contacts (id, notice, code, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, $6)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(contact)
    .bind("通讯录员工")
    .bind(format!("T-CT-{contact}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&pool)
    .await
    .expect("ensure contact");
    let in_contact: bool = sqlx::query_scalar(
        "SELECT COUNT(*) > 0 FROM isahl.zc_id_contacts WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(contact)
    .fetch_one(&pool)
    .await
    .expect("contact check");
    assert!(in_contact, "联系人在 zc_id_contacts 命中");
    for (sql, left) in [
        (bridge_insert_sql!("zc_id_subj-post_rr_employee"), pos),
        (bridge_insert_sql!("zc_id_subj-org_rr_employee"), org),
    ] {
        sqlx::query(sql)
            .bind(left)
            .bind(contact)
            .execute(&pool)
            .await
            .expect("insert contact employment bridge");
    }
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-post_rr_employee", pos, contact).await,
        1
    );
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-org_rr_employee", org, contact).await,
        1
    );
}

/// group 成员桥：挂接（幂等）与软删解除
#[tokio::test]
async fn group_member_bridge_attach_and_detach() {
    let pool = test_pool().await;
    let group = tid(61);
    let member = tid(62);

    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("ZB", "LNC", "↓_DA"))
            .await
            .expect("resolve group coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-group" (id, notice, code, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4, $5, $6)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(group)
    .bind("测试群组")
    .bind(format!("T-GRP-{group}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&pool)
    .await
    .expect("ensure group");
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("TX", "FJA", "↓_GG"))
            .await
            .expect("resolve member coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_empl-natural" (id, notice, code, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4, $5, $6)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(member)
    .bind("群成员")
    .bind(format!("T-MEM-{member}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&pool)
    .await
    .expect("ensure member");

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-group_rr_member" (ref_left, ref_right)
           VALUES ($1, $2) ON CONFLICT DO NOTHING"#,
    )
    .bind(group)
    .bind(member)
    .execute(&pool)
    .await
    .expect("attach member");
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-group_rr_member", group, member).await,
        1
    );

    sqlx::query(
        r#"UPDATE isahl."zc_id_subj-group_rr_member"
           SET deleted_at = now() WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#,
    )
    .bind(group)
    .bind(member)
    .execute(&pool)
    .await
    .expect("detach member");
    assert_eq!(
        bridge_count(&pool, "zc_id_subj-group_rr_member", group, member).await,
        0
    );
}

/// 岗位类型显示回归（fix-avic-position-category-display）：
/// `ck_category` 两级解析 = 类目-岗位叶表 `code` → 父表 `zc_id_category`（跨子族）`notice` → `''`，
/// 绝不外泄 `ck_category::text` 数字 id（用户报告岗位列表显示 2251799813685249）。
/// 表达式与 org_tree.rs POSITION_SELECT 同构（handler 常量含全列，此处只镜像该解析式）。
const CATEGORY_SQL: &str = r#"SELECT COALESCE(
         (SELECT c.code FROM isahl."zc_id_cate-position" c
          WHERE c.id = p.ck_category AND c.deleted_at IS NULL),
         (SELECT c2.notice FROM isahl.zc_id_category c2
          WHERE c2.id = p.ck_category AND c2.deleted_at IS NULL),
         '')
   FROM isahl."zc_id_subj-position" p WHERE p.id = $1 AND p.deleted_at IS NULL"#;

/// 取或建岗位类目叶表行（code 唯一 ⇒ 跨运行复用同一行，避免每次测试新 id 撞唯一键）。
async fn leaf_category(pool: &PgPool, code: &str, notice: &str) -> i64 {
    if let Some(id) = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_cate-position"
           WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(code)
    .fetch_optional(pool)
    .await
    .expect("lookup leaf category")
    {
        return id;
    }
    if let Some(id) = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_cate-position" (notice, code)
           VALUES ($1, $2) ON CONFLICT DO NOTHING RETURNING id"#,
    )
    .bind(notice)
    .bind(code)
    .fetch_optional(pool)
    .await
    .expect("insert leaf category")
    {
        return id;
    }
    sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_cate-position"
           WHERE code = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(code)
    .fetch_one(pool)
    .await
    .expect("re-read leaf category")
}

async fn resolve_category(pool: &PgPool, position_id: i64) -> String {
    sqlx::query_scalar(CATEGORY_SQL)
        .bind(position_id)
        .fetch_one(pool)
        .await
        .expect("resolve ck_category")
}

/// 插岗位行（可带 `ck_category`），坐标三元组按 §6.12 解析（禁硬编码 ZUID）。
async fn insert_position(pool: &PgPool, id: i64, notice: &str, category: Option<i64>) -> i64 {
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("TX", "FJA", "↓_GG"))
        .await
        .expect("resolve position coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-position" (id, notice, code, ck_category, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING"#,
    )
    .bind(id)
    .bind(notice)
    .bind(format!("T-POS-{id}"))
    .bind(category)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .expect("ensure position");
    id
}

#[tokio::test]
async fn position_category_resolves_visible_label_no_raw_id() {
    let pool = test_pool().await;

    // ① 种子岗：类别 = seed 的 `ccb_member`（`zc_id_cate-position` 叶表行）→ 输出其 code，
    //    前端据此映射中文标签，而非 ck_category::text 数字 id。
    let cat_seed = leaf_category(&pool, "ccb_member", "CCB 成员").await;
    let pos_gov = insert_position(&pool, tid(32), "CCB 主席", Some(cat_seed)).await;
    assert_eq!(
        resolve_category(&pool, pos_gov).await,
        "ccb_member",
        "叶表类别 MUST 输出其 code，而非 ck_category::text 数字 id"
    );

    // ② 页面新建岗：类别 = `zc_id_cate-position` 叶表行 → 首支命中，输出该行 code（页面/WZ 契约）。
    let cat_leaf = leaf_category(&pool, "EXECUTIVE", "决策岗").await;
    let pos_page = insert_position(&pool, tid(35), "页面岗", Some(cat_leaf)).await;
    assert_eq!(
        resolve_category(&pool, pos_page).await,
        "EXECUTIVE",
        "叶表类别 MUST 输出其 code（页面/WZ 五码契约，前端据此映射中文标签）"
    );

    // ③ 无类别岗位（ck_category NULL）→ 空串
    let pos_none = tid(33);
    ensure_position(&pool, pos_none, "无类别岗位", None).await;
    assert_eq!(
        resolve_category(&pool, pos_none).await,
        "",
        "无类别岗位显示为空串"
    );
}

/// 岗位读投影的任职员工 MUST 来自任职桥（fix-position-employee-binding-display）。
///
/// 回归：读投影曾只取主表 `fk_user`（岗位表单从不写、恒 NULL），而「添加任职员工」
/// 写的是 `zc_id_subj-post_rr_employee` 桥 → 提示成功却恒不展示。
/// 本用例直接调用生产投影常量 `POSITION_SELECT`（与 handler 同一 SQL，杜绝漂移）。
#[tokio::test]
async fn position_read_projection_exposes_bridge_employees() {
    use identity_org::handlers::org_tree::{position_row_to_dto, PositionRow, POSITION_SELECT};

    let pool = test_pool().await;
    identity_org::org_scheme::ensure_org_design_scheme(&pool)
        .await
        .expect("同源建表");
    let pos = tid(60);
    let employee = tid(61);

    ensure_position(&pool, pos, "任职投影岗位", None).await;

    // 任职主体 = 通讯录联系人（岗位页 picker 数据源）；坐标形态落库
    // （trigger-registry 通讯联系触发器同款，与 employment_subject_routing_and_bridge 一致）
    let dk_scene: Option<i64> =
        sqlx::query_scalar("SELECT id FROM isahl.zc_id_scene WHERE notice = '通讯联络' LIMIT 1")
            .fetch_one(&pool)
            .await
            .ok();
    let dk_factor: Option<i64> =
        sqlx::query_scalar("SELECT id FROM isahl.zc_id_factor WHERE notice = '通讯主体' LIMIT 1")
            .fetch_one(&pool)
            .await
            .ok();
    let dk_function: Option<i64> =
        sqlx::query_scalar("SELECT id FROM isahl.zc_id_function WHERE notice = '通讯联系' LIMIT 1")
            .fetch_one(&pool)
            .await
            .ok();
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_contacts (id, notice, code, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING"#,
    )
    .bind(employee)
    .bind("任职投影员工")
    .bind(format!("T-CT-{employee}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&pool)
    .await
    .expect("ensure contact employee");

    // 任职桥（POST /positions/{id}/employees 写端落点）
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-post_rr_employee" (ref_left, ref_right)
           VALUES ($1, $2)"#,
    )
    .bind(pos)
    .bind(employee)
    .execute(&pool)
    .await
    .expect("attach employment bridge");

    let sql = DynamicSql::build(
        "{} WHERE p.id = $1 AND p.deleted_at IS NULL AND {}",
        &[
            SqlPart::Static(StaticSql::new(POSITION_SELECT)),
            SqlPart::Static(StaticSql::new(common::real_position_row!(p))),
        ],
    )
    .expect("build position sql");
    let row: PositionRow = sqlx::query_as(sql.sql_safe())
        .bind(pos)
        .fetch_one(&pool)
        .await
        .expect("read position projection");
    let json = serde_json::to_value(position_row_to_dto(row)).expect("serialize position dto");

    assert_eq!(
        json["employees"][0]["id"],
        employee.to_string(),
        "桥行 MUST 出现在读投影 employees（列表/详情同一投影）"
    );
    assert_eq!(
        json["employees"][0]["name"], "任职投影员工",
        "名称经 zc_id_subjects 根 → zc_id_contacts 兜底解析"
    );
    assert_eq!(
        json["userId"],
        serde_json::Value::Null,
        "fk_user 未被岗位表单写入——任职展示不得依赖该标量列"
    );
    // 新增字段缺省（联系人无 employee 叶行 / 无状态桥 / 无 lifecycle 桥 / 无 active 方案槽位）→ null
    assert_eq!(json["employees"][0]["code"], serde_json::Value::Null);
    assert_eq!(json["employees"][0]["status"], serde_json::Value::Null);
    assert_eq!(json["employees"][0]["joinedAt"], serde_json::Value::Null);
    assert_eq!(json["status"], serde_json::Value::Null);
    assert_eq!(json["heads"], serde_json::Value::Null);
}

/// 岗位读投影新增字段（IF-BK-05）：员工工号/就业状态/入职日，岗位 lifecycle 状态，
/// 以及 active 方案 slots 的编制数（positionId 字符串/数字容错）。
#[tokio::test]
async fn position_read_projection_exposes_status_heads_and_employee_fields() {
    use identity_org::handlers::org_tree::{position_row_to_dto, PositionRow, POSITION_SELECT};

    let pool = test_pool().await;
    identity_org::org_scheme::ensure_org_design_scheme(&pool)
        .await
        .expect("同源建表");

    let pos = tid(70);
    let employee = tid(71);
    let job_status = tid(72);
    let employ_status = tid(73);
    let lifecycle_bridge = tid(74);
    let employ_bridge = tid(75);
    let job_status_code = format!("T-JS-{pos}");
    let employ_status_code = format!("T-ES-{employee}");

    ensure_position(&pool, pos, "状态编制投影岗位", None).await;
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("TX", "FJA", "↓_GG"))
            .await
            .expect("resolve employee coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_empl-natural"
               (id, notice, code, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, $6)"#,
    )
    .bind(employee)
    .bind("投影员工")
    .bind(format!("T-EMP-{employee}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&pool)
    .await
    .expect("ensure employee leaf");

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stus-position" (id, notice, code, flag)
           VALUES ($1, $2, $3, 'start')"#,
    )
    .bind(job_status)
    .bind("测试岗位状态")
    .bind(&job_status_code)
    .execute(&pool)
    .await
    .expect("ensure job status");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stus-employ" (id, notice, code, flag)
           VALUES ($1, $2, $3, 'start')"#,
    )
    .bind(employ_status)
    .bind("测试就业状态")
    .bind(&employ_status_code)
    .execute(&pool)
    .await
    .expect("ensure employ status");

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status" (id, ref_left, ref_right)
           VALUES ($1, $2, $3)"#,
    )
    .bind(lifecycle_bridge)
    .bind(pos)
    .bind(job_status)
    .execute(&pool)
    .await
    .expect("lifecycle bridge");

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-employee_r_employ-status"
               (id, ref_left, ref_right, status_date)
           VALUES ($1, $2, $3, $4)"#,
    )
    .bind(employ_bridge)
    .bind(employee)
    .bind(employ_status)
    .bind(chrono::DateTime::parse_from_rfc3339("2026-03-04T00:00:00Z").expect("date"))
    .execute(&pool)
    .await
    .expect("employ-status bridge");

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-post_rr_employee" (ref_left, ref_right)
           VALUES ($1, $2)"#,
    )
    .bind(pos)
    .bind(employee)
    .execute(&pool)
    .await
    .expect("attach employment bridge");

    // active 方案：同岗位两个槽位（positionId 一为字符串、一为数字），另含无关岗位槽位
    let content = serde_json::json!({
        "slots": [
            { "positionId": pos.to_string(), "planned": 5 },
            { "positionId": pos, "planned": 3 },
            { "positionId": "999999999999", "planned": 11 }
        ]
    });
    let scheme_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl_auth.org_design_scheme (code, title, content, state, created_by_id)
           VALUES ($1, $2, $3, 'active', 1) RETURNING id"#,
    )
    .bind(format!("z-test-slots-{}", tid(76)))
    .bind("槽位编制投影方案")
    .bind(content)
    .fetch_one(&pool)
    .await
    .expect("insert active scheme");

    let sql = DynamicSql::build(
        "{} WHERE p.id = $1 AND p.deleted_at IS NULL AND {}",
        &[
            SqlPart::Static(StaticSql::new(POSITION_SELECT)),
            SqlPart::Static(StaticSql::new(common::real_position_row!(p))),
        ],
    )
    .expect("build position sql");
    let row: PositionRow = sqlx::query_as(sql.sql_safe())
        .bind(pos)
        .fetch_one(&pool)
        .await
        .expect("read position projection");
    let json = serde_json::to_value(position_row_to_dto(row)).expect("serialize position dto");

    assert_eq!(
        json["employees"][0]["code"],
        format!("T-EMP-{employee}"),
        "员工工号取 zc_id_subj-employee.code"
    );
    assert_eq!(json["employees"][0]["status"], employ_status_code);
    assert_eq!(json["employees"][0]["joinedAt"], "2026-03-04");
    assert_eq!(json["status"], job_status_code);
    assert_eq!(
        json["heads"], 8,
        "字符串与数字 positionId 均命中，planned 求和"
    );

    // 清理本用例新增的 active 方案，避免污染其它用例的 active 语义
    sqlx::query("DELETE FROM isahl_auth.org_design_scheme WHERE id = $1")
        .bind(scheme_id)
        .execute(&pool)
        .await
        .expect("cleanup scheme");
}
