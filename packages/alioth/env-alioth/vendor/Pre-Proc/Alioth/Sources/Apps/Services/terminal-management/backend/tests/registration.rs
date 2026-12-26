//! Registration transaction against a disposable test DB.
//!
//! Run manually:
//!   TERMINAL_MGMT_TEST_DATABASE_URL=postgres://isahl@localhost:5432/alioth_test \
//!     cargo test -p alioth-service-terminal-management --test registration -- --ignored --nocapture
//!
//! The test writes a unique CHESS terminal and removes it afterwards. It is
//! ignored by default so the unit test suite does not require a database.

use alioth_service_terminal_management::{ops, store};
use sqlx::postgres::PgPoolOptions;
use std::time::{SystemTime, UNIX_EPOCH};

#[tokio::test]
#[ignore = "requires TERMINAL_MGMT_TEST_DATABASE_URL"]
async fn registration_writes_leaf_and_auth_in_one_transaction() {
    let url = std::env::var("TERMINAL_MGMT_TEST_DATABASE_URL")
        .expect("set TERMINAL_MGMT_TEST_DATABASE_URL to a disposable test DB");
    let pool = common::testing::connect_test_db_url_with_options(
        &url,
        PgPoolOptions::new().max_connections(2),
    )
    .await;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let code = format!("TEST-TM-{stamp}");
    let username = format!("test-terminal-{stamp}");

    let request = store::CreateTerminalRequest {
        code: code.clone(),
        username: username.clone(),
        password: Some("test-password".to_string()),
        display_name: Some("测试终端".to_string()),
        fk_user: None,
        screen_type: Some("soldier".to_string()),
        scenario_id: Some("test-scenario".to_string()),
        surface: Some("soldier".to_string()),
        invalid_at: None,
        token: Some("secret-token".to_string()),
        device_id: None,
        profile: Some(serde_json::json!({ "note": "registration-test" })),
    };

    let row = store::register_terminal(&pool, &request, 7)
        .await
        .expect("register terminal");
    assert_eq!(row.code, code);
    assert_eq!(row.screen_type.as_deref(), Some("soldier"));
    assert_eq!(row.created_by_id.as_deref(), Some("7"));
    assert_eq!(row.updated_by_id.as_deref(), Some("7"));
    assert!(row.has_password);
    assert!(row.has_token);

    // 凭据只写不读：wire 上只有 hasPassword/hasToken，绝不出现凭据本体。
    let wire = serde_json::to_value(&row).expect("serialize terminal");
    for forbidden in ["password", "passwordHash", "password_hash", "token"] {
        assert!(
            wire.get(forbidden).is_none(),
            "credential field {forbidden} leaked on wire: {wire}"
        );
    }
    assert_eq!(
        wire.get("hasPassword").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(wire.get("hasToken").and_then(|v| v.as_bool()), Some(true));

    // 基表读取（PostgreSQL 继承）包含叶行，列表与详情都可见。
    let listed = store::list_terminals(
        &pool,
        &store::ListQuery {
            screen_type: Some("soldier".to_string()),
            scenario_id: None,
        },
    )
    .await
    .expect("list terminals");
    let listed_row = listed
        .iter()
        .find(|candidate| candidate.code == code)
        .expect("leaf row visible through base read");
    assert_eq!(listed_row.id, row.id);
    assert!(listed_row.has_password);
    assert!(listed_row.has_token);

    let base: (i64,) = sqlx::query_as(
        "SELECT d.id FROM isahl.zc_id_device d WHERE d.code = $1 AND d.deleted_at IS NULL",
    )
    .bind(&code)
    .fetch_one(&pool)
    .await
    .expect("base row visible through inheritance");
    let leaf: (i64, Option<i64>) = sqlx::query_as(
        r#"SELECT id, password_id FROM isahl."zc_id_devi-chess"
           WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(base.0)
    .fetch_one(&pool)
    .await
    .expect("leaf row");
    let auth: (i64, Option<String>) =
        sqlx::query_as("SELECT id, password_hash FROM isahl_auth.auth_users WHERE username = $1")
            .bind(&username)
            .fetch_one(&pool)
            .await
            .expect("auth user");
    assert_eq!(leaf.1, Some(auth.0), "leaf password_id points at auth user");
    assert!(auth
        .1
        .as_deref()
        .is_some_and(|hash| hash.starts_with("$argon2")));

    let updated_code = format!("{code}-U");
    let update = store::UpdateTerminalRequest {
        code: Some(updated_code.clone()),
        display_name: Some("更新终端".to_string()),
        fk_user: None,
        screen_type: Some("cockpit".to_string()),
        scenario_id: Some("test-scenario-2".to_string()),
        surface: Some("cockpit".to_string()),
        invalid_at: Some("2030-01-01T00:00:00Z".to_string()),
        device_id: None,
        notice: Some("updated".to_string()),
        profile: Some(serde_json::json!({ "note": "updated" })),
    };
    let updated = store::update_terminal(&pool, &row.id, &update, 8)
        .await
        .expect("update terminal")
        .expect("terminal exists");
    assert_eq!(updated.code, updated_code);
    assert_eq!(updated.display_name.as_deref(), Some("更新终端"));
    assert_eq!(updated.screen_type.as_deref(), Some("cockpit"));
    assert_eq!(updated.updated_by_id.as_deref(), Some("8"));
    assert_eq!(
        updated.profile.get("note").and_then(|value| value.as_str()),
        Some("updated")
    );

    let base_audit: (Option<i64>, Option<String>) =
        sqlx::query_as("SELECT updated_by_id, code FROM isahl.zc_id_device WHERE id = $1")
            .bind(base.0)
            .fetch_one(&pool)
            .await
            .expect("base audit");
    assert_eq!(base_audit.0, Some(8));
    assert_eq!(base_audit.1.as_deref(), Some(updated_code.as_str()));

    let leaf_audit: (Option<i64>, Option<String>) = sqlx::query_as(
        r#"SELECT updated_by_id, profile->>'screenType'
           FROM isahl."zc_id_devi-chess" WHERE id = $1"#,
    )
    .bind(base.0)
    .fetch_one(&pool)
    .await
    .expect("leaf audit");
    assert_eq!(leaf_audit.0, Some(8));
    assert_eq!(leaf_audit.1.as_deref(), Some("cockpit"));

    let display_name: Option<String> =
        sqlx::query_scalar("SELECT display_name FROM isahl_auth.auth_users WHERE id = $1")
            .bind(auth.0)
            .fetch_one(&pool)
            .await
            .expect("auth display");
    assert_eq!(display_name.as_deref(), Some("更新终端"));

    let deleted = store::soft_delete_terminal(&pool, &row.id, 9)
        .await
        .expect("soft delete")
        .expect("terminal exists");
    assert_eq!(deleted.id, row.id);
    assert_eq!(deleted.deleted_by, "9");
    let base_deleted: (Option<i64>, bool) = sqlx::query_as(
        "SELECT deleted_by_id, deleted_at IS NOT NULL FROM isahl.zc_id_device WHERE id = $1",
    )
    .bind(base.0)
    .fetch_one(&pool)
    .await
    .expect("base delete audit");
    assert_eq!(base_deleted.0, Some(9));
    assert!(base_deleted.1);
    assert!(
        store::get_terminal(&pool, &row.id)
            .await
            .expect("get deleted terminal")
            .is_none(),
        "soft-deleted terminal MUST be hidden"
    );

    // Cleanup (best effort; unique identity makes leftovers identifiable).
    let _ = sqlx::query(r#"DELETE FROM isahl."zc_id_devi-chess" WHERE id = $1"#)
        .bind(base.0)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM isahl_auth.auth_users WHERE id = $1")
        .bind(auth.0)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM isahl.zc_id_device WHERE id = $1")
        .bind(base.0)
        .execute(&pool)
        .await;
}

#[tokio::test]
#[ignore = "requires TERMINAL_MGMT_TEST_DATABASE_URL"]
async fn registration_failure_rolls_back_auth_and_leaf() {
    let url = std::env::var("TERMINAL_MGMT_TEST_DATABASE_URL")
        .expect("set TERMINAL_MGMT_TEST_DATABASE_URL to a disposable test DB");
    let pool = common::testing::connect_test_db_url_with_options(
        &url,
        PgPoolOptions::new().max_connections(2),
    )
    .await;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let code = format!("TEST-TM-ROLLBACK-{stamp}");
    let username = format!("test-terminal-rollback-{stamp}");
    // NUL byte is rejected by PostgreSQL text encoding at the leaf insert, after
    // the fresh auth row was inserted in the same transaction.
    let request = store::CreateTerminalRequest {
        code: code.clone(),
        username: username.clone(),
        password: Some("test-password".to_string()),
        display_name: Some("回滚终端".to_string()),
        fk_user: None,
        screen_type: Some("soldier".to_string()),
        scenario_id: Some("test-scenario".to_string()),
        surface: Some("soldier".to_string()),
        invalid_at: None,
        token: Some("rollback\0token".to_string()),
        device_id: None,
        profile: Some(serde_json::json!({ "note": "rollback-test" })),
    };

    let result = store::register_terminal(&pool, &request, 11).await;
    assert!(result.is_err(), "NUL token MUST fail the leaf insert");

    let leaf: Option<i64> =
        sqlx::query_scalar(r#"SELECT id FROM isahl."zc_id_devi-chess" WHERE code = $1"#)
            .bind(&code)
            .fetch_optional(&pool)
            .await
            .expect("query leaf");
    assert!(
        leaf.is_none(),
        "failed registration MUST NOT leave a leaf row"
    );

    let auth: Option<i64> =
        sqlx::query_scalar("SELECT id FROM isahl_auth.auth_users WHERE username = $1")
            .bind(&username)
            .fetch_optional(&pool)
            .await
            .expect("query auth");
    assert!(
        auth.is_none(),
        "failed registration MUST roll back the auth row"
    );

    let base: Option<i64> = sqlx::query_scalar("SELECT id FROM isahl.zc_id_device WHERE code = $1")
        .bind(&code)
        .fetch_optional(&pool)
        .await
        .expect("query base");
    assert!(
        base.is_none(),
        "failed registration MUST NOT leave a base row"
    );
}

/// 终端编码唯一性用例的注册请求（两台终端除编码 / 账号外同形）。
fn uniqueness_request(code: &str, username: &str) -> store::CreateTerminalRequest {
    store::CreateTerminalRequest {
        code: code.to_string(),
        username: username.to_string(),
        password: Some("test-password".to_string()),
        display_name: Some("唯一性测试终端".to_string()),
        fk_user: None,
        screen_type: Some("soldier".to_string()),
        scenario_id: Some("test-scenario".to_string()),
        surface: Some("soldier".to_string()),
        invalid_at: None,
        token: Some("secret-token".to_string()),
        device_id: None,
        profile: Some(serde_json::json!({ "note": "code-uniqueness-test" })),
    }
}

/// 只带编码的更新请求。
fn code_only_update(code: &str) -> store::UpdateTerminalRequest {
    store::UpdateTerminalRequest {
        code: Some(code.to_string()),
        display_name: None,
        fk_user: None,
        screen_type: None,
        scenario_id: None,
        surface: None,
        invalid_at: None,
        device_id: None,
        notice: None,
        profile: None,
    }
}

/// 清理唯一性用例注册的终端（叶行、基表行、auth 账号）；用例失败也尽量不留残留。
async fn purge_terminal(pool: &sqlx::PgPool, id: i64, username: &str) {
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_devi-chess" WHERE id = $1"#,
        id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl.zc_id_device WHERE id = $1"#,
        id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl_auth.auth_users WHERE username = $1"#,
        username
    );
}

#[tokio::test]
#[ignore = "requires TERMINAL_MGMT_TEST_DATABASE_URL"]
async fn duplicate_code_registration_is_rejected_without_side_effects() {
    let url = std::env::var("TERMINAL_MGMT_TEST_DATABASE_URL")
        .expect("set TERMINAL_MGMT_TEST_DATABASE_URL to a disposable test DB");
    let pool = common::testing::connect_test_db_url_with_options(
        &url,
        PgPoolOptions::new().max_connections(2),
    )
    .await;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let code = format!("TEST-TM-DUP-{stamp}");
    let first_user = format!("test-terminal-dup-a-{stamp}");
    let second_user = format!("test-terminal-dup-b-{stamp}");

    let first = store::register_terminal(&pool, &uniqueness_request(&code, &first_user), 7)
        .await
        .expect("register first terminal");

    let err = store::register_terminal(&pool, &uniqueness_request(&code, &second_user), 7)
        .await
        .expect_err("duplicate code MUST be rejected");
    assert!(err.starts_with("终端编码已占用"), "unexpected error: {err}");

    // 无副作用：没有第二个终端行，也没有为被拒请求创建账号。
    let same_code: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl.zc_id_device WHERE code = $1 AND deleted_at IS NULL",
    )
    .bind(&code)
    .fetch_one(&pool)
    .await
    .expect("count terminals");
    assert_eq!(
        same_code, 1,
        "rejected registration MUST NOT leave a terminal row"
    );
    let second_auth: Option<i64> =
        sqlx::query_scalar("SELECT id FROM isahl_auth.auth_users WHERE username = $1")
            .bind(&second_user)
            .fetch_optional(&pool)
            .await
            .expect("query auth");
    assert!(
        second_auth.is_none(),
        "rejected registration MUST NOT create an account"
    );

    purge_terminal(
        &pool,
        first.id.parse::<i64>().expect("numeric id"),
        &first_user,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires TERMINAL_MGMT_TEST_DATABASE_URL"]
async fn update_rejects_code_taken_by_another_terminal_but_allows_own_code() {
    let url = std::env::var("TERMINAL_MGMT_TEST_DATABASE_URL")
        .expect("set TERMINAL_MGMT_TEST_DATABASE_URL to a disposable test DB");
    let pool = common::testing::connect_test_db_url_with_options(
        &url,
        PgPoolOptions::new().max_connections(2),
    )
    .await;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let code_a = format!("TEST-TM-OWN-A-{stamp}");
    let code_b = format!("TEST-TM-OWN-B-{stamp}");
    let user_a = format!("test-terminal-own-a-{stamp}");
    let user_b = format!("test-terminal-own-b-{stamp}");

    let a = store::register_terminal(&pool, &uniqueness_request(&code_a, &user_a), 7)
        .await
        .expect("register terminal a");
    let b = store::register_terminal(&pool, &uniqueness_request(&code_b, &user_b), 7)
        .await
        .expect("register terminal b");
    let a_id = a.id.parse::<i64>().expect("numeric id");
    let b_id = b.id.parse::<i64>().expect("numeric id");

    // 改成他人编码 ⇒ 拒绝，行不变。
    let err = store::update_terminal(&pool, &b.id, &code_only_update(&code_a), 8)
        .await
        .expect_err("update to another terminal's code MUST be rejected");
    assert!(err.starts_with("终端编码已占用"), "unexpected error: {err}");
    let b_after: Option<String> = sqlx::query_scalar(
        "SELECT code FROM isahl.zc_id_device WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(b_id)
    .fetch_optional(&pool)
    .await
    .expect("read terminal b");
    assert_eq!(
        b_after.as_deref(),
        Some(code_b.as_str()),
        "rejected update MUST NOT change the row"
    );

    // 保留自身编码的更新放行。
    let kept = store::update_terminal(&pool, &b.id, &code_only_update(&code_b), 8)
        .await
        .expect("update with own code")
        .expect("terminal exists");
    assert_eq!(kept.code, code_b);

    purge_terminal(&pool, a_id, &user_a).await;
    purge_terminal(&pool, b_id, &user_b).await;
}

#[tokio::test]
async fn topology_and_health_degrade_without_admin_token() {
    std::env::set_var("RARENA_HEALTH_URL", "http://127.0.0.1:1");
    std::env::remove_var("RARENA_HEALTH_TOKEN");
    // 隔离运行期 token 文件（DEPLOY_PATH 下的 .runtime/rchess-health.token）：本用例只测「无 token」。
    std::env::set_var(
        "RARENA_HEALTH_TOKEN_FILE",
        std::env::temp_dir().join("rchess-health-token-absent"),
    );

    let health = serde_json::to_value(ops::health().await).expect("health json");
    assert_eq!(
        health
            .get("rchess")
            .and_then(|value| value.get("adminTokenConfigured"))
            .and_then(|value| value.as_bool()),
        Some(false)
    );
    assert_eq!(
        health
            .get("rchess")
            .and_then(|value| value.get("health"))
            .and_then(|value| value.get("ok"))
            .and_then(|value| value.as_bool()),
        Some(false)
    );

    let topology = serde_json::to_value(ops::topology().await).expect("topology json");
    let rchess = topology.get("rchess").expect("rchess");
    assert_eq!(
        rchess
            .get("adminAvailable")
            .and_then(|value| value.as_bool()),
        Some(false)
    );
    assert_eq!(
        rchess
            .get("raft")
            .and_then(|value| value.get("available"))
            .and_then(|value| value.as_bool()),
        Some(false)
    );
    assert_eq!(
        rchess
            .get("metrics")
            .and_then(|value| value.get("available"))
            .and_then(|value| value.as_bool()),
        Some(false)
    );

    // 文件兜底 = dev 单源（.runtime/rchess-health.token）：无 env 时仍应启用管理端点。
    let token_file = std::env::temp_dir().join(format!(
        "rchess-health-token-fallback-{}.txt",
        std::process::id()
    ));
    std::fs::write(&token_file, "file-token\n").expect("write token file");
    std::env::set_var("RARENA_HEALTH_TOKEN_FILE", &token_file);

    let health = serde_json::to_value(ops::health().await).expect("health json");
    assert_eq!(
        health
            .get("rchess")
            .and_then(|value| value.get("adminTokenConfigured"))
            .and_then(|value| value.as_bool()),
        Some(true)
    );
    let topology = serde_json::to_value(ops::topology().await).expect("topology json");
    assert_eq!(
        topology
            .get("rchess")
            .and_then(|value| value.get("adminAvailable"))
            .and_then(|value| value.as_bool()),
        Some(true)
    );

    let _ = std::fs::remove_file(&token_file);
}
