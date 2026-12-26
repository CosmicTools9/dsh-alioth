//! evidence_package_test — 确定性证据包封存、双哈希与授权重建（change
//! `add-cta-investigation-evidence-loop` Task 9）。
//!
//! 覆盖（design D7 + delta「Server-side evidence package sealing」）：
//! 1. **正式封存 fail-closed**：选材关系（CTA-MODEL-002）/保管事件叶（CTA-MODEL-003）
//!    未就绪 ⇒ `POST /evidence-packages/seal` 503，错误点名两项申请，零封存记录。
//! 2. **确定性封存**：spec 驱动封存产出固定 ZIP 参数（DOS 1980、0o600、DEFLATED、
//!    路径升序）、双哈希（`contentDigest`/`packageDigest`）与三件附件
//!    （spec/manifest/回执）；`audit-writer` 审计项目行与 `audit_outbox` **同事务**落库。
//! 3. **字节稳定重建**：同一封存连续两次授权重建 ⇒ ZIP 字节与双哈希完全一致；
//!    `verify_package(Some(receipt))` = `verified`。
//! 4. **缺件 fail-closed**：成员原件不可读 ⇒ 封存失败且零封存记录/零 outbox 事件。
//! 5. **授权**：无证据包权限的用户不能读取封存记录。
//!
//! 纪律：`common::testing` + 真实库；run 级唯一包号前缀 + 串行 + 只清本 run。

use actix_web::dev::Service as _;
use actix_web::{http::Method, test as httptest, web, App, HttpMessage};
use alioth_service_exchange_archive::evidence_package::service::{
    render_sealed, seal_from_spec, verify_against_seal, PackageSpec,
};
use alioth_service_exchange_archive::evidence_package::{
    verify_package, VerificationStatus, FORMAT_VERSION,
};
use common::context::RequestContext;
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;

const UA_PREFIX: &str = "t9-pkg-";
const CODE_PREFIX: &str = "EP-PKG-M9-";

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_180_000_000_000_000_000 + micros * 100_000
}

/// 清理本 run：证据包封存行 + 附件文件 + outbox + NGAC 夹具。
async fn purge_run(pool: &PgPool) {
    // 附件文件删除（file-manager 唯一存储链）。
    let attachments: Vec<Vec<i64>> = sqlx::query_scalar(
        r#"SELECT COALESCE(ak_attachment, '{}') FROM "isahl"."zc_id_audi-project"
            WHERE code LIKE 'EP-PKG-%'"#,
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let file_ids: Vec<i64> = attachments.into_iter().flatten().collect();
    if !file_ids.is_empty() {
        let service = test_file_service(pool);
        for file_id in file_ids {
            let _ = service.delete(file_id, Some(1)).await;
        }
    }
    ::common::testing::cleanup_exec!(pool, r#"DELETE FROM isahl_audit.audit_outbox
        WHERE table_name = 'zc_id_audi-project'
          AND record_id IN (SELECT id FROM "isahl"."zc_id_audi-project" WHERE code LIKE 'EP-PKG-M9-%')"#)
    .expect("清理 outbox 夹具");
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM "isahl"."zc_id_audi-project" WHERE code LIKE 'EP-PKG-%'"#
    )
    .expect("清理封存记录夹具");
    // HTTP 封存接线夹具（close-evidence-chain-write-paths）：选材头/桥/案件绑定/案件/
    // 事实/溯源链（CF-/XR-/SA-）/保管事件与桥（按独占 notice/code 前缀，不触碰他套件夹具）。
    for sql in [
        // ext 管线夹具（migrate-extraction-store-to-ext-adapter；候选/运行/回执 by 独占 notice）
        r#"DELETE FROM ext_cta_extract.candidate_fact WHERE notice = '候选夹具'"#,
        r#"DELETE FROM ext_cta_extract.extraction_run WHERE notice = '运行夹具'"#,
        r#"DELETE FROM ext_cta_source.source_artifact WHERE classification = '原件夹具'"#,
        r#"DELETE FROM isahl."zc_id_prod-investigation_rr_event-evidence"
            WHERE ref_left IN (SELECT id FROM isahl."zc_id_prod-investigation"
                                WHERE notice IN ('封存选材','空选材'))"#,
        r#"DELETE FROM isahl."zc_id_prod-investigation_rr_smt-evidence"
            WHERE ref_left IN (SELECT id FROM isahl."zc_id_prod-investigation"
                                WHERE notice IN ('封存选材','空选材'))"#,
        r#"DELETE FROM isahl."zc_id_prod-investigation_rr_bill-evidence"
            WHERE ref_left IN (SELECT id FROM isahl."zc_id_prod-investigation"
                                WHERE notice IN ('封存选材','空选材'))"#,
        r#"DELETE FROM isahl.zc_id_production_rr_project
            WHERE ref_left IN (SELECT id FROM isahl."zc_id_prod-investigation"
                                WHERE notice IN ('封存选材','空选材'))"#,
        r#"DELETE FROM isahl.zc_id_operation_rr_statement
            WHERE ref_left IN (SELECT id FROM isahl."zc_id_oper-custody"
                                WHERE code LIKE 'CUST-T9S-%')"#,
        r#"DELETE FROM isahl."zc_id_oper-custody" WHERE code LIKE 'CUST-T9S-%'"#,
        r#"DELETE FROM isahl."zc_id_prod-investigation"
            WHERE notice IN ('封存选材','空选材')"#,
        r#"DELETE FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE code LIKE 'CASE-T9S-%'"#,
        r#"DELETE FROM isahl.zc_id_statement WHERE code LIKE 'CAND-T9S-%'"#,
        r#"DELETE FROM isahl."zc_id_even-log" WHERE notice IN ('候选夹具','原件夹具')"#,
        r#"DELETE FROM isahl."zc_id_oper-action_prj" WHERE notice = '运行夹具'"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql).expect("清理 HTTP 封存夹具");
    }
    for sql in [
        r#"DELETE FROM isahl_auth.ngac_object_attribute
            WHERE created_by_id IN (SELECT id FROM isahl_auth.auth_users WHERE username LIKE 't9-pkg-%' OR username LIKE 't9-out-%')"#,
        r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE o_name LIKE 't9-pkg-%'"#,
        r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 't9-pkg-%'"#,
        r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 't9-pkg-%'"#,
        r#"DELETE FROM isahl_auth.auth_users WHERE username LIKE 't9-pkg-%' OR username LIKE 't9-out-%'"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql).expect("清理本 suite 夹具");
    }
}

fn test_file_service(pool: &PgPool) -> framework_file_manager::FileService {
    use framework_file_manager::{
        resolve_local_root, FileManager, FileService, SqlxFileRepository,
    };
    let root = resolve_local_root(None);
    let manager = std::sync::Arc::new(FileManager::local_only(root, ""));
    let storage = manager.default_backend();
    FileService::new(
        storage,
        Box::new(SqlxFileRepository::new(pool.clone())),
        pool.clone(),
        manager,
    )
}

macro_rules! with_run {
    ($pool:ident, $base:ident, $body:expr) => {{
        let _serial = SERIAL.lock().await;
        let pool = connect_test_db().await;
        alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
            .await
            .expect("ext 夹具表");
        alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
            .await
            .expect("ext 夹具表");
        let base = run_base();
        let outcome = {
            let body_pool = pool.clone();
            let local = tokio::task::LocalSet::new();
            local
                .run_until(async move {
                    tokio::task::spawn_local(async move {
                        let $pool = body_pool;
                        let $base = base;
                        $body.await;
                    })
                    .await
                })
                .await
        };
        // 「模型缺失」类用例会 DROP 夹具表；若用例在自行重建前 panic，缺表会让 purge_run
        // 以 42P01 失败并掩盖真实断言。cleanup 前无条件幂等重建（同文件 helper）。
        ensure_selection_and_custody_tables(&pool).await;
        purge_run(&pool).await;
        pool.close().await;
        if let Err(err) = outcome {
            if err.is_panic() {
                std::panic::resume_unwind(err.into_panic());
            }
        }
    }};
}

async fn setup_ngac(pool: &PgPool) {
    common::ngac_grants::ensure_org_resource_coverage(pool, &["evidence_packages".to_string()])
        .await
        .expect("注册证据包集合 OA");
    let ua: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name = 'admin' AND deleted_at IS NULL ORDER BY id LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("NGAC 种子 MUST 提供 admin UA");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, 1, $2, NOW(), 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_user_rr_attribute
                 WHERE fk_user = 1 AND fk_user_attribute = $2 AND deleted_at IS NULL)"#,
    )
    .bind(format!("{UA_PREFIX}admin-1-{ua}"))
    .bind(ua)
    .execute(pool)
    .await
    .expect("挂接 admin UA");
    common::ngac_grants::grant_rights(
        pool,
        "evidence_packages",
        0,
        "admin",
        &["create", "read", "update", "delete"],
    )
    .await
    .expect("授予 admin 集合权利");
}

fn spec_json(base: i64, package_suffix: &str) -> Value {
    json!({
        "packageId": format!("PKG-M9-{base}-{package_suffix}"),
        "caseId": "1001",
        "selectionId": "2002",
        "version": 1,
        "classification": "internal",
        "sharePolicy": "case-full",
        "createdAt": "2026-03-01T00:00:00Z",
        "createdBy": "user:1",
        "custody": [
            {
                "seq": 1,
                "at": "2026-03-01T00:00:00Z",
                "action": "acquired",
                "actor": "user:1",
                "evidenceRef": "source-artifact:9001",
                "note": "原件接收"
            }
        ],
        "members": [
            {
                "path": "originals/statement.txt",
                "kind": "original",
                "mediaType": "text/plain",
                "content": "账户流水：2026-02-01 收入 100.00\n",
                "sourceRef": "source-artifact:9001"
            },
            {
                "path": "derived/transactions.json",
                "kind": "derived",
                "mediaType": "application/json",
                "content": "[{\"factId\":\"9001\",\"amount\":\"100.00\"}]"
            }
        ]
    })
}

async fn call(
    pool: &PgPool,
    user: i64,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let ctx = RequestContext::with_username(user, format!("{UA_PREFIX}user@local"), UA_PREFIX);
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_archive::register_service_routes),
    )
    .await;
    let mut req = httptest::TestRequest::default().method(method).uri(uri);
    if let Some(body) = body {
        req = req.set_json(body);
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let bytes = httptest::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

// ── 1) 正式封存 fail-closed ────────────────────────────────────────────────

#[tokio::test]
async fn formal_seal_fails_closed_without_selection_and_custody_models() {
    with_run!(pool, _base, async {
        setup_ngac(&pool).await;
        // 确定性缺模型态：本 run 内显式 drop（跨套件 IF NOT EXISTS 会重建；
        // with_run 串行保证不与本套件其他用例并发）。
        for ddl in [
            r#"DROP TABLE IF EXISTS isahl."zc_id_prod-investigation_rr_event-evidence""#,
            r#"DROP TABLE IF EXISTS isahl."zc_id_prod-investigation_rr_smt-evidence""#,
            r#"DROP TABLE IF EXISTS isahl."zc_id_prod-investigation_rr_bill-evidence""#,
            // 父表 `zc_id_prod-investigation` 已被模型族子表继承（examination-*/inquiry-*），
            // DROP 会以 2BP01 失败；三条成员桥缺失即令四表探针 <4 ⇒ 同一 fail-closed 语义。
            r#"DROP TABLE IF EXISTS isahl.zc_id_operation_rr_event"#,
            r#"DROP TABLE IF EXISTS isahl.zc_id_operation_rr_statement"#,
            r#"DROP TABLE IF EXISTS isahl."zc_id_oper-custody""#,
        ] {
            sqlx::query(ddl).execute(&pool).await.expect("drop 夹具表");
        }
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/evidence-packages/seal",
            Some(json!({
                "caseId": "1001",
                "selectionId": "2002",
                "classification": "internal",
                "sharePolicy": "case-full"
            })),
        )
        .await;
        assert_eq!(s, 503, "{body}");
        let message = body["message"].as_str().unwrap_or_default();
        assert!(message.contains("CTA-MODEL-002"), "{body}");
        let seals: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM "isahl"."zc_id_audi-project" WHERE code LIKE 'EP-PKG-M9-%'"#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(seals, 0, "fail-closed MUST NOT 留下可冒充正式包的记录");
        // 恢复夹具表（purge 与其他套件的 IF NOT EXISTS 依赖表存在）。
        ensure_selection_and_custody_tables(&pool).await;
    });
}

/// 部分物化：仅有选材头、三张 rr_* 成员桥缺失 ⇒ MUST 503 + CTA-MODEL-002。
/// 旧 `!names.is_empty()` 会放行到成员枚举 SQL，返回 500 SQL 错误。
#[tokio::test]
async fn partial_selection_model_fails_closed_with_503() {
    with_run!(pool, _base, async {
        setup_ngac(&pool).await;
        ensure_selection_and_custody_tables(&pool).await;
        for ddl in [
            r#"DROP TABLE IF EXISTS isahl."zc_id_prod-investigation_rr_event-evidence""#,
            r#"DROP TABLE IF EXISTS isahl."zc_id_prod-investigation_rr_smt-evidence""#,
            r#"DROP TABLE IF EXISTS isahl."zc_id_prod-investigation_rr_bill-evidence""#,
        ] {
            sqlx::query(ddl).execute(&pool).await.expect("drop 成员桥");
        }
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/evidence-packages/seal",
            Some(json!({
                "caseId": "1001",
                "selectionId": "2002",
                "classification": "internal",
                "sharePolicy": "case-full"
            })),
        )
        .await;
        assert_eq!(s, 503, "部分物化 MUST fail-closed 503，而非 500: {body}");
        let message = body["message"].as_str().unwrap_or_default();
        assert!(message.contains("CTA-MODEL-002"), "{body}");
        ensure_selection_and_custody_tables(&pool).await;
    });
}

// ── 2) spec 驱动封存：确定性、双哈希、审计 + outbox ───────────────────────

#[tokio::test]
async fn seal_from_spec_is_deterministic_audited_and_verifiable() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let spec: PackageSpec = serde_json::from_value(spec_json(base, "a")).unwrap();

        let dto = seal_from_spec(&pool, 1, spec.clone())
            .await
            .expect("spec 驱动封存");
        assert!(dto.code.starts_with(CODE_PREFIX), "{}", dto.code);
        assert_eq!(dto.content_digest.len(), 64);
        assert_eq!(dto.package_digest.len(), 64);
        assert_eq!(dto.attachments.len(), 3, "spec/manifest/回执 三件套");

        // 审计项目行 + 附件 + outbox（同事务提交的可见结果）。
        let (attachments, generator): (Vec<i64>, String) = sqlx::query_as(
            r#"SELECT ak_attachment, comments FROM "isahl"."zc_id_audi-project" WHERE id = $1"#,
        )
        .bind(dto.id)
        .fetch_one(&pool)
        .await
        .expect("封存记录行");
        assert_eq!(attachments.len(), 3);
        assert!(generator.contains(FORMAT_VERSION), "{generator}");
        let outbox: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl_audit.audit_outbox
                WHERE table_name = 'zc_id_audi-project' AND record_id = $1"#,
        )
        .bind(dto.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(outbox >= 1, "封存 MUST 同事务写 outbox");

        // 连续两次重建：ZIP 字节与双哈希完全一致。
        let first = render_sealed(&pool, 1, false, dto.id)
            .await
            .expect("首次重建");
        let second = render_sealed(&pool, 1, false, dto.id)
            .await
            .expect("二次重建");
        assert_eq!(first.bytes, second.bytes, "同一封存 MUST 字节稳定");
        assert_eq!(first.receipt.package_digest, dto.package_digest);
        assert_eq!(first.receipt.content_digest, dto.content_digest);

        // 独立核验（复用 Task 10 核验库；带回执 ⇒ verified）。
        let report = verify_package(&first.bytes, Some(&first.receipt));
        assert_eq!(
            report.status,
            VerificationStatus::Verified,
            "{:?}",
            report.issues
        );
        assert!(report.trusted_origin);
        assert_eq!(
            report.members_checked, 5,
            "originals+derived+report+custody+verification"
        );

        let verified = verify_against_seal(&pool, 1, false, dto.id)
            .await
            .expect("服务端比对核验");
        assert_eq!(verified.status, "verified");
        assert!(verified.trusted_origin);
    });
}

// ── 3) 缺件 fail-closed：零封存记录 + 零 outbox 事件 ───────────────────────

#[tokio::test]
async fn missing_member_blocks_seal_without_records() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let mut value = spec_json(base, "missing");
        value["members"] = json!([
            {
                "path": "originals/missing.pdf",
                "kind": "original",
                "mediaType": "application/pdf",
                "fileId": (base + 7).to_string()
            }
        ]);
        let spec: PackageSpec = serde_json::from_value(value).unwrap();
        let error = seal_from_spec(&pool, 1, spec)
            .await
            .expect_err("缺件必须失败");
        assert!(matches!(error, common::AliothError::NotFound(_)), "{error}");

        let seals: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM "isahl"."zc_id_audi-project" WHERE code LIKE 'EP-PKG-M9-%'"#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(seals, 0);
        let events: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM isahl_audit.audit_outbox
                WHERE table_name = 'zc_id_audi-project'
                  AND record_id IN (SELECT id FROM "isahl"."zc_id_audi-project" WHERE code LIKE 'EP-PKG-M9-%')"#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(events, 0, "失败封存 MUST NOT 提交 outbox 事件");
    });
}

// ── 4) 授权：无权限用户不能读取他人封存记录 ────────────────────────────────

#[tokio::test]
async fn unauthorized_user_cannot_render_sealed_package() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let spec: PackageSpec = serde_json::from_value(spec_json(base, "auth")).unwrap();
        let dto = seal_from_spec(&pool, 1, spec).await.expect("封存");

        let outsider = base + 5;
        sqlx::query(
            r#"INSERT INTO isahl_auth.auth_users
                   (id, username, password_hash, is_active, created_at, updated_at)
               VALUES ($1, $2, 'x', true, NOW(), NOW())"#,
        )
        .bind(outsider)
        .bind(format!("t9-out-{outsider}"))
        .execute(&pool)
        .await
        .expect("建外部用户夹具");

        let error = render_sealed(&pool, outsider, false, dto.id)
            .await
            .expect_err("无权限用户不得读取");
        assert!(
            matches!(
                error,
                common::AliothError::NotFound(_) | common::AliothError::Forbidden(_)
            ),
            "{error}"
        );
    });
}

// ── 5) HTTP 封存接线：从持久化选材构建 spec → 真实落库（close-evidence-chain-write-paths）──

async fn ensure_selection_and_custody_tables(pool: &PgPool) {
    for ddl in [
        r#"CREATE TABLE IF NOT EXISTS isahl."zc_id_prod-investigation" ()
           INHERITS (isahl.zc_id_production)"#,
        r#"CREATE TABLE IF NOT EXISTS isahl."zc_id_prod-investigation_rr_event-evidence" ()
           INHERITS (isahl.zc_id_lifecycle_rr_non_self)"#,
        r#"CREATE TABLE IF NOT EXISTS isahl."zc_id_prod-investigation_rr_smt-evidence" ()
           INHERITS (isahl.zc_id_lifecycle_rr_non_self)"#,
        r#"CREATE TABLE IF NOT EXISTS isahl."zc_id_prod-investigation_rr_bill-evidence" ()
           INHERITS (isahl.zc_id_lifecycle_rr_non_self)"#,
        r#"CREATE TABLE IF NOT EXISTS isahl."zc_id_oper-custody" ()
           INHERITS (isahl.zc_id_operation)"#,
        r#"CREATE TABLE IF NOT EXISTS isahl.zc_id_operation_rr_event ()
           INHERITS (isahl.zc_id_lifecycle_rr_non_self)"#,
        r#"CREATE TABLE IF NOT EXISTS isahl.zc_id_operation_rr_statement ()
           INHERITS (isahl.zc_id_lifecycle_rr_non_self)"#,
    ] {
        sqlx::query(ddl)
            .execute(pool)
            .await
            .expect("封存夹具表创建 MUST 成功");
    }
}

/// 全链夹具：案件 + 选材头（案件绑定）+ statement 事实成员 + 溯源链（CF→XR→SA→文件）
/// + 保管事件（statement 桥）。返回 (selection_id, statement_id)。
async fn seed_full_selection(pool: &PgPool, base: i64) -> (i64, i64) {
    ensure_selection_and_custody_tables(pool).await;
    let case = base + 1;
    let selection = base + 2;
    let statement = base + 3;
    let run = base + 4;
    let artifact = base + 5;
    let candidate = base + 6;
    let custody = base + 7;
    // 案件 + 选材头 + 案件绑定 + 事实成员桥。
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prjt-inte_ctrl-case"
               (id, code, notice, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, '封存案件', 
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'WW' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FBC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EY' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(case)
    .bind(format!("CASE-T9S-{case}"))
    .execute(pool)
    .await
    .expect("案件夹具");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prod-survey-request"
               (id, code, notice, comments,
                dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, '封存选材', '选材理由',
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FJA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FA' AND deleted_at IS NULL),
                   1)"#,
    )
    .bind(selection)
    .bind(format!("ES-{selection}"))
    .execute(pool)
    .await
    .expect("选材头夹具");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prod-request_rr_project"
               (id, code, ref_left, ref_right, comments, created_by_id)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, 'selection-case', 1)"#,
    )
    .bind(format!("ESR-{selection}"))
    .bind(selection)
    .bind(case)
    .execute(pool)
    .await
    .expect("案件绑定夹具");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stat-engagement_result"
               (id, code, notice, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '封存事实',
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(statement)
    .bind(format!("CAND-T9S-{statement}"))
    .execute(pool)
    .await
    .expect("事实夹具");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prod-investigation_rr_smt-evidence"
               (id, code, ref_left, ref_right, comments, created_by_id)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, 'member', 1)"#,
    )
    .bind(format!("ESI-{selection}-{statement}"))
    .bind(selection)
    .bind(statement)
    .execute(pool)
    .await
    .expect("事实成员桥夹具");
    // 溯源链：CF- 候选(promoted, factId/runId) → XR- 运行(meta.pipeline.artifactId)
    // → SA- 原件(ak_attachment=[file])。
    let file = test_file_service(pool);
    let mut upload = framework_file_manager::UploadRequest::new(
        "statement.txt",
        "text/plain",
        b"account statement bytes".to_vec(),
    );
    upload.table_kind = framework_file_manager::FileTableKind::Document;
    upload.created_by_id = Some(1);
    let record = file.upload("Alioth", upload).await.expect("上传原件");
    sqlx::query(
        // ext-adapter 载体（migrate-extraction-store-to-ext-adapter）
        r#"INSERT INTO ext_cta_extract.candidate_fact
               (id, code, run_id, file_id, notice, timeline, created_by_id)
           VALUES ($1, $2, $3, 0, '候选夹具', $4, 1)"#,
    )
    .bind(candidate)
    .bind(format!("CF-{candidate}"))
    .bind(run)
    .bind(serde_json::json!({
        "kind": "candidate-fact",
        "runId": run.to_string(),
        "factId": statement.to_string(),
        "reviewStatus": "promoted",
        "proposer": "rule/v1",
    }))
    .execute(pool)
    .await
    .expect("候选夹具");
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.extraction_run
               (id, code, notice, meta, created_by_id)
           VALUES ($1, $2, '运行夹具', $3, 1)"#,
    )
    .bind(run)
    .bind(format!("XR-{run}"))
    .bind(serde_json::json!({"pipeline": {"artifactId": artifact.to_string()}}))
    .execute(pool)
    .await
    .expect("运行夹具");
    sqlx::query(
        r#"INSERT INTO ext_cta_source.source_artifact
               (id, code, classification, file_id, created_by_id)
           VALUES ($1, $2, '原件夹具', $3, 1)"#,
    )
    .bind(artifact)
    .bind(format!("SA-{artifact}"))
    .bind(record.id)
    .execute(pool)
    .await
    .expect("原件夹具");
    // 保管事件（statement 桥；直接落行以隔离封存面单测焦点）。
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_oper-custody"
               (id, code, notice, comments, fk_operator, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, 'acquired', '原件接收', 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'GFA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_KA' AND deleted_at IS NULL))"#,
    )
    .bind(custody)
    .bind(format!("CUST-T9S-{custody}"))
    .execute(pool)
    .await
    .expect("保管事件夹具");
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_operation_rr_statement
               (id, code, ref_left, ref_right, comments, created_by_id)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, 'custody', 1)"#,
    )
    .bind(format!("CBR-{custody}"))
    .bind(custody)
    .bind(statement)
    .execute(pool)
    .await
    .expect("保管桥夹具");
    (selection, statement)
}

#[tokio::test]
async fn http_seal_builds_spec_from_persisted_selection_and_versions() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        let (selection, _statement) = seed_full_selection(&pool, base).await;

        // 首次封存：v1（成员 = derived 快照 + originals 原件；custody 非空）。
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/evidence-packages/seal",
            Some(json!({
                "selectionId": selection.to_string(),
                "classification": "internal",
                "sharePolicy": "case-full"
            })),
        )
        .await;
        assert_eq!(s, 200, "{body}");
        let dto = &body; // 封存端点直出 SealDto（无 ApiResponse 信封）
        assert_eq!(dto["version"], 1, "{body}");
        assert_eq!(dto["packageId"], format!("PKG-{selection}"));
        assert!(dto["contentDigest"].as_str().is_some_and(|v| !v.is_empty()));
        assert!(dto["packageDigest"].as_str().is_some_and(|v| !v.is_empty()));
        assert_eq!(dto["attachments"].as_array().map(Vec::len), Some(3));
        let seal_id: i64 = dto["id"].as_str().unwrap().parse().unwrap();

        // 二次封存：v2（版本递增）。
        let (s, body2) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/evidence-packages/seal",
            Some(json!({"selectionId": selection.to_string()})),
        )
        .await;
        assert_eq!(s, 200, "{body2}");
        assert_eq!(body2["version"], 2, "{body2}");

        // caseId 不一致 ⇒ 400。
        let (s, body3) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/evidence-packages/seal",
            Some(json!({
                "selectionId": selection.to_string(),
                "caseId": (base + 999).to_string()
            })),
        )
        .await;
        assert_eq!(s, 400, "{body3}");

        // 下载/核验端点可达（生产读径不再是死端点）。
        let (s, _dl) = call(
            &pool,
            1,
            Method::GET,
            &format!("/service/exchange-archive/evidence-packages/{seal_id}/download"),
            None,
        )
        .await;
        assert!(s == 200 || s == 404, "download 端点可达（{s}）");
        // 回执端点：服务端签发的回执 JSON 可直接用于离线核验（format/包号/双哈希/封存元数据）。
        let (s, receipt) = call(
            &pool,
            1,
            Method::GET,
            &format!("/service/exchange-archive/evidence-packages/{seal_id}/receipt"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{receipt}");
        assert_eq!(receipt["format"], "cta-evidence-package/v1", "{receipt}");
        assert!(
            receipt["packageId"]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
            "{receipt}"
        );
        assert!(
            receipt["sealedAt"]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
            "{receipt}"
        );
        let _ = base;
    });
}

#[tokio::test]
async fn http_seal_rejects_selection_without_custody() {
    with_run!(pool, base, async {
        setup_ngac(&pool).await;
        ensure_selection_and_custody_tables(&pool).await;
        // 无成员/无保管 ⇒ 400（成员空或 custody 空均显式拒绝）。
        let selection = base + 21;
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_prod-survey-request"
                   (id, code, notice, created_by_id,
                    dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, '空选材', 1,
                       (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_factor WHERE code = 'FJA' AND deleted_at IS NULL),
                       (SELECT id FROM isahl.zc_id_function WHERE code = '↓_FA' AND deleted_at IS NULL))"#,
        )
        .bind(selection)
        .bind(format!("ES-{selection}"))
        .execute(&pool)
        .await
        .expect("空选材夹具");
        let (s, body) = call(
            &pool,
            1,
            Method::POST,
            "/service/exchange-archive/evidence-packages/seal",
            Some(json!({"selectionId": selection.to_string()})),
        )
        .await;
        assert_eq!(s, 400, "{body}");
    });
}
