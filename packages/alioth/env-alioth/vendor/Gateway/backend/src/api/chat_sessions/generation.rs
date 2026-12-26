//! 回合生成登记（turn handle 单源，2026-10-25 收敛）。
//!
//! 此前回合的身份与寿命住在 `mod.rs` 的进程级 `GENERATION_CACHE`，且只有 HTTP 异步
//! 路径写入——WS 回合对 `/response` 轮询、`/cancel`、`regenerate` 409 完全不可见。
//! 现在两种传输都经本模块 `start` / `finish` 开轮结轮；条目的寿命规则（TTL 300s、
//! 写入时 GC、completed 读后移除、failed 保留至 TTL）是本模块的实现细节，调用方
//! MUST NOT 直接操作底层映射。
//!
//! 规约：`openspec/specs/chat-sessions :: turn-registry-cross-transport`
//! （change fix-architecture-review-20261025）。

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use tokio::sync::{watch, RwLock};

use super::ChatMessageResponse;

/// 失败/完成条目保留时长（防前端丢帧后重读 None → 202 假象；写入时 GC 过期项）。
pub(crate) const GENERATION_ENTRY_TTL: Duration = Duration::from_secs(300);

/// 回合终态：完成（含响应）或失败（含用户可见错误文案）。
#[derive(Debug, Clone)]
pub(crate) enum GenerationStatus {
    Processing,
    Completed(Box<ChatMessageResponse>),
    Failed(String),
}

struct GenerationEntry {
    status: GenerationStatus,
    created_at: Instant,
    cancel_tx: watch::Sender<bool>,
}

/// 回合条目键：(session_id, generation_id)；generation_id = 本轮用户消息 id。
type GenerationMap = HashMap<(i64, i64), GenerationEntry>;

static GENERATIONS: LazyLock<Arc<RwLock<GenerationMap>>> =
    LazyLock::new(|| Arc::new(RwLock::new(HashMap::new())));

fn generations() -> &'static Arc<RwLock<GenerationMap>> {
    &GENERATIONS
}

/// 回合当前状态快照（对调用方只读；`Completed` 克隆出响应。Box 与
/// `GenerationStatus` 同形——避免 clippy large_enum_variant）。
#[derive(Debug, Clone)]
pub(crate) enum GenerationSnapshot {
    Processing,
    Completed(Box<ChatMessageResponse>),
    Failed(String),
}

fn retain_fresh(map: &mut GenerationMap) {
    map.retain(|_, entry| entry.created_at.elapsed() <= GENERATION_ENTRY_TTL);
}

/// 开轮：登记 Processing 条目并顺带 GC 过期项；返回取消接收端（供 turn 检查点消费）。
pub(crate) async fn start(session_id: i64, generation_id: i64) -> watch::Receiver<bool> {
    let cache = generations().clone();
    let mut guard = cache.write().await;
    retain_fresh(&mut guard);
    let (cancel_tx, rx) = watch::channel(false);
    guard.insert(
        (session_id, generation_id),
        GenerationEntry {
            status: GenerationStatus::Processing,
            created_at: Instant::now(),
            cancel_tx,
        },
    );
    rx
}

/// 结轮：落终态（保留原取消通道；条目不存在 = WS/HTTP 竞争下先到期的 TTL 清理，容忍重建）。
pub(crate) async fn finish(session_id: i64, generation_id: i64, status: GenerationStatus) {
    let cache = generations().clone();
    let mut guard = cache.write().await;
    match guard.get_mut(&(session_id, generation_id)) {
        Some(entry) => {
            entry.status = status;
            entry.created_at = Instant::now();
        }
        None => {
            let (cancel_tx, _) = watch::channel(false);
            guard.insert(
                (session_id, generation_id),
                GenerationEntry {
                    status,
                    created_at: Instant::now(),
                    cancel_tx,
                },
            );
        }
    }
}

/// 该会话最新条目的 key（无参轮询/取消用；`created_at` 最新）。
async fn latest_key(session_id: i64) -> Option<(i64, i64)> {
    let cache = generations().clone();
    let guard = cache.read().await;
    guard
        .iter()
        .filter(|((sid, _), _)| *sid == session_id)
        .max_by_key(|(_, entry)| entry.created_at)
        .map(|(key, _)| *key)
}

/// 该会话最新回合的 generation_id（completed 读后清理用；无条目 → None）。
pub(crate) async fn latest_generation_id(session_id: i64) -> Option<i64> {
    latest_key(session_id).await.map(|(_, gid)| gid)
}

/// 精确查询回合快照。
pub(crate) async fn snapshot(session_id: i64, generation_id: i64) -> Option<GenerationSnapshot> {
    let cache = generations().clone();
    let guard = cache.read().await;
    guard
        .get(&(session_id, generation_id))
        .map(|entry| match &entry.status {
            GenerationStatus::Processing => GenerationSnapshot::Processing,
            GenerationStatus::Completed(msg) => GenerationSnapshot::Completed(msg.clone()),
            GenerationStatus::Failed(err) => GenerationSnapshot::Failed(err.clone()),
        })
}

/// 该会话最新回合快照（无参轮询用；条目不存在 → `None`）。
pub(crate) async fn latest(session_id: i64) -> Option<GenerationSnapshot> {
    let key = latest_key(session_id).await?;
    snapshot(session_id, key.1).await
}

/// completed 读后移除（成功投递的清理语义；failed/processing 不动）。
pub(crate) async fn remove(session_id: i64, generation_id: i64) {
    let cache = generations().clone();
    let mut guard = cache.write().await;
    guard.remove(&(session_id, generation_id));
}

/// 取消该会话最新在途回合；无可取消对象（不存在/非 Processing）→ false。
pub(crate) async fn cancel_latest(session_id: i64) -> bool {
    let cache = generations().clone();
    let guard = cache.read().await;
    let key = guard
        .iter()
        .filter(|((sid, _), _)| *sid == session_id)
        .filter(|(_, entry)| matches!(entry.status, GenerationStatus::Processing))
        .max_by_key(|(_, entry)| entry.created_at)
        .map(|(key, _)| *key);
    let Some(key) = key else {
        return false;
    };
    if let Some(GenerationEntry { cancel_tx, .. }) = guard.get(&key) {
        return cancel_tx.send(true).is_ok();
    }
    false
}

/// 该会话是否有在途回合（单飞 409 判据；任意传输开启的 Processing 均算）。
pub(crate) async fn has_in_flight(session_id: i64) -> bool {
    let cache = generations().clone();
    let guard = cache.read().await;
    guard
        .iter()
        .filter(|((sid, _), _)| *sid == session_id)
        .any(|(_, entry)| matches!(entry.status, GenerationStatus::Processing))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_message() -> ChatMessageResponse {
        ChatMessageResponse {
            id: 1,
            role: "assistant".to_string(),
            content: "ok".to_string(),
            created_at: chrono::Utc::now(),
            agent_code: "general".to_string(),
            structured: None,
            requires_input: false,
            suggested_actions: vec![],
            usage: None,
            knowledge_refs: None,
            tool_calls: None,
        }
    }

    #[tokio::test]
    async fn start_snapshot_finish_lifecycle() {
        let key = (i64::from_be_bytes(*b"lifetst1"), 42);
        let rx = start(key.0, key.1).await;
        assert!(matches!(
            snapshot(key.0, key.1).await,
            Some(GenerationSnapshot::Processing)
        ));
        assert!(has_in_flight(key.0).await);
        assert!(cancel_latest(key.0).await, "在途回合应可取消");
        assert!(*rx.borrow(), "取消信号应送达 turn 检查点");
        finish(
            key.0,
            key.1,
            GenerationStatus::Completed(Box::new(sample_message())),
        )
        .await;
        assert!(!has_in_flight(key.0).await, "终态不算在途");
        match snapshot(key.0, key.1).await {
            Some(GenerationSnapshot::Completed(msg)) => assert_eq!(msg.content, "ok"),
            other => panic!("应落 Completed：{other:?}"),
        }
        remove(key.0, key.1).await;
        assert!(snapshot(key.0, key.1).await.is_none(), "completed 读后移除");
    }

    #[tokio::test]
    async fn cancel_latest_targets_newest_processing() {
        let session = i64::from_be_bytes(*b"lateses1");
        let _old = start(session, 1).await;
        let _new = start(session, 2).await;
        finish(session, 1, GenerationStatus::Failed("stale".to_string())).await;
        // latest 应回落到仍 Processing 的 gen 2（Failed 的 gen 1 不可取消）
        assert!(cancel_latest(session).await, "应取消最新在途回合 (gen 2)");
        // 取消置位不改状态（status 保持 Processing 直至 finish——与原 cache 语义一致）
        assert!(cancel_latest(session).await, "置位后未结轮仍可重发取消");
        finish(
            session,
            2,
            GenerationStatus::Completed(Box::new(ChatMessageResponse {
                id: 2,
                role: "assistant".to_string(),
                content: "done".to_string(),
                created_at: chrono::Utc::now(),
                agent_code: "general".to_string(),
                structured: None,
                requires_input: false,
                suggested_actions: vec![],
                usage: None,
                knowledge_refs: None,
                tool_calls: None,
            })),
        )
        .await;
        assert!(!has_in_flight(session).await, "结轮后无在途 → cancel false");
        assert!(!cancel_latest(session).await);
        assert!(matches!(
            latest(session).await,
            Some(GenerationSnapshot::Completed(_))
        ));
        // 清场：断言 TTL 前条目仍在（键含会话段，跨测试冲突面为零）
        let cache = generations().clone();
        let guard = cache.read().await;
        assert!(guard.contains_key(&(session, 2)));
        drop(guard);
        let _ = json!(null); // 保持 json 导入被使用（快照断言形态统一）
    }
}
