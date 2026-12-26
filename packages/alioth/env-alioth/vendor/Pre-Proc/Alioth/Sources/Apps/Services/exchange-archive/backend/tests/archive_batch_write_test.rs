//! 归档批次叶表写径（change `fix-archive-batch-leaf-write-path`）。
//!
//! 契约：`POST/PUT/DELETE /archive-batches` 落 `isahl."zc_id_stor-ctn-fold"`（MUST NOT 写父表
//! `zc_id_stor-data`）；创建要求 `code` 与名称，活动行内编码唯一（409 且无残留）；批次清单
//! 不混入库房等兄弟叶的行。

mod support;

use actix_web::http::Method;
use common::context::RequestContext;
use serde_json::{json, Value};
use sqlx::PgPool;
use support::*;

const BASE_URI: &str = "/service/exchange-archive/archive-batches";

fn code(base: i64, tag: &str) -> String {
    format!("{}{tag}", batch_write_prefix(base))
}

async fn create_batch(pool: &PgPool, ctx: RequestContext, body: Value) -> (u16, Value) {
    call_json(pool, ctx, Method::POST, BASE_URI, Some(body)).await
}

fn id_of(body: &Value) -> String {
    body["id"]
        .as_str()
        .unwrap_or_else(|| panic!("创建响应 MUST 含字符串 id：{body}"))
        .to_string()
}

/// 编码在 `zc_id_stor-data` 继承树内的全部物理落点（tableoid）。
async fn leaves_of_code(pool: &PgPool, code: &str) -> Vec<String> {
    sqlx::query_scalar::<_, String>(
        r#"SELECT tableoid::regclass::text FROM isahl."zc_id_stor-data" WHERE code = $1"#,
    )
    .bind(code)
    .fetch_all(pool)
    .await
    .expect("回查编码落点")
}

/// 批次行的物理落点（tableoid）与本体坐标（`JA/GFA/↓_KA`）。
async fn batch_leaf_facts(pool: &PgPool, code: &str) -> (String, String) {
    sqlx::query_as::<_, (String, String)>(
        r#"SELECT b.tableoid::regclass::text,
                  s.code || '/' || f.code || '/' || n.code
             FROM isahl."zc_id_stor-ctn-fold" b
             JOIN isahl.zc_id_scene s ON s.id = b.dk_scene
             JOIN isahl.zc_id_factor f ON f.id = b.dk_factor
             JOIN isahl.zc_id_function n ON n.id = b.dk_function
            WHERE b.code = $1 AND b.deleted_at IS NULL"#,
    )
    .bind(code)
    .fetch_one(pool)
    .await
    .expect("批次行 MUST 落在容器-文件夹叶")
}

/// 批次行 `url` 列的原文（载荷字段 `path` 的落列）。
async fn landed_path(pool: &PgPool, code: &str) -> Option<String> {
    sqlx::query_scalar(
        r#"SELECT url FROM isahl."zc_id_stor-ctn-fold"
            WHERE code = $1 AND deleted_at IS NULL"#,
    )
    .bind(code)
    .fetch_one(pool)
    .await
    .expect("回查 path 落列")
}

async fn live_rows(pool: &PgPool, code: &str) -> i64 {
    sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_stor-ctn-fold"
            WHERE code = $1 AND deleted_at IS NULL"#,
    )
    .bind(code)
    .fetch_one(pool)
    .await
    .expect("回查活动批次行")
}

async fn name_of(pool: &PgPool, id: &str) -> Option<String> {
    sqlx::query_scalar(
        r#"SELECT notice FROM isahl."zc_id_stor-ctn-fold"
            WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(id.parse::<i64>().expect("id 为数值"))
    .fetch_one(pool)
    .await
    .expect("回查批次名称")
}

#[tokio::test]
async fn create_update_and_soft_delete_land_on_batch_leaf() {
    run_isolated(|pool, base| async move {
        let user = attach_admin(&pool, base + 900).await;
        let ctx = ctx_for(user, false);
        let code = code(base, "A");
        let pointer = "file:///tmp/m38-batch.tar?token=canary";
        let (status, body) = create_batch(
            &pool,
            ctx.clone(),
            json!({
                "code": code,
                "name": "M38 写径批次",
                "path": pointer,
                "configId": "2533274790395904011",
                "capacity": 7,
                "attachments": ["2533274790395904061"],
            }),
        )
        .await;
        assert_eq!(status, 201, "{body}");
        assert_eq!(body["code"], json!(code));
        assert_eq!(body["name"], json!("M38 写径批次"));
        assert_eq!(body["capacity"], json!("7"));
        assert_eq!(body["configId"], json!("2533274790395904011"));
        assert_eq!(body["attachments"], json!(["2533274790395904061"]));
        assert!(
            !body.to_string().contains("canary"),
            "path 原文不得进入 DTO：{body}"
        );
        let id = id_of(&body);

        let leaves = leaves_of_code(&pool, &code).await;
        assert_eq!(leaves.len(), 1, "编码 MUST 只落一行：{leaves:?}");
        assert!(
            leaves[0].contains("zc_id_stor-ctn-fold"),
            "批次行 MUST 落容器-文件夹叶：{leaves:?}"
        );
        let (leaf, coords) = batch_leaf_facts(&pool, &code).await;
        assert!(leaf.contains("zc_id_stor-ctn-fold"), "{leaf}");
        assert_eq!(coords, "JA/GFA/↓_KA");
        assert_eq!(
            landed_path(&pool, &code).await.as_deref(),
            Some(pointer),
            "载荷 path MUST 原文落继承列 url"
        );

        let list = get_json(&pool, &format!("{BASE_URI}?search={code}")).await;
        assert_eq!(list["data"]["total"], json!(1), "{list}");
        assert_eq!(list["data"]["items"][0]["id"], json!(id));

        // 更新：保留自身编码放行；未传字段保留；载荷 `path` 落列且不外泄。
        let moved = "file:///tmp/m38-batch.tar?token=canary-2";
        let (status, body) = call_json(
            &pool,
            ctx.clone(),
            Method::PUT,
            &format!("{BASE_URI}/{id}"),
            Some(json!({
                "code": code,
                "name": "M38 写径批次（改）",
                "path": moved,
                "capacity": 9,
            })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["data"]["name"], json!("M38 写径批次（改）"));
        assert_eq!(body["data"]["capacity"], json!("9"));
        assert_eq!(
            body["data"]["configId"],
            json!("2533274790395904011"),
            "未传字段 MUST 保留：{body}"
        );
        assert!(
            !body.to_string().contains("canary"),
            "path 原文不得进入 DTO：{body}"
        );
        assert_eq!(
            landed_path(&pool, &code).await.as_deref(),
            Some(moved),
            "更新载荷 path MUST 落继承列 url"
        );

        let (status, body) = call_json(
            &pool,
            ctx.clone(),
            Method::DELETE,
            &format!("{BASE_URI}/{id}"),
            None,
        )
        .await;
        assert_eq!(status, 204, "软删 MUST 204：{body}");
        let gone = get_json(&pool, &format!("{BASE_URI}/{id}")).await;
        assert_eq!(
            gone["code"],
            json!("NOT_FOUND"),
            "软删后 MUST 不可读：{gone}"
        );
        assert_eq!(live_rows(&pool, &code).await, 0, "删除 MUST 软删批次行");
    })
    .await;
}

#[tokio::test]
async fn create_rejects_missing_fields_duplicate_code_and_scenario_partition() {
    run_isolated(|pool, base| async move {
        let ctx = ctx_real(&pool, true).await;
        let code = code(base, "B");
        for (label, body) in [
            ("缺 code", json!({"name": "无编码批次"})),
            ("缺名称", json!({"code": code})),
            ("空白编码", json!({"code": "  ", "name": "空白编码批次"})),
            (
                "C4D- 分区",
                json!({"code": "C4D-ARC-M38-NEG", "name": "想定分区批次"}),
            ),
        ] {
            let (status, out) = create_batch(&pool, ctx.clone(), body).await;
            assert_eq!(status, 400, "{label} MUST 400（实际 {status}: {out}）");
        }
        assert!(
            leaves_of_code(&pool, "C4D-ARC-M38-NEG").await.is_empty(),
            "被拒请求 MUST NOT 落行"
        );

        let (status, body) = create_batch(
            &pool,
            ctx.clone(),
            json!({"code": code, "name": "首个批次"}),
        )
        .await;
        assert_eq!(status, 201, "{body}");
        let (status, body) = create_batch(
            &pool,
            ctx.clone(),
            json!({"code": code, "name": "重复编码批次"}),
        )
        .await;
        assert_eq!(status, 409, "重复编码 MUST 409：{body}");
        assert_eq!(body["code"], json!("CONFLICT"), "{body}");
        assert!(
            body["message"].to_string().contains(&code),
            "冲突文案 MUST 点名编码：{body}"
        );
        assert_eq!(live_rows(&pool, &code).await, 1, "冲突 MUST NOT 落行");
    })
    .await;
}

#[tokio::test]
async fn update_rejects_code_taken_by_another_batch_but_allows_own_code() {
    run_isolated(|pool, base| async move {
        let user = attach_admin(&pool, base + 901).await;
        let ctx = ctx_for(user, false);
        let (code_a, code_b) = (code(base, "C1"), code(base, "C2"));
        let (status, _) = create_batch(
            &pool,
            ctx.clone(),
            json!({"code": code_a, "name": "批次甲"}),
        )
        .await;
        assert_eq!(status, 201);
        let (status, body) = create_batch(
            &pool,
            ctx.clone(),
            json!({"code": code_b, "name": "批次乙"}),
        )
        .await;
        assert_eq!(status, 201, "{body}");
        let id_b = id_of(&body);
        let uri_b = format!("{BASE_URI}/{id_b}");

        let (status, body) = call_json(
            &pool,
            ctx.clone(),
            Method::PUT,
            &uri_b,
            Some(json!({"code": code_a})),
        )
        .await;
        assert_eq!(status, 409, "改成他人编码 MUST 409：{body}");
        assert_eq!(
            name_of(&pool, &id_b).await.as_deref(),
            Some("批次乙"),
            "拒绝 MUST NOT 改写批次乙"
        );

        let (status, body) = call_json(
            &pool,
            ctx.clone(),
            Method::PUT,
            &uri_b,
            Some(json!({"name": "批次乙（改名）"})),
        )
        .await;
        assert_eq!(status, 200, "不带编码的更新 MUST 放行：{body}");
        assert_eq!(body["data"]["code"], json!(code_b), "编码 MUST 不变");

        let (status, body) = call_json(
            &pool,
            ctx.clone(),
            Method::PUT,
            &uri_b,
            Some(json!({"code": code_b})),
        )
        .await;
        assert_eq!(status, 200, "保留自身编码 MUST 放行：{body}");
        assert_eq!(body["data"]["name"], json!("批次乙（改名）"));
    })
    .await;
}

#[tokio::test]
async fn batch_list_excludes_sibling_leaf_rows() {
    run_isolated(|pool, base| async move {
        let ctx = ctx_real(&pool, true).await;
        let code = code(base, "D");
        // 库房叶（`zc_id_stor-data` 的兄弟叶）：旧父表读径会把它并入批次清单。
        let vault = base + 6;
        insert_vault_url(&pool, vault, "file:///tmp/m38-sibling.tar", Some(1)).await;
        let (status, body) = create_batch(
            &pool,
            ctx,
            json!({"code": code, "name": "M38-ARC-SIB 批次"}),
        )
        .await;
        assert_eq!(status, 201, "{body}");
        let id = id_of(&body);

        let list = get_json(&pool, &format!("{BASE_URI}?search=M38-ARC-SIB")).await;
        assert_eq!(
            list["data"]["total"],
            json!(1),
            "批次清单 MUST 只含批次行：{list}"
        );
        assert_eq!(list["data"]["items"][0]["id"], json!(id));

        let vault_list = get_json(&pool, &format!("{BASE_URI}?search=M38-ARC-VAULT-{vault}")).await;
        assert_eq!(
            vault_list["data"]["total"],
            json!(0),
            "库房行 MUST NOT 出现在批次清单：{vault_list}"
        );
    })
    .await;
}
