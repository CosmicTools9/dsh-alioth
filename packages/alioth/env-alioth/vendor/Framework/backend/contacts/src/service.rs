//! 联系人查询服务
//!
//! 聚合链:
//!   zc_id_entity → zc_id_entity_rr_contacts → zc_id_contacts
//!               → zc_id_contacts_rr_infos → zc_id_contact_infos
//!   叶表: zc_id_info-email, zc_id_info-telephone, zc_id_info-im,
//!          zc_id_info-isahl, zc_id_info-postal, zc_id_info-zipcode
//!
//! 使用 QueryBuilder::fetch_refs + OrderedJunction(ToMany) 替代 raw JOIN，
//! 避免 polymorphic rr + DISTINCT ON 导致的 email/phone 互斥丢失。
//! 返回 typed `infos` 数组供前端消费。

use common::sql_dispatch::{DynamicSql, SqlFragment, SqlPart, StaticSql};
use crud::{entity::AliothDbEntity, pagination::PaginatedResponse, query_builder::QueryBuilder};
use sqlx::PgPool;

use crate::models::{ContactInfo, ContactInfoValue, ContactsEntity};

/// `_refs` 消费面类型化视图（refs-rawvalue-passthrough）：实体字段以 RawValue 零树透传，
/// 本服务为唯一树消费点 ⇒ 按需解析为 typed struct（分配 = 实际值数，远低于 Value 树）。
#[derive(serde::Deserialize, Default)]
struct RefsView {
    #[serde(default)]
    email: Vec<RefItem>,
    #[serde(default)]
    phone: Vec<RefItem>,
    #[serde(default)]
    im: Vec<RefItem>,
    #[serde(default)]
    isahl: Vec<RefItem>,
    #[serde(default)]
    postal: Vec<RefItem>,
    #[serde(default)]
    zipcode: Vec<RefItem>,
    #[serde(default)]
    department: Option<NoticeRef>,
}

#[derive(serde::Deserialize)]
struct RefItem {
    /// 目标行 id（`refs` 的 display_fields 含 `id`；联系方式 id 即消息层身份）
    #[serde(default)]
    id: Option<i64>,
    notice: Option<String>,
    #[serde(default)]
    is_default: bool,
}

#[derive(serde::Deserialize)]
struct NoticeRef {
    notice: Option<String>,
}

/// 账号 1:1 绑定实体解析出的联系人及其首选联系方式。
///
/// 链：`auth_users.entity_id`（1:1 绑定）→ `zc_id_entity`
/// → `zc_id_entity_rr_contacts`（`default_contact` 优先）→ `zc_id_contacts`
/// → `zc_id_contacts_rr_infos`（`default_info` 优先）→ `zc_id_contact_infos`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserContactRef {
    /// 联系人（`zc_id_contacts`）id——presence / 通讯录语义
    pub contact_id: i64,
    /// 首选联系方式（`zc_id_contact_infos`）id——消息发送方地址语义；无联系方式时为 None
    pub info_id: Option<i64>,
}

pub struct ContactsService;

impl ContactsService {
    /// 账号 → 其 1:1 绑定实体（`auth_users.entity_id`）下的默认联系人 / 首选联系方式。
    ///
    /// 未绑定（`entity_id IS NULL`）、或实体无联系人、或联系人无联系方式 → None。
    /// 联系链的唯一实现（此前 chat 发送方解析与 heartbeat 反查各自手写，锚点/关系表不一致）。
    pub async fn resolve_user_contact(
        pool: &PgPool,
        user_id: i64,
    ) -> Result<Option<UserContactRef>, String> {
        let row: Option<(i64, Option<i64>)> = sqlx::query_as(
            r#"
            SELECT c.id,
                   (SELECT ci.id
                      FROM isahl."zc_id_contacts_rr_infos" cri
                      JOIN isahl.zc_id_contact_infos ci ON ci.id = cri.ref_right
                     WHERE cri.ref_left = c.id
                       AND cri.deleted_at IS NULL
                       AND ci.deleted_at IS NULL
                     ORDER BY cri.default_info DESC NULLS LAST, ci.id
                     LIMIT 1)
              FROM isahl_auth.auth_users u
              JOIN isahl.zc_id_entity e ON e.id = u.entity_id
              JOIN isahl."zc_id_entity_rr_contacts" er ON er.ref_left = e.id
              JOIN isahl.zc_id_contacts c ON c.id = er.ref_right
             WHERE u.id = $1
               AND u.entity_id IS NOT NULL
               AND e.deleted_at IS NULL
               AND er.deleted_at IS NULL
               AND c.deleted_at IS NULL
             ORDER BY er.default_contact DESC NULLS LAST, c.id
             LIMIT 1
            "#,
        )
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| format!("resolve user contact failed: {}", e))?;

        Ok(row.map(|(contact_id, info_id)| UserContactRef {
            contact_id,
            info_id,
        }))
    }

    /// 联系方式（`zc_id_contact_infos`）→ 所属联系人（`zc_id_contacts`）id。
    ///
    /// 方向契约：消息层身份空间是**联系方式** id（`zc_id_message."fk_sender-addr"`
    /// 与参与方关系叶的 `ref_right`），联系人（`zc_id_contacts`）是聚合层产物；
    /// 本函数即该聚合的反向单跳（经 `zc_id_contacts_rr_infos`，`default_info` 优先）。
    /// 多命中按同一择一规则取首选；无行 → None。
    pub async fn resolve_contact_of_info(
        pool: &PgPool,
        info_id: i64,
    ) -> Result<Option<i64>, String> {
        let row: Option<i64> = sqlx::query_scalar(
            r#"
            SELECT cri.ref_left
              FROM isahl."zc_id_contacts_rr_infos" cri
              JOIN isahl.zc_id_contacts c ON c.id = cri.ref_left
             WHERE cri.ref_right = $1
               AND cri.deleted_at IS NULL
               AND c.deleted_at IS NULL
             ORDER BY cri.default_info DESC NULLS LAST, cri.ref_left
             LIMIT 1
            "#,
        )
        .bind(info_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| format!("resolve contact of info failed: {}", e))?;
        Ok(row)
    }

    /// 联系人（`zc_id_contacts`）→ 首选联系方式（`zc_id_contact_infos`）id。
    ///
    /// 与 `resolve_user_contact` 同一择一规则（`default_info` 优先），供消息参与方
    /// 写入（AI 回复收件人 = 对话方首选联系方式）使用。无联系方式 → None。
    pub async fn resolve_preferred_info(
        pool: &PgPool,
        contact_id: i64,
    ) -> Result<Option<i64>, String> {
        let row: Option<i64> = sqlx::query_scalar(
            r#"
            SELECT ci.id
              FROM isahl."zc_id_contacts_rr_infos" cri
              JOIN isahl.zc_id_contact_infos ci ON ci.id = cri.ref_right
             WHERE cri.ref_left = $1
               AND cri.deleted_at IS NULL
               AND ci.deleted_at IS NULL
             ORDER BY cri.default_info DESC NULLS LAST, ci.id
             LIMIT 1
            "#,
        )
        .bind(contact_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| format!("resolve preferred info failed: {}", e))?;
        Ok(row)
    }

    /// 获取联系人列表（含全部关联信息，支持分页）
    pub async fn list_contacts(
        pool: &PgPool,
        page: i64,
        page_size: i64,
    ) -> Result<(Vec<ContactInfo>, i64), String> {
        let builder = QueryBuilder::<ContactsEntity>::new(pool)
            .raw_filter("notice IS NOT NULL AND notice != ''".into());

        let paginated: PaginatedResponse<ContactsEntity> = builder
            .fetch_refs(page, page_size)
            .await
            .map_err(|e| format!("contacts query failed: {}", e))?;

        let contacts = paginated
            .items
            .into_iter()
            .map(Self::entity_to_info)
            .collect();

        Ok((contacts, paginated.total))
    }

    fn entity_to_info(entity: ContactsEntity) -> ContactInfo {
        // RawValue 零树透传（refs-rawvalue-passthrough）：唯一树消费点按需类型化解析
        let refs: RefsView = entity
            ._refs
            .as_ref()
            .and_then(|j| serde_json::from_str(j.0.get()).ok())
            .unwrap_or_default();

        // 从 _refs 中收集全部 info 值为 typed infos 数组
        let mut infos: Vec<ContactInfoValue> = Vec::new();
        for (kind, items) in [
            ("email", &refs.email),
            ("phone", &refs.phone),
            ("im", &refs.im),
            ("isahl", &refs.isahl),
            ("postal", &refs.postal),
            ("zipcode", &refs.zipcode),
        ] {
            for item in items {
                infos.push(ContactInfoValue {
                    id: item.id,
                    kind: kind.to_string(),
                    value: item.notice.clone().unwrap_or_default(),
                    is_default: item.is_default,
                });
            }
        }

        // 部门名称
        let department = refs.department.and_then(|d| d.notice);

        // 便捷字段：取默认邮箱和电话
        let email = infos
            .iter()
            .find(|i| i.kind == "email" && i.is_default)
            .or_else(|| infos.iter().find(|i| i.kind == "email"))
            .map(|i| i.value.clone());
        let phone = infos
            .iter()
            .find(|i| i.kind == "phone" && i.is_default)
            .or_else(|| infos.iter().find(|i| i.kind == "phone"))
            .map(|i| i.value.clone());

        ContactInfo {
            id: entity.id,
            name: entity.notice.unwrap_or_default(),
            email,
            phone,
            department,
            position: entity.position,
            avatar_url: entity.avatar_url,
            is_online: None,
            infos,
        }
    }

    /// 创建联系人（事务内完成 contact + info + rr 写入）
    pub async fn create_contact(
        pool: &PgPool,
        req: crate::models::CreateContactRequest,
    ) -> Result<ContactInfo, String> {
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| format!("begin tx failed: {}", e))?;

        // code 必填（DTO_DESIGN_SPEC：本体核心编码）——空缺时自动生成（与 subjects SUBJ- 同范式）
        let code = match req.code.as_deref().map(str::trim) {
            Some(c) if !c.is_empty() => c.to_string(),
            _ => {
                let z: i64 = sqlx::query_scalar("SELECT isahl.gen_next_zuid()")
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| format!("generate contact code failed: {}", e))?;
                format!("CT-{:06}", z % 1_000_000)
            }
        };
        // 叶表坐标（§6.12）：联系人行 dk 经静态绑定解析（禁硬编码 ZUID）
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, ("TX", "FJA", "↓_GG"))
                .await
                .map_err(|e| format!("resolve contact coords failed: {}", e))?;
        let contact_id: i64 = sqlx::query_scalar(
            "INSERT INTO isahl.zc_id_contacts (notice, code, comments, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
        )
        .bind(&req.name)
        .bind(&code)
        .bind(&req.comments)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| format!("create contact failed: {}", e))?;

        for info in &req.infos {
            Self::create_contact_info_direct(&mut tx, contact_id, info).await?;
        }

        tx.commit()
            .await
            .map_err(|e| format!("commit tx failed: {}", e))?;

        Self::get_contact_by_id(pool, contact_id)
            .await
            .and_then(|c| c.ok_or_else(|| "created contact not found".to_string()))
    }

    /// 更新联系人（事务内完成，替换全部 infos）
    pub async fn update_contact(
        pool: &PgPool,
        id: i64,
        req: crate::models::UpdateContactRequest,
        user_id: i64,
    ) -> Result<Option<ContactInfo>, String> {
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| format!("begin tx failed: {}", e))?;

        if req.name.is_some() || req.code.is_some() || req.comments.is_some() {
            sqlx::query(
                "UPDATE isahl.zc_id_contacts SET notice = COALESCE($1, notice), code = COALESCE($2, code), comments = COALESCE($3, comments) WHERE id = $4 AND deleted_at IS NULL",
            )
            .bind(&req.name)
            .bind(&req.code)
            .bind(&req.comments)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("update contact failed: {}", e))?;
        }

        if !req.infos.is_empty() {
            // 先收集旧值行 id（rr_infos 软删前），再同事务级联软删值行与关系行
            let old_info_ids: Vec<i64> = sqlx::query_scalar(
                r#"SELECT ref_right FROM isahl."zc_id_contacts_rr_infos" WHERE ref_left = $1 AND deleted_at IS NULL"#,
            )
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| format!("collect old infos failed: {}", e))?;
            if !old_info_ids.is_empty() {
                // 父表 UPDATE（PG 继承语义落子表行），对齐 subjects.rs remove_subject_contact
                sqlx::query(
                    r#"UPDATE isahl.zc_id_contact_infos x SET deleted_at = now(), deleted_by_id = $2, updated_at = now() WHERE x.id = ANY($1) AND x.deleted_at IS NULL"#,
                )
                .bind(&old_info_ids)
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| format!("soft delete old infos failed: {}", e))?;
            }
            sqlx::query(
                r#"UPDATE isahl."zc_id_contacts_rr_infos" SET deleted_at = now(), deleted_by_id = $2, updated_at = now() WHERE ref_left = $1 AND deleted_at IS NULL"#,
            )
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("clear old infos failed: {}", e))?;

            for info in &req.infos {
                Self::create_contact_info_direct(&mut tx, id, info).await?;
            }
        }

        tx.commit()
            .await
            .map_err(|e| format!("commit tx failed: {}", e))?;

        Self::get_contact_by_id(pool, id).await
    }

    /// 删除联系人（同事务级联软删：entity_rr_contacts 挂接行 + info 值行 + rr_infos + contacts）
    pub async fn delete_contact(pool: &PgPool, id: i64, user_id: i64) -> Result<bool, String> {
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| format!("begin tx failed: {}", e))?;

        // 实体挂接行（ref_right = 联系人 id）
        sqlx::query(
            r#"UPDATE isahl."zc_id_entity_rr_contacts" SET deleted_at = now(), deleted_by_id = $2, updated_at = now() WHERE ref_right = $1 AND deleted_at IS NULL"#,
        )
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("delete entity contact links failed: {}", e))?;

        // 值行软删（先取 id——rr_infos 软删前）
        let info_ids: Vec<i64> = sqlx::query_scalar(
            r#"SELECT ref_right FROM isahl."zc_id_contacts_rr_infos" WHERE ref_left = $1 AND deleted_at IS NULL"#,
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| format!("collect infos failed: {}", e))?;
        if !info_ids.is_empty() {
            sqlx::query(
                r#"UPDATE isahl.zc_id_contact_infos x SET deleted_at = now(), deleted_by_id = $2, updated_at = now() WHERE x.id = ANY($1) AND x.deleted_at IS NULL"#,
            )
            .bind(&info_ids)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("soft delete infos failed: {}", e))?;
        }

        // 关系行
        sqlx::query(
            r#"UPDATE isahl."zc_id_contacts_rr_infos" SET deleted_at = now(), deleted_by_id = $2, updated_at = now() WHERE ref_left = $1 AND deleted_at IS NULL"#,
        )
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("delete info links failed: {}", e))?;

        // 联系人本体
        let affected = sqlx::query(
            r#"UPDATE isahl.zc_id_contacts SET deleted_at = now(), deleted_by_id = $2, updated_at = now() WHERE id = $1 AND deleted_at IS NULL"#,
        )
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("delete contact failed: {}", e))?;

        tx.commit()
            .await
            .map_err(|e| format!("commit tx failed: {}", e))?;

        Ok(affected.rows_affected() > 0)
    }

    /// 按 ID 获取单条联系人
    async fn get_contact_by_id(pool: &PgPool, id: i64) -> Result<Option<ContactInfo>, String> {
        let refs_suffix = crud::reference::build_refs_select_suffix::<ContactsEntity>();
        // 表名编译期固化（字面量与 `ContactsEntity::table_name()` 同源，禁运行期拼表名）；
        // refs_suffix = crud 设施产物（实体引用元数据派生，非用户输入）；SELECT 列位不可绑定 ⇒ 运行期片段入口
        let sql = DynamicSql::build(
            r#"SELECT {} {} FROM isahl."zc_id_contacts" AS e WHERE e.id = $1 AND e.deleted_at IS NULL"#,
            &[
                SqlPart::Static(StaticSql::new(ContactsEntity::SELECT_FIELDS)),
                SqlPart::Fragment(SqlFragment::runtime(refs_suffix)),
            ],
        )
        .map_err(|e| e.to_string())?;
        let entity: Option<ContactsEntity> = sqlx::query_as(sql.sql_safe())
            .bind(id)
            .fetch_optional(pool)
            .await
            .map_err(|e| format!("get contact by id failed: {}", e))?;
        let entity = match entity {
            Some(e) => e,
            None => return Ok(None),
        };
        Ok(Some(Self::entity_to_info(entity)))
    }

    /// 创建单条联系方式并关联到联系人（事务内使用）
    async fn create_contact_info_direct(
        executor: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        contact_id: i64,
        info: &crate::models::ContactInfoInput,
    ) -> Result<(), String> {
        // PostgreSQL inheritance: INSERT into child table auto-creates row visible in parent
        // 批注 6c9efdc1：前端 6 枚举（mobile/fax/wechat/qq）与后端白名单不一致
        // ——别名归一：mobile→telephone、fax→postal、wechat/qq→im
        let kind = match info.kind.as_str() {
            "mobile" => "telephone",
            "fax" => "postal",
            "wechat" | "qq" => "im",
            other => other,
        };
        // 叶表坐标（§6.12）：联系方式叶表（zc_id_contact_infos 族）dk 经静态绑定解析
        // （禁硬编码 ZUID；与同文件 zc_id_contacts / zc_id_info-postal 同款三元组）
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(executor, ("TX", "FJA", "↓_GG"))
                .await
                .map_err(|e| format!("resolve contact info coords failed: {}", e))?;
        // zc_id_info-isahl（站内信）语义独立于其余联系方式叶表：declared 源为
        // trigger-registry/src/entity.rs 的 notice 解析（场所标识/消息账号/通讯联系）
        // → RR/PFA/↓_MA（三码已 DB 实证存在）。禁硬编码 ZUID。
        let (isahl_scene, isahl_factor, isahl_function) =
            ontology_binding::resolve_conn(executor, ("RR", "PFA", "↓_MA"))
                .await
                .map_err(|e| format!("resolve info-isahl coords failed: {}", e))?;
        let info_id = match kind {
            "email" => sqlx::query_scalar::<_, i64>(
                r#"INSERT INTO isahl."zc_id_info-email" (notice, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4) RETURNING id"#,
            )
            .bind(&info.value)
            .bind(dk_scene)
            .bind(dk_factor)
            .bind(dk_function)
            .fetch_one(&mut **executor)
            .await
            .map_err(|e| format!("create email info failed: {}", e))?,
            "phone" | "telephone" => sqlx::query_scalar::<_, i64>(
                r#"INSERT INTO isahl."zc_id_info-telephone" (notice, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4) RETURNING id"#,
            )
            .bind(&info.value)
            .bind(dk_scene)
            .bind(dk_factor)
            .bind(dk_function)
            .fetch_one(&mut **executor)
            .await
            .map_err(|e| format!("create phone info failed: {}", e))?,
            "im" => sqlx::query_scalar::<_, i64>(
                r#"INSERT INTO isahl."zc_id_info-im" (notice, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4) RETURNING id"#,
            )
            .bind(&info.value)
            .bind(dk_scene)
            .bind(dk_factor)
            .bind(dk_function)
            .fetch_one(&mut **executor)
            .await
            .map_err(|e| format!("create im info failed: {}", e))?,
            "isahl" => sqlx::query_scalar::<_, i64>(
                r#"INSERT INTO isahl."zc_id_info-isahl" (notice, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4) RETURNING id"#,
            )
            .bind(&info.value)
            .bind(isahl_scene)
            .bind(isahl_factor)
            .bind(isahl_function)
            .fetch_one(&mut **executor)
            .await
            .map_err(|e| format!("create isahl info failed: {}", e))?,
            "postal" => sqlx::query_scalar::<_, i64>(
                r#"INSERT INTO isahl."zc_id_info-postal" (notice, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4) RETURNING id"#,
            )
            .bind(&info.value)
            .bind(dk_scene)
            .bind(dk_factor)
            .bind(dk_function)
            .fetch_one(&mut **executor)
            .await
            .map_err(|e| format!("create postal info failed: {}", e))?,
            "zipcode" => sqlx::query_scalar::<_, i64>(
                r#"INSERT INTO isahl."zc_id_info-zipcode" (notice, dk_scene, dk_factor, dk_function) VALUES ($1, $2, $3, $4) RETURNING id"#,
            )
            .bind(&info.value)
            .bind(dk_scene)
            .bind(dk_factor)
            .bind(dk_function)
            .fetch_one(&mut **executor)
            .await
            .map_err(|e| format!("create zipcode info failed: {}", e))?,
            other => return Err(format!("unknown info kind: {}", other)),
        };

        // 批注 76ddc317 / 18f2a80a：默认唯一性——同一联系人下**每个分类至多一个默认**。
        // 分类判据 = 值行所在叶表（`zc_id_contact_infos.tableoid`）：kind 归一已在上一段完成
        // （mobile→telephone、fax→postal、wechat/qq→im），故「同叶表」等价于「同分类」，
        // 与读径（`resolve_preferred_info` / `resolve_user_contact` 按 `default_info` 优先取一条）
        // 同源，不另立分类定义。同分类出现多个 `is_default` 时**后写入者胜出**（payload 顺序）。
        if info.is_default {
            sqlx::query(
                r#"UPDATE isahl."zc_id_contacts_rr_infos" ri
                      SET default_info = FALSE, updated_at = now()
                    WHERE ri.ref_left = $1
                      AND ri.deleted_at IS NULL
                      AND ri.default_info
                      AND ri.ref_right <> $2
                      AND ri.ref_right IN (
                            SELECT ci.id FROM isahl.zc_id_contact_infos ci
                             WHERE ci.deleted_at IS NULL
                               AND ci.tableoid = (
                                     SELECT tableoid FROM isahl.zc_id_contact_infos WHERE id = $2
                                   )
                          )"#,
            )
            .bind(contact_id)
            .bind(info_id)
            .execute(&mut **executor)
            .await
            .map_err(|e| format!("unset same-kind defaults failed: {}", e))?;
        }

        // 关联到联系人
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_contacts_rr_infos" (ref_left, ref_right, default_info) VALUES ($1, $2, $3)"#,
        )
        .bind(contact_id)
        .bind(info_id)
        .bind(info.is_default)
        .execute(&mut **executor)
        .await
        .map_err(|e| format!("create info link failed: {}", e))?;

        Ok(())
    }
}
