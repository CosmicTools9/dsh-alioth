//! ConnectionEndpoint 凭据写侧校验（Task 2 Wave A）。
//!
//! 契约（`openspec/changes/add-cta-investigation-evidence-loop` design「凭据」段）：
//! `enc_fields` 写侧只接受**平台合法加密形态**（`master-key` 密文信封），明文与伪加密
//! 一律 fail-closed（400），且错误文本 MUST NOT 回显提交的凭证值。
//! 校验必须发生在任何数据库写之前——被拒请求不得产生/改写行。
//!
//! 形态判据单源 = `master_key::shape`（纯函数，无需 keyring）：
//! - 接受 `enc:v2:<keyId>:<base64(nonce‖ct‖tag)>`（平台当前产出形态）
//! - 接受遗留 `enc:<base64(nonce‖ct‖tag)>`（v1 DB 密文，master-key 级联兼容）
//! - 拒绝 `.env` 专用 shell CBC `enc:<hex_iv>:<b64>`（Rust MUST NOT 解密该形态）
//! - 拒绝明文、空 `enc:`、非法 base64、短于 nonce+tag 的载荷、非字符串/非对象值

mod support;

use actix_web::dev::Service as _;
use actix_web::http::Method;
use actix_web::test as httptest;
use actix_web::{web, App, HttpMessage};
use base64::Engine as _;
use common::context::RequestContext;
use serde_json::{json, Value};
use sqlx::PgPool;

use support::{ctx_for, run_isolated};

const CODE_PREFIX: &str = "M38A-SRC-CRED-";

/// 测试库明文 canary：任何反馈文本出现它 = 秘密泄露。
const SECRET_CANARY: &str = "M38A-plain-smtp-password";

/// 平台合法密文（由平台加密通道 `master_key::encode` 产出，测试钥固定）。
fn platform_ciphertext(plaintext: &str) -> String {
    let key = master_key::Key::from_raw([7u8; master_key::KEY_LEN]);
    let bare = master_key::encode(&key, plaintext).expect("平台加密通道 MUST 产出 v2 密文");
    format!("enc:{bare}")
}

/// 遗留 v1 形态：`enc:<base64(nonce‖ct‖tag)>`（结构合法，密钥不参与形态校验）。
fn legacy_gcm_shape() -> String {
    let payload = base64::engine::general_purpose::STANDARD.encode([0xABu8; 12 + 16 + 4]);
    format!("enc:{payload}")
}

async fn purge_cred_rows(pool: &PgPool) {
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_prot-openapi_config" WHERE code LIKE 'M38A-SRC-CRED-%'"#
    )
    .expect("清理本测凭据夹具 MUST 成功（失败即红，不得静默残留）");
}

/// 真实注册路由调用（注入 `RequestContext`；不装配扩展注册表 = 直通语义）。
async fn call(
    pool: &PgPool,
    ctx: RequestContext,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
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
    if let Some(body) = body {
        req = req.set_json(body);
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let bytes = httptest::read_body(resp).await;
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert!(
        !text.contains(SECRET_CANARY),
        "错误/成功反馈 MUST NOT 回显凭证明文（实际 {status}: {text}）"
    );
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn insert_endpoint_with_credentials(pool: &PgPool, id: i64, code: &str, enc: Value) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prot-openapi_config"
               (id, code, notice, settings, enc_fields, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'GEA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_HF' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(code)
    .bind(format!("M38A 凭据夹具 {id}"))
    .bind(json!({"protocol": "openapi", "path": "/m38a"}))
    .bind(enc)
    .execute(pool)
    .await
    .expect("插入 ConnectionEndpoint 凭据夹具");
}

async fn stored_enc_fields(pool: &PgPool, id: i64) -> Value {
    sqlx::query_scalar(r#"SELECT enc_fields FROM isahl."zc_id_prot-openapi_config" WHERE id = $1"#)
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("回查 enc_fields")
}

async fn rows_with_code(pool: &PgPool, code: &str) -> i64 {
    sqlx::query_scalar(r#"SELECT COUNT(*) FROM isahl."zc_id_prot-openapi_config" WHERE code = $1"#)
        .bind(code)
        .fetch_one(pool)
        .await
        .expect("回查行数")
}

// ── 纯函数面：形态判据 ────────────────────────────────────────────────────

#[test]
fn rejects_plaintext_credentials() {
    let err = alioth_service_exchange_source::models::validate_encrypted_fields(&json!({
        "password": SECRET_CANARY,
    }))
    .expect_err("明文凭证 MUST 拒绝");
    assert!(
        matches!(err, common::AliothError::BadRequest(_)),
        "明文拒绝 MUST 映射 400（实际 {err:?}）"
    );
    assert!(
        !err.to_string().contains(SECRET_CANARY),
        "拒绝理由 MUST NOT 回显凭证值：{err}"
    );
}

#[test]
fn rejects_pseudo_encrypted_and_wrong_carrier_forms() {
    for bad in [
        // 伪加密：`enc:` 后非 base64
        "enc:not-valid-base64!!",
        // 空载荷
        "enc:",
        // v2 结构残缺（无载荷）
        "enc:v2:deadbeef:",
        // v2 载荷非法 base64
        "enc:v2:deadbeef:zzz",
        // v2 缺密钥标识
        "enc:v2::QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFB",
        // 载荷过短（base64("ABC") = 3 字节，不足 nonce+tag）
        "enc:QUJD",
        // `.env` 专用 shell CBC（Rust MUST NOT 解密 DB 载体）
        "enc:00112233445566778899aabbccddeeff:QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFB",
        // 裸 base64（无 enc: 前缀 = 非平台 DB 凭证形态）
        "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFB",
    ] {
        assert!(
            alioth_service_exchange_source::models::validate_encrypted_fields(
                &json!({ "password": bad })
            )
            .is_err(),
            "伪加密/非法形态 MUST 拒绝：{bad}"
        );
    }
}

#[test]
fn rejects_non_object_and_non_string_payloads() {
    for bad in [
        json!("secret"),
        json!([1, 2, 3]),
        json!({"password": 123}),
        json!({"password": null}),
    ] {
        assert!(
            alioth_service_exchange_source::models::validate_encrypted_fields(&bad).is_err(),
            "非对象/非字符串值 MUST 拒绝：{bad}"
        );
    }
}

#[test]
fn accepts_platform_ciphertext_and_empty_credential_sets() {
    let cases = [
        // 平台当前产出（v2 信封）
        json!({"password": platform_ciphertext("smtp-auth-code")}),
        // 遗留 v1 DB 形态
        json!({"password": legacy_gcm_shape()}),
        // 多键 + 非凭证形态的键不得误判
        json!({
            "client_secret": platform_ciphertext("cs"),
            "api_key": legacy_gcm_shape(),
        }),
    ];
    for ok in cases {
        alioth_service_exchange_source::models::validate_encrypted_fields(&ok)
            .unwrap_or_else(|e| panic!("平台合法密文 MUST 接受：{ok} → {e:?}"));
    }
    // 无凭证 / 空集合 = 合法（无凭据可加密）
    alioth_service_exchange_source::models::validate_encrypted_fields(&Value::Null)
        .expect("enc_fields=null MUST 接受（无凭证）");
    alioth_service_exchange_source::models::validate_encrypted_fields(&json!({}))
        .expect("空对象 MUST 接受（无凭证）");
}

// ── 真实写径：create/update 在任何 DB 写之前 fail-closed ──────────────────

#[tokio::test]
async fn create_rejects_plaintext_before_any_write() {
    run_isolated(|pool, _base| async move {
        purge_cred_rows(&pool).await;
        let code = format!("{CODE_PREFIX}create-plain");

        let (status, body) = call(
            &pool,
            ctx_for(1, true),
            Method::POST,
            "/service/exchange-source/connection-endpoints",
            Some(json!({
                "code": code,
                "name": "M38A 明文端点",
                "settings": {"protocol": "openapi"},
                "enc_fields": {"password": SECRET_CANARY},
            })),
        )
        .await;

        assert_eq!(
            status, 400,
            "明文 enc_fields MUST 400（实际 {status}: {body}）"
        );
        assert_eq!(
            rows_with_code(&pool, &code).await,
            0,
            "校验 MUST 早于 INSERT：不得产生行"
        );
    })
    .await;
}

#[tokio::test]
async fn create_rejects_pseudo_encrypted_before_any_write() {
    run_isolated(|pool, _base| async move {
        purge_cred_rows(&pool).await;
        let code = format!("{CODE_PREFIX}create-pseudo");

        let (status, body) = call(
            &pool,
            ctx_for(1, true),
            Method::POST,
            "/service/exchange-source/connection-endpoints",
            Some(json!({
                "code": code,
                "name": "M38A 伪加密端点",
                "enc_fields": {"password": "enc:not-valid-base64!!"},
            })),
        )
        .await;

        assert_eq!(status, 400, "伪加密 MUST 400（实际 {status}: {body}）");
        assert_eq!(rows_with_code(&pool, &code).await, 0, "不得产生行");
    })
    .await;
}

#[tokio::test]
async fn create_accepts_platform_ciphertext() {
    run_isolated(|pool, _base| async move {
        purge_cred_rows(&pool).await;
        let code = format!("{CODE_PREFIX}create-ok");
        let enc = json!({ "password": platform_ciphertext("smtp-auth-code") });

        let (status, body) = call(
            &pool,
            ctx_for(1, true),
            Method::POST,
            "/service/exchange-source/connection-endpoints",
            Some(json!({
                "code": code,
                "name": "M38A 加密端点",
                "settings": {"protocol": "openapi"},
                "enc_fields": enc,
            })),
        )
        .await;

        assert_eq!(
            status, 201,
            "合法密文 MUST 创建成功（实际 {status}: {body}）"
        );
        let id: i64 = sqlx::query_scalar(
            r#"SELECT id FROM isahl."zc_id_prot-openapi_config" WHERE code = $1"#,
        )
        .bind(&code)
        .fetch_one(&pool)
        .await
        .expect("创建成功 MUST 落行");
        assert_eq!(
            stored_enc_fields(&pool, id).await,
            enc,
            "密文 MUST 原样入库（服务端不做二次加密/改写）"
        );
        assert!(
            body.get("enc_fields").is_none(),
            "响应 DTO MUST NOT 发布 enc_fields：{body}"
        );
        purge_cred_rows(&pool).await;
    })
    .await;
}

#[tokio::test]
async fn update_rejects_plaintext_and_pseudo_before_any_write() {
    run_isolated(|pool, base| async move {
        purge_cred_rows(&pool).await;
        // 通用 PUT 走 `ensure_write_allowed`（不含 standalone 分支）⇒ 正向放行须 admin。
        let user = support::attach_admin(&pool, base + 901).await;
        let id = base + 1;
        let original = json!({ "password": platform_ciphertext("original") });
        insert_endpoint_with_credentials(
            &pool,
            id,
            &format!("{CODE_PREFIX}update"),
            original.clone(),
        )
        .await;

        for bad in [
            json!({"password": SECRET_CANARY}),
            json!({"password": "enc:QUJD"}),
        ] {
            let (status, body) = call(
                &pool,
                ctx_for(user, false),
                Method::PUT,
                &format!("/service/exchange-source/connection-endpoints/{id}"),
                Some(json!({ "name": "M38A 改名", "enc_fields": bad })),
            )
            .await;
            assert_eq!(
                status, 400,
                "非法 enc_fields MUST 400（实际 {status}: {body}）"
            );
            assert_eq!(
                stored_enc_fields(&pool, id).await,
                original,
                "被拒请求 MUST NOT 改写既有凭据行"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn update_accepts_platform_ciphertext() {
    run_isolated(|pool, base| async move {
        purge_cred_rows(&pool).await;
        let user = support::attach_admin(&pool, base + 902).await;
        let id = base + 2;
        insert_endpoint_with_credentials(
            &pool,
            id,
            &format!("{CODE_PREFIX}update-ok"),
            json!({ "password": platform_ciphertext("original") }),
        )
        .await;
        let rotated = json!({ "password": platform_ciphertext("rotated") });

        let (status, body) = call(
            &pool,
            ctx_for(user, false),
            Method::PUT,
            &format!("/service/exchange-source/connection-endpoints/{id}"),
            Some(json!({ "name": "M38A 轮换", "enc_fields": rotated })),
        )
        .await;

        assert_eq!(
            status, 200,
            "合法密文 MUST 更新成功（实际 {status}: {body}）"
        );
        assert_eq!(
            stored_enc_fields(&pool, id).await,
            rotated,
            "轮换后的密文 MUST 落库"
        );
    })
    .await;
}
