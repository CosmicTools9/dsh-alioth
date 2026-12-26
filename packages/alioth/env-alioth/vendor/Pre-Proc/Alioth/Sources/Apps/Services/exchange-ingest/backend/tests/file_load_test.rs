//! file job run 装载前置步集成测试（add-foundry-auto-file-import T4.2）：
//! 锚点 + endpoint roots → 白名单校验 → 全量解析 → `ext_cta_extract.file_load` 落行 → 规则映射生效；
//! 同 runRef 已装载 ⇒ 幂等跳过；白名单外路径 ⇒ 403 且零写入。
mod support;

use serde_json::{json, Value};
use sha2::Digest;
use sqlx::PgPool;

use support::{attach_admin, ctx_for, post_json, prohibit, run_isolated};

fn sha256_hex(content: &[u8]) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(content);
    hex::encode(hasher.finalize())
}

fn run_uri(job: i64) -> String {
    format!("/service/exchange-ingest/ingest-jobs/{job}/run")
}

async fn insert_endpoint(pool: &PgPool, id: i64, roots: &[String]) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prot-openapi_config"
               (id, code, notice, settings, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'GEA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_HF' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M45-FILE-ENDPOINT-{id}"))
    .bind(format!("M45 文件源 {id}"))
    .bind(json!({ "protocol": "file", "kind": "file", "auth_type": "none", "roots": roots }))
    .execute(pool)
    .await
    .expect("插入 ConnectionEndpoint 夹具");
}

async fn insert_anchor(
    pool: &PgPool,
    run_id: i64,
    endpoint_id: i64,
    rel_path: &str,
    sha256: &str,
    row_count: u64,
) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_oper-observe_prj"
               (id, code, notice, fk_subject, meta, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FRA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_HF' AND deleted_at IS NULL))"#,
    )
    .bind(run_id)
    .bind(format!("M45-FILE-ANCHOR-{run_id}"))
    .bind(format!("M45 文件锚点 {run_id}"))
    .bind(endpoint_id)
    .bind(json!({
        "scope": "file",
        "filePath": rel_path,
        "sha256": sha256,
        "mtimeUnix": 0,
        "columns": ["id", "名称"],
        "rowCount": row_count,
        "adapterSchema": "file-adapter/v1",
    }))
    .execute(pool)
    .await
    .expect("插入锚点 run 夹具");
}

fn adapter_payload() -> Value {
    json!({
        "format": "csv",
        "headerRow": 1,
        "columns": [
            { "src": "id", "tgt": "externalId", "type": "number", "ops": ["trim", "cast:number"] },
            { "src": "名称", "tgt": "name", "type": "string", "ops": ["trim"] }
        ],
        "cleaning": { "dropIfEmpty": ["name"] },
        "confidence": 0.91
    })
}

async fn insert_job(pool: &PgPool, id: i64, anchor_id: i64, endpoint_id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_oper-action_prj"
               (id, code, notice, meta, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_GG' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M45-FILE-JOB-{id}"))
    .bind(format!("M45 文件导入作业 {id}"))
    .bind(json!({
        "pipeline": {
            "steps": ["detect", "anchor", "generate", "review", "assemble", "run"],
            "runRef": anchor_id,
            "endpointId": endpoint_id,
        },
        "sourceKind": "file",
        "adapter": adapter_payload(),
    }))
    .execute(pool)
    .await
    .expect("插入 file job 夹具");
}

/// 在 job meta 上写 `fileLoad` 幂等标记（runRef + sha256 双键）。
async fn set_file_load_marker(pool: &PgPool, job: i64, run_ref: i64, sha256: &str, rows: u64) {
    sqlx::query(
        r#"UPDATE isahl."zc_id_oper-action_prj" SET meta = meta || $1::jsonb WHERE id = $2"#,
    )
    .bind(json!({ "fileLoad": { "runRef": run_ref, "sha256": sha256, "rows": rows } }))
    .bind(job)
    .execute(pool)
    .await
    .expect("写 fileLoad 幂等标记");
}

/// rhai 迁移后 expression = 脚本契约（旧文法 `target<=source|ops` + `!drop-if-empty` 已退役）。
/// 语义对齐旧夹具：externalId ← id（trim + cast:number）、name ← 名称（trim）、name 空行判脏。
const FILE_RULE_SCRIPT: &str = r#"let out = #{};
let n = ctx["名称"];
if type_of(n) == "string" { n.trim(); }
out["name"] = n;
out["externalId"] = to_number(ctx["id"]);
#{ "values": out, "drop_if_empty": ["name"] }"#;

async fn insert_rule(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_form-mapping"
               (id, code, notice, expression, active, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, TRUE, 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M45-FILE-RULE-{id}"))
    .bind(format!("M45 文件导入规则 {id}"))
    .bind(FILE_RULE_SCRIPT)
    .execute(pool)
    .await
    .expect("插入 TransformRule 夹具");
}

async fn loaded_records(pool: &PgPool, job: i64, run_ref: i64) -> Vec<(String, Value)> {
    sqlx::query_as(
        r#"SELECT code, timeline FROM ext_cta_extract.file_load
           WHERE $1 = ANY(ak_source) AND code LIKE $2 AND deleted_at IS NULL
           ORDER BY code"#,
    )
    .bind(job)
    .bind(format!("FILEADP-REC-{run_ref}-%"))
    .fetch_all(pool)
    .await
    .expect("回查装载记录")
}

async fn job_meta(pool: &PgPool, job: i64) -> Value {
    sqlx::query_scalar(r#"SELECT meta FROM isahl."zc_id_oper-action_prj" WHERE id = $1"#)
        .bind(job)
        .fetch_one(pool)
        .await
        .expect("回查 job meta")
}

/// 装载 + 映射：文件行数 = 入库行数，字段映射与清洗算子生效，meta 血缘保留。
#[tokio::test]
async fn file_job_run_loads_rows_and_applies_mapping() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let csv = "id,名称\n1, 苹果 \n2,香蕉\n3,樱桃\n";
        std::fs::write(tmp.path().join("orders.csv"), csv).unwrap();
        let sha = sha256_hex(csv.as_bytes());

        let endpoint = base + 81;
        let anchor = base + 82;
        let job = base + 83;
        let rule = base + 84;
        insert_endpoint(
            &pool,
            endpoint,
            &[tmp.path().to_string_lossy().into_owned()],
        )
        .await;
        insert_anchor(&pool, anchor, endpoint, "orders.csv", &sha, 3).await;
        insert_job(&pool, job, anchor, endpoint).await;
        insert_rule(&pool, rule).await;

        let (status, body) = post_json(&pool, ctx_for(base + 901, true), &run_uri(job)).await;
        assert_eq!(status, 200, "file job run 应成功：{body}");
        assert_eq!(body["recordsTotal"], json!(3), "{body}");
        assert_eq!(body["recordsTransformed"], json!(3), "{body}");

        let rows = loaded_records(&pool, job, anchor).await;
        assert_eq!(rows.len(), 3, "装载行数 MUST = 文件行数：{rows:?}");
        assert_eq!(rows[0].0, format!("FILEADP-REC-{anchor}-1"));
        // 映射生效：externalId 为数值、name 已 trim
        assert_eq!(
            rows[0].1["externalId"],
            json!(1),
            "列映射/类型转换生效（to_number 整数串 → i64）"
        );
        assert_eq!(rows[0].1["name"], json!("苹果"), "trim 生效");
        assert_eq!(rows[2].1["externalId"], json!(3));

        let meta = job_meta(&pool, job).await;
        assert_eq!(meta["sourceKind"], json!("file"), "meta 血缘保留：{meta}");
        assert_eq!(meta["pipeline"]["runRef"], json!(anchor));
        assert_eq!(meta["fileLoad"]["sha256"], json!(sha));
        assert_eq!(meta["fileLoad"]["rows"], json!(3));
        assert_eq!(meta["recordsTransformed"], json!(3));
    })
    .await;
}

/// 幂等：job meta 的 `fileLoad` 同时命中 runRef + sha256 ⇒ 跳过装载，不产生重复行。
#[tokio::test]
async fn file_job_run_skips_when_run_ref_and_sha_match() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let csv = "id,名称\n1, 苹果 \n2,香蕉\n";
        std::fs::write(tmp.path().join("orders.csv"), csv).unwrap();
        let sha = sha256_hex(csv.as_bytes());

        let endpoint = base + 91;
        let anchor = base + 92;
        let job = base + 93;
        let rule = base + 94;
        insert_endpoint(
            &pool,
            endpoint,
            &[tmp.path().to_string_lossy().into_owned()],
        )
        .await;
        insert_anchor(&pool, anchor, endpoint, "orders.csv", &sha, 2).await;
        insert_job(&pool, job, anchor, endpoint).await;
        insert_rule(&pool, rule).await;
        set_file_load_marker(&pool, job, anchor, &sha, 1).await;

        // 预置一条已装载记录（同 runRef 前缀 + 本 job 归属）⇒ 幂等判据命中
        sqlx::query(
            r#"INSERT INTO ext_cta_extract.file_load
                   (id, code, notice, timeline, ak_source, created_by_id, updated_by_id)
               VALUES ($1, $2, $3, $4, $5, 1, 1)"#,
        )
        .bind(base + 95)
        .bind(format!("FILEADP-REC-{anchor}-1"))
        .bind("M45 已装载记录")
        .bind(json!({ "id": "1", "名称": " 苹果 " }))
        .bind(vec![job])
        .execute(&pool)
        .await
        .expect("预置已装载记录");

        let (status, body) = post_json(&pool, ctx_for(base + 902, true), &run_uri(job)).await;
        assert_eq!(status, 200, "二次 run 应成功（幂等跳过装载）：{body}");
        assert_eq!(body["recordsTotal"], json!(1), "不得追加装载行：{body}");

        let rows = loaded_records(&pool, job, anchor).await;
        assert_eq!(rows.len(), 1, "同 runRef 记录不得重复：{rows:?}");
        assert_eq!(rows[0].1["externalId"], json!(1), "既有行仍被映射");
    })
    .await;
}

/// 同 runRef 但 sha256 变化（文件重新锚定）⇒ 视为新装载，不因旧标记跳过。
#[tokio::test]
async fn file_job_run_reloads_when_sha_changes() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let csv = "id,名称\n1, 苹果 \n2,香蕉\n";
        std::fs::write(tmp.path().join("orders.csv"), csv).unwrap();
        let sha = sha256_hex(csv.as_bytes());

        let endpoint = base + 131;
        let anchor = base + 132;
        let job = base + 133;
        let rule = base + 134;
        insert_endpoint(
            &pool,
            endpoint,
            &[tmp.path().to_string_lossy().into_owned()],
        )
        .await;
        insert_anchor(&pool, anchor, endpoint, "orders.csv", &sha, 2).await;
        insert_job(&pool, job, anchor, endpoint).await;
        insert_rule(&pool, rule).await;
        // 旧指纹标记（同 runRef、不同 sha256）⇒ 不得命中幂等
        set_file_load_marker(&pool, job, anchor, &"0".repeat(64), 1).await;
        sqlx::query(
            r#"INSERT INTO ext_cta_extract.file_load
                   (id, code, notice, timeline, ak_source, created_by_id, updated_by_id)
               VALUES ($1, $2, $3, $4, $5, 1, 1)"#,
        )
        .bind(base + 135)
        .bind(format!("FILEADP-REC-{anchor}-OLD"))
        .bind("M45 旧指纹记录")
        .bind(json!({ "id": "9", "名称": "旧行" }))
        .bind(vec![job])
        .execute(&pool)
        .await
        .expect("预置旧指纹记录");

        let (status, body) = post_json(&pool, ctx_for(base + 904, true), &run_uri(job)).await;
        assert_eq!(status, 200, "sha 变化后应重新装载：{body}");
        assert_eq!(body["recordsTotal"], json!(3), "旧行 1 + 新装载 2：{body}");
        let rows = loaded_records(&pool, job, anchor).await;
        assert_eq!(rows.len(), 3, "新指纹行 MUST 追加：{rows:?}");
        let meta = job_meta(&pool, job).await;
        assert_eq!(meta["fileLoad"]["sha256"], json!(sha));
        assert_eq!(meta["fileLoad"]["rows"], json!(2));
    })
    .await;
}

/// P1：file 装载创建新记录，非 standalone run 缺 `ingest_records:create` ⇒ 403 且零写入。
#[tokio::test]
async fn file_job_run_requires_ingest_records_create_authorization() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let csv = "id,名称\n1, 苹果 \n";
        std::fs::write(tmp.path().join("orders.csv"), csv).unwrap();
        let sha = sha256_hex(csv.as_bytes());

        let endpoint = base + 141;
        let anchor = base + 142;
        let job = base + 143;
        let rule = base + 144;
        insert_endpoint(
            &pool,
            endpoint,
            &[tmp.path().to_string_lossy().into_owned()],
        )
        .await;
        insert_anchor(&pool, anchor, endpoint, "orders.csv", &sha, 1).await;
        insert_job(&pool, job, anchor, endpoint).await;
        insert_rule(&pool, rule).await;

        let user = attach_admin(&pool, 0).await;
        prohibit(&pool, "ingest_records", 0, &["create"]).await;

        let (status, body) = post_json(&pool, ctx_for(user, false), &run_uri(job)).await;
        assert_eq!(status, 403, "缺 ingest_records:create MUST 403：{body}");
        let rows = loaded_records(&pool, job, anchor).await;
        assert!(rows.is_empty(), "拒绝装载 MUST 零写入：{rows:?}");
    })
    .await;
}

/// 白名单逃逸：锚点 filePath 越界 ⇒ 403 且零写入（不进入业务事务）。
#[tokio::test]
async fn file_job_run_rejects_path_outside_whitelist() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let endpoint = base + 101;
        let anchor = base + 102;
        let job = base + 103;
        let rule = base + 104;
        insert_endpoint(
            &pool,
            endpoint,
            &[tmp.path().to_string_lossy().into_owned()],
        )
        .await;
        insert_anchor(&pool, anchor, endpoint, "../../etc/passwd", "deadbeef", 0).await;
        insert_job(&pool, job, anchor, endpoint).await;
        insert_rule(&pool, rule).await;

        let (status, _body) = post_json(&pool, ctx_for(base + 903, true), &run_uri(job)).await;
        assert_eq!(status, 403, "白名单外装载路径 MUST 403");
        let rows = loaded_records(&pool, job, anchor).await;
        assert!(rows.is_empty(), "失败装载 MUST 零写入：{rows:?}");
    })
    .await;
}

/// 规则按作业绑定：本作业只应用 `context.jobId` 命中自己的规则；
/// 其他作业的规则不得参与（否则跨作业串味：作业 2 的行被打上作业 1 的 `voucherDate`）。
#[tokio::test]
async fn file_job_run_applies_only_its_bound_rules() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let csv = "id,名称\n1, 苹果 \n2,香蕉\n";
        std::fs::write(tmp.path().join("orders.csv"), csv).unwrap();
        let sha = sha256_hex(csv.as_bytes());

        let endpoint = base + 91;
        let anchor = base + 92;
        let job = base + 93;
        let other_job = base + 94;
        let my_rule = base + 95;
        let foreign_rule = base + 96;
        insert_endpoint(
            &pool,
            endpoint,
            &[tmp.path().to_string_lossy().into_owned()],
        )
        .await;
        insert_anchor(&pool, anchor, endpoint, "orders.csv", &sha, 2).await;
        insert_job(&pool, job, anchor, endpoint).await;

        // 本作业规则：只映射 name
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_form-mapping"
                   (id, code, notice, expression, active, context, created_by_id, updated_by_id)
               VALUES ($1, $2, $3, $4, TRUE, $5, 1, 1)"#,
        )
        .bind(my_rule)
        .bind(format!("M45-BOUND-RULE-{my_rule}"))
        .bind("本作业规则")
        // `name<=名称|trim` 的脚本契约等价（trim 原地变异需经 let 变量）。
        .bind(
            r#"let n = ctx["名称"];
if type_of(n) == "string" { n.trim(); }
#{ "values": #{ "name": n } }"#,
        )
        .bind(json!({ "jobId": job.to_string() }))
        .execute(&pool)
        .await
        .expect("插入本作业规则");
        // 其他作业规则：若被误用会写入 externalId
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_form-mapping"
                   (id, code, notice, expression, active, context, created_by_id, updated_by_id)
               VALUES ($1, $2, $3, $4, TRUE, $5, 1, 1)"#,
        )
        .bind(foreign_rule)
        .bind(format!("M45-FOREIGN-RULE-{foreign_rule}"))
        .bind("其他作业规则")
        .bind(r#"#{ "values": #{ "externalId": to_number(ctx["id"]) } }"#)
        .bind(json!({ "jobId": other_job.to_string() }))
        .execute(&pool)
        .await
        .expect("插入其他作业规则");

        let (status, body) = post_json(&pool, ctx_for(base + 911, true), &run_uri(job)).await;
        assert_eq!(status, 200, "file job run 应成功：{body}");
        assert_eq!(
            body["rulesApplied"],
            json!(1),
            "只应用本作业绑定规则：{body}"
        );

        let rows = loaded_records(&pool, job, anchor).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1["name"], json!("苹果"), "本作业规则生效");
        assert!(
            rows[0].1.get("externalId").is_none(),
            "其他作业规则 MUST NOT 参与：{}",
            rows[0].1
        );
    })
    .await;
}

/// 脏行（`drop-if-empty` 命中）软删：不进记录清单、摘要计数 `recordsDropped`。
#[tokio::test]
async fn file_job_run_soft_deletes_drop_if_empty_rows() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        // 第 3 行名称为空 ⇒ 命中 !drop-if-empty:name
        let csv = "id,名称\n1, 苹果 \n2,\n";
        std::fs::write(tmp.path().join("orders.csv"), csv).unwrap();
        let sha = sha256_hex(csv.as_bytes());

        let endpoint = base + 97;
        let anchor = base + 98;
        let job = base + 99;
        let rule = base + 100;
        insert_endpoint(
            &pool,
            endpoint,
            &[tmp.path().to_string_lossy().into_owned()],
        )
        .await;
        insert_anchor(&pool, anchor, endpoint, "orders.csv", &sha, 2).await;
        insert_job(&pool, job, anchor, endpoint).await;
        insert_rule(&pool, rule).await;

        let (status, body) = post_json(&pool, ctx_for(base + 912, true), &run_uri(job)).await;
        assert_eq!(status, 200, "file job run 应成功：{body}");
        assert_eq!(body["recordsDropped"], json!(1), "脏行计 1：{body}");
        assert_eq!(body["recordsTransformed"], json!(1));

        // 存活记录只剩 1 条（脏行被软删）
        let alive = loaded_records(&pool, job, anchor).await;
        assert_eq!(alive.len(), 1, "脏行 MUST NOT 留在记录清单：{alive:?}");
        assert_eq!(alive[0].1["name"], json!("苹果"));

        // 脏行物理仍在但已软删（可审计）
        let dropped: i64 = sqlx::query_scalar(
            r#"SELECT count(*) FROM ext_cta_extract.file_load
                WHERE $1 = ANY(ak_source) AND deleted_at IS NOT NULL"#,
        )
        .bind(job)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(dropped, 1, "脏行应软删留痕");
    })
    .await;
}

/// 通用（未绑定）规则多条并存 ⇒ fail-closed：静默全量应用是跨作业串味的成因。
#[tokio::test]
async fn file_job_run_rejects_multiple_unbound_rules() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let csv = "id,名称\n1, 苹果 \n";
        std::fs::write(tmp.path().join("orders.csv"), csv).unwrap();
        let sha = sha256_hex(csv.as_bytes());

        // 清空通用规则后造两条（context 无 jobId）
        sqlx::query(r#"DELETE FROM isahl."zc_id_form-mapping" WHERE context->>'jobId' IS NULL"#)
            .execute(&pool)
            .await
            .unwrap();
        insert_rule(&pool, base + 101).await;
        insert_rule(&pool, base + 102).await;

        let endpoint = base + 103;
        let anchor = base + 104;
        let job = base + 105;
        insert_endpoint(
            &pool,
            endpoint,
            &[tmp.path().to_string_lossy().into_owned()],
        )
        .await;
        insert_anchor(&pool, anchor, endpoint, "orders.csv", &sha, 1).await;
        insert_job(&pool, job, anchor, endpoint).await;

        let (status, body) = post_json(&pool, ctx_for(base + 913, true), &run_uri(job)).await;
        assert_eq!(status, 400, "多条通用规则应 fail-closed：{body}");
        let msg = body.to_string();
        assert!(msg.contains("通用规则"), "错误须说明成因：{msg}");

        // 清理本次夹具
        sqlx::query(r#"DELETE FROM isahl."zc_id_form-mapping" WHERE context->>'jobId' IS NULL"#)
            .execute(&pool)
            .await
            .unwrap();
    })
    .await;
}
