//! env 配置族（`approval` 分类 → `zc_id_prot-env_config`）集成测试
//! （add-identity-verify-and-approval-config-gui）
//!
//! 覆盖：find_by_code 命中 approval 族（`_f_`/`_t_` 投影）→ update 翻转
//! settings.enabled → 再读回验证；fixture 自建自清（测试库共享，code 幂等键）。

use ::common::testing::connect_test_db;
use alioth_gateway::system_config_repo::SystemConfigRepo;
use sqlx::Row;
use system_config::{CreateSystemConfigRequest, SystemConfigRepository, UpdateSystemConfigRequest};

const CODE: &str = "approval:auto-approve";

#[tokio::test]
async fn approval_family_roundtrip() {
    let pool = connect_test_db().await;

    // fixture：确保开关行存在且带 provider 键（与模型级种子 §5/5b 同构）
    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-env_config" WHERE code = $1"#)
        .bind(CODE)
        .execute(&pool)
        .await
        .expect("clear switch row");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prot-env_config"
             (notice, code, settings, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES ('注册审批自动通过（test）', $1,
                   jsonb_build_object('enabled', false, 'provider', 'platform'), 1,
                   (SELECT id FROM isahl.zc_id_scene    WHERE code = 'JE'   AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor   WHERE code = 'GEC'  AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL))"#,
    )
    .bind(CODE)
    .execute(&pool)
    .await
    .expect("insert switch fixture");

    let repo = SystemConfigRepo::new(pool.clone());

    // 1. find_by_code 命中 approval 族，投影分类/提供商正确
    let cfg = repo
        .find_by_code(CODE)
        .await
        .expect("find_by_code")
        .expect("switch row must be found");
    assert_eq!(
        cfg._f_.as_deref(),
        Some("approval"),
        "分类 MUST 为 approval"
    );
    assert_eq!(
        cfg._t_.as_deref(),
        Some("platform"),
        "provider MUST 投影 platform"
    );
    assert_eq!(cfg.enabled, Some(false), "初始 enabled=false");

    // 2. update 翻转 enabled（GUI 编辑同路径：_f_ 必填，settings 走合并）
    let updated = repo
        .update(
            cfg.id,
            &UpdateSystemConfigRequest {
                notice: None,
                code: None,
                _f_: Some("approval".to_string()),
                _t_: Some("platform".to_string()),
                comments: None,
                credentials: None,
                settings: None,
                enabled: Some(true),
                is_default: None,
                domain_: None,
            },
            None,
        )
        .await
        .expect("update")
        .expect("updated row must be returned");
    assert_eq!(
        updated.enabled,
        Some(true),
        "update 后 enabled MUST 为 true"
    );

    // 3. 再读回：settings.enabled 持久化且 provider 键未丢
    let reread = repo
        .find_by_code(CODE)
        .await
        .expect("re-read")
        .expect("switch row must persist");
    assert_eq!(reread.enabled, Some(true), "enabled MUST 持久化");
    assert_eq!(
        reread._t_.as_deref(),
        Some("platform"),
        "update MUST NOT 丢 provider 键"
    );

    // 清理
    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-env_config" WHERE code = $1"#)
        .bind(CODE)
        .execute(&pool)
        .await
        .ok();
}

/// 运行期写径 MUST 盖章表级坐标（env 族声明 = JE/GEC/↑_DA）——
/// 历史缺陷：insert_sql 不带 dk_*，设置页新建行落 NULL（check-ontology-coords 规则 A）。
#[tokio::test]
async fn insert_stamps_declared_coords() {
    let pool = connect_test_db().await;
    let code = "approval:test-insert-coords";
    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-env_config" WHERE code = $1"#)
        .bind(code)
        .execute(&pool)
        .await
        .ok();

    SystemConfigRepo::new(pool.clone())
        .insert(
            &CreateSystemConfigRequest {
                notice: Some("坐标写径测试".to_string()),
                code: Some(code.to_string()),
                _f_: Some("approval".to_string()),
                _t_: Some("platform".to_string()),
                comments: None,
                credentials: None,
                settings: Some(serde_json::json!({})),
                enabled: false,
                is_default: false,
                domain_: None,
            },
            None,
        )
        .await
        .expect("insert config");

    let row = sqlx::query(
        r#"SELECT dk_scene, dk_factor, dk_function, _f_, _t_ FROM isahl."zc_id_prot-env_config" WHERE code = $1"#,
    )
    .bind(code)
    .fetch_one(&pool)
    .await
    .expect("select coords");
    let got: [Option<i64>; 3] = [
        row.try_get("dk_scene").unwrap(),
        row.try_get("dk_factor").unwrap(),
        row.try_get("dk_function").unwrap(),
    ];
    assert!(
        got.iter().all(Option::is_some),
        "insert MUST 盖章 dk_*: {got:?}"
    );

    let dims = sqlx::query(
        r#"SELECT (SELECT id FROM isahl.zc_id_scene    WHERE code = 'JE'   AND deleted_at IS NULL) AS s,
                  (SELECT id FROM isahl.zc_id_factor   WHERE code = 'GEC'  AND deleted_at IS NULL) AS f,
                  (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL) AS u"#,
    )
    .fetch_one(&pool)
    .await
    .expect("dims");
    assert_eq!(got[0], dims.try_get("s").unwrap());
    assert_eq!(got[1], dims.try_get("f").unwrap());
    assert_eq!(got[2], dims.try_get("u").unwrap());
    assert_eq!(
        row.try_get::<Option<String>, _>("_f_").unwrap().as_deref(),
        Some("设计"),
        "insert MUST 派生 _f_"
    );
    assert_eq!(
        row.try_get::<Option<String>, _>("_t_").unwrap().as_deref(),
        Some("实例"),
        "insert MUST 派生 _t_"
    );

    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-env_config" WHERE code = $1"#)
        .bind(code)
        .execute(&pool)
        .await
        .ok();
}

/// 存量行（历史写径落 NULL 坐标）在下一次 update 时 MUST 被回填（COALESCE，不覆盖已有值）。
#[tokio::test]
async fn update_backfills_missing_coords() {
    let pool = connect_test_db().await;
    let code = "approval:test-update-backfill";
    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-env_config" WHERE code = $1"#)
        .bind(code)
        .execute(&pool)
        .await
        .ok();
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prot-env_config"
             (notice, code, settings, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES ('坐标回填测试', $1, '{}'::jsonb, 1,
                   (SELECT id FROM isahl.zc_id_scene    WHERE code = 'JE'   AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor   WHERE code = 'GEC'  AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL))
           RETURNING id"#,
    )
    .bind(code)
    .fetch_one(&pool)
    .await
    .expect("insert coords fixture");
    // 构造历史写径状态：坐标 NULL（运行时写径曾不盖章）；UPDATE 不在叶表 INSERT 门禁扫描面内。
    sqlx::query(
        r#"UPDATE isahl."zc_id_prot-env_config"
              SET dk_scene = NULL, dk_factor = NULL, dk_function = NULL
            WHERE id = $1"#,
    )
    .bind(id)
    .execute(&pool)
    .await
    .expect("null coords fixture");

    SystemConfigRepo::new(pool.clone())
        .update(
            id,
            &UpdateSystemConfigRequest {
                notice: None,
                code: None,
                _f_: Some("approval".to_string()),
                _t_: Some("platform".to_string()),
                comments: None,
                credentials: None,
                settings: None,
                enabled: Some(true),
                is_default: None,
                domain_: None,
            },
            None,
        )
        .await
        .expect("update")
        .expect("row");

    let row = sqlx::query(
        r#"SELECT dk_scene, dk_factor, dk_function, _f_, _t_ FROM isahl."zc_id_prot-env_config" WHERE id = $1"#,
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("select coords");
    for col in ["dk_scene", "dk_factor", "dk_function"] {
        let v: Option<i64> = row.try_get(col).unwrap();
        assert!(v.is_some(), "update MUST 回填 {col}");
    }
    for col in ["_f_", "_t_"] {
        let v: Option<String> = row.try_get(col).unwrap();
        assert!(v.is_some(), "update MUST 回填 {col}");
    }

    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-env_config" WHERE code = $1"#)
        .bind(code)
        .execute(&pool)
        .await
        .ok();
}

/// 集成配置族按语义坐标写入（llm = JD/GEA/↑_HF；模型登记待
/// MC-20261111-config-family-coords-class-gaps 确认）。
#[tokio::test]
async fn insert_stamps_semantic_coords_for_integration_family() {
    let pool = connect_test_db().await;
    let code = "config:test-llm-semantic-coords";
    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-llm_config" WHERE code = $1"#)
        .bind(code)
        .execute(&pool)
        .await
        .ok();

    SystemConfigRepo::new(pool.clone())
        .insert(
            &CreateSystemConfigRequest {
                notice: Some("语义坐标测试".to_string()),
                code: Some(code.to_string()),
                _f_: Some("llm".to_string()),
                _t_: Some("openai".to_string()),
                comments: None,
                credentials: None,
                settings: Some(serde_json::json!({})),
                enabled: false,
                is_default: false,
                domain_: None,
            },
            None,
        )
        .await
        .expect("insert llm config");

    let row = sqlx::query(
        r#"SELECT s.code AS scene, f.code AS factor, u.code AS function,
                  e._f_ AS form, e._t_ AS layer
             FROM isahl."zc_id_prot-llm_config" e
             LEFT JOIN isahl.zc_id_scene s ON s.id = e.dk_scene
             LEFT JOIN isahl.zc_id_factor f ON f.id = e.dk_factor
             LEFT JOIN isahl.zc_id_function u ON u.id = e.dk_function
            WHERE e.code = $1"#,
    )
    .bind(code)
    .fetch_one(&pool)
    .await
    .expect("select semantic codes");
    for (col, want) in [("scene", "JD"), ("factor", "GEA"), ("function", "↑_HF")] {
        let got: Option<String> = row.try_get(col).unwrap();
        assert_eq!(got.as_deref(), Some(want), "{col} MUST = {want}");
    }
    for (col, want) in [("form", "设计"), ("layer", "实例")] {
        let got: Option<String> = row.try_get(col).unwrap();
        assert_eq!(
            got.as_deref(),
            Some(want),
            "{col} MUST = {want}（类列派生）"
        );
    }

    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-llm_config" WHERE code = $1"#)
        .bind(code)
        .execute(&pool)
        .await
        .ok();
}
