//! 实例附件 — `POST|GET /approval-instances/{id}/attachments` + approve 意见附件集成测试
//!
//! 覆盖（`openspec/changes/add-approval-attachments` :: instance-attachment-actions /
//! opinion-attachments）：
//! - 上传引用（POST）→ 列表投影（GET，name/size/uploader/time）→ 摘除（DELETE；
//!   非上传者 403 / 上传者成功）
//! - approve 带 attachment_ids → 意见行 ak_attachment 落数组
//! - instance detail 历史投影 attachments
//! - 悬空 file_id → 400 且意见行不落
//!
//! 共享库 ⇒ 串行：`cargo test --test attachment_test -- --test-threads=1`

mod common;

use ::common::testing::connect_test_db;
use actix_web::{dev::Service, test, web, App, HttpMessage};
use approval::handlers;
use serde_json::{json, Value};
use sqlx::PgPool;

use common::{grant_user_access, setup_test_schema};

const APP: i64 = 4801; // 审批人/上传者
const OTHER: i64 = 4802; // 非上传者（持 approve 集合权）

/// 单节点流程 + 实例（suspend_resume_test 同形最简夹具）
async fn make_instance(pool: &PgPool, code: &str, operator: i64) -> i64 {
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool.clone(), ("JC", "FTA", "↑_NA"))
            .await
            .unwrap();
    let flow_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_proc-approve" (id, notice, code, comments, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, 'test', 1, $3, $4, $5)
           RETURNING id"#,
    )
    .bind(code)
    .bind(code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    let (even_dk_scene, even_dk_factor, even_dk_function) =
        ontology_binding::resolve(&pool.clone(), ("JC", "FTA", "↑_NA"))
            .await
            .unwrap();
    let template_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_appr-process"
                   (notice, created_by_id, code, comments, _t_, dk_scene, dk_factor, dk_function)
           VALUES ($1, 1, $1, $1, 'flow-context', $2, $3, $4)
           RETURNING id"#,
    )
    .bind(code)
    .bind(even_dk_scene)
    .bind(even_dk_factor)
    .bind(even_dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
        .await
        .unwrap();
    let op_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-approve" (notice, code, created_by_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES ($1, $1, 1, '实现', '范例', $2, $3, $4) RETURNING id"#,
    )
    .bind(code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_operation_rr_event (id, ref_left, ref_right, created_by_id)
           VALUES (isahl.gen_next_uid(329), $1, $2, 1)"#,
    )
    .bind(op_id)
    .bind(template_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_process_rr_operation
           (id, code, ref_left, ref_right, comments, "next-ops", created_by_id)
           VALUES (isahl.gen_next_uid(494), $1, $2, $3, 'approve', '[]'::jsonb, 1)"#,
    )
    .bind(code)
    .bind(flow_id)
    .bind(op_id)
    .execute(pool)
    .await
    .unwrap();

    // 实例（tpl_id = 节点 operation 行）
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
        .await
        .unwrap();
    let instance_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-approve"
           (id, notice, code, fk_subject, fk_operator, created_by_id, tpl_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), '待审', $2, $3, $3, $3, $4, '实现', '实例', $5, $6, $7)
           RETURNING id"#,
    )
    .bind(code)
    .bind(format!("{code}-inst"))
    .bind(operator)
    .bind(op_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    let template: i64 = sqlx::query_scalar(
        r#"SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe
           WHERE oe.ref_left = $1 AND oe.deleted_at IS NULL ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(op_id)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_operation_rr_event (id, ref_left, ref_right, created_by_id)
           VALUES (isahl.gen_next_uid(329), $1, $2, 1)"#,
    )
    .bind(instance_id)
    .bind(template)
    .execute(pool)
    .await
    .unwrap();
    instance_id
}

/// 造 file 行（zc_id_file-document 最小列；返回 file id）
async fn make_file(pool: &PgPool, name: &str, size: i64) -> i64 {
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
        .await
        .unwrap();
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_file-document"
           (notice, code, qk_size, created_by_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES ($1, $1, $2, 1, '实现', '范例', $3, $4, $5)
           RETURNING id"#,
    )
    .bind(name)
    .bind(rust_decimal::Decimal::from(size))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn call(
    pool: &PgPool,
    actor: i64,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> actix_web::dev::ServiceResponse {
    let ctx = ::common::context::RequestContext::with_username(actor, "actor@test", "actor");
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(std::sync::Arc::new(
                ::common::event_bus::InMemoryEventBus::new(),
            )
                as std::sync::Arc<dyn ::common::event_bus::DomainEventBus>))
            .app_data(web::Data::new(std::sync::Arc::new(
                common::noop_messaging::NoopMessaging::default(),
            )
                as std::sync::Arc<dyn ::common::messaging::MessagingService>))
            .service(
                web::scope("/test")
                    .wrap_fn(move |req, srv| {
                        req.extensions_mut().insert(ctx.clone());
                        srv.call(req)
                    })
                    .configure(handlers::approval_attachment::register)
                    .configure(handlers::approve_reject::register)
                    .configure(handlers::instance_detail::register),
            ),
    )
    .await;
    let req = match (method, body) {
        ("POST", Some(b)) => test::TestRequest::post()
            .uri(&format!("/test{path}"))
            .set_json(b)
            .to_request(),
        ("POST", None) => test::TestRequest::post()
            .uri(&format!("/test{path}"))
            .to_request(),
        ("GET", _) => test::TestRequest::get()
            .uri(&format!("/test{path}"))
            .to_request(),
        ("DELETE", _) => test::TestRequest::delete()
            .uri(&format!("/test{path}"))
            .to_request(),
        _ => unreachable!(),
    };
    test::call_service(&app, req).await
}

async fn cleanup(pool: &PgPool, code: &str) {
    let flow: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_proc-approve" WHERE code = $1 AND deleted_at IS NULL"#,
    )
    .bind(code)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if let Some(flow_id) = flow {
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_deta-opinion" WHERE fk_list IN (SELECT id FROM isahl."zc_id_oper-approve" WHERE code = $1) OR fk_list IN (SELECT ref_right FROM isahl.zc_id_process_rr_operation WHERE ref_left = $2)"#,
            format!("{code}-inst"),
            flow_id
        );
        let ops: Vec<i64> = sqlx::query_scalar(
            r#"SELECT ref_right FROM isahl.zc_id_process_rr_operation WHERE ref_left = $1"#,
        )
        .bind(flow_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
        for op in ops {
            let _ = ::common::testing::cleanup_exec!(
                pool,
                "DELETE FROM isahl.zc_id_operation_rr_event WHERE ref_left = $1",
                op
            );
            let _ = ::common::testing::cleanup_exec!(
                pool,
                r#"DELETE FROM isahl."zc_id_oper-approve" WHERE id = $1"#,
                op
            );
            let _ = ::common::testing::cleanup_exec!(
                pool,
                r#"DELETE FROM isahl."zc_id_oper-approve" WHERE code = $1 AND tpl_id = $2"#,
                format!("{code}-inst"),
                op
            );
        }
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl.zc_id_process_rr_operation WHERE ref_left = $1"#,
            flow_id
        );
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_oper-approve" WHERE code = $1 AND tpl_id IS NULL AND code LIKE '%-inst'"#,
            format!("{code}-inst")
        );
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_proc-approve" WHERE id = $1"#,
            flow_id
        );
    }
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_file-document" WHERE code LIKE 'ATTEST-%'"#
    );
}

#[tokio::test]
async fn attachment_roundtrip_and_permission() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_user_access(&pool, APP, "approval_instances", &["approve"])
        .await
        .unwrap();
    // OTHER：角色 UA 仅持 approve（grant_user_access 挂 admin UA ⇒ 命中摘除豁免，
    // 测不到 403——withdraw_test 同款「权限过、所有权拒」路径判据）
    common::ensure_role_member(&pool, "r_att_other", OTHER)
        .await
        .unwrap();
    {
        sqlx::query(
            r#"INSERT INTO isahl_auth.ngac_object_attribute
               (id, o_name, fk_policy_class, resource_type, fk_resource, created_at)
               SELECT isahl.gen_next_zuid(), 'grant-wild-att', pc.id, '*', 0, NOW()
               FROM isahl_auth.ngac_policy_class pc
               WHERE pc.o_name = 'default'
                 AND NOT EXISTS (SELECT 1 FROM isahl_auth.ngac_object_attribute
                                 WHERE resource_type = '*' AND fk_resource = 0 AND deleted_at IS NULL)"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO isahl_auth.ngac_association
               (id, fk_user_attribute, fk_object_attribute, fk_policy_class, ak_access_rights, created_at)
               SELECT isahl.gen_next_zuid(), ua.id, oa.id, pc.id,
                      ARRAY(SELECT id FROM isahl_auth.ngac_access_right WHERE o_name = 'approve'),
                      NOW()
               FROM isahl_auth.ngac_user_attribute ua
               CROSS JOIN (SELECT id FROM isahl_auth.ngac_object_attribute
                           WHERE resource_type = '*' AND fk_resource = 0 AND deleted_at IS NULL LIMIT 1) oa
               CROSS JOIN (SELECT id FROM isahl_auth.ngac_policy_class WHERE o_name = 'default' LIMIT 1) pc
               WHERE ua.o_name = 'r_att_other' AND ua.deleted_at IS NULL
                 AND NOT EXISTS (
                     SELECT 1 FROM isahl_auth.ngac_association a
                     WHERE a.fk_user_attribute = ua.id AND a.fk_object_attribute = oa.id
                       AND a.deleted_at IS NULL
                 )"#,
        )
        .execute(&pool)
        .await
        .unwrap();
    }

    let inst = make_instance(&pool, "FLOW-ATTEST", APP).await;
    let f1 = make_file(&pool, "ATTEST-报告.pdf", 1024).await;
    let f2 = make_file(&pool, "ATTEST-附件.zip", 2048).await;

    // POST：挂引用
    let resp = call(
        &pool,
        APP,
        "POST",
        &format!("/approval-instances/{inst}/attachments"),
        Some(json!({ "file_ids": [f1.to_string(), f2.to_string()] })),
    )
    .await;
    assert!(resp.status().is_success(), "挂附件失败: {}", resp.status());

    // GET：列表投影（name/size）
    let resp = call(
        &pool,
        OTHER,
        "GET",
        &format!("/approval-instances/{inst}/attachments"),
        None,
    )
    .await;
    assert!(resp.status().is_success());
    let body: Value = test::read_body_json(resp).await;
    let arr = body["data"].as_array().unwrap();
    assert_eq!(arr.len(), 2, "两附件投影");
    assert!(
        arr.iter()
            .any(|a| a["name"] == json!("ATTEST-报告.pdf") && a["size"] == json!(1024)),
        "投影含 name/size: {arr:?}"
    );

    // DELETE：非上传者 403
    let resp = call(
        &pool,
        OTHER,
        "DELETE",
        &format!("/approval-instances/{inst}/attachments/{f1}"),
        None,
    )
    .await;
    assert_eq!(resp.status(), 403, "非上传者摘除应 403");

    // DELETE：上传者成功 → 列表收敛
    let resp = call(
        &pool,
        APP,
        "DELETE",
        &format!("/approval-instances/{inst}/attachments/{f1}"),
        None,
    )
    .await;
    assert!(resp.status().is_success(), "上传者摘除失败");
    let resp = call(
        &pool,
        APP,
        "GET",
        &format!("/approval-instances/{inst}/attachments"),
        None,
    )
    .await;
    let body: Value = test::read_body_json(resp).await;
    let arr = body["data"].as_array().unwrap();
    assert_eq!(arr.len(), 1, "摘除后剩 1");
    assert_eq!(arr[0]["fileId"].as_str(), Some(f2.to_string()).as_deref());

    cleanup(&pool, "FLOW-ATTEST").await;
}

#[tokio::test]
async fn approve_with_attachments_and_detail_projection() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_user_access(&pool, APP, "approval_instances", &["approve"])
        .await
        .unwrap();

    let inst = make_instance(&pool, "FLOW-ATTEST-B", APP).await;
    let f1 = make_file(&pool, "ATTEST-意见附件.pdf", 512).await;

    // approve 带 attachment_ids
    let resp = call(
        &pool,
        APP,
        "POST",
        &format!("/approval-instances/{inst}/approve"),
        Some(json!({ "opinion": "同意", "attachment_ids": [f1.to_string()] })),
    )
    .await;
    assert!(
        resp.status().is_success(),
        "approve 失败: {}",
        resp.status()
    );

    // 意见行 ak_attachment 落数组
    let (ak,): (Option<Vec<i64>>,) = sqlx::query_as(
        r#"SELECT ak_attachment FROM isahl."zc_id_deta-opinion"
           WHERE fk_list = $1 AND notice = '审批通过' AND deleted_at IS NULL"#,
    )
    .bind(inst)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ak, Some(vec![f1]), "意见行应承载附件数组");

    // instance detail 历史投影 attachments
    let resp = call(
        &pool,
        APP,
        "GET",
        &format!("/approval-instances/{inst}/detail"),
        None,
    )
    .await;
    assert!(resp.status().is_success());
    let body: Value = test::read_body_json(resp).await;
    let history = body["data"]["history"].as_array().unwrap();
    let found = history
        .iter()
        .flat_map(|h| h["opinions"].as_array().cloned().unwrap_or_default())
        .any(|o| {
            o["attachments"]
                .as_array()
                .map(|a| a.iter().any(|x| x["fileId"] == json!(f1.to_string())))
                .unwrap_or(false)
        });
    assert!(found, "详情投影应含意见附件: {body}");

    cleanup(&pool, "FLOW-ATTEST-B").await;
}

#[tokio::test]
async fn dangling_file_id_rejected() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_user_access(&pool, APP, "approval_instances", &["approve"])
        .await
        .unwrap();

    let inst = make_instance(&pool, "FLOW-ATTEST-C", APP).await;

    // 悬空 file_id → 400 且意见行不落
    let resp = call(
        &pool,
        APP,
        "POST",
        &format!("/approval-instances/{inst}/approve"),
        Some(json!({ "opinion": "同意", "attachment_ids": ["999999999"] })),
    )
    .await;
    assert_eq!(resp.status(), 400, "悬空附件引用应 400");
    let n: i64 =
        sqlx::query_scalar(r#"SELECT count(*) FROM isahl."zc_id_deta-opinion" WHERE fk_list = $1"#)
            .bind(inst)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(n, 0, "意见行不得落");

    // POST attachments 同判据
    let resp = call(
        &pool,
        APP,
        "POST",
        &format!("/approval-instances/{inst}/attachments"),
        Some(json!({ "file_ids": ["999999999"] })),
    )
    .await;
    assert_eq!(resp.status(), 400);

    cleanup(&pool, "FLOW-ATTEST-C").await;
}
