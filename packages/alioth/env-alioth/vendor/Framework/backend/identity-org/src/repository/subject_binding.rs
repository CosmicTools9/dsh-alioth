//! 主体绑定数据访问（候选枚举 + 当前绑定态）
//!
//! 为什么在 Framework：候选的组织/岗位查询与「当前绑定是否占位」都是**模型事实**的读取面
//! （表族 + `settings.subject_binding` 语义）；Gateway 只做鉴权与 DTO 装配
//! （change `enforce-model-semantics-in-framework` S1b）。

use sqlx::{PgPool, Postgres, Transaction};

use crate::subject_binding::is_placeholder;

/// 绑定态查询失败面。
pub enum BoundLookup {
    /// 用户行不存在。
    UserNotFound,
    /// DB 错误（调用方映射为 500）。
    Db(sqlx::Error),
}

/// 雇佣主体 / 上级法人候选：`subjects` 中的组织类行。
///
/// `tableoid` 排除自然人叶表（`zc_id_empl-natural`）与代理叶表（`zc_id_empl-agent`）：
/// WZ 等库组织直接落 subjects 父表、主库走 subj-org 子表——父表查询两种落法通吃。
pub async fn binding_org_options(pool: &PgPool) -> Vec<(i64, String)> {
    sqlx::query_as(
        r#"SELECT id, COALESCE(notice, code, id::text) FROM isahl.zc_id_subjects
           WHERE deleted_at IS NULL
             AND tableoid NOT IN ('isahl."zc_id_empl-natural"'::regclass, 'isahl."zc_id_empl-agent"'::regclass)
           ORDER BY notice NULLS LAST, id"#,
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

/// 岗位候选：`zc_id_subj-position` 非删除行。
pub async fn binding_position_options(pool: &PgPool) -> Vec<(i64, String)> {
    sqlx::query_as(
        r#"SELECT id, COALESCE(notice, code, id::text) FROM isahl."zc_id_subj-position"
           WHERE deleted_at IS NULL ORDER BY notice NULLS LAST, id"#,
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

/// 当前 user 已绑实体类型 + 是否占位绑定（Err = 用户不存在 / DB）。
///
/// 占位语义单一实现 = [`is_placeholder`]；本函数持锁读取（`FOR UPDATE`）以支撑绑定主流程。
pub async fn bound_entity_type(
    tx: &mut Transaction<'_, Postgres>,
    user_id: i64,
) -> Result<(Option<String>, bool), BoundLookup> {
    let row: Option<(Option<String>, Option<serde_json::Value>)> = sqlx::query_as(
        "SELECT entity_table, settings FROM isahl_auth.auth_users WHERE id = $1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(BoundLookup::Db)?;
    match row {
        None => Err(BoundLookup::UserNotFound),
        Some((table, settings)) => {
            let placeholder = is_placeholder(table.as_deref(), settings.as_ref());
            Ok((table, placeholder))
        }
    }
}

/// 绑定状态聚合（status 端点）：装载后由调用方以纯判定组装 DTO。
pub struct BindingStatus {
    pub table: Option<String>,
    pub entity_id: Option<i64>,
    /// 存量特权 UA（admin / auditor / operator / enterprise）豁免面。
    pub privileged: bool,
    pub settings: Option<serde_json::Value>,
    /// 当前绑定实体下的 user 总数（含自身）；未绑 ⇒ 0。
    pub member_count: i64,
    /// 主体行存在性；查询失败 ⇒ true（只读端点不因 DB 抖动锁死用户）。
    pub entity_row_exists: bool,
}

/// 读取绑定状态；`None` = 用户行不存在。
pub async fn load_binding_status(pool: &PgPool, user_id: i64) -> Option<BindingStatus> {
    #[allow(clippy::type_complexity)] // sqlx 行类型
    let row: Option<(Option<String>, Option<i64>, bool, Option<serde_json::Value>)> =
        sqlx::query_as(
            r#"SELECT entity_table, entity_id,
                  EXISTS (
                      SELECT 1 FROM isahl_auth.ngac_user_rr_attribute ur
                      JOIN isahl_auth.ngac_user_attribute ua ON ua.id = ur.fk_user_attribute
                      WHERE ur.fk_user = $1 AND ur.deleted_at IS NULL
                        AND ua.o_name IN ('admin', 'auditor', 'operator', 'enterprise')
                  ) AS privileged,
                      settings
           FROM isahl_auth.auth_users WHERE id = $1"#,
        )
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    let (table, entity_id, privileged, settings) = row?;

    let member_count: i64 = match (table.as_deref(), entity_id) {
        (Some(t), Some(eid)) => sqlx::query_scalar(
            "SELECT COUNT(*) FROM isahl_auth.auth_users WHERE entity_table = $1 AND entity_id = $2",
        )
        .bind(t)
        .bind(eid)
        .fetch_one(pool)
        .await
        .unwrap_or(1),
        _ => 0,
    };
    let entity_row_exists: bool = match entity_id {
        Some(eid) => sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM isahl.zc_id_subjects WHERE id = $1 AND deleted_at IS NULL)",
        )
        .bind(eid)
        .fetch_one(pool)
        .await
        .unwrap_or(true),
        None => false,
    };

    Some(BindingStatus {
        table,
        entity_id,
        privileged,
        settings,
        member_count,
        entity_row_exists,
    })
}

/// system 哨兵用户主体同步（first-wins）：特权用户绑定成功后，把同一主体同步给 system（id=1）。
///
/// 已绑有效业务主体不覆盖；仅未绑 / 占位（`settings.subject_binding`）/ 悬空三态可同步。
/// 单条条件 UPDATE 原子完成（无先查后写竞态）；清占位标记防复发 + `subject_sync` 溯源；
/// 自绑守卫（操作者即 system 时跳过）。失败仅 warn，不阻断绑定主流程。
pub async fn sync_system_binding(
    pool: &PgPool,
    operator_id: i64,
    entity_table: &str,
    entity_id: i64,
) -> bool {
    // 门控：特权 UA（admin/auditor/operator/enterprise，与 status 特权豁免同集）
    let privileged: bool = match sqlx::query_scalar(
        r#"SELECT EXISTS (
            SELECT 1 FROM isahl_auth.ngac_user_rr_attribute ur
            JOIN isahl_auth.ngac_user_attribute ua ON ua.id = ur.fk_user_attribute
            WHERE ur.fk_user = $1 AND ur.deleted_at IS NULL
              AND ua.o_name IN ('admin', 'auditor', 'operator', 'enterprise'))"#,
    )
    .bind(operator_id)
    .fetch_one(pool)
    .await
    {
        Ok(p) => p,
        Err(e) => {
            common::telemetry::warn!("sync_system_subject: 特权 UA 查询失败: {e}");
            return false;
        }
    };
    if !privileged {
        return false;
    }

    match sqlx::query(
        r#"UPDATE isahl_auth.auth_users u
           SET entity_table = $1, entity_id = $2, updated_at = NOW(), updated_by_id = $3,
               settings = COALESCE(u.settings, '{}'::jsonb) - 'subject_binding'
                          || jsonb_build_object('subject_sync', $3::text)
           WHERE u.id = 1 AND u.id <> $3
             AND (u.entity_id IS NULL
                  OR COALESCE(u.settings, '{}'::jsonb) ->> 'subject_binding' IS NOT NULL
                  OR NOT EXISTS (SELECT 1 FROM isahl.zc_id_subjects s
                                 WHERE s.id = u.entity_id AND s.deleted_at IS NULL))"#,
    )
    .bind(entity_table)
    .bind(entity_id)
    .bind(operator_id)
    .execute(pool)
    .await
    {
        Ok(res) if res.rows_affected() > 0 => {
            common::telemetry::info!(
                "sync_system_subject: system 已同步绑定 {entity_table}/{entity_id}（操作者 {operator_id}）"
            );
            true
        }
        Ok(_) => false,
        Err(e) => {
            common::telemetry::warn!("sync_system_subject: system 同步失败: {e}");
            false
        }
    }
}

/// 绑定目标存在性（雇佣主体 / 岗位），供 personal 绑定的前置校验。
pub async fn binding_targets_exist(
    tx: &mut Transaction<'_, Postgres>,
    employer_org_id: i64,
    position_id: i64,
) -> (bool, bool) {
    let org_exists: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(SELECT 1 FROM isahl.zc_id_subjects WHERE id = $1 AND deleted_at IS NULL)"#,
    )
    .bind(employer_org_id)
    .fetch_one(&mut **tx)
    .await
    .unwrap_or(false);
    let pos_exists: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(SELECT 1 FROM isahl."zc_id_subj-position" WHERE id = $1 AND deleted_at IS NULL)"#,
    )
    .bind(position_id)
    .fetch_one(&mut **tx)
    .await
    .unwrap_or(false);
    (org_exists, pos_exists)
}

/// 建自然人叶表行（`id = gen_next_zuid()`；坐标三元组随行，缺省 NULL）。
pub async fn create_natural_person(
    tx: &mut Transaction<'_, Postgres>,
    real_name: &str,
    user_id: i64,
    dk: (Option<i64>, Option<i64>, Option<i64>),
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_empl-natural"
               (id, notice, code, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6) RETURNING id"#,
    )
    .bind(real_name)
    .bind(format!("emp-{user_id}"))
    .bind(user_id)
    .bind(dk.0)
    .bind(dk.1)
    .bind(dk.2)
    .fetch_one(&mut **tx)
    .await
}

/// 任职关系桥（雇佣主体 ↔ 自然人叶表行）。
pub async fn link_subject_employee(
    tx: &mut Transaction<'_, Postgres>,
    org_id: i64,
    employee_id: i64,
    user_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-org_rr_employee" (id, ref_left, ref_right, created_by_id)
           VALUES (isahl.gen_next_uid(392), $1, $2, $3)"#,
    )
    .bind(org_id)
    .bind(employee_id)
    .bind(user_id)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

/// 用户实体绑定 + 清占位标记（`settings.subject_binding` 防复发）。
pub async fn set_user_entity(
    tx: &mut Transaction<'_, Postgres>,
    user_id: i64,
    entity_table: &str,
    entity_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE isahl_auth.auth_users SET entity_id = $1, entity_table = $2, \
         updated_at = NOW(), settings = COALESCE(settings, '{}'::jsonb) - 'subject_binding' \
         WHERE id = $3",
    )
    .bind(entity_id)
    .bind(entity_table)
    .bind(user_id)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

/// `zc_id_subjects` 行存在性（未删除）。
pub async fn subject_row_exists(tx: &mut Transaction<'_, Postgres>, subject_id: i64) -> bool {
    sqlx::query_scalar(
        r#"SELECT EXISTS(SELECT 1 FROM isahl.zc_id_subjects WHERE id = $1 AND deleted_at IS NULL)"#,
    )
    .bind(subject_id)
    .fetch_one(&mut **tx)
    .await
    .unwrap_or(false)
}

/// `zc_id_entity` 行存在性（未删除）。
pub async fn entity_row_exists(tx: &mut Transaction<'_, Postgres>, entity_id: i64) -> bool {
    sqlx::query_scalar(
        r#"SELECT EXISTS(SELECT 1 FROM isahl."zc_id_entity" WHERE id = $1 AND deleted_at IS NULL)"#,
    )
    .bind(entity_id)
    .fetch_one(&mut **tx)
    .await
    .unwrap_or(false)
}

/// 建自然人叶表行（可指定 `code`；失败返回 `Ok(None)` 的软失败由调用方决定）。
pub async fn create_natural_person_with_code(
    tx: &mut Transaction<'_, Postgres>,
    real_name: &str,
    code: &str,
    user_id: i64,
    dk: (Option<i64>, Option<i64>, Option<i64>),
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_empl-natural"
               (id, notice, code, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6) RETURNING id"#,
    )
    .bind(real_name)
    .bind(code)
    .bind(user_id)
    .bind(dk.0)
    .bind(dk.1)
    .bind(dk.2)
    .fetch_optional(&mut **tx)
    .await
}

/// 建非银行法人叶表行（法人代表 `fk_representative` 实列化 + comments 文本快照）。
pub async fn create_legal_org(
    tx: &mut Transaction<'_, Postgres>,
    company_name: &str,
    code: &str,
    comments: Option<String>,
    representative_id: Option<i64>,
    user_id: i64,
    dk: (Option<i64>, Option<i64>, Option<i64>),
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_orga-non-banking-legal"
                   (id, notice, code, comments, fk_representative, created_by_id,
                    dk_scene, dk_factor, dk_function)
                   VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, $7, $8) RETURNING id"#,
    )
    .bind(company_name)
    .bind(code)
    .bind(comments)
    .bind(representative_id)
    .bind(user_id)
    .bind(dk.0)
    .bind(dk.1)
    .bind(dk.2)
    .fetch_one(&mut **tx)
    .await
}

/// 上级归属桥（上级法人 ↔ 当前法人）。
pub async fn link_subject_subordinate(
    tx: &mut Transaction<'_, Postgres>,
    parent_id: i64,
    org_id: i64,
    user_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-org_rr_subordinate" (id, ref_left, ref_right, created_by_id)
           VALUES (isahl.gen_next_uid(598), $1, $2, $3)"#,
    )
    .bind(parent_id)
    .bind(org_id)
    .bind(user_id)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

/// 主体行实际落表（`tableoid` 服务端解析；不依赖请求声明的类型）。
pub async fn resolve_subject_table(
    tx: &mut Transaction<'_, Postgres>,
    entity_id: i64,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT c.relname::text FROM isahl.zc_id_subjects s \
         JOIN pg_class c ON c.oid = s.tableoid \
         WHERE s.id = $1 AND s.deleted_at IS NULL",
    )
    .bind(entity_id)
    .fetch_optional(&mut **tx)
    .await
}

/// 用户实体绑定（带 `updated_by_id` 溯源；subject 路径使用）。
pub async fn bind_user_entity_with_actor(
    tx: &mut Transaction<'_, Postgres>,
    user_id: i64,
    entity_table: &str,
    entity_id: i64,
    actor_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE isahl_auth.auth_users \
         SET entity_id = $1, entity_table = $2, updated_at = NOW(), updated_by_id = $3, \
             settings = COALESCE(settings, '{}'::jsonb) - 'subject_binding' \
         WHERE id = $4",
    )
    .bind(entity_id)
    .bind(entity_table)
    .bind(actor_id)
    .bind(user_id)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

/// 建主体叶表行（白名单六叶表 → SQL + 坐标三元组；非法类型 = Protocol 错误）。
pub async fn insert_subject_row(
    tx: &mut Transaction<'_, Postgres>,
    table: &str,
    notice: &str,
    code: &str,
    user_id: i64,
) -> Result<i64, sqlx::Error> {
    let (sql, coords): (&str, Option<ontology_binding::Coords>) = match table {
        "zc_id_orga-non-banking-legal" => (
            r#"INSERT INTO isahl."zc_id_orga-non-banking-legal"
                   (id, notice, code, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6) RETURNING id"#,
            Some(("TX", "FJA", "↓_GG")),
        ),
        "zc_id_bank-commercial" => (
            r#"INSERT INTO isahl."zc_id_bank-commercial"
                   (id, notice, code, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6) RETURNING id"#,
            Some(("ZH", "LNK", "↓_DA")),
        ),
        "zc_id_empl-natural" => (
            r#"INSERT INTO isahl."zc_id_empl-natural"
                   (id, notice, code, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6) RETURNING id"#,
            Some(("TX", "FJA", "↓_GG")),
        ),
        "zc_id_empl-agent" => (
            r#"INSERT INTO isahl."zc_id_empl-agent"
                   (id, notice, code, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6) RETURNING id"#,
            Some(("ZJ", "LNC", "↓_EH")),
        ),
        "zc_id_orga-department" => (
            r#"INSERT INTO isahl."zc_id_orga-department"
                   (id, notice, code, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6) RETURNING id"#,
            Some(("TX", "FJA", "↓_GG")),
        ),
        "zc_id_subj-group" => (
            r#"INSERT INTO isahl."zc_id_subj-group"
                   (id, notice, code, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6) RETURNING id"#,
            Some(("ZB", "LNC", "↓_DA")),
        ),
        _ => return Err(sqlx::Error::Protocol("invalid subject_type".into())),
    };
    let mut query = sqlx::query_scalar::<_, i64>(sql)
        .bind(notice)
        .bind(code)
        .bind(user_id);
    if let Some(c) = coords {
        let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve_conn(tx, c).await?;
        query = query.bind(dk_scene).bind(dk_factor).bind(dk_function);
    }
    query.fetch_one(&mut **tx).await
}

/// 行锁读取当前绑定锚点（并发解绑/改绑串行化）；`None` = 用户不存在。
pub async fn lock_user_anchor(
    tx: &mut Transaction<'_, Postgres>,
    user_id: i64,
) -> Result<Option<(Option<String>, Option<i64>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT entity_table, entity_id FROM isahl_auth.auth_users WHERE id = $1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await
}

/// 清锚点 + 占位标记（其余 settings 键保留；占位绑定解绑后不再判占位）。
pub async fn clear_user_entity(
    tx: &mut Transaction<'_, Postgres>,
    user_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE isahl_auth.auth_users SET entity_table = NULL, entity_id = NULL, \
         settings = COALESCE(settings, '{}'::jsonb) - 'subject_binding', updated_at = NOW() \
         WHERE id = $1",
    )
    .bind(user_id)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

/// 主体类实体的维度坐标（scene/factor/function）单一实现。
///
/// 个人 / 法人 / 法人代表同族（`TX`/`FJA`/`↓_GG`）——模型事实，调用方 MUST NOT 自拟。
pub async fn subject_coords(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(Option<i64>, Option<i64>, Option<i64>), sqlx::Error> {
    ontology_binding::resolve_conn(tx, ("TX", "FJA", "↓_GG")).await
}
