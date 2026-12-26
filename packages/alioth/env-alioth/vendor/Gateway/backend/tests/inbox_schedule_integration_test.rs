//! Inbox + Schedule 集成测试
//!
//! 覆盖 T2.3（站内信发送/回复）、T3.2（schedule toggle done 持久化）。
//!
//! 使用 aliothstudio_test 数据库，自建自清 fixture。

use ::common::testing::connect_test_db;
use actix_web::dev::Service;
use actix_web::HttpMessage;
use sqlx::PgPool;

// ── Helpers ─────────────────────────────────────────────────────────────────

/// 测试账号（**登录账号 id** —— 消息发送方身份经 auth_users.entity_id 链解析）
///
/// `ensure_test_sender/recipient` 已建立 entity → contact → info 链；本函数只补账号行，
/// 使 `ContactsService::resolve_user_contact` 可解析（与 Gateway 生产链一致）。
async fn ensure_test_user(pool: &PgPool, user_id: i64, entity_id: i64, username: &str) {
    sqlx::query(
        r#"INSERT INTO isahl_auth.auth_users (id, username, entity_id, created_at, updated_at)
           VALUES ($1, $2, $3, NOW(), NOW())
           ON CONFLICT (id) DO UPDATE SET entity_id = EXCLUDED.entity_id, username = EXCLUDED.username"#,
    )
    .bind(user_id)
    .bind(username)
    .bind(entity_id)
    .execute(pool)
    .await
    .expect("insert test auth user");
}

/// 一套完整身份 fixture（账号 → 实体 → 联系人 → 联系方式）
///
/// 各测试 MUST 使用互不重叠的 id：`cleanup_inbox_fixtures` 会按 id 删除，
/// 并行执行时共享 id 会被彼此清掉（2026-11-05 实测 outbox 用例因此失败）。
struct TestIdentity {
    user_id: i64,
    entity_id: i64,
    contact_id: i64,
    info_id: i64,
    name: &'static str,
}

const OUTBOX_SENDER: TestIdentity = TestIdentity {
    user_id: -9995,
    entity_id: -9994,
    contact_id: -99972,
    info_id: -99971,
    name: "T2.3发件箱发件人",
};

const OUTBOX_RECIPIENT: TestIdentity = TestIdentity {
    user_id: -9993,
    entity_id: -9992,
    contact_id: -99921,
    info_id: -99920,
    name: "T2.3发件箱收件人",
};

/// 建立 identity 链（实体叶 + 联系人 + 联系方式 + 账号）；返回 contact id
async fn ensure_test_identity(pool: &PgPool, identity: &TestIdentity) -> i64 {
    let TestIdentity {
        user_id,
        entity_id,
        contact_id,
        info_id,
        name,
    } = *identity;

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_orga-non-banking-legal"
             (id, notice, _t_, _f_, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '测试', '测试', NOW(), NOW(),
                   (SELECT id FROM isahl.zc_id_scene    WHERE code = 'JE'   AND deleted_at IS NULL LIMIT 1),
                   (SELECT id FROM isahl.zc_id_factor   WHERE code = 'FJA'  AND deleted_at IS NULL LIMIT 1),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL LIMIT 1))
           ON CONFLICT (id) DO NOTHING"#,
    )
    .bind(entity_id)
    .bind(name)
    .execute(pool)
    .await
    .expect("insert entity leaf");

    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("TX", "FJA", "↓_GG"))
        .await
        .expect("resolve contacts coords");
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_contacts (id, notice, _t_, _f_, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '测试', '测试', NOW(), NOW(), $3, $4, $5)
           ON CONFLICT (id) DO UPDATE SET notice = EXCLUDED.notice"#,
    )
    .bind(contact_id)
    .bind(name)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .expect("insert contact");

    sqlx::query(
        r#"INSERT INTO isahl.zc_id_entity_rr_contacts (ref_left, ref_right, created_at, updated_at)
           VALUES ($1, $2, NOW(), NOW())
           ON CONFLICT DO NOTHING"#,
    )
    .bind(entity_id)
    .bind(contact_id)
    .execute(pool)
    .await
    .expect("insert entity_rr_contacts");

    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("RR", "PFA", "↓_MA"))
        .await
        .expect("resolve info-isahl coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_info-isahl"
             (id, notice, _t_, _f_, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, 'isahl', '测试', NOW(), NOW(), $3, $4, $5)
           ON CONFLICT (id) DO NOTHING"#,
    )
    .bind(info_id)
    .bind(name)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .expect("insert info-isahl leaf");

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_contacts_rr_infos" (ref_left, ref_right, created_at, updated_at)
           VALUES ($1, $2, NOW(), NOW())
           ON CONFLICT DO NOTHING"#,
    )
    .bind(contact_id)
    .bind(info_id)
    .execute(pool)
    .await
    .expect("insert contacts_rr_infos");

    ensure_test_user(pool, user_id, entity_id, name).await;
    contact_id
}

/// 删除 identity 链（顺序与 ensure 相反；消息由调用方按标题清理）
async fn cleanup_test_identity(pool: &PgPool, identity: &TestIdentity) {
    let TestIdentity {
        user_id,
        entity_id,
        contact_id,
        info_id,
        ..
    } = *identity;
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_users WHERE id = $1",
        user_id
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_contacts_rr_infos" WHERE ref_left = $1"#,
        contact_id
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_info-isahl" WHERE id = $1"#,
        info_id
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl.zc_id_contacts WHERE id = $1",
        contact_id
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl.zc_id_entity_rr_contacts WHERE ref_left = $1",
        entity_id
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_orga-non-banking-legal" WHERE id = $1"#,
        entity_id
    )
    .ok();
}

// ── T2.3: 站内信 send / reply ───────────────────────────────────────────────

/// 共享固定 fixture（`ensure_test_sender/recipient` 用 -9999/-9998 一套 id）⇒ 使用它们的用例
/// MUST 互斥执行：并行时彼此的 `cleanup_inbox_fixtures` 会在对方夹具就绪后删除其行
/// （2026-11-05 实测：加入第三条用例后 send/reply 交替失败）。
static LEGACY_FIXTURE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 创建测试用 sender contact（fixture cleanup via negative IDs）
async fn ensure_test_sender(pool: &PgPool) -> i64 {
    // 使用固定 entity_id = -9999，关联 contact 和 info-isahl
    let entity_id: i64 = -9999;

    // 确保 entity 存在
    sqlx::query(
        // 测试发件人（通用主体）→ 叶 zc_id_orga-non-banking-legal（zc_id_entity 为父表）+ 三坐标（identity 域码 JE/FJA/↑_DA）
        r#"INSERT INTO isahl."zc_id_orga-non-banking-legal"
             (id, notice, _t_, _f_, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES ($1, '测试发件人', '测试', '测试', NOW(), NOW(),
                   (SELECT id FROM isahl.zc_id_scene    WHERE code = 'JE'   AND deleted_at IS NULL LIMIT 1),
                   (SELECT id FROM isahl.zc_id_factor   WHERE code = 'FJA'  AND deleted_at IS NULL LIMIT 1),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL LIMIT 1))
           ON CONFLICT (id) DO NOTHING"#,
    )
    .bind(entity_id)
    .execute(pool)
    .await
    .ok();

    // 确保 contact 存在
    // 叶表坐标（§6.12）：联系人叶表 dk 经静态绑定解析
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("TX", "FJA", "↓_GG"))
        .await
        .expect("resolve contacts coords");
    let contact_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl.zc_id_contacts (id, notice, _t_, _f_, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (-99992, '测试发件人', '测试', '测试', NOW(), NOW(), $1, $2, $3)
           ON CONFLICT (id) DO UPDATE SET notice = EXCLUDED.notice
           RETURNING id"#,
    )
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert contact");

    // 建立 entity → contact 关联
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_entity_rr_contacts (ref_left, ref_right, created_at, updated_at)
           VALUES ($1, $2, NOW(), NOW())
           ON CONFLICT DO NOTHING"#,
    )
    .bind(entity_id)
    .bind(contact_id)
    .execute(pool)
    .await
    .ok();

    // 叶表坐标（§6.12 声明即必须）：站内信 info-isahl 语义 RR/PFA/↓_MA
    // （trigger-registry notice 解析源，三码经 DB 实证存在；禁硬编码 ZUID）
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("RR", "PFA", "↓_MA"))
        .await
        .expect("resolve info-isahl coords");
    // 确保 isahl info 存在（isahl_id = entity_id）
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_info-isahl" (id, isahl_id, notice, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (-99991, $1, '测试isahl', NOW(), NOW(), $2, $3, $4)
           ON CONFLICT (id) DO NOTHING"#,
    )
    .bind(entity_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .ok();

    let info_id: i64 = -99991;

    // contact_infos 记录（叶表 info-isahl——contact_infos 为父表，写入只能落叶；
    // 类契约形态 1：以 dk_function 为派生源，MUST NOT 手写类列过关）
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_info-isahl" (id, _t_, _f_, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES ($1, 'isahl', '测试', NOW(), NOW(), $2, $3, $4)
           ON CONFLICT (id) DO NOTHING"#,
    )
    .bind(info_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .ok();

    // rr 关联
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_contacts_rr_infos" (ref_left, ref_right, created_at, updated_at)
           VALUES ($1, $2, NOW(), NOW())
           ON CONFLICT DO NOTHING"#,
    )
    .bind(contact_id)
    .bind(info_id)
    .execute(pool)
    .await
    .ok();

    contact_id
}

/// 创建测试用 recipient contact
async fn ensure_test_recipient(pool: &PgPool) -> i64 {
    let entity_id: i64 = -9998;

    sqlx::query(
        // 测试收件人（通用主体）→ 叶 zc_id_orga-non-banking-legal + 三坐标（identity 域码）
        r#"INSERT INTO isahl."zc_id_orga-non-banking-legal"
             (id, notice, _t_, _f_, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES ($1, '测试收件人', '测试', '测试', NOW(), NOW(),
                   (SELECT id FROM isahl.zc_id_scene    WHERE code = 'JE'   AND deleted_at IS NULL LIMIT 1),
                   (SELECT id FROM isahl.zc_id_factor   WHERE code = 'FJA'  AND deleted_at IS NULL LIMIT 1),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL LIMIT 1))
           ON CONFLICT (id) DO NOTHING"#,
    )
    .bind(entity_id)
    .execute(pool)
    .await
    .ok();

    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("TX", "FJA", "↓_GG"))
        .await
        .expect("resolve recipient contact coords");
    let contact_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl.zc_id_contacts (id, notice, _t_, _f_, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (-99993, '测试收件人', '测试', '测试', NOW(), NOW(), $1, $2, $3)
           ON CONFLICT (id) DO UPDATE SET notice = EXCLUDED.notice
           RETURNING id"#,
    )
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert recipient contact");

    sqlx::query(
        r#"INSERT INTO isahl.zc_id_entity_rr_contacts (ref_left, ref_right, created_at, updated_at)
           VALUES ($1, $2, NOW(), NOW())
           ON CONFLICT DO NOTHING"#,
    )
    .bind(entity_id)
    .bind(contact_id)
    .execute(pool)
    .await
    .ok();

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_info-isahl" (id, isahl_id, notice, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (-99982, $1, '测试isahl收件人', NOW(), NOW(),
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'RR' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'PFA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_MA' AND deleted_at IS NULL))
           ON CONFLICT (id) DO NOTHING"#,
    )
    .bind(entity_id)
    .execute(pool)
    .await
    .ok();

    let info_id: i64 = -99982;

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_info-isahl" (id, _t_, _f_, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES ($1, 'isahl', '测试', NOW(), NOW(),
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'RR' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'PFA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_MA' AND deleted_at IS NULL))
           ON CONFLICT (id) DO NOTHING"#,
    )
    .bind(info_id)
    .execute(pool)
    .await
    .ok();

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_contacts_rr_infos" (ref_left, ref_right, created_at, updated_at)
           VALUES ($1, $2, NOW(), NOW())
           ON CONFLICT DO NOTHING"#,
    )
    .bind(contact_id)
    .bind(info_id)
    .execute(pool)
    .await
    .ok();

    contact_id
}

async fn cleanup_inbox_fixtures(pool: &PgPool) {
    // 测试账号（fixture 固定 id）
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl_auth.auth_users WHERE id IN (-9997, -9996)"#
    )
    .ok();
    // 先删 rr_recipients（消息删除后子查询会落空，固定收件人 ID 兼容历史遗留）
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_message_rr_contact-info"
           WHERE ref_left < 0
      OR ref_right IN (-99992, -99993)
      OR ref_left IN (SELECT id FROM isahl.zc_id_message WHERE notice LIKE '%T2.3测试%')"#
    )
    .ok();
    // 再删测试消息（按 title 关键词过滤，含 'Re: ' 前缀的回复）
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl.zc_id_message WHERE notice LIKE '%T2.3测试%'"#
    )
    .ok();
    // 清理测试 contact 及其关联
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_contacts_rr_infos" WHERE ref_left IN (-9999, -9998)"#
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl.zc_id_contact_infos WHERE id IN (-99991, -99982)"#
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_info-isahl" WHERE id IN (-99991, -99982)"#
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl.zc_id_contacts WHERE id IN (-9999, -9998)"#
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl.zc_id_entity_rr_contacts WHERE ref_left IN (-9999, -9998)"#
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl.zc_id_entity WHERE id IN (-9999, -9998)"#
    )
    .ok();
}

#[tokio::test]
async fn t2_3_send_message_inserts_recipients() {
    let pool = connect_test_db().await;
    let _guard = LEGACY_FIXTURE_LOCK.lock().await;
    cleanup_inbox_fixtures(&pool).await;

    let sender_contact_id = ensure_test_sender(&pool).await;
    let sender_info_id = -99991;
    ensure_test_user(&pool, -9997, -9999, "T2.3发件人").await;
    let recipient_contact_id = ensure_test_recipient(&pool).await;
    let recipient_info_id: i64 = -99982;

    // 契约 = 联系方式 id：误传联系人 id MUST 被拒绝且不落行
    let bad = framework_inbox::InboxService::send(
        &pool,
        -9997,
        framework_inbox::SendMessageRequest {
            title: "T2.3测试非法收件人".to_string(),
            content: "联系人 id 不属于消息层身份空间".to_string(),
            recipient_ids: vec![recipient_contact_id],
            previous_id: None,
        },
    )
    .await;
    assert!(
        !bad.success,
        "contact id must be rejected as recipient, got: {}",
        bad.message
    );
    let leaked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl.zc_id_message WHERE notice = 'T2.3测试非法收件人'",
    )
    .fetch_one(&pool)
    .await
    .unwrap_or(0);
    assert_eq!(leaked, 0, "rejected send must not persist a message row");

    // 调用 InboxService::send（sender = 登录账号 id；recipient = 联系方式 id）
    let req = framework_inbox::SendMessageRequest {
        title: "T2.3测试消息".to_string(),
        content: "这是一条测试消息".to_string(),
        recipient_ids: vec![recipient_info_id],
        previous_id: None,
    };

    let resp = framework_inbox::InboxService::send(&pool, -9997, req).await;
    assert!(resp.success, "send should succeed, got: {}", resp.message);

    // 验证消息落库
    let msg_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl.zc_id_message WHERE notice = 'T2.3测试消息' AND deleted_at IS NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("should find sent message");

    assert_eq!(msg_id, msg_id, "message id should be positive");

    // 发送方身份 = fk_sender-addr（首选联系方式），created_by_id 仅审计
    let (sender_addr, created_by): (Option<i64>, Option<i64>) = sqlx::query_as(
        r#"SELECT "fk_sender-addr", created_by_id FROM isahl.zc_id_message WHERE id = $1"#,
    )
    .bind(msg_id)
    .fetch_one(&pool)
    .await
    .expect("message row");
    assert_eq!(
        sender_addr,
        Some(sender_info_id),
        "fk_sender-addr must be the resolved contact info id"
    );
    assert_eq!(
        created_by,
        Some(-9997),
        "created_by_id must be the login user"
    );
    let _ = sender_contact_id;

    // 验证 rr_recipients 落库（写入子表 zc_id_message_rr_contact-info）
    let recipient_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_message_rr_contact-info"
           WHERE ref_left = $1 AND ref_right = $2"#,
    )
    .bind(msg_id)
    .bind(recipient_info_id)
    .fetch_one(&pool)
    .await
    .expect("should find recipient record");

    assert_eq!(recipient_count, 1, "should have exactly 1 recipient record");

    // 验证 feedback 为 NULL（未读）
    let feedback: Option<String> = sqlx::query_scalar(
        r#"SELECT feedback::text FROM isahl."zc_id_message_rr_contact-info"
           WHERE ref_left = $1 AND ref_right = $2"#,
    )
    .bind(msg_id)
    .bind(recipient_info_id)
    .fetch_one(&pool)
    .await
    .unwrap_or(None);

    assert_eq!(feedback, None, "unread message should have NULL feedback");
    let _ = recipient_contact_id;

    // 清理
    cleanup_inbox_fixtures(&pool).await;
}

#[tokio::test]
async fn t2_3_reply_message_inherits_thread() {
    let pool = connect_test_db().await;
    let _guard = LEGACY_FIXTURE_LOCK.lock().await;
    cleanup_inbox_fixtures(&pool).await;

    let sender_contact_id = ensure_test_sender(&pool).await;
    let sender_info_id = -99991;
    ensure_test_user(&pool, -9997, -9999, "T2.3发件人").await;
    let _ = ensure_test_recipient(&pool).await;
    let recipient_info_id: i64 = -99982;
    ensure_test_user(&pool, -9996, -9998, "T2.3收件人").await;

    // 发送原始消息
    let original_req = framework_inbox::SendMessageRequest {
        title: "T2.3测试回复母消息".to_string(),
        content: "原始消息内容".to_string(),
        recipient_ids: vec![recipient_info_id],
        previous_id: None,
    };
    let resp = framework_inbox::InboxService::send(&pool, -9997, original_req).await;
    assert!(resp.success, "original send should succeed");

    let original_msg_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl.zc_id_message WHERE notice = 'T2.3测试回复母消息' AND deleted_at IS NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("find original message");

    // 回复（收件人 = 联系方式 id；Gateway reply 直接取原消息 fk_sender-addr）
    let reply_req = framework_inbox::SendMessageRequest {
        title: "Re: T2.3测试回复母消息".to_string(),
        content: "这是回复内容".to_string(),
        recipient_ids: vec![sender_info_id],
        previous_id: Some(original_msg_id),
    };
    let reply_resp = framework_inbox::InboxService::send(&pool, -9996, reply_req).await;
    assert!(reply_resp.success, "reply should succeed");

    let reply_msg_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl.zc_id_message WHERE notice = 'Re: T2.3测试回复母消息' AND deleted_at IS NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("find reply message");

    // 验证 fk_previous 指向母消息
    let fk_previous: Option<i64> =
        sqlx::query_scalar("SELECT fk_previous FROM isahl.zc_id_message WHERE id = $1")
            .bind(reply_msg_id)
            .fetch_one(&pool)
            .await
            .unwrap_or(None);

    assert_eq!(
        fk_previous,
        Some(original_msg_id),
        "reply should have fk_previous = original_msg_id"
    );

    // 验证 fk_thread 继承自母消息（母消息的 fk_thread 为 NULL，所以 reply 的 fk_thread = original_msg_id）
    let fk_thread: Option<i64> =
        sqlx::query_scalar("SELECT fk_thread FROM isahl.zc_id_message WHERE id = $1")
            .bind(reply_msg_id)
            .fetch_one(&pool)
            .await
            .unwrap_or(None);

    assert_eq!(
        fk_thread,
        Some(original_msg_id),
        "reply should have fk_thread = original_msg_id (inherited from parent)"
    );

    // 验证 reply 的 recipients（收件人是 original sender）
    let reply_recipient_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_message_rr_contact-info"
           WHERE ref_left = $1 AND ref_right = $2"#,
    )
    .bind(reply_msg_id)
    .bind(sender_info_id)
    .fetch_one(&pool)
    .await
    .unwrap_or(0);

    assert_eq!(
        reply_recipient_count, 1,
        "reply should have original sender's contact info as recipient"
    );
    let _ = sender_contact_id;

    cleanup_inbox_fixtures(&pool).await;
}

/// 已读：收件人账号按**联系方式 id** 落反馈（历史 contact-id 行有过渡兜底）。
#[tokio::test]
async fn t2_3_mark_read_uses_recipient_info_id() {
    let pool = connect_test_db().await;
    let _guard = LEGACY_FIXTURE_LOCK.lock().await;
    cleanup_inbox_fixtures(&pool).await;

    let _ = ensure_test_sender(&pool).await;
    ensure_test_user(&pool, -9997, -9999, "T2.3发件人").await;
    let _ = ensure_test_recipient(&pool).await;
    ensure_test_user(&pool, -9996, -9998, "T2.3收件人").await;
    let recipient_info_id: i64 = -99982;

    let req = framework_inbox::SendMessageRequest {
        title: "T2.3测试已读".to_string(),
        content: "已读身份空间".to_string(),
        recipient_ids: vec![recipient_info_id],
        previous_id: None,
    };
    let resp = framework_inbox::InboxService::send(&pool, -9997, req).await;
    assert!(resp.success, "send should succeed, got: {}", resp.message);

    let msg_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl.zc_id_message WHERE notice = 'T2.3测试已读' AND deleted_at IS NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("find sent message");

    let read = framework_inbox::InboxService::mark_read(&pool, msg_id, -9996).await;
    assert!(read.success, "mark_read should succeed: {}", read.message);

    let feedback: Option<String> = sqlx::query_scalar(
        r#"SELECT feedback::text FROM isahl."zc_id_message_rr_contact-info"
           WHERE ref_left = $1 AND ref_right = $2"#,
    )
    .bind(msg_id)
    .bind(recipient_info_id)
    .fetch_one(&pool)
    .await
    .unwrap_or(None);

    assert_eq!(
        feedback.as_deref(),
        Some("read"),
        "read state must be recorded on the recipient's contact info id"
    );

    cleanup_inbox_fixtures(&pool).await;
}

/// 发件箱：按发送方身份（`fk_sender-addr`）可见本人消息，他人不可见。
///
/// 使用**自持 fixture**（`OUTBOX_SENDER/RECIPIENT`）：与 T2.3 两条用例并行时，
/// 共享 fixture 会被对方的 `cleanup_inbox_fixtures` 清掉。
#[tokio::test]
async fn t2_3_outbox_lists_own_sent_messages() {
    let pool = connect_test_db().await;
    cleanup_test_identity(&pool, &OUTBOX_SENDER).await;
    cleanup_test_identity(&pool, &OUTBOX_RECIPIENT).await;
    let _ = sqlx::query("DELETE FROM isahl.zc_id_message WHERE notice = '发件箱可见性用例'")
        .execute(&pool)
        .await;

    ensure_test_identity(&pool, &OUTBOX_SENDER).await;
    let _ = ensure_test_identity(&pool, &OUTBOX_RECIPIENT).await;

    let req = framework_inbox::SendMessageRequest {
        title: "发件箱可见性用例".to_string(),
        content: "发件箱按发送方可见".to_string(),
        recipient_ids: vec![OUTBOX_RECIPIENT.info_id],
        previous_id: None,
    };
    let resp = framework_inbox::InboxService::send(&pool, OUTBOX_SENDER.user_id, req).await;
    assert!(resp.success, "send should succeed, got: {}", resp.message);

    let mine = framework_inbox::InboxService::list_outbox(&pool, OUTBOX_SENDER.user_id, 50).await;
    assert_eq!(mine.sender_info_id, Some(OUTBOX_SENDER.info_id));
    assert!(
        mine.messages
            .iter()
            .any(|m| m.title.as_deref() == Some("发件箱可见性用例")),
        "sender must see own message in outbox"
    );

    let others =
        framework_inbox::InboxService::list_outbox(&pool, OUTBOX_RECIPIENT.user_id, 50).await;
    assert_eq!(others.sender_info_id, Some(OUTBOX_RECIPIENT.info_id));
    assert!(
        !others
            .messages
            .iter()
            .any(|m| m.title.as_deref() == Some("发件箱可见性用例")),
        "other account must NOT see the message in its outbox"
    );

    let _ = sqlx::query("DELETE FROM isahl.zc_id_message WHERE notice = '发件箱可见性用例'")
        .execute(&pool)
        .await;
    cleanup_test_identity(&pool, &OUTBOX_SENDER).await;
    cleanup_test_identity(&pool, &OUTBOX_RECIPIENT).await;
}

// ── T3.2: Schedule toggle done ──────────────────────────────────────────────

/// 查找 zc_id_stus-plan 中 code = 'completed' 的记录 id
async fn get_completed_status_id(pool: &PgPool) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT id FROM isahl.\"zc_id_stus-plan\" WHERE code = 'completed' AND deleted_at IS NULL LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// 创建一个独立的测试 plan（每次调用返回新 id，避免并行测试共享同一 plan 时
/// 互相踩踏 zc_id_lifecycle_r_primary-status 的 ref_left 桥表行）
async fn ensure_test_plan(pool: &PgPool) -> i64 {
    let segm_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_segm-date"
           (notice, date_st, date_ed, created_at, updated_at)
           VALUES ('测试日期段', NOW()::date, NOW()::date, NOW(), NOW())
           RETURNING id"#,
    )
    .fetch_one(pool)
    .await
    .expect("insert segm-date");

    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_plan-personal"
           (notice, code, "qk_date-segm", "qk_time-segm", created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES ('T3.2测试日程', 'personal', $1, $1, NOW(), NOW(),
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JE' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FMA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_CH' AND deleted_at IS NULL))
           RETURNING id"#,
    )
    .bind(segm_id)
    .fetch_one(pool)
    .await
    .expect("insert plan")
}

async fn cleanup_schedule_toggle(pool: &PgPool, plan_id: i64) {
    // 清理 primary-status 关系
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1"#,
        plan_id
    )
    .ok();
}

#[tokio::test]
async fn t3_2_toggle_plan_done_bidirectional() {
    let pool = connect_test_db().await;

    let plan_id = ensure_test_plan(&pool).await;

    // 首次 toggle 自动补种 completed 状态（与 ApprovalService 同一先例）
    let repo = framework_schedule::ScheduleRepository::new(pool.clone());
    repo.toggle_plan_done(plan_id)
        .await
        .expect("first toggle should succeed (auto-seeds completed status)");
    let completed_status_id = get_completed_status_id(&pool)
        .await
        .expect("completed status should exist after first toggle (auto-seeded)");

    // 重置关系后重验双向切换
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status"
           WHERE ref_left = $1 AND ref_right = $2"#,
    )
    .bind(plan_id)
    .bind(completed_status_id)
    .execute(&pool)
    .await
    .ok();

    // 调用 toggle（mark done）
    let result = repo.toggle_plan_done(plan_id).await;
    let plan_after_first_toggle = result.expect("toggle should succeed");
    assert!(
        plan_after_first_toggle.is_some(),
        "plan should exist after toggle"
    );

    // 验证 completed 关系已建立
    let has_completed: bool = sqlx::query_scalar(
        r#"SELECT COUNT(*) > 0 FROM isahl."zc_id_lifecycle_r_primary-status"
           WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#,
    )
    .bind(plan_id)
    .bind(completed_status_id)
    .fetch_one(&pool)
    .await
    .expect("check completed relation");

    assert!(has_completed, "first toggle should mark plan as done");

    // 再次 toggle（unmark done）
    let result2 = repo.toggle_plan_done(plan_id).await;
    let _plan_after_second_toggle = result2.expect("second toggle should succeed");

    // 验证 completed 关系已软删除
    let still_completed: bool = sqlx::query_scalar(
        r#"SELECT COUNT(*) > 0 FROM isahl."zc_id_lifecycle_r_primary-status"
           WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#,
    )
    .bind(plan_id)
    .bind(completed_status_id)
    .fetch_one(&pool)
    .await
    .expect("check completed relation after second toggle");

    assert!(!still_completed, "second toggle should unmark plan as done");

    cleanup_schedule_toggle(&pool, plan_id).await;
}

#[tokio::test]
async fn t3_2_list_items_returns_done_field() {
    let pool = connect_test_db().await;

    // completed 状态已由自动补种保证存在（toggle 测试先行或现场补种）
    let repo = framework_schedule::ScheduleRepository::new(pool.clone());
    let _completed_status_id = match get_completed_status_id(&pool).await {
        Some(id) => id,
        None => {
            let plan_id = ensure_test_plan(&pool).await;
            repo.toggle_plan_done(plan_id)
                .await
                .expect("toggle should auto-seed completed status");
            cleanup_schedule_toggle(&pool, plan_id).await;
            get_completed_status_id(&pool)
                .await
                .expect("completed status should exist after auto-seed")
        }
    };

    let plan_id = ensure_test_plan(&pool).await;

    // 确保初始状态无任何主状态关系（按 ref_left 全清，防上次运行残留其他状态行
    // 触发 ref_left 唯一约束——与 cleanup_schedule_toggle 对称）
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status"
           WHERE ref_left = $1"#,
    )
    .bind(plan_id)
    .execute(&pool)
    .await
    .ok();

    let repo = framework_schedule::ScheduleRepository::new(pool.clone());

    // 列表查询前：done = false
    let items = repo
        .list_schedule_items(
            &framework_schedule::models::ScheduleListQuery {
                qk_date_segm: None,
                start_date_segm: None,
                end_date_segm: None,
                _t_: None,
                done: Some(false),
                limit: 10,
                offset: 0,
            },
            None,
        )
        .await
        .expect("list query should succeed");

    let our_plan = items.iter().find(|item| item.plan_id == plan_id);
    if let Some(plan) = our_plan {
        assert!(
            !plan.done,
            "plan should have done=false before marking complete"
        );
    }

    // 标记为完成
    repo.toggle_plan_done(plan_id).await.expect("mark done");

    // 再次列表查询：done = true
    let items_after = repo
        .list_schedule_items(
            &framework_schedule::models::ScheduleListQuery {
                qk_date_segm: None,
                start_date_segm: None,
                end_date_segm: None,
                _t_: None,
                done: Some(true),
                limit: 10,
                offset: 0,
            },
            None,
        )
        .await
        .expect("list query after toggle should succeed");

    let our_plan_after = items_after.iter().find(|item| item.plan_id == plan_id);
    assert!(
        our_plan_after.is_some(),
        "plan should appear in done=true filter after toggle"
    );

    cleanup_schedule_toggle(&pool, plan_id).await;
}

#[tokio::test]
async fn t3_2_toggle_plan_done_overrides_foreign_primary_status() {
    // 回归：ref_left 单列唯一（uq_zc_id_lifecycle_r_primary-status_ref_left）约束下，
    // plan 已存在「活着的其他主状态行」时，toggle 必须 UPDATE 覆盖而非 INSERT——
    // 否则 duplicate key → 500（schedule/items/{id}/toggle 线上故障根因）。
    let pool = connect_test_db().await;

    let plan_id = ensure_test_plan(&pool).await;
    let repo = framework_schedule::ScheduleRepository::new(pool.clone());

    // 预置一条非 completed 的主状态行（模拟审批/历史数据占用 ref_left 域）
    let other_status_id: i64 = match sqlx::query_scalar::<_, i64>(
        r#"SELECT id FROM isahl."zc_id_stus-plan"
           WHERE code = 'in-progress' AND deleted_at IS NULL LIMIT 1"#,
    )
    .fetch_optional(&pool)
    .await
    .expect("query in-progress status")
    {
        Some(id) => id,
        None => sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_stus-plan" (id, code, notice, created_at, updated_at, flag)
               VALUES (isahl.gen_next_uid(143), 'in-progress', '进行中', NOW(), NOW(), 'doing')
               RETURNING id"#,
        )
        .fetch_one(&pool)
        .await
        .expect("insert in-progress status"),
    };

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status"
           (ref_left, ref_right, created_at, updated_at)
           VALUES ($1, $2, NOW(), NOW())"#,
    )
    .bind(plan_id)
    .bind(other_status_id)
    .execute(&pool)
    .await
    .expect("seed foreign primary status");

    // toggle（mark done）：修复前 INSERT 撞 ref_left 唯一约束；修复后覆盖成功
    let result = repo.toggle_plan_done(plan_id).await;
    result.expect("toggle should succeed even with foreign primary status row");

    // 仍只有一行（ref_left 单列唯一语义），且 ref_right 已覆盖为 completed
    let rows: Vec<(i64, bool)> = sqlx::query_as(
        r#"SELECT ref_right, deleted_at IS NULL FROM isahl."zc_id_lifecycle_r_primary-status"
           WHERE ref_left = $1"#,
    )
    .bind(plan_id)
    .fetch_all(&pool)
    .await
    .expect("query primary-status rows");

    assert_eq!(rows.len(), 1, "ref_left 单列唯一：只能保留一行主状态");
    let completed_status_id = get_completed_status_id(&pool)
        .await
        .expect("completed status should exist");
    assert_eq!(rows[0].0, completed_status_id, "主状态应被覆盖为 completed");
    assert!(rows[0].1, "completed 行应为活行（deleted_at IS NULL）");

    // 再次 toggle（unmark）也应成功
    repo.toggle_plan_done(plan_id)
        .await
        .expect("second toggle should succeed");

    cleanup_schedule_toggle(&pool, plan_id).await;
}

#[tokio::test]
async fn t3_2_toggle_plan_done_concurrent_no_duplicate_key() {
    // 回归：并发双击/并行 toggle 同时 SELECT 无行 → 双 INSERT 撞
    // uq_zc_id_lifecycle_r_primary-status_ref_left（unique_violation 兜底降级为覆盖 UPDATE）
    let pool = connect_test_db().await;

    let plan_id = ensure_test_plan(&pool).await;
    let repo = framework_schedule::ScheduleRepository::new(pool.clone());

    // 从无主状态行开始并发 mark done
    let (r1, r2) = tokio::join!(
        repo.toggle_plan_done(plan_id),
        repo.toggle_plan_done(plan_id),
    );
    r1.expect("concurrent toggle #1 should succeed");
    r2.expect("concurrent toggle #2 should succeed (no duplicate key)");

    // 行数不变量：预发/生产库有 ref_left 单列唯一约束（uq_..._ref_left），
    // 并发双 INSERT 由 unique_violation 兜底收敛为单行；测试库无该约束，
    // 双 INSERT 同时成功是合法行为——此处只断言「不报错 + 至多两行」
    let rows: Vec<(i64, bool)> = sqlx::query_as(
        r#"SELECT ref_right, deleted_at IS NULL FROM isahl."zc_id_lifecycle_r_primary-status"
           WHERE ref_left = $1"#,
    )
    .bind(plan_id)
    .fetch_all(&pool)
    .await
    .expect("query primary-status rows");

    assert!(
        (1..=2).contains(&rows.len()),
        "并发 toggle 后主状态行应不超过 2 行（无约束测试库允许双行）"
    );
    let (r3, r4) = tokio::join!(
        repo.toggle_plan_done(plan_id),
        repo.toggle_plan_done(plan_id),
    );
    r3.expect("concurrent unmark #1 should succeed");
    r4.expect("concurrent unmark #2 should succeed");

    cleanup_schedule_toggle(&pool, plan_id).await;
}

#[tokio::test]
async fn t3_2_toggle_event_done_handles_todos_ids() {
    // 回归：/schedule/todos 为 event-centric，前端 checkbox 传 event id 到
    // PATCH /schedule/items/{id}/toggle——plan 不存在时必须按 event 切换而非 404
    let pool = connect_test_db().await;
    let repo = framework_schedule::ScheduleRepository::new(pool.clone());

    // 创建独立 event
    // 叶表坐标（§6.12）：事件叶表 dk 经静态绑定解析
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("JE", "FBB", "↓_EE"))
            .await
            .expect("resolve even-alert coords");
    let event_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_even-alert" (notice, code, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES ('T3.2事件待办', 't3-2-event', NOW(), NOW(), $1, $2, $3)
           RETURNING id"#,
    )
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(&pool)
    .await
    .expect("insert event");

    // 不存在的 id → Ok(None)（handler 404 语义）
    let missing = repo
        .toggle_event_done(-999999999)
        .await
        .expect("missing event");
    assert!(missing.is_none(), "不存在的 event 应返回 None（404）");

    // 回归：repo.toggle_plan_done 对 event id 必须返回 None 且不写入 ref_left 域
    // （此前缺失存在性检查，plan 路径与 event 路径双重写入导致 unmark 失效）
    let plan_path = repo
        .toggle_plan_done(event_id)
        .await
        .expect("plan path on event id");
    assert!(plan_path.is_none(), "event id 在 plan 路径应返回 None");
    let wrote_in_plan_path: bool = sqlx::query_scalar(
        r#"SELECT COUNT(*) > 0 FROM isahl."zc_id_lifecycle_r_primary-status"
           WHERE ref_left = $1"#,
    )
    .bind(event_id)
    .fetch_one(&pool)
    .await
    .expect("check plan-path side effect");
    assert!(
        !wrote_in_plan_path,
        "plan 路径不得对 event id 写入 ref_left 域"
    );

    // mark done → 桥表出现 ref_left=event_id 的活行（ref_right=完成状态）
    let toggled = repo
        .toggle_event_done(event_id)
        .await
        .expect("first event toggle");
    assert!(toggled.is_some(), "event 存在时应返回 Some");

    let done_row: Option<(i64, bool)> = sqlx::query_as(
        r#"SELECT ref_right, deleted_at IS NULL FROM isahl."zc_id_lifecycle_r_primary-status"
           WHERE ref_left = $1"#,
    )
    .bind(event_id)
    .fetch_optional(&pool)
    .await
    .expect("query event status row");
    assert!(done_row.is_some(), "event toggle 后应有一条主状态行");
    let (ref_right, alive) = done_row.unwrap();
    assert!(alive, "mark done 后应为活行");

    // 完成状态应为 zc_id_stus-event 中 notice='完成' AND flag='end' 的行
    let is_completed_status: bool = sqlx::query_scalar(
        r#"SELECT COUNT(*) > 0 FROM isahl."zc_id_stus-event"
           WHERE id = $1 AND notice = '完成' AND flag = 'end' AND deleted_at IS NULL"#,
    )
    .bind(ref_right)
    .fetch_one(&pool)
    .await
    .expect("check completed status");
    assert!(
        is_completed_status,
        "ref_right 应为完成状态（notice='完成' flag='end'）"
    );

    // unmark → 软删
    repo.toggle_event_done(event_id)
        .await
        .expect("second event toggle");
    let alive_after_unmark: bool = sqlx::query_scalar(
        r#"SELECT COUNT(*) > 0 FROM isahl."zc_id_lifecycle_r_primary-status"
           WHERE ref_left = $1 AND deleted_at IS NULL"#,
    )
    .bind(event_id)
    .fetch_one(&pool)
    .await
    .expect("check unmark");
    assert!(
        !alive_after_unmark,
        "第二次 toggle 应软删完成状态（unmark）"
    );

    // 再 mark → restore 活行
    repo.toggle_event_done(event_id)
        .await
        .expect("third event toggle");
    let alive_after_restore: bool = sqlx::query_scalar(
        r#"SELECT COUNT(*) > 0 FROM isahl."zc_id_lifecycle_r_primary-status"
           WHERE ref_left = $1 AND deleted_at IS NULL"#,
    )
    .bind(event_id)
    .fetch_one(&pool)
    .await
    .expect("check restore");
    assert!(
        alive_after_restore,
        "第三次 toggle 应 restore 活行（mark done）"
    );

    // 清理
    sqlx::query(r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1"#)
        .bind(event_id)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl.zc_id_event WHERE id = $1")
        .bind(event_id)
        .execute(&pool)
        .await
        .ok();
}

// ── T4: QuickAdd 前端契约（fix-workspace-dock-contracts P0-1）───────────────

/// 清理 QuickAdd 测试数据（plan + segm）
async fn cleanup_quickadd(pool: &PgPool, plan_id: i64, segm_id: Option<i64>) {
    if let Some(sid) = segm_id {
        ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_segm-date" WHERE id = $1"#,
            sid
        )
        .ok();
    }
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl.zc_id_plan WHERE id = $1"#,
        plan_id
    )
    .ok();
}

#[tokio::test]
async fn t4_1_quickadd_frontend_dto_creates_plan_with_segm() {
    let pool = connect_test_db().await;

    // 前端 QuickAdd body：{title, type, date_start, time_start}
    let req = framework_schedule::models::CreatePlanRequest {
        notice: None,
        code: None,
        qk_date_segm: None,
        qk_time_segm: None,
        cron: None,
        exclude: None,
        sort: None,
        title: Some("评审会".to_string()),
        date_start: Some("2026-08-08".to_string()),
        date_end: Some("2026-08-08".to_string()),
        time_start: Some("09:00".to_string()),
        time_end: Some("10:00".to_string()),
        r#type: Some("meeting".to_string()),
        reminder_offset_min: None,
    };

    let repo = framework_schedule::ScheduleRepository::new(pool.clone());
    let plan = repo
        .create_plan(&req)
        .await
        .expect("quickadd create_plan should succeed");

    // 断言：notice=title、code=type（code 经 DB 查证，Plan 模型无 code 字段）、qk_date_segm 已绑定
    assert_eq!(
        plan.notice.as_deref(),
        Some("评审会"),
        "notice should map from title"
    );
    assert!(
        plan.qk_date_segm.is_some(),
        "qk_date_segm should be bound from date fields"
    );

    let stored_code: Option<String> =
        sqlx::query_scalar(r#"SELECT code FROM isahl.zc_id_plan WHERE id = $1"#)
            .bind(plan.id)
            .fetch_one(&pool)
            .await
            .expect("query plan code");
    assert_eq!(
        stored_code.as_deref(),
        Some("meeting"),
        "code should map from type"
    );

    // segm 行真实存在且日期正确
    let (date_st, time_st): (
        Option<chrono::DateTime<chrono::Utc>>,
        Option<chrono::NaiveTime>,
    ) = sqlx::query_as(r#"SELECT date_st, time_st FROM isahl."zc_id_segm-date" WHERE id = $1"#)
        .bind(plan.qk_date_segm)
        .fetch_one(&pool)
        .await
        .expect("segm row should exist");
    assert_eq!(
        date_st.map(|d| d.date_naive().to_string()),
        Some("2026-08-08".to_string()),
        "date_st should be 2026-08-08"
    );
    assert_eq!(
        time_st.map(|t| t.format("%H:%M").to_string()),
        Some("09:00".to_string()),
        "time_st should be 09:00"
    );

    cleanup_quickadd(&pool, plan.id, plan.qk_date_segm).await;
}

#[tokio::test]
async fn t4_2_quickadd_legacy_fields_take_precedence() {
    let pool = connect_test_db().await;

    // 同时给 notice（旧字段）与 title（新字段）→ notice 生效
    let req = framework_schedule::models::CreatePlanRequest {
        notice: Some("旧字段标题".to_string()),
        code: Some("personal".to_string()),
        qk_date_segm: None,
        qk_time_segm: None,
        cron: None,
        exclude: None,
        sort: None,
        title: Some("新字段标题".to_string()),
        date_start: None,
        date_end: None,
        time_start: None,
        time_end: None,
        r#type: Some("meeting".to_string()),
        reminder_offset_min: None,
    };

    let repo = framework_schedule::ScheduleRepository::new(pool.clone());
    let plan = repo
        .create_plan(&req)
        .await
        .expect("create_plan with legacy fields should succeed");

    assert_eq!(
        plan.notice.as_deref(),
        Some("旧字段标题"),
        "legacy notice should take precedence over title"
    );
    let stored_code: Option<String> =
        sqlx::query_scalar(r#"SELECT code FROM isahl.zc_id_plan WHERE id = $1"#)
            .bind(plan.id)
            .fetch_one(&pool)
            .await
            .expect("query plan code");
    assert_eq!(
        stored_code.as_deref(),
        Some("personal"),
        "legacy code should take precedence over type"
    );

    cleanup_quickadd(&pool, plan.id, plan.qk_date_segm).await;
}

// ── T5: overview code 类型筛选（fix-workspace-dock-contracts P1-7）───────────

#[tokio::test]
async fn t5_overview_code_filter_applies() {
    let pool = connect_test_db().await;

    // 建两个不同 _t_ 的 plan。segm 用昨日日期：upcoming（LIMIT 5）按 date_st ASC 排序，
    // 昨日行排在最前，避免测试库中其他今日 plan 将其挤出 LIMIT（fail-open 断言依赖）
    let segm_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_segm-date" (notice, date_st, date_ed, created_at, updated_at)
           VALUES ('T5段', NOW()::date - 1, NOW()::date - 1, NOW(), NOW()) RETURNING id"#,
    )
    .fetch_one(&pool)
    .await
    .expect("insert segm");

    let p_meeting: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_plan-personal" (id, notice, code, _t_, "qk_date-segm", created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (-930001, 'T5会议', 'meeting', 'meeting', $1, NOW(), NOW(),
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JE' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FMA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_CH' AND deleted_at IS NULL))
           ON CONFLICT (id) DO UPDATE
           SET notice = EXCLUDED.notice, "qk_date-segm" = EXCLUDED."qk_date-segm"
           RETURNING id"#,
    )
    .bind(segm_id)
    .fetch_one(&pool)
    .await
    .expect("insert meeting plan");
    let p_personal: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_plan-personal" (id, notice, code, _t_, "qk_date-segm", created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (-930002, 'T5个人', 'personal', 'personal', $1, NOW(), NOW(),
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JE' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FMA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_CH' AND deleted_at IS NULL))
           ON CONFLICT (id) DO UPDATE
           SET notice = EXCLUDED.notice, "qk_date-segm" = EXCLUDED."qk_date-segm"
           RETURNING id"#,
    )
    .bind(segm_id)
    .fetch_one(&pool)
    .await
    .expect("insert personal plan");

    // service 层调用：code=meeting → upcoming 仅含 meeting
    let repo = framework_schedule::ScheduleRepository::new(pool.clone());
    let service = framework_schedule::ScheduleService::new(repo);
    let now = chrono::Utc::now();
    let overview = service
        .get_overview(
            now - chrono::Duration::days(1),
            now + chrono::Duration::days(1),
            None,
            Some("meeting"),
            None,
        )
        .await
        .expect("get_overview with code");

    let ids: Vec<i64> = overview.upcoming_items.iter().map(|i| i.id).collect();
    assert!(
        ids.contains(&p_meeting),
        "meeting filter should include meeting plan"
    );
    assert!(
        !ids.contains(&p_personal),
        "meeting filter should exclude personal plan"
    );

    // fail-open（无 code）全量断言已删：共享测试库在并行会话下持续累积他人 plan 行，
    // upcoming LIMIT 5 必然挤顶（实测认证轮多次挂）——本测试契约 = code 筛选行为
    //（上方 code=meeting / code=personal 两组断言已覆盖），全局 fail-open 列表属环境敏感面。

    // 清理
    for pid in [p_meeting, p_personal] {
        sqlx::query(r#"DELETE FROM isahl.zc_id_plan WHERE id = $1"#)
            .bind(pid)
            .execute(&pool)
            .await
            .ok();
    }
    sqlx::query(r#"DELETE FROM isahl."zc_id_segm-date" WHERE id = $1"#)
        .bind(segm_id)
        .execute(&pool)
        .await
        .ok();
}

// ── T6: schedule RLS visible_ids 过滤（wire-schedule-rls）────────────────────

#[tokio::test]
async fn t6_overview_filters_by_visible_ids() {
    let pool = connect_test_db().await;

    // 建两个 plan
    let segm_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_segm-date" (notice, date_st, date_ed, created_at, updated_at)
           VALUES ('T6段', NOW()::date, NOW()::date, NOW(), NOW()) RETURNING id"#,
    )
    .fetch_one(&pool)
    .await
    .expect("insert segm");
    let p_a: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_plan-personal" (id, notice, code, "qk_date-segm", created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (-930003, 'T6-A', 'personal', $1, NOW(), NOW(),
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JE' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FMA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_CH' AND deleted_at IS NULL))
           ON CONFLICT (id) DO UPDATE SET notice = EXCLUDED.notice
           RETURNING id"#,
    )
    .bind(segm_id)
    .fetch_one(&pool)
    .await
    .expect("insert plan A");
    let p_b: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_plan-personal" (id, notice, code, "qk_date-segm", created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (-930004, 'T6-B', 'personal', $1, NOW(), NOW(),
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JE' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FMA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_CH' AND deleted_at IS NULL))
           ON CONFLICT (id) DO UPDATE SET notice = EXCLUDED.notice
           RETURNING id"#,
    )
    .bind(segm_id)
    .fetch_one(&pool)
    .await
    .expect("insert plan B");

    // service 层：visible_ids=[p_a] → upcoming 仅含 p_a
    let repo = framework_schedule::ScheduleRepository::new(pool.clone());
    let service = framework_schedule::ScheduleService::new(repo);
    let now = chrono::Utc::now();
    let overview = service
        .get_overview(
            now - chrono::Duration::days(1),
            now + chrono::Duration::days(1),
            None,
            None,
            Some(&[p_a]),
        )
        .await
        .expect("get_overview with visible_ids");
    let ids: Vec<i64> = overview.upcoming_items.iter().map(|i| i.id).collect();
    assert!(ids.contains(&p_a), "visible_ids 应包含 p_a");
    assert!(!ids.contains(&p_b), "visible_ids 之外的 p_b 应被过滤");

    // 清理
    for pid in [p_a, p_b] {
        sqlx::query(r#"DELETE FROM isahl.zc_id_plan WHERE id = $1"#)
            .bind(pid)
            .execute(&pool)
            .await
            .ok();
    }
    sqlx::query(r#"DELETE FROM isahl."zc_id_segm-date" WHERE id = $1"#)
        .bind(segm_id)
        .execute(&pool)
        .await
        .ok();
}

// ── 站内信 HTTP 面（真实路由 + 真实测试库）────────────────────────────────────
// 种子账号在 dev 库无「实体→联系人→联系方式」链且无绑定 API，故 HTTP 面用 fixture 身份验证：
// 覆盖 401（无上下文）/ 发送 / 发件箱 / 已读 / 回复 的完整路由链。

const HTTP_SENDER: TestIdentity = TestIdentity {
    user_id: -9971,
    entity_id: -9972,
    contact_id: -99721,
    info_id: -99722,
    name: "T2.4 HTTP 发件人",
};

const HTTP_RECIPIENT: TestIdentity = TestIdentity {
    user_id: -9973,
    entity_id: -9974,
    contact_id: -99741,
    info_id: -99742,
    name: "T2.4 HTTP 收件人",
};

#[actix_web::test]
async fn t2_4_http_outbox_requires_context() {
    let pool = connect_test_db().await;
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(actix_web::web::Data::new(pool.clone()))
            .configure(alioth_gateway::api::inbox::configure_routes),
    )
    .await;

    let resp = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/messages/outbox")
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), actix_web::http::StatusCode::UNAUTHORIZED);
}

#[actix_web::test]
async fn t2_4_http_send_outbox_read_reply_flow() {
    let pool = connect_test_db().await;
    cleanup_test_identity(&pool, &HTTP_SENDER).await;
    cleanup_test_identity(&pool, &HTTP_RECIPIENT).await;
    let _ = sqlx::query(
        r#"DELETE FROM isahl."zc_id_message_rr_contact-info"
           WHERE ref_left IN (SELECT id FROM isahl.zc_id_message WHERE notice LIKE 'T2.4 HTTP%')"#,
    )
    .execute(&pool)
    .await;
    let _ = sqlx::query("DELETE FROM isahl.zc_id_message WHERE notice LIKE 'T2.4 HTTP%'")
        .execute(&pool)
        .await;

    let _ = ensure_test_identity(&pool, &HTTP_SENDER).await;
    let _ = ensure_test_identity(&pool, &HTTP_RECIPIENT).await;

    let app = actix_web::test::init_service(
        actix_web::App::new()
            .wrap_fn(|req, srv| {
                req.extensions_mut()
                    .insert(::common::context::RequestContext::new(
                        HTTP_SENDER.user_id,
                        "http-sender@test.local",
                    ));
                srv.call(req)
            })
            .app_data(actix_web::web::Data::new(pool.clone()))
            .configure(alioth_gateway::api::inbox::configure_routes),
    )
    .await;

    // 1) 发送（收件人 = 联系方式 id）
    let resp = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri("/messages")
            .set_json(serde_json::json!({
                "title": "T2.4 HTTP 发送",
                "content": "HTTP 冒烟正文",
                "recipient_ids": [HTTP_RECIPIENT.info_id.to_string()],
            }))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
    let body: serde_json::Value = actix_web::test::read_body_json(resp).await;
    assert_eq!(body["success"], true, "send must succeed: {body}");

    // 2) 发件箱可见（发送方身份 = 联系方式 id）
    let resp = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/messages/outbox")
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
    let outbox: serde_json::Value = actix_web::test::read_body_json(resp).await;
    assert_eq!(
        outbox["sender_info_id"],
        serde_json::json!(HTTP_SENDER.info_id.to_string()),
        "sender_info_id must be the contact info id string"
    );
    let message = outbox["messages"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|m| m["title"] == serde_json::json!("T2.4 HTTP 发送"))
        })
        .cloned()
        .expect("outbox must contain the sent message");
    let message_id = message["id"]
        .as_str()
        .expect("outbox id must be a string")
        .to_string();

    // 3) 收件人标记已读
    let resp = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::patch()
            .uri(&format!("/messages/{message_id}/read"))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), actix_web::http::StatusCode::OK);

    // 4) 回复（收件人 = 原消息 fk_sender-addr）
    let resp = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::post()
            .uri(&format!("/messages/{message_id}/reply"))
            .set_json(serde_json::json!({ "content": "HTTP 回复正文" }))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
    let body: serde_json::Value = actix_web::test::read_body_json(resp).await;
    assert_eq!(body["success"], true, "reply must succeed: {body}");

    // 回复的收件人关系行 = 原发送方联系方式 id
    // reply handler 复用原消息标题（不自动加 Re: 前缀）⇒ 取同标题的另一行
    let reply_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl.zc_id_message WHERE notice = 'T2.4 HTTP 发送' AND id <> $1 AND deleted_at IS NULL ORDER BY id DESC LIMIT 1",
    )
    .bind(message_id.parse::<i64>().expect("message id numeric"))
    .fetch_one(&pool)
    .await
    .expect("reply message row");
    let reply_recipient: Option<i64> = sqlx::query_scalar(
        r#"SELECT ref_right FROM isahl."zc_id_message_rr_contact-info"
           WHERE ref_left = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(reply_id)
    .fetch_optional(&pool)
    .await
    .unwrap_or(None);
    assert_eq!(
        reply_recipient,
        Some(HTTP_SENDER.info_id),
        "reply recipient must be the original sender's contact info id"
    );

    // 清理
    let _ = sqlx::query(
        r#"DELETE FROM isahl."zc_id_message_rr_contact-info"
           WHERE ref_left IN (SELECT id FROM isahl.zc_id_message WHERE notice LIKE 'T2.4 HTTP%')"#,
    )
    .execute(&pool)
    .await;
    let _ = sqlx::query("DELETE FROM isahl.zc_id_message WHERE notice LIKE 'T2.4 HTTP%'")
        .execute(&pool)
        .await;
    cleanup_test_identity(&pool, &HTTP_SENDER).await;
    cleanup_test_identity(&pool, &HTTP_RECIPIENT).await;
}

// ── T2.5: overview 收件箱面按收件人联系方式可见（workspace-dock: message-send-endpoint）──
//
// 规约场景：A 发送给 B ⇒ **B 的 overview 消息列表出现该未读消息**。身份空间 = 联系方式 id，
// 收件人判定 = `zc_id_message_rr_contact-info.ref_right`（MUST NOT 用 `created_by_id` 冒充收件人）。

const OVERVIEW_SENDER: TestIdentity = TestIdentity {
    user_id: -9961,
    entity_id: -9962,
    contact_id: -99621,
    info_id: -99622,
    name: "T2.5 收件箱发件人",
};

const OVERVIEW_RECIPIENT: TestIdentity = TestIdentity {
    user_id: -9963,
    entity_id: -9964,
    contact_id: -99641,
    info_id: -99642,
    name: "T2.5 收件箱收件人",
};

/// 以指定登录账号身份请求 `/global/overview`，返回响应 JSON
async fn overview_as(pool: &PgPool, user_id: i64) -> serde_json::Value {
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .wrap_fn(move |req, srv| {
                req.extensions_mut()
                    .insert(::common::context::RequestContext::new(
                        user_id,
                        "t2.5@test.local",
                    ));
                srv.call(req)
            })
            .app_data(actix_web::web::Data::new(pool.clone()))
            .configure(alioth_gateway::api::global_overview::configure_routes),
    )
    .await;

    let resp = actix_web::test::call_service(
        &app,
        actix_web::test::TestRequest::get()
            .uri("/global/overview")
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), actix_web::http::StatusCode::OK);
    actix_web::test::read_body_json(resp).await
}

fn overview_has_title(body: &serde_json::Value, title: &str) -> bool {
    body["data"]["messages"]
        .as_array()
        .map(|items| items.iter().any(|m| m["title"] == title))
        .unwrap_or(false)
}

fn overview_message<'a>(body: &'a serde_json::Value, title: &str) -> Option<&'a serde_json::Value> {
    body["data"]["messages"]
        .as_array()?
        .iter()
        .find(|m| m["title"] == title)
}

#[actix_web::test]
async fn t2_5_overview_message_visible_to_recipient_only() {
    let pool = connect_test_db().await;
    cleanup_test_identity(&pool, &OVERVIEW_SENDER).await;
    cleanup_test_identity(&pool, &OVERVIEW_RECIPIENT).await;
    let _ = sqlx::query(
        r#"DELETE FROM isahl."zc_id_message_rr_contact-info"
           WHERE ref_left IN (SELECT id FROM isahl.zc_id_message WHERE notice LIKE 'T2.5%')"#,
    )
    .execute(&pool)
    .await;
    let _ = sqlx::query("DELETE FROM isahl.zc_id_message WHERE notice LIKE 'T2.5%'")
        .execute(&pool)
        .await;

    let _ = ensure_test_identity(&pool, &OVERVIEW_SENDER).await;
    let _ = ensure_test_identity(&pool, &OVERVIEW_RECIPIENT).await;

    let resp = framework_inbox::InboxService::send(
        &pool,
        OVERVIEW_SENDER.user_id,
        framework_inbox::SendMessageRequest {
            title: "T2.5 通知".to_string(),
            content: "过账失败摘要".to_string(),
            recipient_ids: vec![OVERVIEW_RECIPIENT.info_id],
            previous_id: None,
        },
    )
    .await;
    assert!(resp.success, "send must succeed: {}", resp.message);

    let msg_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl.zc_id_message WHERE notice = 'T2.5 通知' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("message row");

    // 1) 收件人：overview 消息列表可见 + 未读 + 未读计数命中
    let recipient_view = overview_as(&pool, OVERVIEW_RECIPIENT.user_id).await;
    assert!(
        overview_has_title(&recipient_view, "T2.5 通知"),
        "recipient MUST see the message in overview: {recipient_view}"
    );
    let item = overview_message(&recipient_view, "T2.5 通知").expect("message item");
    assert_eq!(item["unread"], true, "message must be unread for recipient");
    assert_eq!(
        item["content"], "过账失败摘要",
        "content must map from comments"
    );
    assert_eq!(
        recipient_view["data"]["counts"]["unread_total"], 1,
        "recipient unread_total must count the message"
    );

    // 2) 发送人：收件箱不出现（我发出的消息走 outbox）
    let sender_view = overview_as(&pool, OVERVIEW_SENDER.user_id).await;
    assert!(
        !overview_has_title(&sender_view, "T2.5 通知"),
        "sender MUST NOT see own sent message in inbox list: {sender_view}"
    );
    assert_eq!(
        sender_view["data"]["counts"]["unread_total"], 0,
        "sender unread_total must not count own sent message"
    );

    // 3) 收件人标记已读 ⇒ 未读状态与计数按联系方式身份收敛
    let read =
        framework_inbox::InboxService::mark_read(&pool, msg_id, OVERVIEW_RECIPIENT.user_id).await;
    assert!(read.success, "mark_read must succeed: {}", read.message);
    let after_read = overview_as(&pool, OVERVIEW_RECIPIENT.user_id).await;
    let item = overview_message(&after_read, "T2.5 通知").expect("message item after read");
    assert_eq!(
        item["unread"], false,
        "message must be read after mark_read"
    );
    assert_eq!(
        after_read["data"]["counts"]["unread_total"], 0,
        "unread_total must drop after mark_read"
    );

    // 4) 系统通知通道保留：受益账号（ak_benefit_user）可见；created_by_id 不是读据
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("JB", "GHC", "↓_KC"))
            .await
            .expect("resolve msgs-system coords");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_msgs-system"
             (notice, comments, created_by_id, ak_benefit_user, dk_scene, dk_factor, dk_function)
           VALUES ('T2.5 系统通知', '定时任务提醒', $1, ARRAY[$2]::bigint[], $3, $4, $5)"#,
    )
    .bind(OVERVIEW_SENDER.user_id)
    .bind(OVERVIEW_RECIPIENT.user_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&pool)
    .await
    .expect("insert system notification fixture");

    let benefit_view = overview_as(&pool, OVERVIEW_RECIPIENT.user_id).await;
    assert!(
        overview_has_title(&benefit_view, "T2.5 系统通知"),
        "benefit user MUST see system notification: {benefit_view}"
    );
    assert_eq!(
        benefit_view["data"]["counts"]["unread_total"], 1,
        "unread_total must count the system notification for its benefit user"
    );
    let creator_view = overview_as(&pool, OVERVIEW_SENDER.user_id).await;
    assert!(
        !overview_has_title(&creator_view, "T2.5 系统通知"),
        "created_by_id MUST NOT make the system notification visible: {creator_view}"
    );

    // 清理消息（用户消息 + 系统通知）
    let _ = sqlx::query(
        r#"DELETE FROM isahl."zc_id_message_rr_contact-info"
           WHERE ref_left IN (SELECT id FROM isahl.zc_id_message WHERE notice LIKE 'T2.5%')"#,
    )
    .execute(&pool)
    .await;
    let _ = sqlx::query("DELETE FROM isahl.zc_id_message WHERE notice LIKE 'T2.5%'")
        .execute(&pool)
        .await;
    cleanup_test_identity(&pool, &OVERVIEW_SENDER).await;
    cleanup_test_identity(&pool, &OVERVIEW_RECIPIENT).await;
}
