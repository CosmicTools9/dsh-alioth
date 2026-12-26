//! 站内信业务逻辑 — 读写操作 + 鉴权规则
//! 规约: openspec/specs/inbox-messaging（发送方身份 = `fk_sender-addr`）
//!
//! 身份空间（消息层）：
//! - 发送方 = 消息 `fk_sender-addr`（**联系方式 id**，`zc_id_contact_infos`），由登录账号经
//!   `framework_contacts::ContactsService::resolve_user_contact` 解析（唯一实现）；
//! - `created_by_id` 仅审计语义（登录账号 id），MUST NOT 作为发送方身份读源。
//!
//! 所有权/受益规则：
//! - inbox（`list_inbox` / `count_unread`）: 收件身份 = 联系方式 id（收件人关系行）∨ `ak_benefit_user`；
//!   `created_by_id` 仅审计，MUST NOT 判收件
//! - mark_read: 任何已认证用户可标记消息为已读（反馈按用户隔离）
//! - delete: 仅发送人身份（`fk_sender-addr` = 当前账号首选联系方式）可删；
//!   `fk_sender-addr` 为空的历史行 MUST NOT 被隐式放行（`created_by_id` 身份空间不同，不兜底）

use chrono::Utc;
use framework_contacts::{ContactsService, UserContactRef};
use sqlx::PgPool;

use crate::models::{InboxActionResponse, InboxMessage, OutboxMessage, OutboxResponse};

/// 收件箱列表（可见性口径 = 收件人关系行 ∨ 系统通知受益；未读 = 联系方式 id 反馈）
///
/// 绑定：`$1` 登录账号 id（仅用于 `ak_benefit_user`）、`$2` 首选联系方式 id、`$3` 行数上限。
const INBOX_LIST_SQL: &str = r#"
        SELECT
            m.id,
            COALESCE(s.display_name, s.username, '系统') AS from_user,
            COALESCE(m.notice, '无标题') AS title,
            COALESCE(NULLIF(m.content, ''), m.comments, '') AS content,
            COALESCE(m.created_at::text, '') AS time,
            COALESCE(ci.feedback::text <> 'read', true) AS unread,
            CASE
                WHEN m.tableoid = 'isahl.zc_id_message'::regclass THEN 'system'
                ELSE replace((SELECT relname FROM pg_class WHERE oid = m.tableoid), 'zc_id_msgs-', '')
            END AS msg_type
        FROM isahl.zc_id_message m
        LEFT JOIN isahl."zc_id_message_rr_contact-info" ci
            ON ci.ref_left = m.id AND ci.ref_right = $2::bigint AND ci.deleted_at IS NULL
        LEFT JOIN isahl_auth.auth_users s ON s.id = m.created_by_id
        WHERE m.deleted_at IS NULL
          AND (
            ($2::bigint IS NOT NULL AND EXISTS (
                SELECT 1 FROM isahl."zc_id_message_rr_contact-info" r
                 WHERE r.ref_left = m.id AND r.ref_right = $2::bigint AND r.deleted_at IS NULL))
            OR $1 = ANY(m.ak_benefit_user)
          )
        ORDER BY m.created_at DESC
        LIMIT $3
    "#;

/// 未读计数（与列表同口径；独立 COUNT，不受 LIMIT 截断）
const INBOX_UNREAD_SQL: &str = r#"
        SELECT COUNT(*)
        FROM isahl.zc_id_message m
        LEFT JOIN isahl."zc_id_message_rr_contact-info" ci
            ON ci.ref_left = m.id AND ci.ref_right = $2::bigint AND ci.deleted_at IS NULL
        WHERE m.deleted_at IS NULL
          AND (
            ($2::bigint IS NOT NULL AND EXISTS (
                SELECT 1 FROM isahl."zc_id_message_rr_contact-info" r
                 WHERE r.ref_left = m.id AND r.ref_right = $2::bigint AND r.deleted_at IS NULL))
            OR $1 = ANY(m.ak_benefit_user)
          )
          AND COALESCE(ci.feedback::text <> 'read', true)
    "#;

pub struct InboxService;

impl InboxService {
    /// 登录账号 → 首选联系方式 id（消息发送方地址语义）。
    ///
    /// 链与择一规则 = `framework_contacts::ContactsService::resolve_user_contact`（唯一实现），
    /// 本函数只把「解析不到」翻译为可执行的错误文案。
    async fn sender_info_id(pool: &PgPool, user_id: i64) -> Result<i64, String> {
        let resolved = ContactsService::resolve_user_contact(pool, user_id)
            .await
            .map_err(|e| format!("解析发送方身份失败: {e}"))?;
        match resolved {
            Some(UserContactRef {
                info_id: Some(info_id),
                ..
            }) => Ok(info_id),
            Some(_) => Err(
                "当前账号的联系人未登记联系方式（zc_id_contact_infos / zc_id_contacts_rr_infos），无法确定发送方"
                    .to_string(),
            ),
            None => Err(
                "当前账号未绑定主体与联系人（auth_users.entity_id → zc_id_entity → zc_id_contacts），无法确定发送方"
                    .to_string(),
            ),
        }
    }

    /// 标记消息为已读（幂等）
    /// 返回 (success, message)
    pub async fn mark_read(pool: &PgPool, msg_id: i64, user_id: i64) -> InboxActionResponse {
        // 检查消息是否存在
        let exists: bool = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM isahl.zc_id_message WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(msg_id)
        .fetch_one(pool)
        .await
        .unwrap_or(0)
            > 0;

        if !exists {
            return InboxActionResponse::fail("消息不存在");
        }

        // 收件人身份空间 = 联系方式 id（模型 junction `zc_id_message_rr_contact-info.ref_right`
        // → `zc_id_contact_infos`，`Framework/backend/crud/fk-index.tsv:811/5751`）；代码只认模型空间。
        let Some(info_id) = ContactsService::resolve_user_contact(pool, user_id)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.info_id)
        else {
            return InboxActionResponse::fail(
                "当前账号无联系方式（联系人未登记联系方式），无法标记已读",
            );
        };

        // 在 zc_id_message_rr_recipients 中记录该用户反馈为已读
        let updated = match sqlx::query(
            r#"UPDATE isahl."zc_id_message_rr_recipients"
               SET deleted_at = NULL, feedback = 'read'::isahl.zc_id_message_rr_contact_info_feedback_enum,
                   updated_at = NOW()
               WHERE ref_left = $1 AND ref_right = $2"#,
        )
        .bind(msg_id)
        .bind(info_id)
        .execute(pool)
        .await
        {
            Ok(r) => r.rows_affected(),
            Err(e) => {
                return InboxActionResponse::fail(format!("标记已读失败(contact-info): {}", e))
            }
        };

        // 若没有已有记录，插入新行（联系方式 id 空间）
        if updated == 0 {
            let r1b = sqlx::query(
                r#"INSERT INTO isahl."zc_id_message_rr_recipients" (ref_left, ref_right, feedback)
               SELECT $1, $2, 'read'::isahl.zc_id_message_rr_contact_info_feedback_enum
               WHERE NOT EXISTS (
                   SELECT 1 FROM isahl."zc_id_message_rr_recipients"
                   WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL
               )"#,
            )
            .bind(msg_id)
            .bind(info_id)
            .execute(pool)
            .await;

            if let Err(e) = r1b {
                return InboxActionResponse::fail(format!(
                    "标记已读失败(contact-info insert): {}",
                    e
                ));
            }
        }

        // 更新消息生命周期状态为"已读"
        let status_id = Self::ensure_read_status(pool).await;

        let status_id = match status_id {
            Some(id) => id,
            None => return InboxActionResponse::fail("创建已读状态失败"),
        };

        let row = match crud::audit_outbox::fetch_primary_status_row(pool, msg_id).await {
            Ok(r) => r,
            Err(e) => {
                return InboxActionResponse::fail(format!("读取当前状态失败: {}", e));
            }
        };
        // ref_left 全表唯一 → 活跃行迁移 / 软删行复活 / 无行插入：统一走 restore-aware upsert
        let old_status = row.filter(|(_, active)| *active).map(|(s, _)| s);

        let r2 = crud::audit_outbox::upsert_primary_status_raw(pool, msg_id, status_id, None)
            .await
            .map(|_| ());

        match r2 {
            Ok(_) => {
                // ADR D-010：主状态变更审计（pool 直插路径；失败不回滚业务）
                if let Err(e) = crud::audit_outbox::audit_primary_status(
                    pool,
                    msg_id,
                    old_status,
                    status_id,
                    Some(user_id),
                )
                .await
                {
                    common::telemetry::warn!(
                        "audit_primary_status enqueue failed (inbox {}): {}",
                        msg_id,
                        e
                    );
                }
                InboxActionResponse::ok("已标记为已读")
            }
            Err(e) => InboxActionResponse::fail(format!("更新生命周期状态失败: {}", e)),
        }
    }

    /// 软删除消息（发送人身份可删）
    ///
    /// 判据：行的 `fk_sender-addr` = 当前账号首选联系方式（模型声明 `fk_sender-addr →
    /// zc_id_contact_infos`，`fk-index.tsv:809`）。`created_by_id` 仅审计，不参与鉴权。
    pub async fn delete(pool: &PgPool, msg_id: i64, user_id: i64) -> InboxActionResponse {
        let sender_info_id = ContactsService::resolve_user_contact(pool, user_id)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.info_id);

        let result = sqlx::query(
            r#"UPDATE isahl.zc_id_message
                  SET deleted_at = $1
                WHERE id = $2
                  AND deleted_at IS NULL
                  AND "fk_sender-addr" = $3"#,
        )
        .bind(Utc::now())
        .bind(msg_id)
        .bind(sender_info_id)
        .execute(pool)
        .await;

        match result {
            Ok(r) if r.rows_affected() > 0 => InboxActionResponse::ok("消息已删除"),
            Ok(_) => InboxActionResponse::fail("消息不存在或无权删除"),
            Err(e) => InboxActionResponse::fail(format!("删除失败: {}", e)),
        }
    }

    /// 登录账号 → 首选联系方式 id（收件方身份；未绑定 ⇒ `None`，系统通知仍按 `ak_benefit_user` 可见）
    async fn user_info_id(pool: &PgPool, user_id: i64) -> Option<i64> {
        ContactsService::resolve_user_contact(pool, user_id)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.info_id)
    }

    /// 收件箱：当前账号收到的消息（收件身份 = 联系方式 id）
    ///
    /// 可见性 = 收件人关系行（`zc_id_message_rr_contact-info.ref_right` = 首选联系方式）
    /// ∨ 系统通知受益（`ak_benefit_user` 含登录账号）；`created_by_id` 仅审计，MUST NOT 判收件。
    /// 无登录上下文 ⇒ 空列表（MUST NOT 退化为全表读取）。
    pub async fn list_inbox(pool: &PgPool, user_id: Option<i64>, limit: i64) -> Vec<InboxMessage> {
        let Some(user_id) = user_id else {
            return Vec::new();
        };
        let info_id = Self::user_info_id(pool, user_id).await;
        sqlx::query_as::<_, InboxMessage>(INBOX_LIST_SQL)
            .bind(user_id)
            .bind(info_id)
            .bind(limit.clamp(1, 200))
            .fetch_all(pool)
            .await
            .unwrap_or_default()
    }

    /// 未读消息数（与 [`Self::list_inbox`] 同口径的独立 COUNT，不受列表 LIMIT 截断）
    pub async fn count_unread(pool: &PgPool, user_id: Option<i64>) -> i64 {
        let Some(user_id) = user_id else {
            return 0;
        };
        let info_id = Self::user_info_id(pool, user_id).await;
        sqlx::query_scalar::<_, i64>(INBOX_UNREAD_SQL)
            .bind(user_id)
            .bind(info_id)
            .fetch_one(pool)
            .await
            .unwrap_or(0)
    }

    /// 发件箱：当前账号发出的消息（`fk_sender-addr` 判据）
    ///
    /// MUST NOT 以 `created_by_id` 纳入（发送人身份唯一 = 联系方式）；未绑定联系方式 ⇒ 空列表。
    pub async fn list_outbox(pool: &PgPool, user_id: i64, limit: i64) -> OutboxResponse {
        let sender_info_id = ContactsService::resolve_user_contact(pool, user_id)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.info_id);
        let Some(info_id) = sender_info_id else {
            return OutboxResponse {
                messages: Vec::new(),
                sender_info_id: None,
            };
        };

        let messages = sqlx::query_as::<_, OutboxMessage>(
            r#"SELECT id, notice AS title, content, created_at
                 FROM isahl."zc_id_msgs-system"
                WHERE "fk_sender-addr" = $1
                  AND deleted_at IS NULL
                ORDER BY created_at DESC, id DESC
                LIMIT $2"#,
        )
        .bind(info_id)
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await
        .unwrap_or_default();

        OutboxResponse {
            messages,
            sender_info_id: Some(info_id),
        }
    }

    async fn ensure_read_status(pool: &PgPool) -> Option<i64> {
        let existing = sqlx::query_scalar::<_, i64>(
            r#"SELECT id FROM isahl."zc_id_stus-message" WHERE code = 'read' AND deleted_at IS NULL LIMIT 1"#,
        )
        .fetch_optional(pool)
        .await
        .unwrap_or(None);

        if let Some(id) = existing {
            return Some(id);
        }

        sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_stus-message" (code, notice, enable, flag) VALUES ('read', '已读', true, 'doing') RETURNING id"#,
        )
        .fetch_one(pool)
        .await
        .ok()
    }
    /// 发送站内信（单事务：插消息 + 插收件人记录）
    ///
    /// `sender_user_id` = 登录账号 id（审计列）；发送方身份 = 解析出的首选联系方式写入 `fk_sender-addr`。
    pub async fn send(
        pool: &PgPool,
        sender_user_id: i64,
        req: crate::models::SendMessageRequest,
    ) -> InboxActionResponse {
        if let Err(e) = req.validate() {
            return InboxActionResponse::fail(e);
        }

        // 发送方身份 MUST 先解析成功：落 NULL 后返回成功会让发件箱读面静默缺失
        let sender_info_id = match Self::sender_info_id(pool, sender_user_id).await {
            Ok(id) => id,
            Err(e) => return InboxActionResponse::fail(format!("发送消息失败: {e}")),
        };

        let mut tx = match pool.begin().await {
            Ok(t) => t,
            Err(e) => return InboxActionResponse::fail(format!("开启事务失败: {}", e)),
        };

        // 计算 fk_thread：如果回复，继承原消息的 fk_thread；否则 NULL
        let fk_thread = if let Some(prev_id) = req.previous_id {
            let thread_id: Option<i64> = sqlx::query_scalar(
                "SELECT fk_thread FROM isahl.zc_id_message WHERE id = $1 AND deleted_at IS NULL",
            )
            .bind(prev_id)
            .fetch_optional(&mut *tx)
            .await
            .unwrap_or(None);
            // 若原消息无 thread，用自己的 id 作为 thread；否则继承原 thread
            thread_id.or(Some(prev_id))
        } else {
            None
        };

        // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
        let (dk_scene, dk_factor, dk_function) =
            match ontology_binding::resolve_conn(&mut tx, ("JB", "GHC", "↓_KC")).await {
                Ok(v) => v,
                Err(e) => {
                    let _ = tx.rollback().await;
                    return InboxActionResponse::fail(format!("发送消息失败: 坐标解析失败 {}", e));
                }
            };

        // 插入消息主体（叶表 zc_id_msgs-system；zc_id_message 有子表，父表直写违规）
        // created_by_id = 登录账号（审计）；fk_sender-addr = 首选联系方式（业务身份）
        let msg_id: i64 = match sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_msgs-system"
                (notice, content, created_by_id, "fk_sender-addr", fk_previous, fk_thread, created_at, updated_at, dk_scene, dk_factor, dk_function)
            VALUES ($1, $2, $3, $4, $5, $6, NOW(), NOW(), $7, $8, $9)
            RETURNING id"#,
        )
        .bind(&req.title)
        .bind(&req.content)
        .bind(sender_user_id)
        .bind(sender_info_id)
        .bind(req.previous_id)
        .bind(fk_thread)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .fetch_one(&mut *tx)
        .await
        {
            Ok(id) => id,
            Err(e) => {
                let _ = tx.rollback().await;
                return InboxActionResponse::fail(format!("发送消息失败: {}", e));
            }
        };

        // 收件人 = 联系方式 id（消息层身份空间；与 `fk_sender-addr` / 参与方关系叶同口径）。
        // 非联系方式 id（如误传联系人 id）MUST 显式拒绝，禁止以错空间 id 落行。
        for &recipient_info_id in &req.recipient_ids {
            let exists: bool = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM isahl.zc_id_contact_infos WHERE id = $1 AND deleted_at IS NULL",
            )
            .bind(recipient_info_id)
            .fetch_one(pool)
            .await
            .unwrap_or(0)
                > 0;
            if !exists {
                let _ = tx.rollback().await;
                return InboxActionResponse::fail(format!(
                    "收件人 {recipient_info_id} 不是有效联系方式（zc_id_contact_infos），无法投递"
                ));
            }
            let r = sqlx::query(
                r#"INSERT INTO isahl."zc_id_message_rr_recipients"
                    (ref_left, ref_right, feedback)
                VALUES ($1, $2, NULL::isahl.zc_id_message_rr_contact_info_feedback_enum)"#,
            )
            .bind(msg_id)
            .bind(recipient_info_id)
            .execute(&mut *tx)
            .await;

            if let Err(e) = r {
                let _ = tx.rollback().await;
                return InboxActionResponse::fail(format!("添加收件人失败: {}", e));
            }
        }

        match tx.commit().await {
            Ok(_) => InboxActionResponse::ok("消息已发送"),
            Err(e) => InboxActionResponse::fail(format!("提交事务失败: {}", e)),
        }
    }
}
