//! WebSocket handler for real-time AI chat.
//!
//! Accepts a JSON `{ "message": String }` per frame, stores the message,
//! generates an AI response via the orchestrator, and sends the
//! serialized `ChatMessageResponse` JSON back.

use super::orchestrator::{NewMessage, SessionOrchestrator, TurnInput};
use super::ports::MessageStorePort;
use super::{build_orchestrator, extract_user_id};
use crate::api::chat_sessions::context_envelope::ChatContextEnvelope;
use crate::i18n::I18nManagerRef;
use actix::{Actor, ActorContext, AsyncContext, Handler, Message as ActixMessage, StreamHandler};
use actix_web::{web, HttpMessage, HttpRequest, HttpResponse};
use actix_web_actors::ws;
use i18n::Locale;
use sqlx::PgPool;

#[derive(serde::Deserialize)]
struct WsIncoming {
    /// 帧类型：缺省 = 消息帧（兼容旧客户端）；"cancel" = 取消当前生成（D2.9）
    #[serde(rename = "type", default)]
    frame_type: Option<String>,
    message: Option<String>,
    /// Optional page/entity context, same semantics as CreateMessageRequest.context.
    context: Option<serde_json::Value>,
    /// 附件 [{type:"image",mime,data_base64}]（D2.6；S2 data_base64 唯一通道）
    attachments: Option<serde_json::Value>,
    /// 命中的知识引用 [{key,title}]（D2.15）
    knowledge_refs: Option<serde_json::Value>,
    /// 知识注入结果（顶层兄弟字段，wire 规范，D5；与 context 内旧键兼容）
    knowledge_context: Option<String>,
    /// Agent 路由提示（顶层兄弟字段，wire 规范，D5；与 context 内旧键兼容）
    suggested_agent: Option<String>,
    /// 本轮业务对象引用 `{table, id}`（顶层兄弟字段；HTTP 与 WS MUST 经同一归一实现，
    /// 见 `super::linked_work`）。MUST NOT 内嵌 `context`。
    linked_work: Option<serde_json::Value>,
    /// 模型档位（chat 模型切换）："deep" | "flash"；缺省 = deep（主模型）
    model: Option<String>,
}

#[derive(ActixMessage)]
#[rtype(result = "()")]
struct ChatResult(String);

pub struct ChatWsSession {
    session_id: i64,
    pool: PgPool,
    i18n: I18nManagerRef,
    user_id: Option<i64>,
    locale: String,
    /// 心跳未收 Pong 计数（连续 2 次 → 断开，D2.10）
    pong_missed: u8,
}

/// 出向 typed 帧（D2.10 v2）：chunk / tool(start|end) / final / error。
/// 旧裸帧格式不再发送（前端 M3 同步升级，兼容逻辑在前端）。
fn error_frame(error: &str) -> String {
    serde_json::json!({ "type": "error", "error": error }).to_string()
}

fn final_frame(message: &super::ChatMessageResponse) -> String {
    let mut v = serde_json::to_value(message).unwrap_or_else(|_| serde_json::json!({}));
    if let serde_json::Value::Object(ref mut map) = v {
        map.insert("type".to_string(), serde_json::json!("final"));
    }
    v.to_string()
}

fn stream_frame(ev: super::orchestrator::TurnStreamEvent) -> String {
    match ev {
        super::orchestrator::TurnStreamEvent::Chunk(content) => {
            serde_json::json!({ "type": "chunk", "content": content }).to_string()
        }
        super::orchestrator::TurnStreamEvent::ToolStart { name, arguments } => serde_json::json!({
            "type": "tool",
            "event": "start",
            "name": name,
            "arguments": arguments
        })
        .to_string(),
        super::orchestrator::TurnStreamEvent::ToolEnd {
            name,
            success,
            output,
        } => serde_json::json!({
            "type": "tool",
            "event": "end",
            "name": name,
            "success": success,
            "output": output
        })
        .to_string(),
        // A2UI 增量帧：message 为单条 A2UI v1.0 消息；final 仍携带完整 surface。
        super::orchestrator::TurnStreamEvent::A2ui(message) => {
            serde_json::json!({ "type": "a2ui", "message": message }).to_string()
        }
    }
}

impl Actor for ChatWsSession {
    type Context = ws::WebsocketContext<Self>;

    fn started(&mut self, ctx: &mut Self::Context) {
        // D2.10 心跳：30s 间隔 ws Ping；连续 2 次未收 Pong（死连接）→ 断开。
        ctx.run_interval(std::time::Duration::from_secs(30), |act, ctx| {
            if act.pong_missed >= 2 {
                common::telemetry::info!("Gateway WS 心跳超时断开: session={}", act.session_id);
                ctx.stop();
                return;
            }
            act.pong_missed += 1;
            ctx.ping(b"heartbeat");
        });
    }

    fn stopped(&mut self, _ctx: &mut Self::Context) {
        // WS 断连：会话状态已由 orchestrator 每轮 turn 持久化（update_session_state），
        // 此处仅留痕——in-flight turn 的结果无法送达时，前端可重连后经 HTTP 拉取。
        common::telemetry::info!(
            "Gateway WS 断连: session={} user={:?}",
            self.session_id,
            self.user_id
        );
    }
}

impl Handler<ChatResult> for ChatWsSession {
    type Result = ();

    fn handle(&mut self, msg: ChatResult, ctx: &mut Self::Context) {
        ctx.text(msg.0);
    }
}

impl StreamHandler<Result<ws::Message, ws::ProtocolError>> for ChatWsSession {
    fn handle(&mut self, msg: Result<ws::Message, ws::ProtocolError>, ctx: &mut Self::Context) {
        match msg {
            Ok(ws::Message::Text(text)) => {
                let body: WsIncoming = match serde_json::from_str(&text) {
                    Ok(b) => b,
                    Err(_) => {
                        ctx.text(error_frame("invalid_json"));
                        return;
                    }
                };

                // D2.9：cancel 帧 → 经 generation registry 取消本会话在途回合
                //（单飞保证 ≤1 在途 ⇒ latest 即当前轮；单源，无需 actor 持状态）
                if body.frame_type.as_deref() == Some("cancel") {
                    let sid = self.session_id;
                    tokio::spawn(async move {
                        let _ = super::generation::cancel_latest(sid).await;
                    });
                    return;
                }

                let addr = ctx.address();
                let pool = self.pool.clone();
                let i18n = self.i18n.clone();
                let session_id = self.session_id;
                let user_id = match self.user_id {
                    Some(id) => id,
                    None => {
                        addr.do_send(ChatResult(error_frame("authentication_required")));
                        return;
                    }
                };
                let locale = self.locale.clone();
                let Some(message) = body.message else {
                    addr.do_send(ChatResult(error_frame("missing_message")));
                    return;
                };

                // D5 写侧：顶层兄弟字段 `knowledge_context` / `suggested_agent` 与
                // `context` 折为规范单深度形态后再写入会话快照（storage 稳态即规范形；
                // `from_raw` 仍兼容读旧嵌套行）。三者皆空 → None（不覆盖既有快照）。
                let context = ChatContextEnvelope::from_parts(
                    body.context,
                    body.knowledge_context,
                    body.suggested_agent,
                )
                .to_session_context();

                // 单飞（跨传输统一）：HTTP 或 WS 已有在途回合 → 错误帧（语义同 409）。
                // 判定在 spawned 任务内 await（StreamHandler 同步上下文不可 await）。
                tokio::spawn(async move {
                    // 每帧调 build_orchestrator：内部 `SHARED_ORCHESTRATOR` OnceLock 使
                    // 首轮后仅为 Arc 克隆（≈免费），故保留每帧调用；组装逻辑收在
                    // `build_orchestrator_with`（D3）供测试注入假实现。
                    let orchestrator = build_orchestrator(&pool, i18n);
                    // 流式回调专用 addr（主 addr 后续被 add_message 错误路径 move）
                    let addr_for_chunks = addr.clone();

                    // 单飞（跨传输统一）：HTTP 或 WS 已有在途回合 → 错误帧（语义同 409）
                    if super::generation::has_in_flight(session_id).await {
                        addr.do_send(ChatResult(error_frame("GENERATION_IN_PROGRESS")));
                        return;
                    }

                    if let Err(e) = orchestrator
                        .add_message(
                            session_id,
                            NewMessage {
                                content: message,
                                context,
                                attachments: body.attachments,
                                knowledge_refs: body.knowledge_refs,
                                linked_work: body.linked_work,
                            },
                            user_id,
                        )
                        .await
                    {
                        addr.do_send(ChatResult(error_frame(&e)));
                        return;
                    }

                    // 回合登记（单源）：generation_id = 本轮用户消息 id（与 HTTP 同源）；
                    // 此后 /response、/cancel、409 单飞对本 WS 回合成立
                    let message_store =
                        super::adapters::db_message::SqlxMessageAdapter::new(pool.clone());
                    let generation_id =
                        match message_store.get_last_user_message_row(session_id).await {
                            Ok(Some(row)) => row.id,
                            _ => {
                                addr.do_send(ChatResult(error_frame("NO_USER_MESSAGE")));
                                return;
                            }
                        };
                    let cancel_rx = super::generation::start(session_id, generation_id).await;

                    let input = TurnInput {
                        session_id,
                        user_id,
                        locale,
                        model: body.model,
                        cancel: Some(cancel_rx),
                    };

                    match orchestrator
                        .process_turn(
                            input,
                            // D2.10 typed 帧：LLM chunk / 工具事件 → 增量帧
                            Some(Box::new({
                                let addr = addr_for_chunks.clone();
                                move |ev: super::orchestrator::TurnStreamEvent| {
                                    let frame = stream_frame(ev);
                                    addr.do_send(ChatResult(frame));
                                }
                            })),
                        )
                        .await
                    {
                        Ok(result) => {
                            // 结轮（单源）：终态落 registry——轮询端点可观察
                            super::generation::finish(
                                session_id,
                                generation_id,
                                super::generation::GenerationStatus::Completed(Box::new(
                                    result.message.clone(),
                                )),
                            )
                            .await;
                            // 终止帧：{"type":"final", ...ChatMessageResponse}
                            // （含 id/agent_code，前端 resolve；content 与增量帧累积一致）
                            let frame = final_frame(&result.message);
                            addr.do_send(ChatResult(frame));
                        }
                        Err(e) => {
                            super::generation::finish(
                                session_id,
                                generation_id,
                                super::generation::GenerationStatus::Failed(
                                    super::db_llm_config::visible_message(&e).to_string(),
                                ),
                            )
                            .await;
                            addr.do_send(ChatResult(error_frame(&e)));
                        }
                    }
                });
            }
            Ok(ws::Message::Ping(data)) => {
                ctx.pong(&data);
            }
            Ok(ws::Message::Pong(_)) => {
                // D2.10：Pong 已收 → 清零心跳计数
                self.pong_missed = 0;
            }
            Ok(ws::Message::Close(reason)) => {
                ctx.close(reason);
                ctx.stop();
            }
            _ => {}
        }
    }
}

pub async fn ws_connect(
    pool: web::Data<PgPool>,
    i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    stream: web::Payload,
    path: web::Path<i64>,
) -> Result<HttpResponse, actix_web::Error> {
    let session_id = path.into_inner();
    let user_id = match extract_user_id(&req) {
        Ok(id) => Some(id),
        Err(e) => return Err(e),
    };
    let locale = req
        .extensions()
        .get::<Locale>()
        .cloned()
        .unwrap_or(Locale::new("zh-CN"))
        .to_string();

    let session = ChatWsSession {
        session_id,
        pool: pool.get_ref().clone(),
        i18n: i18n_manager.get_ref().clone(),
        user_id,
        locale,
        pong_missed: 0,
    };

    ws::start(session, &req, stream)
}

#[cfg(test)]
mod tests {
    //! WS 出/入向帧契约（无 LLM、无 DB）：出向 chunk / tool(start|end) / final / error，
    //! 入向消息帧与 cancel 帧解析（真流式 LLM 行为由 orchestrator 轮次测试覆盖）。
    use super::*;

    fn sample_response() -> super::super::ChatMessageResponse {
        super::super::ChatMessageResponse {
            id: 7,
            role: "assistant".to_string(),
            content: "你好".to_string(),
            created_at: chrono::Utc::now(),
            agent_code: "general".to_string(),
            structured: None,
            requires_input: false,
            suggested_actions: vec![],
            usage: None,
            knowledge_refs: None,
            tool_calls: Some(serde_json::json!([{
                "name": "query_sql",
                "arguments": { "query": "SELECT 1" },
                "success": true,
                "output": "1"
            }])),
        }
    }

    /// final 帧透传 tool_calls（溯源抽屉数据面）：4 键形态原样透出。
    #[test]
    fn final_frame_carries_tool_calls_provenance() {
        let frame = final_frame(&sample_response());
        let v: serde_json::Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(v["type"], "final");
        let calls = v["tool_calls"].as_array().expect("final 帧应含 tool_calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["name"], "query_sql");
        assert_eq!(calls[0]["success"], true);
        assert_eq!(calls[0]["output"], "1");
    }

    /// 无工具调用的响应 MUST 省略 tool_calls 字段（旧消息缺省，向后兼容）。
    #[test]
    fn final_frame_omits_tool_calls_when_absent() {
        let mut resp = sample_response();
        resp.tool_calls = None;
        let frame = final_frame(&resp);
        let v: serde_json::Value = serde_json::from_str(&frame).unwrap();
        assert!(
            v.get("tool_calls").is_none(),
            "无记录时不得出现空数组/空对象"
        );
        assert_eq!(v["content"], "你好", "既有字段不破坏");
        assert_eq!(v["agent_code"], "general");
    }

    /// 出向终止帧：`{"type":"final", ...ChatMessageResponse}`（前端据此 resolve）。
    #[test]
    fn final_frame_carries_response_with_final_type() {
        let frame = final_frame(&sample_response());
        let v: serde_json::Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(v["type"], "final");
        assert_eq!(v["content"], "你好");
        assert_eq!(v["agent_code"], "general");
    }

    /// 出向错误帧：`{"type":"error","error":...}`。
    #[test]
    fn error_frame_shape() {
        let v: serde_json::Value = serde_json::from_str(&error_frame("invalid_json")).unwrap();
        assert_eq!(v["type"], "error");
        assert_eq!(v["error"], "invalid_json");
    }

    /// 出向流式帧契约：chunk / tool(start) / tool(end)。
    #[test]
    fn stream_frame_chunk_and_tool_events() {
        use super::super::orchestrator::TurnStreamEvent;

        let chunk: serde_json::Value =
            serde_json::from_str(&stream_frame(TurnStreamEvent::Chunk("片段".to_string())))
                .unwrap();
        assert_eq!(chunk["type"], "chunk");
        assert_eq!(chunk["content"], "片段");

        let start: serde_json::Value =
            serde_json::from_str(&stream_frame(TurnStreamEvent::ToolStart {
                name: "query".to_string(),
                arguments: serde_json::json!({"q": 1}),
            }))
            .unwrap();
        assert_eq!(start["type"], "tool");
        assert_eq!(start["event"], "start");
        assert_eq!(start["name"], "query");
        assert_eq!(start["arguments"]["q"], 1);

        let end: serde_json::Value =
            serde_json::from_str(&stream_frame(TurnStreamEvent::ToolEnd {
                name: "query".to_string(),
                success: true,
                output: "ok".to_string(),
            }))
            .unwrap();
        assert_eq!(end["type"], "tool");
        assert_eq!(end["event"], "end");
        assert!(end["success"].as_bool().unwrap());
        assert_eq!(end["output"], "ok");

        // A2UI 增量帧：单条消息原样封在 message 键下。
        let a2ui: serde_json::Value =
            serde_json::from_str(&stream_frame(TurnStreamEvent::A2ui(serde_json::json!({
                "version": "1.0",
                "createSurface": {"surfaceId": "s", "catalogId": "c"}
            }))))
            .unwrap();
        assert_eq!(a2ui["type"], "a2ui");
        assert_eq!(a2ui["message"]["version"], "1.0");
        assert_eq!(a2ui["message"]["createSurface"]["surfaceId"], "s");
    }

    /// 入向消息帧解析（消息 + context + model）。
    #[test]
    fn incoming_message_frame_parses() {
        let body: WsIncoming = serde_json::from_str(
            r#"{"message":"你好","context":{"pageContext":{}},"model":"flash"}"#,
        )
        .unwrap();
        assert_eq!(body.frame_type, None);
        assert_eq!(body.message.as_deref(), Some("你好"));
        assert_eq!(body.model.as_deref(), Some("flash"));
        assert!(body.context.is_some());
    }

    /// 顶层兄弟字段（wire 规范）解析：knowledge_context / suggested_agent。
    #[test]
    fn incoming_top_level_siblings_parse() {
        let body: WsIncoming = serde_json::from_str(
            r#"{"message":"x","knowledge_context":"K","suggested_agent":"fa"}"#,
        )
        .unwrap();
        assert_eq!(body.knowledge_context.as_deref(), Some("K"));
        assert_eq!(body.suggested_agent.as_deref(), Some("fa"));
    }

    /// 入向 cancel 帧：无 message 亦可解析（D2.9 取消语义）。
    #[test]
    fn incoming_cancel_frame_parses_without_message() {
        let body: WsIncoming = serde_json::from_str(r#"{"type":"cancel"}"#).unwrap();
        assert_eq!(body.frame_type.as_deref(), Some("cancel"));
        assert!(body.message.is_none());
    }

    /// 非法 JSON → 上层发 error 帧（此处断言解析失败）。
    #[test]
    fn incoming_invalid_json_is_rejected() {
        assert!(serde_json::from_str::<WsIncoming>("not json").is_err());
    }
}
