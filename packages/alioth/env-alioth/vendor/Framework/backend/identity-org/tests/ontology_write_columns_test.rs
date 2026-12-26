//! 自定义裸 SQL 仓储的坐标/类列写径测试（environment.rs / license.rs）。
//!
//! 断言：新建行 MUST 带实体坐标与 `derive_form_type` 派生的 `_f_/_t_`；
//! 存量行经 update MUST 回填缺失坐标/类列（COALESCE 不覆盖已有值）。

use common::testing::connect_test_db;
use crud::repository::AliothRepository;
use identity_org::models::{
    CreateBillCheckRequest, CreateEnvironmentRequest, CreateIdentityRequest, CreateLicenseRequest,
    UpdateEnvironmentRequest, UpdateIdentityRequest,
};
use identity_org::repository::{
    BillCheckRepository, EnvironmentRepository, IdentityRepository, LicenseRepository,
};
use sqlx::Row;

#[tokio::test]
async fn create_environment_stamps_coords_and_class() {
    let pool = connect_test_db().await;
    let repo = EnvironmentRepository::new(pool.clone());
    let env = repo
        .create(
            CreateEnvironmentRequest {
                name: "写径坐标测试环境".to_string(),
            },
            1,
        )
        .await
        .expect("create environment");

    let row = sqlx::query(
        r#"SELECT s.code AS scene, f.code AS factor, u.code AS function,
                  e._f_ AS form, e._t_ AS layer
             FROM isahl."zc_id_prot-env_config" e
             LEFT JOIN isahl.zc_id_scene s ON s.id = e.dk_scene
             LEFT JOIN isahl.zc_id_factor f ON f.id = e.dk_factor
             LEFT JOIN isahl.zc_id_function u ON u.id = e.dk_function
            WHERE e.id = $1"#,
    )
    .bind(env.id)
    .fetch_one(&pool)
    .await
    .expect("select env row");
    for (col, want) in [
        ("scene", "JE"),
        ("factor", "GEC"),
        ("function", "↑_DA"),
        ("form", "设计"),
        ("layer", "实例"),
    ] {
        let got: Option<String> = row.try_get(col).unwrap();
        assert_eq!(got.as_deref(), Some(want), "{col} MUST = {want}");
    }

    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-env_config" WHERE id = $1"#)
        .bind(env.id)
        .execute(&pool)
        .await
        .ok();
}

#[tokio::test]
async fn update_environment_backfills_coords_and_class() {
    let pool = connect_test_db().await;
    let repo = EnvironmentRepository::new(pool.clone());
    let id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prot-env_config"
             (notice, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES ('坐标回填测试环境', 1,
                   (SELECT id FROM isahl.zc_id_scene    WHERE code = 'JE'   AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor   WHERE code = 'GEC'  AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL))
           RETURNING id"#,
    )
    .fetch_one(&pool)
    .await
    .expect("insert fixture");
    sqlx::query(
        r#"UPDATE isahl."zc_id_prot-env_config"
              SET dk_scene = NULL, dk_factor = NULL, dk_function = NULL,
                  _f_ = NULL, _t_ = NULL
            WHERE id = $1"#,
    )
    .bind(id)
    .execute(&pool)
    .await
    .expect("null fixture columns");

    repo.update(
        id,
        UpdateEnvironmentRequest {
            name: Some("回填后环境".to_string()),
        },
        1,
    )
    .await
    .expect("update environment")
    .expect("row");

    let row = sqlx::query(
        r#"SELECT dk_scene, dk_factor, dk_function, _f_, _t_
             FROM isahl."zc_id_prot-env_config" WHERE id = $1"#,
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("select backfilled");
    for col in ["dk_scene", "dk_factor", "dk_function"] {
        let v: Option<i64> = row.try_get(col).unwrap();
        assert!(v.is_some(), "update MUST 回填 {col}");
    }
    for col in ["_f_", "_t_"] {
        let v: Option<String> = row.try_get(col).unwrap();
        assert!(v.is_some(), "update MUST 回填 {col}");
    }

    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-env_config" WHERE id = $1"#)
        .bind(id)
        .execute(&pool)
        .await
        .ok();
}

#[tokio::test]
async fn create_license_stamps_coords_and_class() {
    let pool = connect_test_db().await;
    let repo = LicenseRepository::new(pool.clone());
    let license = repo
        .create(
            CreateLicenseRequest {
                name: "写径坐标测试许可".to_string(),
                qk_qty: None,
                qk_period: None,
            },
            1,
        )
        .await
        .expect("create license");

    let row = sqlx::query(
        r#"SELECT s.code AS scene, f.code AS factor, u.code AS function,
                  e._f_ AS form, e._t_ AS layer
             FROM isahl."zc_id_prod-license-purchase" e
             LEFT JOIN isahl.zc_id_scene s ON s.id = e.dk_scene
             LEFT JOIN isahl.zc_id_factor f ON f.id = e.dk_factor
             LEFT JOIN isahl.zc_id_function u ON u.id = e.dk_function
            WHERE e.id = $1"#,
    )
    .bind(license.id)
    .fetch_one(&pool)
    .await
    .expect("select license row");
    for (col, want) in [
        ("scene", "JC"),
        ("factor", "GID"),
        ("function", "↑_DA"),
        ("form", "设计"),
        ("layer", "实例"),
    ] {
        let got: Option<String> = row.try_get(col).unwrap();
        assert_eq!(got.as_deref(), Some(want), "{col} MUST = {want}");
    }

    sqlx::query(r#"DELETE FROM isahl."zc_id_prod-license-purchase" WHERE id = $1"#)
        .bind(license.id)
        .execute(&pool)
        .await
        .ok();
}

/// 扫改代表：非 environment/license 的裸 SQL 仓储（bill_check）新建行类列非空。
#[tokio::test]
async fn create_bill_check_stamps_class() {
    let pool = connect_test_db().await;
    let repo = BillCheckRepository::new(pool.clone());
    let created = repo
        .create(
            CreateBillCheckRequest {
                code: Some("TEST-BC-COORDS".to_string()),
                notice: Some("写径类列测试对账单".to_string()),
                comments: None,
                fk_settle: None,
                fk_account: None,
                qk_amount: None,
                qk_write_off: None,
                qk_tax: None,
                sk_currency: None,
            },
            1,
        )
        .await
        .expect("create bill check");

    let row = sqlx::query(
        r#"SELECT u.code AS function, e._f_ AS form, e._t_ AS layer
             FROM isahl."zc_id_bill-check" e
             LEFT JOIN isahl.zc_id_function u ON u.id = e.dk_function
            WHERE e.id = $1"#,
    )
    .bind(created.id)
    .fetch_one(&pool)
    .await
    .expect("select bill check row");
    assert_eq!(
        row.try_get::<Option<String>, _>("function")
            .unwrap()
            .as_deref(),
        Some("↓_GD")
    );
    assert_eq!(
        row.try_get::<Option<String>, _>("form").unwrap().as_deref(),
        Some("实现")
    );
    assert_eq!(
        row.try_get::<Option<String>, _>("layer")
            .unwrap()
            .as_deref(),
        Some("实例")
    );

    sqlx::query(r#"DELETE FROM isahl."zc_id_bill-check" WHERE id = $1"#)
        .bind(created.id)
        .execute(&pool)
        .await
        .ok();
}

/// 主体叶表创建（IdentityRepository）带坐标/类列；update 的父表回填须覆盖叶行。
#[tokio::test]
async fn identity_create_stamps_class_and_update_backfills_leaf() {
    let pool = connect_test_db().await;
    let repo = IdentityRepository::new(pool.clone());
    let created = repo
        .create(
            CreateIdentityRequest {
                name: "写径类列测试主体".to_string(),
                subject_type: "group".to_string(),
                code: Some("TEST-ID-GROUP".to_string()),
                notice: None,
            },
            1,
        )
        .await
        .expect("create identity");

    let assert_row = |id: i64| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                r#"SELECT u.code AS function, e._f_ AS form, e._t_ AS layer
                     FROM isahl."zc_id_subj-group" e
                     LEFT JOIN isahl.zc_id_function u ON u.id = e.dk_function
                    WHERE e.id = $1"#,
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("select subject leaf row")
        }
    };
    let row = assert_row(created.id).await;
    assert_eq!(
        row.try_get::<Option<String>, _>("function")
            .unwrap()
            .as_deref(),
        Some("↓_DA")
    );
    assert_eq!(
        row.try_get::<Option<String>, _>("form").unwrap().as_deref(),
        Some("实现")
    );
    assert_eq!(
        row.try_get::<Option<String>, _>("layer")
            .unwrap()
            .as_deref(),
        Some("实例")
    );

    // 构造存量态：叶行坐标/类列全 NULL
    sqlx::query(
        r#"UPDATE isahl."zc_id_subj-group"
              SET dk_scene = NULL, dk_factor = NULL, dk_function = NULL,
                  _f_ = NULL, _t_ = NULL
            WHERE id = $1"#,
    )
    .bind(created.id)
    .execute(&pool)
    .await
    .expect("null leaf columns");

    repo.update(
        created.id,
        UpdateIdentityRequest {
            name: Some("写径类列测试主体-改".to_string()),
            code: None,
            notice: None,
            comments: None,
            mdm_codes: None,
            mdm_code: None,
        },
        1,
    )
    .await
    .expect("update identity")
    .expect("row");

    let row = assert_row(created.id).await;
    assert_eq!(
        row.try_get::<Option<String>, _>("function")
            .unwrap()
            .as_deref(),
        Some("↓_DA"),
        "update 的父表回填 MUST 覆盖叶行坐标"
    );
    assert_eq!(
        row.try_get::<Option<String>, _>("form").unwrap().as_deref(),
        Some("实现"),
        "update 的父表回填 MUST 覆盖叶行类列"
    );

    sqlx::query(r#"DELETE FROM isahl."zc_id_subj-group" WHERE id = $1"#)
        .bind(created.id)
        .execute(&pool)
        .await
        .ok();
}

/// 主体叶表规格：INSERT 恒带坐标/类列参数位；已映射实体均可派生类列。
#[test]
fn subject_leaf_specs_bind_coordinates() {
    for kind in [
        "group",
        "employee",
        "agent",
        "country",
        "supranational",
        "zc_id_subj-sovereign",
        "zc_id_subj-ministry",
        "zc_id_subj-bank",
        "department",
        "zc_id_subj-position",
        "legal",
        "commercial-bank",
        "central-bank",
        "zc_id_subj-employee",
        "zc_id_subj-hierarchy",
    ] {
        let leaf = identity_org::models::subject_leaf_spec(kind).expect(kind);
        assert!(
            leaf.insert_sql.contains("dk_scene")
                && leaf.insert_sql.contains("dk_factor")
                && leaf.insert_sql.contains("dk_function")
                && leaf.insert_sql.contains("_f_")
                && leaf.insert_sql.contains("_t_"),
            "{kind} INSERT MUST 带坐标/类列参数位"
        );
        if let Some(entity) = leaf.entity {
            assert!(
                identity_org::repository::form_layer(entity).is_ok(),
                "{kind} → {entity} MUST 可派生类列"
            );
        }
    }
}
