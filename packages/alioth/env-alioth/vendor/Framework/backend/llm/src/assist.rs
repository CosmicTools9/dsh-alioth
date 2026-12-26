//! LLM 装配单实现（**llm crate 自家**；change move-llm-assembly-to-llm-crate 自
//! `approval/src/llm_assist.rs` 整体迁家——原流程域归属的 seam 错位即评审候选 11）。
//!
//! 本模块是**唯一**的 LLM 服务装配实现：读 `isahl."zc_id_prot-llm_config"`
//! （生效行经 `common::config_resolution` 解析，enc_fields.api_key AES-256-GCM 解密），
//! 加 env 兜底后构建 `crate::LlmService`（含 model/flash_model 派生的角色映射与
//! 「未配置」哨兵）。
//! 消费方三域统一从本模块取：Gateway `chat_sessions::adapters::db_llm_config`
//! （`DbLlmConfigAdapter::load_service` 委托）/ `voice` / `turn`，approval
//! `dmn_assist`，Meta 面板（注释同源对齐）。MUST NOT 在别处复制装配逻辑。
//! DSL 表达式校验（`validate_dsl_expression`）属审批域（runtime_engine 依赖），
//! 仍在 `approval/src/llm_assist.rs`，不随迁。
//!
use crate::{GenerationParams, LlmProvider, LlmService, LlmServiceConfig, ReasoningEffort};
use sqlx::PgPool;

/// 「LLM 未配置」内部哨兵前缀（fix-llm-unconfigured-visibility）。
///
/// 只在**进程内**错误串上流转，供端点受理侧分类为 `LLM_NOT_CONFIGURED`；
/// MUST NOT 进入任何用户可见文本——落库/回响应前用 `visible_message()` 剥离。
/// 配置缺失是用户可自行修复的前提缺失，与 DB/SQL 内部错误（`chat-ai-error-sanitized`
/// 的泛化面）不同，故以哨兵显式区分。
pub const LLM_UNCONFIGURED_MARKER: &str = "llm-unconfigured:";

/// 是否为「LLM 未配置」类错误（仅哨兵判定，不做文案匹配）。
pub fn is_unconfigured(err: &str) -> bool {
    err.starts_with(LLM_UNCONFIGURED_MARKER)
}

/// 剥离内部哨兵 —— 用户可见文本入口（用户可见串 MUST NOT 含哨兵）。
pub fn visible_message(err: &str) -> &str {
    err.strip_prefix(LLM_UNCONFIGURED_MARKER)
        .unwrap_or(err)
        .trim()
}

/// 从 provider code + 已解密 api_key + settings 构建 `LlmService`（唯一实现）。
/// `load_llm_service`（DB 优先/env 兜底）与系统配置「测试连接」端点共用——
/// 测试端点从表单草稿或已存行（服务端解密）拿到同构输入后调用本函数，
/// 禁止复制配置解析逻辑（REUSE_FIRST）。
/// `env_fallback`：DB settings 缺失字段时的环境变量兜底（model/flash_model/base_url）。
pub fn build_llm_service(
    provider_code: &str,
    api_key: &str,
    settings: Option<&serde_json::Value>,
    env_fallback: Option<&std::collections::HashMap<String, String>>,
) -> Result<LlmService, String> {
    let provider = map_provider(provider_code)?;

    let env_get = |k: &str| env_fallback.and_then(|m| m.get(k)).map(|s| s.as_str());

    let model = settings
        .and_then(|s| s.get("model").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| env_get("model").map(String::from))
        .unwrap_or_else(|| provider.default_model().to_string());

    let base_url = settings
        .and_then(|s| s.get("base_url").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| env_get("base_url").map(String::from))
        .or_else(|| Some(provider.default_base_url().to_string()));

    let flash_model = settings
        .and_then(|s| s.get("flash_model").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| env_get("flash_model").map(String::from))
        .unwrap_or_else(|| provider.default_flash_model().to_string());

    let timeout_seconds = settings
        .and_then(|s| s.get("timeout").and_then(|v| v.as_i64()))
        .unwrap_or(120) as u64;

    let max_retries = settings
        .and_then(|s| s.get("max_retries").and_then(|v| v.as_i64()))
        .unwrap_or(2) as u32;

    let temperature = settings
        .and_then(|s| s.get("temperature").and_then(|v| v.as_f64()))
        .unwrap_or(1.0);
    let max_tokens = settings
        .and_then(|s| s.get("max_tokens").and_then(|v| v.as_i64()))
        .or_else(|| env_get("max_tokens").and_then(|v| v.parse::<i64>().ok()))
        // 4096 已被 fix-chat-ai-empty-reply 记为「thinking 吃穿预算 ⇒ 空回复」根因；
        // 缺省与 crate 常量同源（不复制字面量）。
        .unwrap_or(crate::DEFAULT_MAX_TOKENS as i64) as u64;
    let top_p = settings
        .and_then(|s| s.get("top_p").and_then(|v| v.as_f64()))
        .unwrap_or(1.0);
    let frequency_penalty = settings
        .and_then(|s| s.get("frequency_penalty").and_then(|v| v.as_f64()))
        .unwrap_or(0.0);
    let presence_penalty = settings
        .and_then(|s| s.get("presence_penalty").and_then(|v| v.as_f64()))
        .unwrap_or(0.0);

    // thinking / reasoning_effort / safety_check：此前硬编码 Medium/None，使
    // `LLM_THINKING` 等 env 在 DB 装配路径（Gateway 对话 / dmn-assist）静默失效。
    // 优先级：settings → env_fallback → 默认。
    let reasoning_effort = settings
        .and_then(|s| s.get("reasoning_effort").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .or_else(|| env_get("reasoning_effort"))
        .and_then(ReasoningEffort::parse)
        .unwrap_or(ReasoningEffort::Medium);
    let thinking = settings
        .and_then(|s| s.get("thinking").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| env_get("thinking").map(String::from));
    let safety_check = settings
        .and_then(|s| s.get("safety_check").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| env_get("safety_check").map(String::from));
    // 下列三个字段此前在 DB 装配路径被硬编码为 None（JSON 里存了也读不到）——
    // 属「配置在 JSON、provider 代码按需消费」的缺口：settings → env → 缺省。
    let response_format = settings
        .and_then(|s| s.get("response_format").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| env_get("response_format").map(String::from));
    let service_tier = settings
        .and_then(|s| s.get("service_tier").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| env_get("service_tier").map(String::from));
    let reasoning_split = settings
        .and_then(|s| s.get("reasoning_split").and_then(|v| v.as_bool()))
        .or_else(|| env_get("reasoning_split").and_then(|v| v.parse().ok()));
    // provider 专属参数：settings.provider_params 原样下传（字符串 JSON 先解析）。
    // 键集由各 provider 接入代码自行识别，未识别键忽略。
    let provider_params = match settings.and_then(|s| s.get("provider_params")) {
        Some(serde_json::Value::String(raw)) => serde_json::from_str(raw)
            .unwrap_or_else(|_| serde_json::Value::Object(Default::default())),
        Some(v @ serde_json::Value::Object(_)) => v.clone(),
        _ => serde_json::Value::Object(Default::default()),
    };

    let generation_params = GenerationParams {
        temperature,
        max_tokens,
        top_p,
        frequency_penalty,
        presence_penalty,
        reasoning_effort,
        response_format,
        thinking,
        service_tier,
        reasoning_split,
        safety_check,
    };

    // 传输协议：settings 优先 → env → Chat Completions（DeepSeek 三形态等价）
    let protocol = settings
        .and_then(|s| s.get("protocol").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .or_else(|| env_get("protocol"))
        .and_then(crate::LlmProtocol::parse)
        .unwrap_or_default();

    if api_key.is_empty() {
        return Err(format!(
            "{} LLM_API_KEY not configured. Add an LLM provider in System Config > LLM or set the LLM_API_KEY environment variable.",
            LLM_UNCONFIGURED_MARKER
        ));
    }

    // roles 由 model / flash_model 派生——必须在结构体字面量移动两者**之前**计算
    // （2026-09-10 修复：HEAD 上 roles 内联在字面量里，导致 model/flash_model 先被
    // 移入字段、再被借用 → E0382，整个 alioth-gateway lib 无法编译）。
    let roles = LlmServiceConfig::resolve_roles(&model, &flash_model);
    let config = LlmServiceConfig {
        provider,
        api_key: api_key.to_string(),
        model,
        base_url,
        flash_model,
        timeout_seconds,
        max_retries,
        generation_params,
        roles,
        protocol,
        provider_params,
    };

    LlmService::new(config).map_err(|e| format!("Failed to init LLM: {e}"))
}

/// Map provider code (from `settings->>'provider'` of `zc_id_prot-llm_config`) to `LlmProvider`.
///
/// 已知 code 单一真相源 = `LlmProvider::FromStr`（含 kimi/moonshot、glm/zhipu、
/// bailian/dashscope/aliyun 别名）。**白名单**=`openai`/`anthropic`/`custom`——
/// 它们是 system-config 合法登记的 OpenAI 兼容接入面，复用 DeepSeek backend（协议由
/// `settings.protocol` 决定）。其余未登记 code MUST fail-closed：错拼 code 若静默回落
/// DeepSeek，会拿该行 base_url/key 打 DeepSeek 形状请求（401/404 难排查）。
fn map_provider(code: &str) -> Result<LlmProvider, String> {
    if let Ok(provider) = code.parse::<LlmProvider>() {
        return Ok(provider);
    }
    match code.to_ascii_lowercase().as_str() {
        "openai" | "anthropic" | "custom" => Ok(LlmProvider::DeepSeek),
        other => Err(format!(
            "未知 LLM provider '{other}'：请使用已登记 code（deepseek / kimi|moonshot / minimax / glm|zhipu / bailian|dashscope|aliyun，或 OpenAI 兼容白名单 openai/anthropic/custom）"
        )),
    }
}

/// 加载 LLM 服务：DB `zc_id_prot-llm_config` enabled 行优先（enc_fields.api_key
/// AES-256-GCM 解密），无行时 env 兜底（LLM_PROVIDER/LLM_API_KEY/LLM_MODEL/
/// LLM_BASE_URL/LLM_FLASH_MODEL）。配置缺失/解密失败均 Err（调用方 fail-closed）；
/// 「未配置」类错误串带 `LLM_UNCONFIGURED_MARKER` 哨兵，供调用方分类
/// （`is_unconfigured`），回用户可见文本前 MUST `visible_message` 剥离。
pub async fn load_llm_service(pool: &PgPool) -> Result<LlmService, String> {
    // ── Env var defaults (lowest priority) ──
    let env_provider = std::env::var("LLM_PROVIDER").unwrap_or_else(|_| "deepseek".to_string());
    // env 分支与 DB 分支同一解密口径（`enc:` 前缀 ⇒ AES-256-GCM；明文原样；解密失败 warn + 回退原值
    // 不静默当口令发送）——原 env 分支直传 `enc:…` 原文致 provider 401（2026-10-16 用户裁决修复）。
    let env_api_key = std::env::var("LLM_API_KEY")
        .map(|v| system_config::crypto::decrypt_prefixed(&v))
        .unwrap_or_default();
    let env_base_url = std::env::var("LLM_BASE_URL").ok().filter(|s| !s.is_empty());

    // ── DB 行（highest priority；生效解析唯一实现 = `common::config_resolution`）──
    let active = common::config_resolution::resolve_active(
        pool,
        common::config_resolution::ConfigFamily::Llm,
        &system_config::crypto::decrypt_prefixed,
    )
    .await
    .map_err(|e| format!("DB error: {e}"))?;

    let (provider_code, api_key, settings) = match active {
        Some(cfg) => {
            let ak = cfg
                .credentials
                .get("api_key")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or(env_api_key.clone());
            (cfg.provider.unwrap_or(env_provider), ak, Some(cfg.settings))
        }
        None => (env_provider, env_api_key, None),
    };

    // 缺省模型随生效 provider 派生（单一真相源 = `LlmProvider::default_*`）：
    // DB 行缺 model/flash_model 时 MUST 落该 provider 的 Pro/Flash 档，MUST NOT 复用
    // 别家 provider 的字面量（旧实现固定 `deepseek-flash` ⇒ DeepSeek 主模型错落 Flash 档、
    // kimi/glm/minimax 行缺字段时拿到 DeepSeek 模型名）。
    let provider = map_provider(&provider_code)?;
    let env_model =
        std::env::var("LLM_MODEL").unwrap_or_else(|_| provider.default_model().to_string());
    let env_flash_model = std::env::var("LLM_FLASH_MODEL")
        .unwrap_or_else(|_| provider.default_flash_model().to_string());

    let env_fallback = env_fallback_for(env_model, env_flash_model, env_base_url);

    build_llm_service(
        &provider_code,
        &api_key,
        settings.as_ref(),
        Some(&env_fallback),
    )
}

/// env 兜底表（settings 未提供时生效）——与 `LlmServiceConfig::from_env` 同源键名。
fn env_fallback_for(
    model: String,
    flash_model: String,
    base_url: Option<String>,
) -> std::collections::HashMap<String, String> {
    let mut env_fallback = std::collections::HashMap::new();
    env_fallback.insert("model".to_string(), model);
    env_fallback.insert("flash_model".to_string(), flash_model);
    if let Some(bu) = base_url {
        env_fallback.insert("base_url".to_string(), bu);
    }
    for (key, env_var) in [
        ("thinking", "LLM_THINKING"),
        ("reasoning_effort", "LLM_REASONING_EFFORT"),
        ("max_tokens", "LLM_MAX_TOKENS"),
        ("safety_check", "LLM_SAFETY_CHECK"),
        ("protocol", "LLM_PROTOCOL"),
        ("response_format", "LLM_RESPONSE_FORMAT"),
        ("service_tier", "LLM_SERVICE_TIER"),
        ("reasoning_split", "LLM_REASONING_SPLIT"),
    ] {
        if let Ok(v) = std::env::var(env_var) {
            if !v.is_empty() {
                env_fallback.insert(key.to_string(), v);
            }
        }
    }
    env_fallback
}

/// 按**能力**加载 LLM 服务（插件式 provider 路由）。
///
/// - `Chat`：委托 [`load_llm_service`]（默认行 + env 兜底，语义不变）。
/// - 其它能力：在生效行集合（`config_resolution::list_active`，默认行优先/更新时间倒序）
///   中取首个 `provider.supports(capability)` 且有 api_key 的行，经 `build_llm_service` 装配。
/// - 无命中 ⇒ 带 `LLM_UNCONFIGURED_MARKER` 的错误（fail-closed，MUST NOT 借用其它能力 provider）。
///
/// 用途：语音（asr/tts）、联网工具（web-tools）、文档 OCR（ocr）不再依赖当前聊天 provider。
pub async fn load_llm_service_for_capability(
    pool: &PgPool,
    capability: crate::Capability,
) -> Result<LlmService, String> {
    if capability == crate::Capability::Chat {
        return load_llm_service(pool).await;
    }
    let rows = common::config_resolution::list_active(
        pool,
        common::config_resolution::ConfigFamily::Llm,
        &system_config::crypto::decrypt_prefixed,
    )
    .await
    .map_err(|e| format!("DB error: {e}"))?;

    for cfg in rows {
        let provider_code = cfg.provider.unwrap_or_default();
        // 严格解析：未登记 provider code MUST NOT 被当作 DeepSeek（能力继承是同类静默回落根因）。
        // 注意 openai/anthropic/custom 虽是 chat 白名单（复用 DeepSeek backend），但语义上不
        // 提供 DeepSeek 工具 API ⇒ 能力解析不使用该白名单，解析失败即跳过。
        let Ok(provider) = provider_code.parse::<crate::LlmProvider>() else {
            continue;
        };
        if !provider.supports(capability) {
            continue;
        }
        let api_key = cfg
            .credentials
            .get("api_key")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        if api_key.is_empty() {
            continue;
        }
        let env_fallback = env_fallback_for(
            provider.default_model().to_string(),
            provider.default_flash_model().to_string(),
            None,
        );
        return build_llm_service(
            &provider_code,
            api_key,
            Some(&cfg.settings),
            Some(&env_fallback),
        );
    }

    Err(format!(
        "{} 无可用 provider 提供能力 '{}'（在系统设置 > LLM 中启用具备该能力的配置）",
        LLM_UNCONFIGURED_MARKER, capability
    ))
}

pub fn extract_json(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let trimmed = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .unwrap_or(trimmed)
        .trim();
    let trimmed = trimmed.strip_suffix("```").unwrap_or(trimmed).trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end > start {
        Some(&trimmed[start..=end])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_provider_recognizes_registered_codes_and_whitelist() {
        // 已登记 code（单一真相源 = FromStr）
        assert_eq!(map_provider("bailian").unwrap(), LlmProvider::Bailian);
        assert_eq!(map_provider("BaiLian").unwrap(), LlmProvider::Bailian);
        assert_eq!(map_provider("dashscope").unwrap(), LlmProvider::Bailian);
        assert_eq!(map_provider("glm").unwrap(), LlmProvider::Glm);
        assert_eq!(map_provider("moonshot").unwrap(), LlmProvider::Kimi);
        // OpenAI 兼容白名单（system-config 合法 code）：复用 DeepSeek backend
        for code in ["openai", "anthropic", "custom"] {
            assert_eq!(map_provider(code).unwrap(), LlmProvider::DeepSeek);
        }
        // 其余未登记 code MUST fail-closed（错拼 code 不得静默回落 DeepSeek）
        for code in ["balian", "bilian", "qwen", ""] {
            assert!(map_provider(code).is_err(), "{code} 必须被拒绝");
        }
    }

    #[test]
    fn build_llm_service_reads_json_generation_params() {
        // settings JSON → GenerationParams：这三个键此前被硬编码 None（读不到）
        let settings = serde_json::json!({
            "model": "deepseek-v4-pro",
            "response_format": "json_object",
            "service_tier": "priority",
            "reasoning_split": true,
            "provider_params": "{\"thinking_budget\": 4096}"
        });
        let svc = build_llm_service("deepseek", "k", Some(&settings), None).expect("build");
        let cfg = svc.config();
        assert_eq!(
            cfg.generation_params.response_format.as_deref(),
            Some("json_object")
        );
        assert_eq!(
            cfg.generation_params.service_tier.as_deref(),
            Some("priority")
        );
        assert_eq!(cfg.generation_params.reasoning_split, Some(true));
        assert_eq!(cfg.provider_params["thinking_budget"], 4096);

        // provider_params object 形态直传；非法字符串 → 空对象（不阻断装配）
        let settings = serde_json::json!({"provider_params": {"thinking_budget": 2048}});
        let svc = build_llm_service("deepseek", "k", Some(&settings), None).expect("build");
        assert_eq!(svc.config().provider_params["thinking_budget"], 2048);

        let settings = serde_json::json!({"provider_params": "not-json"});
        let svc = build_llm_service("deepseek", "k", Some(&settings), None).expect("build");
        assert!(svc
            .config()
            .provider_params
            .as_object()
            .map(|o| o.is_empty())
            .unwrap_or(false));
    }

    #[test]
    fn extract_json_tolerates_fences() {
        let out = extract_json("```json\n{\"expression\": \"a > 1\"}\n```").unwrap();
        assert!(out.contains("a > 1"));
    }

    /// 4.0：缺 api_key ⇒ 错误串带未配置哨兵（端点可分类为 `LLM_NOT_CONFIGURED`）。
    #[test]
    fn unconfigured_error_carries_sentinel() {
        let err = match build_llm_service("deepseek", "", None, None) {
            Ok(_) => panic!("缺 api_key MUST fail-closed"),
            Err(e) => e,
        };
        assert!(err.starts_with(LLM_UNCONFIGURED_MARKER), "{err}");
        assert!(is_unconfigured(&err), "{err}");
        assert_eq!(
            visible_message(&err),
            "LLM_API_KEY not configured. Add an LLM provider in System Config > LLM or set the LLM_API_KEY environment variable."
        );
        // 无哨兵文本原样透传（不误伤）
        assert!(!is_unconfigured("DB error: connection refused"));
        assert_eq!(visible_message("plain failure"), "plain failure");
    }

    /// 4.0：`roles` 由 model/flash_model 派生（`resolve_roles`），MUST NOT 为 `Default` 空表。
    #[test]
    fn roles_derive_from_model_and_flash_model() {
        let settings = serde_json::json!({
            "model": "test-main-model",
            "flash_model": "test-flash-model",
        });
        let service = build_llm_service("deepseek", "sk-test", Some(&settings), None)
            .expect("完整输入应构建成功");
        let config = service.config();
        assert_eq!(config.model, "test-main-model");
        assert_eq!(config.flash_model, "test-flash-model");
        let expected = LlmServiceConfig::resolve_roles(&config.model, &config.flash_model);
        assert_eq!(
            config.roles.len(),
            expected.len(),
            "roles 必须由 model/flash_model 派生，不得为 Default 空表"
        );
        assert!(!config.roles.is_empty(), "Default = 空表 ⇒ 角色映射失效");
        for role in [
            crate::ModelRole::Slow,
            crate::ModelRole::Task,
            crate::ModelRole::Vision,
            crate::ModelRole::Advisor,
            crate::ModelRole::Default,
        ] {
            let got = config.roles.get(&role).expect("resolve_roles 补齐全部角色");
            let want = expected.get(&role).expect("resolve_roles 补齐全部角色");
            assert_eq!(got.model, want.model, "角色 {role:?} 的模型名必须派生");
        }
    }

    fn env_map(pairs: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// env 兜底必须进入 GenerationParams（此前硬编码 Medium/None ⇒ `LLM_THINKING` 静默失效）。
    #[test]
    fn env_fallback_drives_generation_params() {
        let env = env_map(&[
            ("thinking", "disabled"),
            ("reasoning_effort", "max"),
            ("max_tokens", "2048"),
            ("safety_check", "high"),
        ]);
        let service =
            build_llm_service("deepseek", "sk-test", None, Some(&env)).expect("完整输入应构建成功");
        let p = &service.config().generation_params;
        assert_eq!(p.thinking.as_deref(), Some("disabled"));
        assert_eq!(p.reasoning_effort, ReasoningEffort::Max);
        assert_eq!(p.max_tokens, 2048);
        assert_eq!(p.safety_check.as_deref(), Some("high"));
    }

    /// settings 优先于 env（DB 行是裁决者）。
    #[test]
    fn settings_override_env_for_generation_params() {
        let settings = serde_json::json!({
            "reasoning_effort": "max",
            "thinking": "enabled",
        });
        let env = env_map(&[("reasoning_effort", "low"), ("thinking", "disabled")]);
        let service = build_llm_service("deepseek", "sk-test", Some(&settings), Some(&env))
            .expect("完整输入应构建成功");
        let p = &service.config().generation_params;
        assert_eq!(p.reasoning_effort, ReasoningEffort::Max);
        assert_eq!(p.thinking.as_deref(), Some("enabled"));
    }

    /// 缺省预算与 crate 常量同源（4096 是空回复根因，不得回归）。
    #[test]
    fn default_max_tokens_matches_crate_constant() {
        let service =
            build_llm_service("deepseek", "sk-test", None, None).expect("完整输入应构建成功");
        assert_eq!(
            service.config().generation_params.max_tokens,
            crate::DEFAULT_MAX_TOKENS
        );
    }

    /// 无 settings/env 时 Flash 档默认值 = 上游现行名。
    #[test]
    fn default_flash_model_is_current_official_name() {
        let service =
            build_llm_service("deepseek", "sk-test", None, None).expect("完整输入应构建成功");
        assert_eq!(service.config().flash_model, "deepseek-flash");
    }

    /// 缺省模型按 provider 派生（DeepSeek Pro/Flash 两档；kimi 不得落 DeepSeek 字面量）。
    #[test]
    fn provider_defaults_drive_missing_models() {
        let deepseek =
            build_llm_service("deepseek", "sk-test", None, None).expect("完整输入应构建成功");
        assert_eq!(deepseek.config().model, "deepseek-v4-pro");
        assert_eq!(deepseek.config().flash_model, "deepseek-flash");

        let kimi = build_llm_service("kimi", "sk-test", None, None).expect("完整输入应构建成功");
        assert_eq!(kimi.config().model, "k3.1-pro");
        assert_eq!(kimi.config().flash_model, "kimi-for-coding");

        let glm = build_llm_service("glm", "sk-test", None, None).expect("完整输入应构建成功");
        assert_eq!(glm.config().model, "glm-5.4");
        assert_eq!(glm.config().flash_model, "glm-5.3-flash");

        let minimax =
            build_llm_service("minimax", "sk-test", None, None).expect("完整输入应构建成功");
        assert_eq!(minimax.config().model, "MiniMax-M4");
        assert_eq!(minimax.config().flash_model, "MiniMax-M3.1-Flash");
        assert_eq!(
            minimax.config().base_url.as_deref(),
            Some("https://api.minimax.cn")
        );
    }
}
