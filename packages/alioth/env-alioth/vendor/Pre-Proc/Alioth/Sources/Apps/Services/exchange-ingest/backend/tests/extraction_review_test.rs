//! extraction_review_test — 片段抽取、OCR 与候选复核（Task 4 契约测试）。
//!
//! 覆盖（brief Step 1）：
//! 1. text：行/字符区间 locator + 同 run 重放幂等（不产生重复片段/候选）+ 候选隔离
//!    （候选行 dk_* 为 NULL、timeline 为 object ⇒ 不满足 canonical 谓词，不进正式交易读径）；
//! 2. pdf：全文解析器页码 + 字符区间（多页，doc-recognition `extract_pdf_text_full` 入口）；
//! 3. table：工作表/行/列/JSON Pointer locator（CSV + JSONL 逐行失败隔离 = 部分失败可见）；
//! 4. ocr：sidecar 不可用 ⇒ 显式 document 级失败项（不伪造成功、零片段零候选）；
//! 5. 低置信复核：confidence < 0.8 ⇒ reviewRequired=true 且 promote 拒绝未确认请求（400）；
//! 6. 重复晋级：同 candidate 二次 promote 409 且 canonical fact 零重复
//!    （晋级必经 `materialize_exchange_fact`，code = `CAND-{candidate_id}` 幂等键）；
//! 7. 授权：未授权用户 create/list-candidates/promote 一律 404/空集。
//!
//! 纪律（Global Constraints）：`common::testing` + 真实注册路由；数据 run 级唯一、只清本 run、
//! 成功/失败均清理且失败报红；禁止 TRUNCATE / `#[sqlx::test]`；ID 全程字符串。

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
    8_400_000_000_000_000_000 + micros * 100_000
}

fn storage_root() -> std::path::PathBuf {
    let root = std::env::temp_dir().join("m4x-extraction-review");
    std::fs::create_dir_all(&root).expect("建临时存储根");
    root
}

/// 清理本 run 夹具（只清本 run 段 + 本 suite 专属码前缀；失败即红，不静默残留）。
async fn purge(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for (sql, bounded) in [
        // 候选/片段/运行 + 原件回执（ext-adapter 载体，限定本 run 段）
        (
            r#"DELETE FROM ext_cta_extract.candidate_fact WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM ext_cta_extract.content_fragment WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM ext_cta_extract.extraction_run WHERE id >= $1 AND id < $2"#,
            true,
        ),
        (
            r#"DELETE FROM ext_cta_source.source_artifact WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // 晋级产生的 canonical 事实 + 桥（按精确码，本 suite 独占前缀）
        (
            r#"DELETE FROM isahl."zc_id_stat-smt-voucher" WHERE code LIKE 'CAND-CF%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_even-log" WHERE code LIKE 'CAND-CF%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl.zc_id_subjects_rr_account WHERE code LIKE 'CAND-CF%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl.zc_id_event_rr_bill WHERE code LIKE 'CAND-CF%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE code LIKE 'CAND-CF%'"#,
            false,
        ),
        // 平台文件行
        (
            r#"DELETE FROM isahl."zc_id_file-document" WHERE id >= $1 AND id < $2"#,
            true,
        ),
        // NGAC 面（行 OA / 关联 / 本 suite UA）
        (
            r#"DELETE FROM isahl_auth.ngac_association a USING isahl_auth.ngac_object_attribute oa
                WHERE a.fk_object_attribute = oa.id
                  AND oa.fk_resource >= $1 AND oa.fk_resource < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_object_attribute WHERE fk_resource >= $1 AND fk_resource < $2"#,
            true,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'm4x-ex-%'"#,
            false,
        ),
        (
            r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 'm4x-ex-%'"#,
            false,
        ),
    ] {
        let mut step = ::common::testing::CleanupStep::new(sql);
        if bounded {
            step = step.id(base).id(hi);
        }
        ::common::testing::cleanup_steps(pool, &[step])
            .await
            .expect("清理本 run 夹具 MUST 成功（失败即红，不得静默残留）");
    }
}

/// 用户挂独立 UA（授权判定面；deny/prohibition 由具体用例自行加）。
async fn setup_user(pool: &PgPool, base: i64, user_id: i64) -> String {
    let ua = format!("m4x-ex-user-{base}-{user_id}");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_attribute
               (id, o_name, fk_policy_class, created_at, updated_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1,
                  (SELECT fk_policy_class FROM isahl_auth.ngac_user_attribute
                    WHERE o_name = 'admin' AND deleted_at IS NULL LIMIT 1),
                  NOW(), NOW(), 1
            WHERE NOT EXISTS (
                SELECT 1 FROM isahl_auth.ngac_user_attribute WHERE o_name = $1 AND deleted_at IS NULL)"#,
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
            WHERE ua.o_name = $3 AND NOT EXISTS (
                  SELECT 1 FROM isahl_auth.ngac_user_rr_attribute r
                   WHERE r.fk_user = $2 AND r.fk_user_attribute = ua.id AND r.deleted_at IS NULL)"#,
    )
    .bind(format!("{ua}-assign"))
    .bind(user_id)
    .bind(&ua)
    .execute(pool)
    .await
    .expect("挂接 ACL 用户");
    ua
}

/// 集合 OA（Gateway 组合根同源）+ 资源集合/行级授权（测试夹具面；业务写径不扇出授权）。
/// 行级（resource_id != 0）先注册行 OA（PIP 候选集前提），再授予权利。
async fn grant_resource(
    pool: &PgPool,
    ua: &str,
    resource_type: &str,
    resource_id: i64,
    rights: &[&str],
) {
    common::ngac_grants::ensure_org_resource_coverage(pool, &[resource_type.to_string()])
        .await
        .expect("注册资源类型集合 OA");
    if resource_id != 0 {
        common::ngac_grants::ensure_resource_oa(
            pool,
            &common::ngac_grants::ResourceOaSpec {
                o_name: format!("{resource_type}-{resource_id}"),
                resource_type,
                resource_id,
                resource_identifier: Some(resource_type),
                created_by: Some(1),
                policy_class_name: Some("default"),
            },
        )
        .await
        .expect("注册行 OA");
    }
    common::ngac_grants::grant_rights(pool, resource_type, resource_id, ua, rights)
        .await
        .expect("授予资源权利");
}

/// 平台文件链上传（真实 FileService 单源；不自建存储）。
async fn upload_file(
    pool: &PgPool,
    filename: &str,
    content_type: &str,
    data: Vec<u8>,
    auth_users: &[i64],
    user_id: i64,
) -> i64 {
    use framework_file_manager::{FileService, FileTableKind, SqlxFileRepository, UploadRequest};
    let root = framework_file_manager::resolve_local_root(None);
    let manager = std::sync::Arc::new(framework_file_manager::FileManager::local_only(root, ""));
    let storage = manager.default_backend();
    let service = FileService::new(
        storage,
        Box::new(SqlxFileRepository::new(pool.clone())),
        pool.clone(),
        manager,
    );
    let mut req = UploadRequest::new(filename, content_type, data);
    req.table_kind = FileTableKind::Document;
    req.ak_access_user = Some(auth_users.to_vec());
    req.created_by_id = Some(user_id);
    let record = service.upload("Alioth", req).await.expect("平台上传");
    record.id
}

/// 直接落一张 SourceArtifact 接收回执（exchange-source 服务同形：SA- 码 + acquired 时间线
/// + ak_attachment=[file] + ak_source=[endpoint]；OA 注册 + read 授权归夹具）。
async fn seed_artifact_receipt(pool: &PgPool, base: i64, file_id: i64, user_id: i64) -> i64 {
    let receipt_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO ext_cta_source.source_artifact
               (id, code, classification, comments, file_id, source_endpoint_id, timeline, created_by_id)
           VALUES (isahl.gen_next_zuid(), 'SA-' || isahl.gen_next_zuid()::text, $1,
                   $2, $3, $4, $5, $6)
           RETURNING id"#,
    )
    .bind("internal")
    .bind(format!(
        "source_endpoint={}; classification=internal",
        base + 8
    ))
    .bind(file_id)
    .bind(base + 8)
    .bind(json!([{ "at": "2026-01-05T09:00:00Z", "step": 1, "label": "acquired" }]))
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("落 SA- 回执行");
    common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("source_artifacts-{receipt_id}"),
            resource_type: "source_artifacts",
            resource_id: receipt_id,
            resource_identifier: Some("source_artifacts"),
            created_by: Some(user_id),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("注册回执行 OA");
    receipt_id
}

async fn call(
    pool: &PgPool,
    user: i64,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let ctx = RequestContext::with_username(user, "m4x-ex@test.local", "m4x-ex");
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_ingest::register_service_routes),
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

/// 组装一份最小合法 PDF（N 页，每页一行 Helvetica 文本；xref 偏移程序化计算）。
fn minimal_pdf(page_texts: &[&str]) -> Vec<u8> {
    let mut objects: Vec<String> = Vec::new();
    // 1: catalog, 2: pages, 3..3+n: pages, 3+n: font, 4+n..: contents
    let n = page_texts.len();
    let page_ids: Vec<usize> = (0..n).map(|i| 3 + i).collect();
    let font_id = 3 + n;
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {n} >>",
        kids.join(" ")
    ));
    for _ in 0..n {
        objects.push(String::new()); // 占位，稍后填充（内容流 id 依赖页对象）
    }
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
    for (index, text) in page_texts.iter().enumerate() {
        let content_id = 4 + n + index;
        let stream = format!("BT /F1 14 Tf 72 720 Td ({text}) Tj ET",);
        objects[2 + index] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R /Resources << /Font << /F1 {font_id} 0 R >> >> >>"
        );
        objects.push(format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            stream.len(),
            stream
        ));
    }

    let mut out = String::from("%PDF-1.4\n");
    let mut offsets: Vec<usize> = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, body));
    }
    let xref_at = out.len();
    out.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
    out.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
        objects.len() + 1,
        xref_at
    ));
    out.into_bytes()
}

/// CRLF 行终止符的真实文本原件（`\r\n` 记 2 字符 ⇒ 片段字符区间回指原文切片，
/// 回归面：偏移累加若按 +1 计，后续行逐行漂移、切片回指必失败）。
const TEXT_BODY: &str = "对账单 2026-03-15\r\n付款金额 CNY 1,500.00 已清算\r\n备注：无";

async fn create_run(pool: &PgPool, user: i64, artifact_id: i64) -> (u16, Value) {
    call(
        pool,
        user,
        Method::POST,
        "/service/exchange-ingest/extraction-runs",
        Some(json!({
            "artifactId": artifact_id.to_string(),
            "name": "e2e 抽取运行"
        })),
    )
    .await
}

// ── 1) text：行/字符区间 locator + 重放幂等 + 候选隔离 ──────────────────────────

#[tokio::test]
async fn text_extraction_locators_replay_idempotent_and_candidates_isolated() {
    std::env::set_var("DEPLOY_PATH", storage_root());
    let pool = connect_test_db().await;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
        .await
        .expect("ext_cta_extract 夹具表");
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
        .await
        .expect("ext_cta_source 夹具表");
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;

    let user_a: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("非系统真实用户");
    let ua_a = setup_user(&pool, base, user_a).await;

    let file_id = upload_file(
        &pool,
        "statement.txt",
        "text/plain",
        TEXT_BODY.as_bytes().to_vec(),
        &[user_a],
        user_a,
    )
    .await;
    grant_resource(&pool, &ua_a, "files", file_id, &["read"]).await;
    let receipt_id = seed_artifact_receipt(&pool, base, file_id, user_a).await;
    grant_resource(&pool, &ua_a, "source_artifacts", receipt_id, &["read"]).await;
    grant_resource(
        &pool,
        &ua_a,
        "extraction_runs",
        0,
        &["create", "read", "update"],
    )
    .await;
    grant_resource(&pool, &ua_a, "content_fragments", 0, &["create", "read"]).await;
    grant_resource(&pool, &ua_a, "candidate_facts", 0, &["create", "read"]).await;

    // 创建运行：ID 字符串 + code XR-。
    let (s, run) = create_run(&pool, user_a, receipt_id).await;
    assert_eq!(s, 200, "创建运行失败: {run}");
    assert!(run["id"].is_string(), "run id MUST string: {run}");
    let run_id = run["id"].as_str().unwrap().to_string();
    assert!(run_id.parse::<i64>().is_ok(), "id 为字符串承载的 zuid");
    let run_code: String =
        sqlx::query_scalar(r#"SELECT code FROM ext_cta_extract.extraction_run WHERE id = $1"#)
            .bind(run_id.parse::<i64>().unwrap())
            .fetch_one(&pool)
            .await
            .expect("回查 run 行");
    assert!(
        run_code.starts_with("XR-"),
        "run code MUST XR- 前缀: {run_code}"
    );

    // 执行：text 片段含行号 + 字符区间（字符偏移按字符计数，可回指原文切片）。
    let (s, out) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-runs/{run_id}/execute"),
        None,
    )
    .await;
    assert_eq!(s, 200, "执行失败: {out}");
    assert_eq!(out["sourceKind"], "text", "{out}");
    let fragments = out["fragments"].as_array().expect("fragments 数组");
    assert_eq!(fragments.len(), 3, "三非空行各一片段: {out}");
    let body_chars: Vec<char> = TEXT_BODY.chars().collect();
    for (index, fragment) in fragments.iter().enumerate() {
        let locator = &fragment["locator"];
        assert_eq!(locator["type"], "text");
        assert_eq!(locator["line"], json!(index + 1), "行号 1 基: {fragment}");
        let cs = locator["charStart"].as_u64().expect("charStart") as usize;
        let ce = locator["charEnd"].as_u64().expect("charEnd") as usize;
        let text = fragment["text"].as_str().expect("片段文本");
        let sliced: String = body_chars[cs..ce].iter().collect();
        assert_eq!(
            sliced, text,
            "字符区间 MUST 回指原文切片（字符计数）: {fragment}"
        );
        assert!(fragment["id"].is_string(), "fragment id MUST string");
    }
    // 规则候选：日期 + 金额被提出；置信度低于 0.8 ⇒ reviewRequired=true（显式可见）。
    let candidates = out["candidates"].as_array().expect("candidates 数组");
    assert!(
        candidates.len() >= 2,
        "日期/金额 MUST 各产生至少一个候选: {candidates:?}"
    );
    for candidate in candidates {
        assert_eq!(
            candidate["reviewRequired"],
            json!(true),
            "规则候选低置信: {candidate}"
        );
        assert_eq!(candidate["reviewStatus"], "pending");
        assert!(candidate["id"].is_string());
    }

    // 重放幂等：同 run 再执行 ⇒ 片段/候选数不变，库内行数不增。
    let (s, replay) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-runs/{run_id}/execute"),
        None,
    )
    .await;
    assert_eq!(s, 200, "重放失败: {replay}");
    assert_eq!(
        replay["fragments"].as_array().map(|a| a.len()),
        out["fragments"].as_array().map(|a| a.len()),
        "重放 MUST NOT 产生重复片段"
    );
    assert_eq!(
        replay["candidates"].as_array().map(|a| a.len()),
        out["candidates"].as_array().map(|a| a.len()),
        "重放 MUST NOT 产生重复候选"
    );
    let run_id_i64: i64 = run_id.parse().unwrap();
    let fr_rows: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM ext_cta_extract.content_fragment
            WHERE run_id = $1"#,
    )
    .bind(run_id_i64)
    .fetch_one(&pool)
    .await
    .expect("回查片段行数");
    let cf_rows: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM ext_cta_extract.candidate_fact
            WHERE run_id = $1"#,
    )
    .bind(run_id_i64)
    .fetch_one(&pool)
    .await
    .expect("回查候选行数");
    assert_eq!(
        fr_rows as usize,
        fragments.len(),
        "片段行数 MUST 等于首跑片段数"
    );
    assert_eq!(
        cf_rows as usize,
        candidates.len(),
        "候选行数 MUST 等于首跑候选数"
    );

    // 候选隔离：dk_* 全 NULL + timeline 为 object（kind 判别）⇒ canonical 谓词不命中。
    // 候选隔离（ext 载体）：行驻留 ext_cta_extract + object timeline ⇒ 不在 isahl、
    // 不满足任何 canonical 读径谓词（dk_* 列在 ext 表不存在 = 天然隔离）。
    let isolated: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM ext_cta_extract.candidate_fact
            WHERE run_id = $1 AND jsonb_typeof(timeline) = 'object'"#,
    )
    .bind(run_id_i64)
    .fetch_one(&pool)
    .await
    .expect("回查候选隔离形状");
    assert_eq!(isolated, cf_rows, "所有候选行 MUST 均为非 canonical 形状");
    // canonical 读径谓词（canonical_fact 宏同形）显式反证：零命中。
    // canonical 读径反证：候选驻留 ext 表 ⇒ isahl 交易读径零命中。
    let canonical_hits: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_even-log"
            WHERE code LIKE 'CF-%' AND $1 = ANY(ak_source)"#,
    )
    .bind(run_id_i64)
    .fetch_one(&pool)
    .await
    .expect("canonical 谓词反证");
    assert_eq!(canonical_hits, 0, "候选行 MUST NOT 进入正式交易读径");

    // 候选清单端点：同集合 + id 字符串。
    let (s, list) = call(
        &pool,
        user_a,
        Method::GET,
        &format!("/service/exchange-ingest/extraction-runs/{run_id}/candidates"),
        None,
    )
    .await;
    assert_eq!(s, 200, "{list}");
    let listed = list.as_array().expect("候选清单数组");
    assert_eq!(listed.len(), candidates.len());
    assert!(listed[0]["id"].is_string(), "候选 id MUST string: {list}");

    purge(&pool, base).await;
    pool.close().await;
}

// ── 2) pdf：全文解析器页码 + 字符区间 ───────────────────────────────────────────

#[tokio::test]
async fn pdf_extraction_pages_and_char_ranges() {
    std::env::set_var("DEPLOY_PATH", storage_root());
    let pool = connect_test_db().await;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
        .await
        .expect("ext_cta_extract 夹具表");
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
        .await
        .expect("ext_cta_source 夹具表");
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;

    let user_a: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("非系统真实用户");
    let ua_a = setup_user(&pool, base, user_a).await;

    let bytes = minimal_pdf(&["First page total CNY 500.00", "Second page 2026-04-01"]);
    let file_id = upload_file(
        &pool,
        "contract.pdf",
        "application/pdf",
        bytes,
        &[user_a],
        user_a,
    )
    .await;
    grant_resource(&pool, &ua_a, "files", file_id, &["read"]).await;
    let receipt_id = seed_artifact_receipt(&pool, base, file_id, user_a).await;
    grant_resource(&pool, &ua_a, "source_artifacts", receipt_id, &["read"]).await;
    grant_resource(
        &pool,
        &ua_a,
        "extraction_runs",
        0,
        &["create", "read", "update"],
    )
    .await;
    grant_resource(&pool, &ua_a, "content_fragments", 0, &["create", "read"]).await;
    grant_resource(&pool, &ua_a, "candidate_facts", 0, &["create", "read"]).await;

    let (s, run) = create_run(&pool, user_a, receipt_id).await;
    assert_eq!(s, 200, "{run}");
    let run_id = run["id"].as_str().unwrap().to_string();

    let (s, out) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-runs/{run_id}/execute"),
        None,
    )
    .await;
    assert_eq!(s, 200, "PDF 执行失败: {out}");
    assert_eq!(out["sourceKind"], "pdf", "{out}");
    let fragments = out["fragments"].as_array().expect("fragments 数组");
    assert!(
        fragments.len() >= 2,
        "两页 PDF MUST 产出至少两个页级片段: {out}"
    );
    let mut seen_pages: Vec<i64> = Vec::new();
    for fragment in fragments {
        let locator = &fragment["locator"];
        assert_eq!(locator["type"], "pdf", "{fragment}");
        let page = locator["page"].as_i64().expect("页码");
        assert!(page >= 1, "页码 1 基: {fragment}");
        seen_pages.push(page);
        let cs = locator["charStart"].as_u64().expect("charStart") as usize;
        let ce = locator["charEnd"].as_u64().expect("charEnd") as usize;
        let text = fragment["text"].as_str().expect("片段文本");
        assert!(!text.is_empty(), "页片段非空: {fragment}");
        assert!(ce > cs, "字符区间单调: {fragment}");
        assert!(
            locator.get("truncated").is_some(),
            "截断标记显式: {fragment}"
        );
    }
    seen_pages.sort();
    seen_pages.dedup();
    assert!(
        seen_pages.len() >= 2,
        "页码 MUST 覆盖至少两个不同页: {seen_pages:?}"
    );
    // 全文解析器入口：meta/summary 记录 parser 版本（截断版 helper 禁用 ⇒ fulltext 标识）。
    let parser = out["summary"]["parser"].as_str().unwrap_or_default();
    assert!(
        parser.contains("fulltext"),
        "PDF MUST 走全文解析器入口: {out}"
    );

    purge(&pool, base).await;
    pool.close().await;
}

// ── 3) table：工作表/行/列 locator + JSONL 逐行失败隔离（部分失败可见） ──────────

#[tokio::test]
async fn table_locators_and_partial_failure_isolation() {
    std::env::set_var("DEPLOY_PATH", storage_root());
    let pool = connect_test_db().await;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
        .await
        .expect("ext_cta_extract 夹具表");
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
        .await
        .expect("ext_cta_source 夹具表");
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;

    let user_a: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("非系统真实用户");
    let ua_a = setup_user(&pool, base, user_a).await;

    // CSV：两数据行；locator 含 sheet/row/jsonPointer，columns 记列名（行列可回指）。
    let csv = "item,amount\n尾款,3000.00\n运费,120.50\n";
    let file_id = upload_file(
        &pool,
        "freight.csv",
        "text/csv",
        csv.as_bytes().to_vec(),
        &[user_a],
        user_a,
    )
    .await;
    grant_resource(&pool, &ua_a, "files", file_id, &["read"]).await;
    let receipt_id = seed_artifact_receipt(&pool, base, file_id, user_a).await;
    grant_resource(&pool, &ua_a, "source_artifacts", receipt_id, &["read"]).await;
    grant_resource(
        &pool,
        &ua_a,
        "extraction_runs",
        0,
        &["create", "read", "update"],
    )
    .await;
    grant_resource(&pool, &ua_a, "content_fragments", 0, &["create", "read"]).await;
    grant_resource(&pool, &ua_a, "candidate_facts", 0, &["create", "read"]).await;
    let (s, run) = create_run(&pool, user_a, receipt_id).await;
    assert_eq!(s, 200, "{run}");
    let run_id = run["id"].as_str().unwrap().to_string();
    let (s, out) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-runs/{run_id}/execute"),
        None,
    )
    .await;
    assert_eq!(s, 200, "CSV 执行失败: {out}");
    assert_eq!(out["sourceKind"], "table", "{out}");
    assert_eq!(
        out["status"], "succeeded",
        "CSV 无失败行 ⇒ succeeded: {out}"
    );
    let fragments = out["fragments"].as_array().expect("fragments");
    assert_eq!(fragments.len(), 2, "两数据行各一片段: {out}");
    let locator = &fragments[0]["locator"];
    assert_eq!(locator["type"], "table");
    assert_eq!(locator["row"], json!(2), "数据行号含表头偏移: {locator}");
    assert!(
        locator["jsonPointer"].is_string(),
        "JSON Pointer: {locator}"
    );
    let columns = fragments[0]["columns"].as_array().expect("columns");
    assert_eq!(columns[0], "item", "列名保留: {fragments:?}");
    assert_eq!(columns[1], "amount");

    // CSV 部分失败：第 3 行列数漂移（严格列数 ⇒ 行级错误）⇒ 该行错误隔离，其余行片段保留，
    // run=partial。（平台 Document 上传白名单不含 .jsonl，部分失败用例走 CSV 列数漂移行。）
    let broken_csv = "item,amount\n尾款,3000.00\nbroken,120.50,extra\n运费,120.50\n";
    let file_id2 = upload_file(
        &pool,
        "broken.csv",
        "text/csv",
        broken_csv.as_bytes().to_vec(),
        &[user_a],
        user_a,
    )
    .await;
    grant_resource(&pool, &ua_a, "files", file_id2, &["read"]).await;
    let receipt_id2 = seed_artifact_receipt(&pool, base, file_id2, user_a).await;
    grant_resource(&pool, &ua_a, "source_artifacts", receipt_id2, &["read"]).await;
    grant_resource(
        &pool,
        &ua_a,
        "extraction_runs",
        0,
        &["create", "read", "update"],
    )
    .await;
    grant_resource(&pool, &ua_a, "content_fragments", 0, &["create", "read"]).await;
    let (s, run2) = create_run(&pool, user_a, receipt_id2).await;
    assert_eq!(s, 200, "{run2}");
    let run2_id = run2["id"].as_str().unwrap().to_string();
    let (s, out2) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-runs/{run2_id}/execute"),
        None,
    )
    .await;
    assert_eq!(s, 200, "损坏 CSV 执行失败: {out2}");
    assert_eq!(
        out2["status"], "partial",
        "部分失败 MUST 显式 partial: {out2}"
    );
    let fragments2 = out2["fragments"].as_array().expect("fragments");
    assert_eq!(
        fragments2.len(),
        2,
        "合法两行 MUST 保留（失败隔离）: {out2}"
    );
    let errors = out2["errors"].as_array().expect("errors");
    assert_eq!(errors.len(), 1, "损坏记录 MUST 恰一条错误: {out2}");
    assert_eq!(errors[0]["scope"], "line", "{errors:?}");
    assert_eq!(
        errors[0]["line"],
        json!(3),
        "错误定位到损坏记录起始行: {errors:?}"
    );
    assert!(
        !errors[0]["reason"].as_str().unwrap_or_default().is_empty(),
        "失败原因可见: {errors:?}"
    );
    // 部分失败不得以成功摘要掩盖：summary.errorCount 与错误数一致。
    assert_eq!(out2["summary"]["errorCount"], json!(1), "{out2}");

    purge(&pool, base).await;
    pool.close().await;
}

// ── 4) OCR：sidecar 不可用 ⇒ 显式失败项，不伪造成功 ─────────────────────────────

#[tokio::test]
async fn ocr_unavailable_is_explicit_failure() {
    std::env::set_var("DEPLOY_PATH", storage_root());
    let pool = connect_test_db().await;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
        .await
        .expect("ext_cta_extract 夹具表");
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
        .await
        .expect("ext_cta_source 夹具表");
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;

    let user_a: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("非系统真实用户");
    let ua_a = setup_user(&pool, base, user_a).await;

    // PNG magic 头的最小图片字节（平台上传按扩展名/magic 放行；sidecar 未部署 ⇒ 不可用）。
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png.extend_from_slice(b"minimal-png-payload-for-extraction-test");
    let file_id = upload_file(&pool, "waybill.png", "image/png", png, &[user_a], user_a).await;
    grant_resource(&pool, &ua_a, "files", file_id, &["read"]).await;
    let receipt_id = seed_artifact_receipt(&pool, base, file_id, user_a).await;
    grant_resource(&pool, &ua_a, "source_artifacts", receipt_id, &["read"]).await;
    grant_resource(
        &pool,
        &ua_a,
        "extraction_runs",
        0,
        &["create", "read", "update"],
    )
    .await;
    grant_resource(&pool, &ua_a, "content_fragments", 0, &["create", "read"]).await;
    grant_resource(&pool, &ua_a, "candidate_facts", 0, &["create", "read"]).await;
    let (s, run) = create_run(&pool, user_a, receipt_id).await;
    assert_eq!(s, 200, "{run}");
    let run_id = run["id"].as_str().unwrap().to_string();

    let (s, out) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-runs/{run_id}/execute"),
        None,
    )
    .await;
    assert_eq!(
        s, 200,
        "OCR 不可用 MUST 仍返回运行结果（fail-visible）: {out}"
    );
    assert_eq!(out["sourceKind"], "ocr", "{out}");
    assert_eq!(out["status"], "failed", "零片段 + 有错误 ⇒ failed: {out}");
    let fragments = out["fragments"].as_array().expect("fragments");
    assert!(
        fragments.is_empty(),
        "OCR 不可用 MUST NOT 产生伪造片段: {out}"
    );
    let errors = out["errors"].as_array().expect("errors");
    assert!(!errors.is_empty(), "OCR 不可用 MUST 落显式错误项: {out}");
    assert_eq!(errors[0]["scope"], "document", "{errors:?}");
    let reason = errors[0]["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("OCR"),
        "失败原因 MUST 指明 OCR 通道: {reason}"
    );

    purge(&pool, base).await;
    pool.close().await;
}

// ── 5/6) 低置信复核 + 重复晋级：promote 必经 materialize_exchange_fact ───────────

/// 直接落一张候选行（execute 同形：CF- 码 + object timeline + ak_source=[run]），
/// 并授予调用者该行 read/update（判定时刻派生所需的直接授权面）。
async fn seed_candidate(
    pool: &PgPool,
    ua: &str,
    run_id: i64,
    file_id: i64,
    confidence: f64,
) -> i64 {
    let candidate_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO ext_cta_extract.candidate_fact
               (id, code, run_id, file_id, notice, summary, timeline, created_by_id)
           VALUES (isahl.gen_next_zuid(), 'CF-' || isahl.gen_next_zuid()::text, $1,
                   $2, $3, $4, $5, $6)
           RETURNING id"#,
    )
    .bind(run_id)
    .bind(file_id)
    .bind("候选：付款金额")
    .bind("proposed amount CNY 1,500.00")
    .bind(json!({
        "kind": "candidate-fact",
        "runId": run_id.to_string(),
        "fragmentIds": [],
        "proposed": { "kind": "amount", "amountText": "1500.00", "currency": "CNY" },
        "confidence": confidence,
        "reviewRequired": confidence < 0.8,
        "reviewStatus": "pending",
        "proposer": "rule/v1"
    }))
    .bind(1_i64)
    .fetch_one(pool)
    .await
    .expect("落候选行");
    common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("candidate_facts-{candidate_id}"),
            resource_type: "candidate_facts",
            resource_id: candidate_id,
            resource_identifier: Some("candidate_facts"),
            created_by: Some(1),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("注册候选行 OA");
    common::ngac_grants::grant_rights(
        pool,
        "candidate_facts",
        candidate_id,
        ua,
        &["read", "update"],
    )
    .await
    .expect("授予候选行 read/update");
    candidate_id
}

fn promote_body(acknowledge_low: bool) -> Value {
    json!({
        "name": "合同付款",
        "leaf": "bank",
        "occurredOn": "2026-03-15",
        "steps": [
            { "at": "2026-03-15T08:00:00+00:00", "step": 1, "label": "付款", "amount": "1500.00", "direction": "out" }
        ],
        "acknowledgeLowConfidence": acknowledge_low
    })
}

#[tokio::test]
async fn low_confidence_promotion_requires_explicit_review() {
    std::env::set_var("DEPLOY_PATH", storage_root());
    let pool = connect_test_db().await;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
        .await
        .expect("ext_cta_extract 夹具表");
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
        .await
        .expect("ext_cta_source 夹具表");
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;

    let user_a: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("非系统真实用户");
    let ua_a = setup_user(&pool, base, user_a).await;
    grant_resource(
        &pool,
        &ua_a,
        "candidate_facts",
        0,
        &["create", "read", "update"],
    )
    .await;
    grant_resource(&pool, &ua_a, "ingest_records", 0, &["create"]).await;

    let low = seed_candidate(&pool, &ua_a, base + 11, base + 12, 0.4).await;
    let high = seed_candidate(&pool, &ua_a, base + 13, base + 14, 0.95).await;

    // 低置信候选未带确认 ⇒ 400（低置信必须显式复核）。
    let (s, body) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-candidates/{low}/promote"),
        Some(promote_body(false)),
    )
    .await;
    assert_eq!(s, 400, "低置信未确认 MUST 400: {body}");
    // 带确认 ⇒ 晋级成功（经 materialize_exchange_fact）。
    let (s, ok) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-candidates/{low}/promote"),
        Some(promote_body(true)),
    )
    .await;
    assert_eq!(s, 200, "确认后晋级 MUST 200: {ok}");
    assert_eq!(ok["candidateId"], low.to_string(), "{ok}");
    assert!(ok["factId"].is_string(), "factId MUST string: {ok}");

    // 高置信候选无需确认标记。
    let (s, ok2) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-candidates/{high}/promote"),
        Some(promote_body(false)),
    )
    .await;
    assert_eq!(s, 200, "高置信 MUST 无需确认标记: {ok2}");

    // 晋级后 canonical 形状核验：dk 坐标 TX/FHC/↓_EP + timeline 数组。
    let fact_id: i64 = ok["factId"].as_str().unwrap().parse().unwrap();
    let canonical: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_stat-smt-voucher"
            WHERE id = $1
              AND dk_scene = (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL)
              AND dk_factor = (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL)
              AND dk_function = (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL)"#,
    )
    .bind(fact_id)
    .fetch_one(&pool)
    .await
    .expect("回查 canonical 形状");
    assert_eq!(canonical, 1, "晋级事实 MUST 是 canonical 行");

    purge(&pool, base).await;
    pool.close().await;
}

/// 声明式 canonicalCode：值落 canonical code；同 code 内容变化经 HTTP 追加新版本；
/// 非法字符 400；缺省行为（CAND-CF{id}）不变（由既有用例背书）。
#[tokio::test]
async fn declared_canonical_code_routes_cross_document_versions() {
    std::env::set_var("DEPLOY_PATH", storage_root());
    let pool = connect_test_db().await;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
        .await
        .expect("ext_cta_extract 夹具表");
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
        .await
        .expect("ext_cta_source 夹具表");
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;
    let declared = format!("CANON-T3-{base}");

    let user_a: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("非系统真实用户");
    let ua_a = setup_user(&pool, base, user_a).await;
    grant_resource(
        &pool,
        &ua_a,
        "candidate_facts",
        0,
        &["create", "read", "update"],
    )
    .await;
    grant_resource(&pool, &ua_a, "ingest_records", 0, &["create"]).await;

    let first = seed_candidate(&pool, &ua_a, base + 21, base + 22, 0.95).await;
    let second = seed_candidate(&pool, &ua_a, base + 23, base + 24, 0.95).await;

    // 非法声明（空格）⇒ 400。
    let mut bad = promote_body(false);
    bad["canonicalCode"] = json!("非法 编码!");
    let (s, body) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-candidates/{first}/promote"),
        Some(bad),
    )
    .await;
    assert_eq!(s, 400, "非法 canonicalCode MUST 400: {body}");

    // 声明值 ⇒ canonical code = 声明值。
    let mut body1 = promote_body(false);
    body1["canonicalCode"] = json!(declared);
    let (s, ok1) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-candidates/{first}/promote"),
        Some(body1),
    )
    .await;
    assert_eq!(s, 200, "{ok1}");
    let rows1: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_stat-smt-voucher" WHERE code = $1"#,
    )
    .bind(&declared)
    .fetch_one(&pool)
    .await
    .expect("回查声明 code 行数");
    assert_eq!(rows1, 1, "声明 code MUST 落 canonical 行");

    // 同声明 code 的第二文档候选（不同金额）⇒ HTTP 追加新版本（两行同 code）。
    let mut body2 = promote_body(false);
    body2["canonicalCode"] = json!(declared);
    body2["steps"][0]["amount"] = json!("999.00");
    let (s, ok2) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-candidates/{second}/promote"),
        Some(body2),
    )
    .await;
    assert_eq!(s, 200, "第二文档同 code 晋级 MUST 200（追加版本）: {ok2}");
    let rows2: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_stat-smt-voucher" WHERE code = $1"#,
    )
    .bind(&declared)
    .fetch_one(&pool)
    .await
    .expect("回查版本行数");
    assert_eq!(
        rows2, 2,
        "同 code 内容变化 MUST 追加新版本（跨文档矛盾可配对）"
    );
    assert_ne!(ok1["factId"], ok2["factId"], "两版本是不同行（旧行保留）");

    // 自清理（本用例独占 code 前缀）。
    sqlx::query(r#"DELETE FROM isahl."zc_id_stat-smt-voucher" WHERE code = $1"#)
        .bind(&declared)
        .execute(&pool)
        .await
        .expect("清理声明 code 夹具");
    purge(&pool, base).await;
    pool.close().await;
}

#[tokio::test]
async fn duplicate_promotion_is_idempotent_and_auditable() {
    std::env::set_var("DEPLOY_PATH", storage_root());
    let pool = connect_test_db().await;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
        .await
        .expect("ext_cta_extract 夹具表");
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
        .await
        .expect("ext_cta_source 夹具表");
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;

    let user_a: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("非系统真实用户");
    let ua_a = setup_user(&pool, base, user_a).await;
    grant_resource(
        &pool,
        &ua_a,
        "candidate_facts",
        0,
        &["create", "read", "update"],
    )
    .await;
    grant_resource(&pool, &ua_a, "ingest_records", 0, &["create"]).await;

    let candidate = seed_candidate(&pool, &ua_a, base + 21, base + 22, 0.95).await;
    let (s, first) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-candidates/{candidate}/promote"),
        Some(promote_body(false)),
    )
    .await;
    assert_eq!(s, 200, "{first}");
    let fact_id = first["factId"].as_str().unwrap().to_string();

    // 重复晋级 ⇒ 409（错误消息携带既有 factId，可审计）且事实行数不增。
    let (s, second) = call(
        &pool,
        user_a,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-candidates/{candidate}/promote"),
        Some(promote_body(false)),
    )
    .await;
    assert_eq!(s, 409, "重复晋级 MUST 409: {second}");
    assert!(
        second["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&fact_id),
        "409 消息 MUST 携带既有事实 id: {second}"
    );
    let fact_rows: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_stat-smt-voucher" WHERE code = $1"#,
    )
    .bind(format!("CAND-CF{candidate}"))
    .fetch_one(&pool)
    .await
    .expect("回查事实行数");
    assert_eq!(fact_rows, 1, "同 candidate 幂等键 MUST 只有一行事实");

    // 未授权用户 promote ⇒ 404（候选不可见，不泄露存在性）。
    let user_b: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("第二个非系统用户");
    assert_ne!(user_a, user_b);
    let _ua_b = setup_user(&pool, base, user_b).await;
    let (s, _) = call(
        &pool,
        user_b,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-candidates/{candidate}/promote"),
        Some(promote_body(false)),
    )
    .await;
    assert_eq!(s, 404, "未授权用户 MUST 404");

    // 候选行晋级后 reviewStatus=promoted + factId 回写（可审计）。
    let timeline: Value =
        sqlx::query_scalar(r#"SELECT timeline FROM ext_cta_extract.candidate_fact WHERE id = $1"#)
            .bind(candidate)
            .fetch_one(&pool)
            .await
            .expect("回查候选 timeline");
    assert_eq!(timeline["reviewStatus"], "promoted", "{timeline}");
    assert_eq!(timeline["factId"], json!(fact_id), "{timeline}");

    purge(&pool, base).await;
    pool.close().await;
}

// ── 7) 授权：未授权用户创建/候选清单全 404/空集 ─────────────────────────────────

#[tokio::test]
async fn unauthorized_users_cannot_create_or_read_candidates() {
    std::env::set_var("DEPLOY_PATH", storage_root());
    let pool = connect_test_db().await;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
        .await
        .expect("ext_cta_extract 夹具表");
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
        .await
        .expect("ext_cta_source 夹具表");
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;

    let (user_a, user_b): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id LIMIT 1),
                (SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id DESC LIMIT 1)",
    )
    .fetch_one(&pool)
    .await
    .expect("两个非系统真实用户");
    let ua_a = setup_user(&pool, base, user_a).await;
    let _ua_b = setup_user(&pool, base, user_b).await;

    let file_id = upload_file(
        &pool,
        "private.txt",
        "text/plain",
        TEXT_BODY.as_bytes().to_vec(),
        &[user_a],
        user_a,
    )
    .await;
    grant_resource(&pool, &ua_a, "files", file_id, &["read"]).await;
    let receipt_id = seed_artifact_receipt(&pool, base, file_id, user_a).await;
    grant_resource(&pool, &ua_a, "source_artifacts", receipt_id, &["read"]).await;
    grant_resource(&pool, &ua_a, "extraction_runs", 0, &["create", "read"]).await;

    // B 对原件无授权 ⇒ 创建运行 404（不泄露回执存在性）。
    let (s, _) = call(
        &pool,
        user_b,
        Method::POST,
        "/service/exchange-ingest/extraction-runs",
        Some(json!({ "artifactId": receipt_id.to_string() })),
    )
    .await;
    assert_eq!(s, 404, "未授权用户创建运行 MUST 404");
    // 不存在的回执同样 404。
    let (s, _) = call(
        &pool,
        user_a,
        Method::POST,
        "/service/exchange-ingest/extraction-runs",
        Some(json!({ "artifactId": (base + 999).to_string() })),
    )
    .await;
    assert_eq!(s, 404, "不存在的回执 MUST 404");

    // A 正常创建 + B 无法读取其候选清单（candidate_facts 不可见 ⇒ 404）。
    let (s, run) = create_run(&pool, user_a, receipt_id).await;
    assert_eq!(s, 200, "{run}");
    let run_id = run["id"].as_str().unwrap().to_string();
    let (s, _) = call(
        &pool,
        user_b,
        Method::GET,
        &format!("/service/exchange-ingest/extraction-runs/{run_id}/candidates"),
        None,
    )
    .await;
    assert_eq!(s, 404, "未授权用户候选清单 MUST 404");

    purge(&pool, base).await;
    pool.close().await;
}

// ── 8) 文档 adapter：生成/应用/幂等/低置信门禁 + 批量抽取 ───────────────────────

#[tokio::test]
async fn document_adapter_apply_replays_and_batch_skips_succeeded_runs() {
    std::env::set_var("DEPLOY_PATH", storage_root());
    let pool = connect_test_db().await;
    alioth_service_exchange_ingest::ext_schema::ensure_ext_cta_extract_schema(&pool)
        .await
        .expect("ext_cta_extract 夹具表");
    alioth_service_exchange_source::ext_schema::ensure_ext_cta_source_schema(&pool)
        .await
        .expect("ext_cta_source 夹具表");
    let _serial = SERIAL.lock().await;
    let base = run_base();
    purge(&pool, base).await;

    let user: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.auth_users WHERE id <> 1 ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("非系统真实用户");
    let ua = setup_user(&pool, base, user).await;
    let body = "交易日：2025-07-23\n小写金额：1979192.85\n流水号：1562025072303352";
    let file_id = upload_file(
        &pool,
        &format!("receipt-{base}.txt"),
        "text/plain",
        body.as_bytes().to_vec(),
        &[user],
        user,
    )
    .await;
    grant_resource(&pool, &ua, "files", file_id, &["read"]).await;
    let receipt_id = seed_artifact_receipt(&pool, base, file_id, user).await;
    grant_resource(&pool, &ua, "source_artifacts", receipt_id, &["read"]).await;
    grant_resource(
        &pool,
        &ua,
        "extraction_runs",
        0,
        &["create", "read", "update"],
    )
    .await;
    grant_resource(&pool, &ua, "content_fragments", 0, &["create", "read"]).await;
    grant_resource(
        &pool,
        &ua,
        "candidate_facts",
        0,
        &["create", "read", "update"],
    )
    .await;
    grant_resource(&pool, &ua, "ingest_records", 0, &["create"]).await;

    let (s, run) = create_run(&pool, user, receipt_id).await;
    assert_eq!(s, 200, "创建运行失败: {run}");
    let run_id = run["id"].as_str().unwrap().to_string();
    let (s, executed) = call(
        &pool,
        user,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-runs/{run_id}/execute"),
        None,
    )
    .await;
    assert_eq!(s, 200, "执行失败: {executed}");
    assert_eq!(executed["sourceKind"], "text", "{executed}");
    assert!(
        executed["summary"]["fragmentCount"].as_u64().unwrap_or(0) >= 3,
        "片段计数: {executed}"
    );

    let adapter = json!({
        "schema": "document-adapter/v1",
        "docType": "bank_receipt",
        "format": "text",
        "fields": [
            {
                "tgt": "paidAt",
                "type": "date",
                "locator": { "kind": "label", "label": "交易日" },
                "ops": ["cast:date"]
            },
            {
                "tgt": "amount",
                "type": "number",
                "locator": { "kind": "label", "label": "小写金额" },
                "ops": ["trim", "cast:number"]
            },
            {
                "tgt": "receiptNo",
                "locator": { "kind": "line_regex", "pattern": "流水号[:：]\\s*(?P<value>[0-9]+)" },
                "ops": []
            }
        ],
        "confidence": 0.9
    });
    let apply_uri =
        format!("/service/exchange-ingest/extraction-runs/{run_id}/document-adapter/apply");
    let (s, applied) = call(
        &pool,
        user,
        Method::POST,
        &apply_uri,
        Some(json!({ "adapter": adapter })),
    )
    .await;
    assert_eq!(s, 200, "adapter apply 失败: {applied}");
    assert_eq!(applied["replayed"], json!(false));
    let candidate_ids = applied["candidateIds"].as_array().expect("candidateIds");
    assert_eq!(candidate_ids.len(), 3, "{applied}");
    assert!(candidate_ids.iter().all(|id| id.is_string()));
    assert_eq!(applied["applied"].as_array().unwrap().len(), 3);

    // 同 adapter 重放：返回既有候选，不重复插行。
    let (s, replayed) = call(
        &pool,
        user,
        Method::POST,
        &apply_uri,
        Some(json!({ "adapter": adapter })),
    )
    .await;
    assert_eq!(s, 200, "{replayed}");
    assert_eq!(replayed["replayed"], json!(true));
    assert_eq!(replayed["candidateIds"], applied["candidateIds"]);
    let run_id_i64: i64 = run_id.parse().unwrap();
    let cf_rows: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM ext_cta_extract.candidate_fact
            WHERE run_id = $1 AND timeline->>'proposer' = 'document-adapter/v1'"#,
    )
    .bind(run_id_i64)
    .fetch_one(&pool)
    .await
    .expect("回查 adapter 候选行数");
    assert_eq!(cf_rows, 3, "重放 MUST NOT 重复插候选");
    // 候选隔离：dk_* 全 NULL + object timeline ⇒ 不进入 canonical 读径。
    let isolated: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM ext_cta_extract.candidate_fact
            WHERE run_id = $1 AND timeline->>'proposer' = 'document-adapter/v1'
              AND jsonb_typeof(timeline) = 'object'"#,
    )
    .bind(run_id_i64)
    .fetch_one(&pool)
    .await
    .expect("回查 adapter 候选隔离形状");
    assert_eq!(isolated, 3, "adapter 候选 MUST 保持非 canonical 形状");
    // adapter 状态落在顶层 meta（不被 persist_extraction 的 extraction 整块覆盖）。
    let meta: Value =
        sqlx::query_scalar(r#"SELECT meta FROM ext_cta_extract.extraction_run WHERE id = $1"#)
            .bind(run_id_i64)
            .fetch_one(&pool)
            .await
            .expect("回查运行 meta");
    assert!(
        meta["documentAdapter"]["adapterHash"].is_string(),
        "顶层 meta.documentAdapter.adapterHash MUST 存在: {meta}"
    );
    assert!(
        meta["extraction"].get("documentAdapter").is_none(),
        "adapter 状态 MUST NOT 放在 extraction 块（会被整块覆盖）: {meta}"
    );
    assert_eq!(
        meta["documentAdapter"]["fragmentIds"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or_default(),
        executed["summary"]["fragmentCount"].as_u64().unwrap_or(0) as usize,
        "adapter fragmentIds MUST 收敛到当前抽取版本: {meta}"
    );

    // adapter 候选可走既有 promote 晋级（document-field 只是另一种候选 kind）。
    let promote_id = candidate_ids[0].as_str().unwrap();
    let (s, promoted) = call(
        &pool,
        user,
        Method::POST,
        &format!("/service/exchange-ingest/extraction-candidates/{promote_id}/promote"),
        Some(json!({
            "occurredOn": "2025-07-23",
            "leaf": "bank",
            "steps": [{ "at": "2025-07-23T00:00:00Z", "step": 1, "amount": "1979192.85", "direction": "out" }],
            "name": "adapter candidate"
        })),
    )
    .await;
    assert_eq!(s, 200, "adapter 候选晋级失败: {promoted}");
    assert!(
        promoted["factId"].is_string(),
        "晋级 MUST 返回正式事实 id: {promoted}"
    );

    // 低置信门禁：不同 docType（新 hash）+ confidence 0.5，未确认 ⇒ 400；确认 ⇒ 200。
    let low_adapter = json!({
        "schema": "document-adapter/v1",
        "docType": "bank_receipt_low",
        "format": "text",
        "fields": [
            {
                "tgt": "paidAt",
                "type": "date",
                "locator": { "kind": "label", "label": "交易日" },
                "ops": ["cast:date"]
            }
        ],
        "confidence": 0.5
    });
    let (s, _) = call(
        &pool,
        user,
        Method::POST,
        &apply_uri,
        Some(json!({ "adapter": low_adapter })),
    )
    .await;
    assert_eq!(s, 400, "低置信未确认 MUST 400");
    let (s, acked) = call(
        &pool,
        user,
        Method::POST,
        &apply_uri,
        Some(json!({ "adapter": low_adapter, "acknowledgeLowConfidence": true })),
    )
    .await;
    assert_eq!(s, 200, "低置信确认后应成功: {acked}");
    assert_eq!(acked["applied"].as_array().unwrap().len(), 1);

    // 批量：同一原件已有成功 run ⇒ skip。
    let (s, batch) = call(
        &pool,
        user,
        Method::POST,
        "/service/exchange-ingest/extraction-batches",
        Some(json!({ "artifactIds": [receipt_id.to_string()] })),
    )
    .await;
    assert_eq!(s, 200, "批量失败: {batch}");
    assert_eq!(batch["skipped"].as_array().unwrap().len(), 1);
    assert!(batch["runs"].as_array().unwrap().is_empty());
    assert!(batch["failures"].as_array().unwrap().is_empty());
    assert!(
        batch["skipped"][0]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("sha256="),
        "skip 依据 MUST 带内容哈希: {batch}"
    );

    // 批量部分失败：一个有效新原件 + 一个不存在回执 ⇒ 1 run + 1 failure。
    let file2 = upload_file(
        &pool,
        &format!("receipt2-{base}.txt"),
        "text/plain",
        body.as_bytes().to_vec(),
        &[user],
        user,
    )
    .await;
    grant_resource(&pool, &ua, "files", file2, &["read"]).await;
    let receipt2 = seed_artifact_receipt(&pool, base + 1, file2, user).await;
    grant_resource(&pool, &ua, "source_artifacts", receipt2, &["read"]).await;
    let (s, partial) = call(
        &pool,
        user,
        Method::POST,
        "/service/exchange-ingest/extraction-batches",
        Some(json!({ "artifactIds": [receipt2.to_string(), (base + 999).to_string()] })),
    )
    .await;
    assert_eq!(s, 200, "批量部分失败应返回 200 回执: {partial}");
    assert_eq!(partial["runs"].as_array().unwrap().len(), 1, "{partial}");
    assert_eq!(
        partial["failures"].as_array().unwrap().len(),
        1,
        "{partial}"
    );
    assert!(partial["skipped"].as_array().unwrap().is_empty());

    purge(&pool, base).await;
    purge(&pool, base + 1).await;
    pool.close().await;
}
