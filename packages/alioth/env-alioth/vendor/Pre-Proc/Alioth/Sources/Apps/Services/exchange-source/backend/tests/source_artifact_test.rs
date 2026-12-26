//! SourceArtifact 契约测试（真实 DB + 平台 file-manager + 真实 NGAC 文件 ACL）。
//!
//! 覆盖：登记回执（三授权列全空拒绝）、真实文件读授权（他人 404）、封存幂等冲突、
//! 封存后拒绝通用改写、内容字节回读、DTO 无 `case_id`、ID 字符串、无成员写入。

use actix_web::dev::Service as _;
use actix_web::{http::Method, test as httptest, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

const SEGMENT: i64 = 20_000;

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    8_300_000_000_000_000_000 + micros * 100_000
}

fn storage_root() -> std::path::PathBuf {
    let root = std::env::temp_dir().join("m3b-source-artifacts");
    std::fs::create_dir_all(&root).expect("建临时存储根");
    root
}

async fn purge(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for sql in [
        r#"DELETE FROM ext_cta_source.source_artifact WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE fk_resource >= $1 AND fk_resource < $2"#,
        r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'm3b-sa-%'"#,
        r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 'm3b-sa-%'"#,
        r#"DELETE FROM isahl_auth.ngac_prohibition WHERE o_name LIKE 'm3b-sa-%'"#,
    ] {
        let mut step = ::common::testing::CleanupStep::new(sql);
        if sql.contains("$1") {
            step = step.id(base).id(hi);
        }
        ::common::testing::cleanup_steps(pool, &[step])
            .await
            .expect("清理原件夹具");
    }
}

async fn setup_user(pool: &PgPool, base: i64, user_id: i64) -> String {
    let ua = format!("m3b-sa-user-{base}-{user_id}");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_attribute
               (id, o_name, fk_policy_class, created_at, updated_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1,
                  (SELECT fk_policy_class FROM isahl_auth.ngac_user_attribute
                    WHERE o_name = 'admin' AND deleted_at IS NULL LIMIT 1),
                  NOW(), NOW(), 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_user_attribute
                 WHERE o_name = $1 AND deleted_at IS NULL)"#,
    )
    .bind(&ua)
    .execute(pool)
    .await
    .expect("建 ACL UA");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, ua.id, NOW(), 1
             FROM isahl_auth.ngac_user_attribute ua
            WHERE ua.o_name = $3 AND ua.deleted_at IS NULL
              AND NOT EXISTS (
                    SELECT 1 FROM isahl_auth.ngac_user_rr_attribute r
                     WHERE r.fk_user = $2 AND r.fk_user_attribute = ua.id
                       AND r.deleted_at IS NULL)"#,
    )
    .bind(format!("{ua}-assign"))
    .bind(user_id)
    .bind(&ua)
    .execute(pool)
    .await
    .expect("挂接 ACL 用户");
    common::ngac_grants::grant_rights(pool, "files", 0, &ua, &["read"])
        .await
        .expect("集合读授权");
    ua
}

/// 集合 OA（Gateway 启动同源）+ cta-investigator 角色集合 create/read + 用户挂角色。
async fn setup_investigator_role(pool: &PgPool, user_id: i64) {
    common::ngac_grants::ensure_org_resource_coverage(pool, &["source_artifacts".to_string()])
        .await
        .expect("注册 source_artifacts 集合 OA");
    common::ngac_grants::grant_rights(
        pool,
        "source_artifacts",
        0,
        "cta-investigator",
        &["create", "read"],
    )
    .await
    .expect("角色集合授权");
    let ua_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name = 'cta-investigator' AND deleted_at IS NULL",
    )
    .fetch_one(pool)
    .await
    .expect("seed MUST 提供 cta-investigator UA");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, $3, NOW(), 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_user_rr_attribute
                 WHERE fk_user = $2 AND fk_user_attribute = $3 AND deleted_at IS NULL)"#,
    )
    .bind(format!("m3b-sa-role-{user_id}"))
    .bind(user_id)
    .bind(ua_id)
    .execute(pool)
    .await
    .expect("挂接经侦员角色");
}

/// 给文件挂行 OA 并授予 read。
async fn grant_file(pool: &PgPool, ua: &str, file_id: i64) {
    common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("files-{file_id}"),
            resource_type: "files",
            resource_id: file_id,
            resource_identifier: Some("files"),
            created_by: Some(1),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("注册文件 OA");
    common::ngac_grants::grant_rights(pool, "files", file_id, ua, &["read"])
        .await
        .expect("授予文件读");
}

async fn call(
    pool: &PgPool,
    user: i64,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let ctx = RequestContext::with_username(user, "m3b-sa@test.local", "m3b-sa");
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_source::register_service_routes),
    )
    .await;
    let mut req = httptest::TestRequest::default().method(method).uri(uri);
    if let Some(b) = body {
        req = req.set_json(b);
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let bytes = httptest::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn call_bytes(pool: &PgPool, user: i64, uri: &str) -> (u16, Vec<u8>) {
    let ctx = RequestContext::with_username(user, "m3b-sa@test.local", "m3b-sa");
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_source::register_service_routes),
    )
    .await;
    let resp =
        httptest::call_service(&app, httptest::TestRequest::get().uri(uri).to_request()).await;
    let status = resp.status().as_u16();
    (status, httptest::read_body(resp).await.to_vec())
}

#[tokio::test]
async fn source_artifact_register_seal_and_content_across_users() {
    std::env::set_var("DEPLOY_PATH", storage_root());
    let pool = connect_test_db().await;
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
        .await
        .expect("ext_cta_source 夹具表");
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;

    // 必须避开 SYSTEM_USER_ID(=1)：封存后 created_by 会是它。
    let (user_a, user_b): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id LIMIT 1),
                (SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id DESC LIMIT 1)",
    )
    .fetch_one(&pool)
    .await
    .expect("两个非系统真实用户");
    assert_ne!(user_a, user_b);
    let ua_a = setup_user(&pool, base, user_a).await;
    setup_investigator_role(&pool, user_a).await;
    let ua_b = setup_user(&pool, base, user_b).await;

    // 平台文件链上传（真实 FileService；不自建存储）。
    let bytes = b"m3b source artifact payload".to_vec();
    let file_id = alioth_service_exchange_source::services::source_artifact::upload_file(
        &pool,
        "artifact.txt",
        "text/plain",
        bytes.clone(),
        &[user_a],
        user_a,
    )
    .await
    .expect("平台上传");
    grant_file(&pool, &ua_a, file_id).await;
    // B 的否定面：显式 prohibition（deny-overrides）确保其真实不可读（不依赖 UA 继承的偶然性）。
    let oa_id: i64 = sqlx::query_scalar(
        r#"SELECT id FROM isahl_auth.ngac_object_attribute
            WHERE resource_type = 'files' AND fk_resource = $1 AND deleted_at IS NULL"#,
    )
    .bind(file_id)
    .fetch_one(&pool)
    .await
    .expect("回查文件 OA");
    let ua_b_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name = $1 AND deleted_at IS NULL",
    )
    .bind(&ua_b)
    .fetch_one(&pool)
    .await
    .expect("回查 B 的 UA");
    let rights: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_access_right WHERE o_name = ANY(ARRAY['read','update'])",
    )
    .fetch_all(&pool)
    .await
    .expect("解析权利 id");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_prohibition
               (id, o_name, fk_user_attribute, fk_object_attribute, ak_access_rights, is_active,
                created_at, updated_at, created_by_id)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, TRUE, NOW(), NOW(), 1)"#,
    )
    .bind(format!("m3b-sa-proh-{base}"))
    .bind(ua_b_id)
    .bind(oa_id)
    .bind(&rights)
    .execute(&pool)
    .await
    .expect("插入 B 的文件 prohibition");

    // 三授权列全空 ⇒ 拒绝登记。
    let empty_file = alioth_service_exchange_source::services::source_artifact::upload_file(
        &pool,
        "empty.txt",
        "text/plain",
        b"no-acl".to_vec(),
        &[],
        user_a,
    )
    .await
    .expect("平台上传（无授权列）");
    let (s, body) = call(
        &pool,
        user_a,
        Method::POST,
        "/service/exchange-source/source-artifacts",
        Some(json!({
            "file_id": empty_file.to_string(),
            "source_endpoint_id": (base + 7).to_string(),
            "acquired_at": "2026-01-05T09:00:00Z",
            "classification": "internal"
        })),
    )
    .await;
    assert_eq!(s, 400, "三授权列全空 MUST 拒绝: {body}");

    // 正常登记。
    let (s, artifact) = call(
        &pool,
        user_a,
        Method::POST,
        "/service/exchange-source/source-artifacts",
        Some(json!({
            "file_id": file_id.to_string(),
            "source_endpoint_id": (base + 8).to_string(),
            "acquired_at": "2026-01-05T09:00:00Z",
            "classification": "internal"
        })),
    )
    .await;
    assert_eq!(s, 200, "登记失败: {artifact}");
    assert!(artifact["id"].is_string(), "id MUST string: {artifact}");
    assert_eq!(artifact["file_id"], file_id.to_string());
    assert_eq!(artifact["sealed"], false);
    assert!(artifact.get("case_id").is_none(), "DTO MUST NOT 含 case_id");
    let artifact_id = artifact["id"].as_str().unwrap().to_string();

    // 生产资源面：回执行 OA MUST 存在（PEP 判定对象；授权由判定时刻派生，见下）。
    let receipt_oa: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl_auth.ngac_object_attribute
            WHERE resource_type = 'source_artifacts' AND fk_resource = $1 AND deleted_at IS NULL"#,
    )
    .bind(artifact_id.parse::<i64>().unwrap())
    .fetch_one(&pool)
    .await
    .expect("回查回执 OA");
    assert_eq!(receipt_oa, 1, "create MUST 注册 source_artifacts 行 OA");
    // 创建者授权 = **判定时刻派生**（`4107a7cf` 对 `derive-creator-grants-from-lifecycle`
    // 的落地）：业务写径 MUST NOT 扇出 `grant_rights`（门禁
    // `check-ngac-creator-grant-single-write` 判据②把「写径物化授权」记为违约）⇒ 该行
    // 资源面**不应**出现 association；写径只保证调用者 per-user 直派 UA 与其绑定在场
    // （判定时刻派生的 user 轴）。旧断言（association ≥ 1）已随该设计变更失效。
    let association: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl_auth.ngac_association a
             JOIN isahl_auth.ngac_object_attribute oa ON oa.id = a.fk_object_attribute
            WHERE oa.resource_type = 'source_artifacts' AND oa.fk_resource = $1
              AND a.deleted_at IS NULL"#,
    )
    .bind(artifact_id.parse::<i64>().unwrap())
    .fetch_one(&pool)
    .await
    .expect("回查回执 association");
    assert_eq!(
        association, 0,
        "业务写径 MUST NOT 物化创建者授权（判定时刻派生；见 4107a7cf / 门禁①）"
    );
    let direct_ua: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl_auth.ngac_user_rr_attribute r
             JOIN isahl_auth.ngac_user_attribute ua ON ua.id = r.fk_user_attribute
            WHERE r.fk_user = $1 AND ua.o_name = $2
              AND r.deleted_at IS NULL AND ua.deleted_at IS NULL"#,
    )
    .bind(user_a)
    .bind(format!("user-{user_a}"))
    .fetch_one(&pool)
    .await
    .expect("回查调用者直派 UA");
    assert!(
        direct_ua >= 1,
        "create MUST 落调用者 per-user 直派 UA 绑定（判定时刻派生所需的 user 轴）"
    );

    // C2：PDP 判定链 —— 角色集合 create/read + 行 create/read 均可见。
    let receipt_id = artifact_id.parse::<i64>().unwrap();
    let role_collection: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl_auth.ngac_association a
             JOIN isahl_auth.ngac_user_attribute ua ON ua.id = a.fk_user_attribute
             JOIN isahl_auth.ngac_object_attribute oa ON oa.id = a.fk_object_attribute
            WHERE ua.o_name = 'cta-investigator' AND oa.resource_type = 'source_artifacts'
              AND oa.fk_resource = 0 AND a.deleted_at IS NULL"#,
    )
    .fetch_one(&pool)
    .await
    .expect("回查角色集合授权");
    assert!(
        role_collection >= 1,
        "cta-investigator MUST 持有集合 create/read"
    );
    // ext 载体（migrate-extraction-store-to-ext-adapter）：平台 lifecycle 属权推导对
    // ext 表结构性不可用 ⇒ 行可达 = 行门谓词（创建者 ∪ 行关联；与服务面 receipt_visible
    // 同口径）。集合授权面（上）+ 行门（下）共同构成 PDP 等价判定链。
    let row_reachable: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(
               SELECT 1 FROM ext_cta_source.source_artifact r
                WHERE r.id = $1 AND r.deleted_at IS NULL
                  AND (r.created_by_id = $2
                       OR EXISTS(
                           SELECT 1 FROM isahl_auth.ngac_association a
                             JOIN isahl_auth.ngac_object_attribute oa
                               ON oa.id = a.fk_object_attribute
                            WHERE oa.resource_type = 'source_artifacts' AND oa.fk_resource = $1
                              AND oa.deleted_at IS NULL AND a.deleted_at IS NULL
                              AND a.fk_user_attribute = ANY(
                                  SELECT ua_id FROM isahl_auth.effective_ua_ids($2)))))"#,
    )
    .bind(receipt_id)
    .bind(user_a)
    .fetch_one(&pool)
    .await
    .expect("行门判定");
    assert!(row_reachable, "回执行门 MUST 对创建者放行");

    // 列表：授权用户可见本回执；未授权用户为空集。
    let (s, list) = call(
        &pool,
        user_a,
        Method::GET,
        "/service/exchange-source/source-artifacts",
        None,
    )
    .await;
    assert_eq!(s, 200, "{list}");
    let ids: Vec<&str> = list
        .as_array()
        .map(|rows| rows.iter().filter_map(|r| r["id"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        ids.contains(&artifact_id.as_str()),
        "列表 MUST 含本回执: {list}"
    );

    // 未授权用户：登记/读取/取字节全部 404。
    let (s, _) = call(
        &pool,
        user_b,
        Method::POST,
        "/service/exchange-source/source-artifacts",
        Some(json!({
            "file_id": file_id.to_string(),
            "source_endpoint_id": (base + 8).to_string(),
            "acquired_at": "2026-01-05T09:00:00Z",
            "classification": "internal"
        })),
    )
    .await;
    assert_eq!(s, 404, "未授权用户 MUST NOT 登记他人文件");
    let (s, _) = call(
        &pool,
        user_b,
        Method::GET,
        &format!("/service/exchange-source/source-artifacts/{artifact_id}"),
        None,
    )
    .await;
    assert_eq!(s, 404);
    let (s, list_b) = call(
        &pool,
        user_b,
        Method::GET,
        "/service/exchange-source/source-artifacts",
        None,
    )
    .await;
    assert_eq!(s, 200);
    let visible_ids: Vec<&str> = list_b
        .as_array()
        .map(|rows| rows.iter().filter_map(|r| r["id"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        !visible_ids.contains(&artifact_id.as_str()),
        "未授权用户列表 MUST NOT 含本回执: {list_b}"
    );
    let (s, _) = call_bytes(
        &pool,
        user_b,
        &format!("/service/exchange-source/source-artifacts/{artifact_id}/content"),
    )
    .await;
    assert_eq!(s, 404);

    // 授权用户读取字节。
    let (s, data) = call_bytes(
        &pool,
        user_a,
        &format!("/service/exchange-source/source-artifacts/{artifact_id}/content"),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(data, bytes, "内容 MUST 与上传字节一致");

    // 封存前：创建者持有文件（通用面可写）。
    let service =
        alioth_service_exchange_source::services::source_artifact::platform_file_service(&pool);
    assert!(
        service
            .get_metadata_owned(file_id, user_a)
            .await
            .expect("owned 查询")
            .is_some(),
        "封存前创建者 MUST 拥有文件"
    );

    // 封存 → 幂等冲突。
    let (s, sealed) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-source/source-artifacts/{artifact_id}/seal"),
        None,
    )
    .await;
    assert_eq!(s, 200, "{sealed}");
    assert_eq!(sealed["sealed"], true);
    assert!(sealed["sealed_at"].is_string());
    let (s, body) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-source/source-artifacts/{artifact_id}/seal"),
        None,
    )
    .await;
    assert_eq!(s, 409, "重复封存 MUST 409: {body}");

    // 封存后：文件归系统保全主体，原创建者不再拥有 ⇒ 通用文件面 PUT/DELETE 不可达。
    assert!(
        service
            .get_metadata_owned(file_id, user_a)
            .await
            .expect("owned 查询")
            .is_none(),
        "封存后原创建者 MUST NOT 拥有文件（通用改写入可被拒）"
    );
    let delete_err = service.delete(file_id, Some(user_a)).await;
    assert!(
        matches!(
            delete_err,
            Err(framework_file_manager::FileError::NotFound(_))
        ),
        "封存后通用删除 MUST NotFound: {delete_err:?}"
    );
    let (owner, access): (i64, Vec<i64>) = sqlx::query_as(
        r#"SELECT created_by_id, COALESCE(ak_access_user, '{}') FROM isahl."zc_id_file-document" WHERE id = $1"#,
    )
    .bind(file_id)
    .fetch_one(&pool)
    .await
    .expect("回查文件行");
    assert_eq!(
        owner,
        common::SYSTEM_USER_ID,
        "封存后 created_by_id MUST 为系统主体"
    );
    assert!(access.is_empty(), "封存后三授权列 MUST 清空");

    // 但 CTA 读径仍可取字节（file OA 读断言仍在；checksum 校验由 download 承担）。
    let (s, again) = call_bytes(
        &pool,
        user_a,
        &format!("/service/exchange-source/source-artifacts/{artifact_id}/content"),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(again, bytes);

    // 封存后通用改写不得改字节：该资源无 PUT/DELETE 端点（405）。
    for method in [Method::PUT, Method::DELETE] {
        let (s, _) = call(
            &pool,
            user_a,
            method,
            &format!("/service/exchange-source/source-artifacts/{artifact_id}"),
            Some(json!({"classification": "tampered"})),
        )
        .await;
        assert_eq!(s, 405, "封存后 MUST 无通用改写路由");
    }

    // 回执时间线追加式：acquired + sealed。
    let steps: Value =
        sqlx::query_scalar(r#"SELECT timeline FROM ext_cta_source.source_artifact WHERE id = $1"#)
            .bind(artifact_id.parse::<i64>().unwrap())
            .fetch_one(&pool)
            .await
            .expect("回查回执 timeline");
    assert_eq!(steps.as_array().map(|a| a.len()), Some(2), "{steps}");

    // 无成员写入（案卷表本 run 段零行）。
    let case_rows: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE id >= $1 AND id < $2"#,
    )
    .bind(base)
    .bind(base + SEGMENT)
    .fetch_one(&pool)
    .await
    .expect("案卷行数");
    assert_eq!(case_rows, 0, "原件登记 MUST NOT 写案件/成员行");

    purge(&pool, base).await;
    pool.close().await;
}
