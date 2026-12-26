//! REQ-57 闭环证据：NGAC 策略变更的即时生效 / 历史版本可查 / 指定版本回滚留痕。
//!
//! 判据（逐条可执行）：
//! 1. 策略修改即时影响权限决策——撤销关联（软删）后，下一次 PDP 决策立即翻转，
//!    且 `ngac_policy_version` 信号 bump（PDP 缓存失效契约，SQL 030 触发器）。
//! 2. 策略历史版本可查——每次策略写入在同一事务内落
//!    `isahl_auth.ngac_policy_audit_log` 行级 before/after 镜像，
//!    按时间排序构成可回放的历史版本链（row N 的 new_values == row N+1 的 old_values）。
//! 3. 回滚到指定版本生效并留审计痕——以审计行记录的历史状态为回滚目标，
//!    经写服务层（`ngac::policy_write`，admin HTTP 端点同源）执行反向写：
//!    决策恢复为回滚前判定，且回滚写本身产生**新的**审计行 + 版本 bump。
//!
//! 决策面 = `POST /pdp/check`（`decide_access` 实时评估、无决策缓存，
//! I4 policy-invariants：PEP/SSO MUST NOT 缓存决策结果）。

mod common;

use actix_web::HttpMessage;
use actix_web::{test, web, App};
use gateway_sso::auth::jwt::{configure_token_validation, encode_access_token, Claims};
use gateway_sso::auth::AuthState;
use gateway_sso::ngac::policy_write::{self, Actor, AssociationPatch, ProhibitionPatch};
use serde_json::json;
use sqlx::PgPool;

const RESOURCE_TYPE_PREFIX: &str = "zz_req57";

async fn connect() -> PgPool {
    ::common::testing::connect_test_db().await
}

struct Fixture {
    admin_id: i64,
    actor: Actor,
    user_id: i64,
    ua_id: i64,
    oa_id: i64,
    assoc_id: i64,
    resource: String,
    suffix: String,
}

async fn current_version(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT version FROM isahl_auth.ngac_policy_version ORDER BY id LIMIT 1")
        .fetch_one(pool)
        .await
        .expect("ngac_policy_version row")
}

/// UA + 业务资源 OA + read 关联 + 决策主体/审计主体用户（ngac_graph_snapshot_test 夹具裁剪）。
async fn seed(pool: &PgPool, suffix: &str) -> Fixture {
    common::ensure_auth_users(pool)
        .await
        .expect("ensure auth_users");
    gateway_sso::ngac::ensure::ensure_ngac_extension_tables(pool).await;

    let suffix = format!(
        "{suffix}-{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let mut ids = Vec::new();
    for name in [
        format!("req57_admin_{suffix}"),
        format!("req57_user_{suffix}"),
    ] {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO isahl_auth.auth_users (id, username, status, is_active, created_at, updated_at) \
             VALUES (isahl.gen_next_zuid(), $1, 'active', true, NOW(), NOW()) \
             ON CONFLICT (username) DO UPDATE SET updated_at = NOW() \
             RETURNING id",
        )
        .bind(&name)
        .fetch_one(pool)
        .await
        .expect("seed user");
        ids.push(id);
    }
    let (admin_id, user_id) = (ids[0], ids[1]);

    sqlx::query(
        "INSERT INTO isahl_auth.ngac_policy_class (o_name) VALUES ('default') ON CONFLICT DO NOTHING",
    )
    .execute(pool)
    .await
    .ok();
    let pc: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_policy_class WHERE o_name='default' LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("policy class");

    let ua_name = format!("zz-req57-ua-{suffix}");
    let ua_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.ngac_user_attribute (o_name, fk_policy_class, created_at, updated_at) \
         VALUES ($1, $2, NOW(), NOW()) \
         ON CONFLICT (o_name, fk_policy_class) WHERE (deleted_at IS NULL) DO UPDATE SET updated_at = NOW() \
         RETURNING id",
    )
    .bind(&ua_name)
    .bind(pc)
    .fetch_one(pool)
    .await
    .expect("seed UA");
    sqlx::query(
        "INSERT INTO isahl_auth.ngac_user_rr_attribute (fk_user, fk_user_attribute, created_at, updated_at) \
         VALUES ($1, $2, NOW(), NOW()) ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(ua_id)
    .execute(pool)
    .await
    .expect("bind UA to subject user");

    sqlx::query(
        "INSERT INTO isahl_auth.ngac_access_right (o_name) VALUES ('read') ON CONFLICT (o_name) DO NOTHING",
    )
    .execute(pool)
    .await
    .ok();
    let read_right: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_access_right WHERE o_name='read' LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("read right");

    let resource_type = format!("{RESOURCE_TYPE_PREFIX}_{suffix}");
    let fk_resource: i64 = 4_257_000;
    let resource = format!("{resource_type}:{fk_resource}");
    let oa_name = format!("zz-req57-oa-{suffix}");
    let oa_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.ngac_object_attribute \
             (o_name, fk_policy_class, resource_type, fk_resource, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, NOW(), NOW()) RETURNING id",
    )
    .bind(&oa_name)
    .bind(pc)
    .bind(&resource_type)
    .bind(fk_resource)
    .fetch_one(pool)
    .await
    .expect("seed OA");
    let assoc_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.ngac_association \
             (o_name, fk_user_attribute, fk_object_attribute, fk_policy_class, ak_access_rights, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, ARRAY[$5]::BIGINT[], NOW(), NOW()) RETURNING id",
    )
    .bind(format!("req57-assoc-{suffix}"))
    .bind(ua_id)
    .bind(oa_id)
    .bind(pc)
    .bind(read_right)
    .fetch_one(pool)
    .await
    .expect("seed association");

    Fixture {
        admin_id,
        actor: Actor::internal(admin_id),
        user_id,
        ua_id,
        oa_id,
        assoc_id,
        resource,
        suffix: suffix.to_string(),
    }
}

/// 构造 `/pdp/check` 调用（enforce_decision_subject：Bearer sub == 决策主体 + Claims 注入）。
async fn decide(
    pool: &PgPool,
    ast: &AuthState,
    user_id: i64,
    resource: &str,
    action: &str,
) -> bool {
    configure_token_validation(
        "http://localhost:9002".to_string(),
        "http://localhost:9002".to_string(),
    );
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .configure(gateway_sso::ngac::pdp::configure_routes),
    )
    .await;
    let claims = Claims::new(&user_id.to_string(), "", false);
    let token = encode_access_token(&claims, &ast.jwt_private_key).expect("mint token");
    let req = test::TestRequest::post()
        .uri("/pdp/check")
        .insert_header(("Authorization", format!("Bearer {}", token)))
        .set_json(json!({"user_id": user_id, "resource": resource, "action": action}))
        .to_request();
    req.extensions_mut().insert(claims);
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 200, "pdp check should respond 200");
    let body: serde_json::Value = test::read_body_json(resp).await;
    body["permitted"].as_bool().expect("permitted is bool")
}

async fn audit_rows(
    pool: &PgPool,
    entity_type: &str,
    entity_id: i64,
) -> Vec<(
    i64,
    String,
    Option<serde_json::Value>,
    Option<serde_json::Value>,
)> {
    sqlx::query_as(
        "SELECT id, action, old_values, new_values FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type = $1 AND entity_id = $2 ORDER BY id",
    )
    .bind(entity_type)
    .bind(entity_id)
    .fetch_all(pool)
    .await
    .expect("query audit history")
}

async fn cleanup(pool: &PgPool, f: &Fixture) {
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_policy_audit_log WHERE \
         (entity_type = 'association' AND entity_id = $1) OR \
         (entity_type = 'prohibition' AND entity_id IN \
           (SELECT id FROM isahl_auth.ngac_prohibition WHERE o_name LIKE $2))",
        f.assoc_id,
        format!("zz-req57-proh-{}%", f.suffix)
    );
    let _ =
        ::common::testing::cleanup_exec!(pool,
    "DELETE FROM isahl_auth.ngac_prohibition WHERE fk_user_attribute = $1 OR o_name LIKE $2",
    f.ua_id,
    format!("zz-req57-proh-{}%", f.suffix));
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_association WHERE id = $1",
        f.assoc_id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_object_attribute WHERE id = $1",
        f.oa_id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user_attribute = $1",
        f.ua_id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_user_attribute WHERE id = $1",
        f.ua_id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_users WHERE id = ANY($1)",
        vec![f.admin_id, f.user_id]
    );
}

/// 判据 1：策略修改（撤销关联，软删）后，同一主体的下一次 PDP 决策立即由 Permit 翻转为
/// 拒绝；`ngac_policy_version` bump（PDP 缓存失效信号）；软删落在
/// `ngac_policy_audit_log`（action=delete + 变更前镜像）。
#[tokio::test]
async fn req57_policy_modification_immediately_affects_decision_and_bumps_version() {
    let pool = connect().await;
    let ast = common::test_auth_state();
    let f = seed(&pool, "immediate").await;

    // 基线：关联在位 → Permit
    assert!(
        decide(&pool, &ast, f.user_id, &f.resource, "read").await,
        "基线决策应为 Permit"
    );

    let version_before = current_version(&pool).await;

    // 策略修改：撤销关联（admin HTTP 端点同源写服务层）
    let deleted = policy_write::delete_association(&pool, &f.actor, f.assoc_id)
        .await
        .expect("delete_association");
    assert!(deleted, "association 软删应报告成功");

    // 即时生效：同一请求形态的下一次决策 → 拒绝（实时评估，无决策缓存）
    assert!(
        !decide(&pool, &ast, f.user_id, &f.resource, "read").await,
        "撤销关联后决策应立即变为拒绝"
    );

    // 版本信号 bump（关联 DELETE 触发器）
    let version_after = current_version(&pool).await;
    assert!(
        version_after > version_before,
        "策略修改必须 bump ngac_policy_version（before={version_before}, after={version_after}）"
    );

    // 软删留审计痕：action=delete + 变更前镜像（历史版本内容）
    let rows = audit_rows(&pool, "association", f.assoc_id).await;
    let del = rows
        .iter()
        .find(|(_, action, _, _)| action.as_str() == "delete")
        .unwrap_or_else(|| panic!("软删必须写审计行，实际历史: {rows:?}"));
    assert!(
        del.2.is_some(),
        "delete 审计行必须携带 old_values 变更前镜像"
    );

    cleanup(&pool, &f).await;
}

/// 判据 2：策略历史版本可查——每次修改落 before/after 镜像审计行，
/// 按 id 排序构成连续历史链（row N 的 new_values == row N+1 的 old_values）。
#[tokio::test]
async fn req57_policy_history_versions_viewable_via_audit_mirror_chain() {
    let pool = connect().await;
    let f = seed(&pool, "history").await;

    // 两次连续修改（o_name: 原名 → v2 → v3），各自留 update 审计行
    let original_name = format!("req57-assoc-{}", f.suffix);
    for new_name in [
        format!("req57-assoc-{}-v2", f.suffix),
        format!("req57-assoc-{}-v3", f.suffix),
    ] {
        let updated = policy_write::update_association(
            &pool,
            &f.actor,
            f.assoc_id,
            &AssociationPatch {
                o_name: Some(new_name),
                ..Default::default()
            },
        )
        .await
        .expect("update_association");
        assert!(updated, "association 更新应报告成功");
    }

    // 历史版本可查：按 id 升序的审计行序列
    let rows = audit_rows(&pool, "association", f.assoc_id).await;
    assert!(
        rows.len() >= 2,
        "两次修改必须各留一条审计行，实际 {} 条",
        rows.len()
    );
    for (_, action, old, new) in &rows {
        assert_eq!(action, "update");
        assert!(old.is_some(), "update 审计行必须携带 old_values");
        assert!(new.is_some(), "update 审计行必须携带 new_values");
    }
    // 历史链连续性：row N 的 new_values == row N+1 的 old_values（版本可回放）
    for w in rows.windows(2) {
        let prev_new = w[0].3.as_ref().expect("prev new_values");
        let next_old = w[1].2.as_ref().expect("next old_values");
        assert_eq!(
            prev_new.get("o_name"),
            next_old.get("o_name"),
            "历史链断裂：row new_values 与下一 row old_values 不连续"
        );
    }
    // 首行 old_values = 变更前原始版本；末行 new_values = 当前生效版本
    assert_eq!(
        rows[0].2.as_ref().unwrap().get("o_name"),
        Some(&json!(original_name)),
        "首行 old_values 应为原始版本名"
    );
    assert_eq!(
        rows.last().unwrap().3.as_ref().unwrap().get("o_name"),
        Some(&json!(format!("req57-assoc-{}-v3", f.suffix))),
        "末行 new_values 应为当前生效版本名"
    );

    cleanup(&pool, &f).await;
}

/// 判据 3：回滚到指定版本生效并留审计痕。
///
/// 流程：基线 Permit → 新增禁止（决策立即 Deny，insert 审计行 = 该版本起点）→
/// 以「禁止存在之前的版本」为回滚目标，经写服务层执行反向写（删除禁止）→
/// 决策恢复 Permit（回滚生效）→ 禁止实体产生 insert+delete 两条有序审计行
/// （回滚留痕）→ 版本信号再次 bump。
#[tokio::test]
async fn req57_rollback_to_specified_version_takes_effect_and_leaves_audit_trail() {
    let pool = connect().await;
    let ast = common::test_auth_state();
    let f = seed(&pool, "rollback").await;

    // 基线：Permit
    assert!(
        decide(&pool, &ast, f.user_id, &f.resource, "read").await,
        "基线决策应为 Permit"
    );
    let version_baseline = current_version(&pool).await;

    // 策略修改：新建 read 禁止（deny-overrides）→ 决策立即 Deny
    let proh_id =
        policy_write::create_prohibition(&pool, &f.actor, f.ua_id, f.oa_id, &["read".to_string()])
            .await
            .expect("create_prohibition");
    assert!(
        !decide(&pool, &ast, f.user_id, &f.resource, "read").await,
        "新增禁止后决策应立即 Deny"
    );
    let version_after_change = current_version(&pool).await;
    assert!(version_after_change > version_baseline);

    // 指定回滚版本 = 禁止存在之前的状态；insert 审计行即为该版本的边界记录
    let insert_rows = audit_rows(&pool, "prohibition", proh_id).await;
    let insert_row = insert_rows
        .iter()
        .find(|(_, action, _, _)| action.as_str() == "insert")
        .unwrap_or_else(|| panic!("新建禁止必须落 insert 审计行: {insert_rows:?}"));
    let insert_audit_id = insert_row.0;
    assert!(
        insert_row.3.is_some(),
        "insert 审计行携带 new_values（该版本的完整定义）"
    );

    // 回滚：删除禁止（恢复到指定版本）
    let rolled_back = policy_write::delete_prohibition(&pool, &f.actor, proh_id)
        .await
        .expect("delete_prohibition");
    assert!(rolled_back, "回滚（删禁止）应报告成功");

    // 回滚生效：决策恢复 Permit
    assert!(
        decide(&pool, &ast, f.user_id, &f.resource, "read").await,
        "回滚到指定版本后决策应恢复 Permit"
    );

    // 回滚留审计痕：insert 之后新增 delete 审计行（id 严格更大 = 时间在后）
    let history = audit_rows(&pool, "prohibition", proh_id).await;
    let delete_row = history
        .iter()
        .find(|(_, action, _, _)| action.as_str() == "delete")
        .unwrap_or_else(|| panic!("回滚必须留 delete 审计行: {history:?}"));
    assert!(
        delete_row.0 > insert_audit_id,
        "回滚审计行必须晚于被回滚版本的 insert 审计行（{} > {}）",
        delete_row.0,
        insert_audit_id
    );
    assert!(delete_row.2.is_some(), "delete 审计行携带 old_values 镜像");

    // 版本信号再次 bump（回滚本身也是一次策略变更）
    let version_after_rollback = current_version(&pool).await;
    assert!(
        version_after_rollback > version_after_change,
        "回滚写必须 bump ngac_policy_version"
    );

    // ProhibitionPatch 导入面编译锁定（更新路径同源自判据 2，此处不重复行为断言）
    let _ = ProhibitionPatch::default();

    cleanup(&pool, &f).await;
}
