//! SLA 超时自动处理
//!
//! 定时检查审批实例是否超过 SLA 时限，超时自动驳回。
//! SLA 通过 `qk_sla → zc_id_scal-duration.mark` 获取小时数（o_number 是
//! 维度/模型派生字段，不承载数值；SLA 定位用 code）。
//!
//! 质量保障与审计语义（业务关注，非基础设施轮询）：
//! - 作为 `framework-scheduler` 的 `ApprovalSlaHandler` 注册（plan_code=`approval-sla-timeout`），
//!   调度循环写 `zc_id_oper-planing` 执行实例（业务可查询的质量活动记录）。
//! - 自动驳回经 `record_audit_event`（sla.auto_reject，SYSTEM_USER_ID 归属）审计留痕；
//!   驳回/超时数据可供 quality 模块 SLA 统计（node-durations/bottlenecks）查询。
//!
//! 系统身份：以 `SYSTEM_USER_ID`（1）为审计归属，经 NGAC 授权 + 审计监管。
//! 装配：Gateway main.rs 经 `SchedulerService::register` 注册，调度循环驱动。

use crate::handlers::approve_reject::{publish_approval_completed, update_lifecycle_status};
use crate::handlers::notify::{instance_title, notify_user};
use async_trait::async_trait;
use common::audit::{record_audit_event, Decision};
use common::event_bus::DomainEventBus;
use common::permissions::require_row_or_collection_access;
use common::SYSTEM_USER_ID;
use framework_scheduler::{ScheduledHandler, SchedulerContext, SchedulerError, SchedulerResult};
use sqlx::PgPool;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 系统身份就绪印记（进程级一次）。
///
/// 背景（2026-10-28 实测）：`common::system_user::ensure_system_user` 此前只在测试夹具
/// 调用，生产启动链无调用点 ⇒ `SYSTEM_USER_ID` 无 admin UA 绑定，`isahl_auth.is_admin(1)`
/// 恒 `false`，SLA 自动驳回每轮被 NGAC 拒绝（日志 `SLA auto-reject denied`），超时实例
/// 永久滞留 pending。此处以进程级幂等印记补上生产调用点；ensure 本身幂等，并发首轮竞态
/// 无害（最多重复执行一次）。
static SYSTEM_IDENTITY_ENSURED: AtomicBool = AtomicBool::new(false);

/// 确保系统身份 + NGAC admin 授权就绪（失败仅告警，不阻断本轮扫描）。
async fn ensure_system_identity(pool: &PgPool) {
    if SYSTEM_IDENTITY_ENSURED.load(Ordering::Relaxed) {
        return;
    }
    match common::system_user::ensure_system_user(pool).await {
        Ok(()) => {
            SYSTEM_IDENTITY_ENSURED.store(true, Ordering::Relaxed);
        }
        Err(e) => {
            common::telemetry::warn!("SLA: ensure_system_user failed: {}", e);
        }
    }
}

/// 计划 code（zc_id_plan-perform 种子行）
pub const SLA_PLAN_CODE: &str = "approval-sla-timeout";
/// 驳回终态动作码——与人工驳回（approve_reject.rs REJECT_NOTICE）同一动作码，
/// 状态派生（fk_list = 实例 id + notice CASE）才能正确呈现 rejected。
const REJECT_NOTICE: &str = "审批驳回";
/// 自动驳回原因（写入 opinion 字段，留痕区分人工/自动）
const AUTO_REJECT_REASON: &str = "SLA 超时自动驳回";
/// 升级转交留痕 notice（防无限转交判据 + 审计可查）
const ESCALATE_NOTICE: &str = "审批升级";

/// SLA 超时自动驳回 handler（framework-scheduler 注册）
pub struct ApprovalSlaHandler {
    pool: PgPool,
    bus: Arc<dyn DomainEventBus>,
    /// 升级通知投递（可选注入；None 时跳过通知不阻断驳回）
    messaging: Option<Arc<dyn common::messaging::MessagingService>>,
}

impl ApprovalSlaHandler {
    pub fn new(pool: PgPool, bus: Arc<dyn DomainEventBus>) -> Self {
        Self {
            pool,
            bus,
            messaging: None,
        }
    }

    /// 注入消息服务（fix-approval-engine-semantics D7：SLA 超时升级通知）。
    /// 可选：未注入时跳过升级通知，驳回主流程不受影响。
    pub fn with_messaging(
        mut self,
        messaging: Arc<dyn common::messaging::MessagingService>,
    ) -> Self {
        self.messaging = Some(messaging);
        self
    }
}

/// SLA 超时升级转交（2026-09-03 裁决：SLA 超时 → 升级岗位接管续审）：
/// - 目标 = 节点载体 timeline.escalateTo 岗位（publish 由 roleEscalate 物化岗位名；旧 escalateTo 读兼容）
/// - 成员经 common::ngac_org::resolve_member_user_ids 收敛解析（指派 UA ∪ 岗位直管/任职持有者）
/// - 转交 = 实例 fk_operator 重指派为首位活跃成员 + created_at 刷新（SLA 续期）+ opinion 留痕
///   （notice='审批升级'）+ audit（sla.escalate_transfer）+ 成员通知（messaging 注入时）
/// - 未配置升级岗位 / 无活跃成员 / 实例已升级转交过一次（防无限转交）→ Ok(false)，调用方走自动驳回
async fn try_escalate_transfer(
    pool: &PgPool,
    messaging: Option<&Arc<dyn common::messaging::MessagingService>>,
    instance_id: i64,
    node_id: i64,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let escalated_before: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (
               SELECT 1 FROM isahl."zc_id_deta-opinion"
               WHERE fk_list = $1 AND notice = $2 AND deleted_at IS NULL
           )"#,
    )
    .bind(instance_id)
    .bind(ESCALATE_NOTICE)
    .fetch_one(pool)
    .await
    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
    if escalated_before {
        common::telemetry::warn!(
            "SLA 超时实例 {}：已升级转交过一次，二轮超时按自动驳回处理",
            instance_id
        );
        return Ok(false);
    }
    let escalate_role: Option<String> = sqlx::query_scalar::<_, Option<String>>(
        r#"SELECT NULLIF(ea.timeline->>'escalateTo', '')
             FROM isahl."zc_id_even-approve" ea
            WHERE ea.id = $1 AND ea.deleted_at IS NULL
            LIMIT 1"#,
    )
    .bind(node_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
    .flatten()
    .filter(|r| !r.trim().is_empty());
    let Some(role) = escalate_role else {
        return Ok(false);
    };
    {
        let mut conn = pool
            .acquire()
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
        let members: Vec<i64> =
            common::ngac_org::resolve_member_user_ids(&mut conn, &role, 200).await;
        drop(conn);
        if members.is_empty() {
            common::telemetry::warn!(
                "SLA 超时实例 {}：升级岗位 '{}' 无活跃成员，按自动驳回处理",
                instance_id,
                role
            );
            return Ok(false);
        }
        let takeover = members[0];
        // 转交：处理人重指派 + SLA 续期（created_at 为 SLA 时限基准）
        sqlx::query(
            r#"UPDATE isahl."zc_id_oper-approve"
               SET fk_operator = $2, created_at = NOW(), updated_at = NOW()
               WHERE id = $1 AND deleted_at IS NULL"#,
        )
        .bind(instance_id)
        .bind(takeover)
        .execute(pool)
        .await
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
        let date_anchor = crate::handlers::approve_reject::today_date_anchor(pool)
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
        // 坐标静态绑定（§6.12；code→ZUID 解析，禁硬编码 ZUID）：意见叶行落 dk 三元组
        let (dk_scene, dk_factor, dk_function) =
            crate::dk::resolve_ontology_coords_pool(pool, crate::dk::DkEntity::JcFtaNc)
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_deta-opinion"
               (id, notice, opinion, fk_list, fk_biller, qk_date, created_at, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, NOW(), $6, $7, $8)"#,
        )
        .bind(ESCALATE_NOTICE)
        .bind(format!(
            "SLA 超时升级转交至岗位 {}（接管成员 {}）",
            role, takeover
        ))
        .bind(instance_id)
        .bind(SYSTEM_USER_ID)
        .bind(date_anchor)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .execute(pool)
        .await
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
        let _ = record_audit_event(
            pool,
            SYSTEM_USER_ID,
            "system@aliothstudio.local",
            &format!("approval_instances:{}", instance_id),
            "sla.escalate_transfer",
            &Decision::Permit,
        )
        .await;
        if let Some(m) = messaging {
            let title = "审批超时升级";
            let label = instance_title(pool, instance_id)
                .await
                .unwrap_or_else(|| format!("审批实例 {}", instance_id));
            let content = format!(
                "审批实例「{}」已超 SLA，升级至 {} 岗位——已转交跟进处理（节点 {}）",
                label, role, node_id
            );
            for uid in &members {
                notify_user(m, *uid, title, &content).await;
            }
        }
    }
    Ok(true)
}

#[async_trait]
impl ScheduledHandler for ApprovalSlaHandler {
    fn plan_code(&self) -> &str {
        SLA_PLAN_CODE
    }

    async fn run(&self, _ctx: &SchedulerContext) -> Result<SchedulerResult, SchedulerError> {
        check_and_reject_with(&self.pool, &self.bus, self.messaging.as_ref())
            .await
            .map_err(|_| SchedulerError::Internal("sla check failed".to_string()))?;
        Ok(SchedulerResult {
            summary: "审批 SLA 超时检查完成（超时实例已自动驳回）".to_string(),
            processed: 1,
        })
    }
}

/// 查询并处理超时实例
/// `pub`：集成测试（tests/）直接调用验证轮询链路
pub async fn check_and_reject(
    pool: &PgPool,
    bus: &Arc<dyn DomainEventBus>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    check_and_reject_with(pool, bus, None).await
}

/// 带升级通知的完整链路（fix-approval-engine-gap-closure D6）：messaging 注入时，
/// 超时自动驳回后按节点载体 timeline.escalateTo 岗位投递升级通知（未配置/无成员
/// 仅 warn 留痕）；None 时行为与原 check_and_reject 一致。
pub async fn check_and_reject_with(
    pool: &PgPool,
    bus: &Arc<dyn DomainEventBus>,
    messaging: Option<&Arc<dyn common::messaging::MessagingService>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // 系统身份（auth_users + admin UA 绑定）就绪——自动驳回以 ADMIN 集合权授权。
    ensure_system_identity(pool).await;

    let overdue = sqlx::query_as::<_, (i64,)>(
        r#"
        SELECT i.id
        FROM isahl."zc_id_oper-approve" i
        JOIN isahl.zc_id_operation_rr_event oe ON oe.ref_left = i.id AND oe.deleted_at IS NULL
        JOIN isahl."zc_id_even-approve" ev
          ON ev.id = oe.ref_right AND ev.deleted_at IS NULL
        JOIN isahl."zc_id_scal-duration" sd ON sd.id = ev.qk_sla
        WHERE i.deleted_at IS NULL
          AND NOT EXISTS (
              SELECT 1 FROM isahl."zc_id_lifecycle_r_primary-status" ls
              JOIN isahl."zc_id_stus-approve" s ON s.id = ls.ref_right
              WHERE ls.ref_left = i.id AND ls.deleted_at IS NULL
                AND s.code IN ('approved', 'rejected', 'withdrawn', 'cancelled', 'abstained')
          )
          -- 人工挂起（runtime-suspend-resume）：最新桥状态 = suspended ⇒ 本轮跳过
          -- （latest-wins 语义——历史挂起行经 resume 写 pending 后不再命中）
          AND COALESCE((
              SELECT s2.code FROM isahl."zc_id_lifecycle_r_primary-status" ls2
              JOIN isahl."zc_id_stus-approve" s2 ON s2.id = ls2.ref_right
              WHERE ls2.ref_left = i.id AND ls2.deleted_at IS NULL
              ORDER BY ls2.created_at DESC LIMIT 1
          ), 'pending') <> 'suspended'
          AND i.created_at + (sd.mark * INTERVAL '1 hour') < NOW()
        LIMIT 100
    "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;

    for (id,) in &overdue {
        // 实例级互斥（fix-approval-error-branch-integrity）：并发轮询者（多进程/
        // 并发调用者）对同一 overdue 实例 MUST 串行——幂等此前只依赖「上一轮已写
        // 终态桥」这一跨轮事实，并发窗口内各轮询者会各写一条驳回意见（实测 3 条
        // vs 期望 1）。取不到锁 = 另一轮询者正在处理该实例 → 跳过；处理完（含失败）
        // 必解锁。
        let Some(mut guard) = try_lock_instance(pool, *id).await? else {
            common::telemetry::info!("SLA scan: instance {} 正被另一轮询者处理——跳过", id);
            continue;
        };
        let result = process_overdue_instance(pool, bus, messaging, *id).await;
        if let Err(e) = unlock_instance(&mut guard, *id).await {
            common::telemetry::warn!("SLA scan: advisory unlock failed (instance {}): {}", id, e);
        }
        result?;
    }

    Ok(())
}

/// 取该实例的轮询互斥锁（专用连接持有；取不到返回 None 并归还连接）
async fn try_lock_instance(
    pool: &PgPool,
    instance_id: i64,
) -> Result<
    Option<sqlx::pool::PoolConnection<sqlx::Postgres>>,
    Box<dyn std::error::Error + Send + Sync>,
> {
    let mut conn = pool.acquire().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1::bigint)")
        .bind(instance_id)
        .fetch_one(&mut *conn)
        .await?;
    if locked {
        Ok(Some(conn))
    } else {
        Ok(None)
    }
}

/// 释放轮询互斥锁（MUST 在同一连接上解锁——advisory lock 归会话所有）
async fn unlock_instance(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Postgres>,
    instance_id: i64,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query("SELECT pg_advisory_unlock($1::bigint)")
        .bind(instance_id)
        .fetch_one(&mut **conn)
        .await?;
    Ok(())
}

/// 单个 overdue 实例的自动驳回处理（原循环体；调用方持该实例的轮询互斥锁）
async fn process_overdue_instance(
    pool: &PgPool,
    bus: &Arc<dyn DomainEventBus>,
    messaging: Option<&Arc<dyn common::messaging::MessagingService>>,
    id: i64,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // 载体（事件）id：升级转交按节点载体定位升级岗位
    let event_id: Option<i64> = sqlx::query_scalar(
        r#"SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe
               WHERE oe.ref_left = $1 AND oe.deleted_at IS NULL
               ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
    .flatten();

    // NGAC 授权：与人工 approve/reject 同一判据（实例行级 → 集合级回落）。
    // 旧实现用 `approval_actions:<事件 id>`：事件 id 不是 NGAC 资源（OA 行挂在实例上），
    // 行级闭包恒空且无集合回落 ⇒ 系统身份即使持 admin 也被拒（2026-10-28 实测）。
    if let Err(e) =
        require_row_or_collection_access(pool, SYSTEM_USER_ID, "approval_instances", id, "approve")
            .await
    {
        common::telemetry::warn!("SLA auto-reject denied by NGAC for instance {}: {}", id, e);
        let _ = record_audit_event(
            pool,
            SYSTEM_USER_ID,
            "system@aliothstudio.local",
            &format!("approval_instances:{}", id),
            "sla.auto_reject",
            &Decision::Deny,
        )
        .await;
        return Ok(());
    }

    // SLA 超时升级转交（2026-09-03 裁决）：升级岗位接管续审（首轮）；
    // 未配置升级岗位/无活跃成员/已升级过一次 → 走下方自动驳回
    if try_escalate_transfer(pool, messaging, id, event_id.unwrap_or(0)).await? {
        return Ok(());
    }

    // 时间锚（flow-process-continuity 规约）：SLA 驳回意见写当日标量；解析失败仅跳过该实例
    let date_anchor = match crate::handlers::approve_reject::today_date_anchor(pool).await {
        Ok(v) => v,
        Err(e) => {
            common::telemetry::warn!(
                "SLA auto-reject date anchor failed for instance {}: {}",
                id,
                e
            );
            return Ok(());
        }
    };

    // 坐标静态绑定（§6.12；code→ZUID 解析，禁硬编码 ZUID）：意见叶行落 dk 三元组；
    // 解析失败降级 NULL（不阻断自动驳回，与既有告警面一致）
    let (dk_scene, dk_factor, dk_function) =
        match crate::dk::resolve_ontology_coords_pool(pool, crate::dk::DkEntity::JcFtaNc).await {
            Ok(v) => v,
            Err(e) => {
                common::telemetry::warn!("SLA 坐标解析失败（instance {}）: {}", id, e);
                (None, None, None)
            }
        };

    match sqlx::query(
            r#"INSERT INTO isahl."zc_id_deta-opinion"
               (id, notice, opinion, fk_list, fk_biller, qk_date, created_at, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, NOW(), $6, $7, $8)"#,
        )
        .bind(REJECT_NOTICE)
        .bind(AUTO_REJECT_REASON)
        .bind(id)
        .bind(SYSTEM_USER_ID)
        .bind(date_anchor)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .execute(pool)
        .await
        {
            Ok(_) => {
                // 操作级审计：系统自动驳回成功
                let _ = record_audit_event(
                    pool,
                    SYSTEM_USER_ID,
                    "system@aliothstudio.local",
                    &format!("approval_instances:{}", id),
                    "sla.auto_reject",
                    &Decision::Permit,
                )
                .await;

                // D6：与 reject 一致链路——主状态桥接 rejected + 事件发布
                if let Err(e) =
                    update_lifecycle_status(pool, id, "rejected", "已拒绝", SYSTEM_USER_ID).await
                {
                    common::telemetry::error!(
                        "SLA auto-reject status update failed for instance {}: {}",
                        id,
                        e
                    );
                } else {
                    // ApprovalCompleted 事件（result=rejected / reason=SLA 超时）
                    publish_approval_completed(bus, pool, id, "rejected", Some("SLA 超时")).await;
                    // 2026-09-02 A3：vote 实例 SLA 驳回同属终态动作 → 终局判定
                    if let Err(e) =
                        crate::advance::vote_terminal_advance(pool, id, SYSTEM_USER_ID, Some(bus))
                            .await
                    {
                        common::telemetry::warn!(
                            "vote terminal advance after SLA reject failed for instance {}: {}",
                            id,
                            e
                        );
                    }
                }
            }
            Err(e) => {
                common::telemetry::error!(
                    "SLA auto-reject write failed for instance {}: {}",
                    id,
                    e
                );
            }
        }

    Ok(())
}
