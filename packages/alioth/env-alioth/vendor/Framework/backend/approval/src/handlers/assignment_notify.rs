//! 审批待办生成通知消费（assignment-notification）
//!
//! 消费 `advance::create_approval_instances` 发布的 `ApprovalAssigned` 领域事件：
//! payload.instanceIds 逐实例解析**当前**审批人（`notify::current_operator`——
//! 委托改派/升级转交后的落点，而非物化时的初始 assignee）投递「新待办」系统通知。
//! 投递失败仅 warn——通知是增强投递，不阻断发布方主流程（与 cc_notify 同口径）。
//! 无 messaging 注入（降级）：仅记录事件，不投递。

use common::event_bus::{DomainEvent, DomainEventBus};
use common::messaging::MessagingService;
use sqlx::PgPool;
use std::sync::Arc;

use super::notify::{current_operator, instance_title, notify_user};

async fn handle_event(
    pool: &PgPool,
    messaging: &Option<Arc<dyn MessagingService>>,
    event: DomainEvent,
) {
    if event.event_type != "ApprovalAssigned" {
        return;
    }
    let label = event
        .payload
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let instances: Vec<i64> = event
        .payload
        .get("instanceIds")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|u| u.as_str().and_then(|s| s.parse().ok()))
                .collect()
        })
        .unwrap_or_default();
    if instances.is_empty() {
        return;
    }
    let Some(messaging) = messaging.as_ref() else {
        common::telemetry::warn!(
            "ApprovalAssigned node '{}' {} 实例但无 messaging 注入——降级仅记录，不投递",
            label,
            instances.len()
        );
        return;
    };
    for instance_id in instances {
        let Some(operator) = current_operator(pool, instance_id).await else {
            common::telemetry::warn!(
                "ApprovalAssigned instance {} 无当前审批人（fk_operator/fk_subject 均 NULL）——跳过通知",
                instance_id
            );
            continue;
        };
        let title = instance_title(pool, instance_id)
            .await
            .unwrap_or_else(|| format!("审批实例 #{}", instance_id));
        let node_part = if label.is_empty() {
            String::new()
        } else {
            format!("（节点「{label}」）")
        };
        notify_user(
            messaging,
            operator,
            "新审批待办",
            &format!("「{}」{} 流转到你名下，请及时处理。", title, node_part),
        )
        .await;
    }
}

/// 订阅 ApprovalAssigned（Gateway 装配：event_bus 就绪后 spawn；messaging 复用
/// SLA 注入的实例；None = 降级仅记录）。
pub fn subscribe_assignment_notify(
    bus: Arc<dyn DomainEventBus>,
    pool: PgPool,
    messaging: Option<Arc<dyn MessagingService>>,
) {
    actix_web::rt::spawn(async move {
        let mut subscriber = match bus.subscribe("ApprovalAssigned").await {
            Ok(s) => s,
            Err(e) => {
                common::telemetry::error!(
                    "assignment-notify: subscribe ApprovalAssigned failed: {}",
                    e
                );
                return;
            }
        };
        loop {
            match subscriber.recv().await {
                Ok(evt) => handle_event(&pool, &messaging, evt).await,
                Err(_) => continue,
            }
        }
    });
}
