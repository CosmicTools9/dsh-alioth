use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::str::FromStr;

/// 模型角色（对齐 oh-my-pi 的角色化模型管理）。
///
/// 每个角色可独立配置模型与生成参数（`LLM_MODEL_<ROLE>` env），
/// 任务按角色选型组合不同模型共同完成。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelRole {
    /// 通用默认（常规任务；缺省 Flash 档 `flash_model`）
    Default,
    /// 深度推理（复杂分析/长程规划；缺省旗舰模型 `model` + high effort + 大 max_tokens）
    Slow,
    /// 高频任务执行（结构化提取/生成；缺省 flash 档 + low effort）
    Task,
    /// 视觉/多模态（预留槽位；缺省 flash 档，显式配置优先）
    Vision,
    /// 轻量咨询/建议（缺省 flash 档）
    Advisor,
}

impl ModelRole {
    /// env 变量名：LLM_MODEL_DEFAULT / LLM_MODEL_SLOW / …（Default 兼容 LLM_MODEL 别名）
    pub fn env_var(&self) -> &'static str {
        match self {
            Self::Default => "LLM_MODEL_DEFAULT",
            Self::Slow => "LLM_MODEL_SLOW",
            Self::Task => "LLM_MODEL_TASK",
            Self::Vision => "LLM_MODEL_VISION",
            Self::Advisor => "LLM_MODEL_ADVISOR",
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Slow => "slow",
            Self::Task => "task",
            Self::Vision => "vision",
            Self::Advisor => "advisor",
        }
    }
}

impl std::fmt::Display for ModelRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 角色绑定的模型 + 生成参数覆盖
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleModel {
    pub model: String,
    pub generation_params: GenerationParams,
}

/// token 用量（provider 响应中的 prompt/completion tokens）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// DeepSeek v4 / OpenAI o-series reasoning effort level.
///
/// Aligned with oh-my-pi's `Effort` enum (5 levels):
/// https://github.com/can1357/oh-my-pi — model-thinking.ts
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Minimal,
    Low,
    Medium,
    High,
    #[serde(rename = "xhigh")]
    XHigh,
    /// DeepSeek v4 / Kimi K3 官方最高档 `max`（独立档位，非 xhigh 别名）
    #[serde(rename = "max")]
    Max,
}

impl std::fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Minimal => write!(f, "minimal"),
            Self::Low => write!(f, "low"),
            Self::Medium => write!(f, "medium"),
            Self::High => write!(f, "high"),
            Self::XHigh => write!(f, "xhigh"),
            Self::Max => write!(f, "max"),
        }
    }
}

impl ReasoningEffort {
    /// Parse a string from the API / env config into the typed enum.
    /// Returns `None` for unrecognised values.
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::XHigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    /// Returns the API-level string value for the reasoning effort.
    /// Returns `None` for variants that should not be sent.
    ///
    /// DeepSeek v4 / Kimi K3 官方档位 low/high/max：
    /// minimal → "low" (lowest available), xhigh → "high" (high 别名),
    /// medium → None (let API apply its default, preserving prefix cache).
    pub fn as_api_value(&self) -> Option<&'static str> {
        match self {
            Self::Minimal => Some("low"),
            Self::Low => Some("low"),
            Self::Medium => None, // default; omit to preserve prefix cache
            Self::High => Some("high"),
            Self::XHigh => Some("high"),
            Self::Max => Some("max"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmServiceConfig {
    pub provider: LlmProvider,
    pub api_key: String,
    /// 旗舰模型（复杂任务：Slow 角色 / Gateway `deep` 档 / 元数据 Pro 档显式选择）
    pub model: String,
    /// 默认模型（Flash 档：常规任务、Default/Task/Vision/Advisor 角色与缺省请求）
    pub flash_model: String,
    pub base_url: Option<String>,
    pub timeout_seconds: u64,
    pub max_retries: u32,
    pub generation_params: GenerationParams,
    /// 角色化模型表（default/slow/task/vision/advisor）。
    /// 未列出的角色在 from_env 时按缺省映射补齐；序列化缺省为空表。
    #[serde(default)]
    pub roles: HashMap<ModelRole, RoleModel>,
    /// 传输协议（DeepSeek 三形态等价；Kimi/MiniMax/GLM 只有 Chat Completions）。
    /// 缺省 = Chat Completions；env `LLM_PROTOCOL` 覆盖。
    #[serde(default)]
    pub protocol: LlmProtocol,
    /// provider 专属参数原样 JSON（来自 settings.provider_params；由对应 backend 自行解析，
    /// 未识别键 MUST 忽略）。不同 provider 参数表不同，故不做全局类型化。
    #[serde(default)]
    pub provider_params: serde_json::Value,
}

/// LLM 传输协议形态。
///
/// DeepSeek 官方同时提供三种等价接入面（能力一致：thinking/tools/web tools/safety/title）：
/// - `chat_completions`：`POST {base}/v1/chat/completions`（默认）
/// - `anthropic_messages`：`POST {base}/anthropic/v1/messages`
/// - `responses`：`POST {base}/responses`
///
/// 其它 provider 只实现 Chat Completions；选择非默认值时按 Chat Completions 处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProtocol {
    #[default]
    ChatCompletions,
    AnthropicMessages,
    Responses,
}

impl LlmProtocol {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "chat" | "chat_completions" | "openai" => Some(Self::ChatCompletions),
            "anthropic" | "anthropic_messages" | "messages" => Some(Self::AnthropicMessages),
            "responses" => Some(Self::Responses),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ChatCompletions => "chat_completions",
            Self::AnthropicMessages => "anthropic_messages",
            Self::Responses => "responses",
        }
    }
}

impl LlmServiceConfig {
    /// 从环境变量解析 LLM 配置
    ///
    /// 默认适配当前 `LLM_PROVIDER` 的模型名和 API 地址，
    /// 可通过 `LLM_MODEL` / `LLM_FLASH_MODEL` / `LLM_BASE_URL` 单独覆盖。
    /// 角色模型：`LLM_MODEL_DEFAULT/SLOW/TASK/VISION/ADVISOR`（见 [`ModelRole::env_var`]），
    /// 未配置的角色按缺省映射：default/task/vision/advisor→Flash 档（task 附 low effort），
    /// slow（复杂任务）→旗舰模型档（high effort/16384 max_tokens）。
    pub fn from_env() -> Self {
        let provider = LlmProvider::from_env();
        let default_model = provider.default_model().to_string();
        let default_flash = provider.default_flash_model().to_string();
        let default_base_url = provider.default_base_url().to_string();
        let generation_params = GenerationParams {
            temperature: std::env::var("LLM_TEMPERATURE")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(1.0),
            max_tokens: std::env::var("LLM_MAX_TOKENS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(DEFAULT_MAX_TOKENS),
            top_p: 1.0,
            frequency_penalty: 0.0,
            presence_penalty: 0.0,
            reasoning_effort: std::env::var("LLM_REASONING_EFFORT")
                .ok()
                .and_then(|s| ReasoningEffort::parse(&s))
                .unwrap_or(ReasoningEffort::Medium),
            response_format: std::env::var("LLM_RESPONSE_FORMAT").ok(),
            thinking: std::env::var("LLM_THINKING").ok(),
            service_tier: std::env::var("LLM_SERVICE_TIER").ok(),
            reasoning_split: std::env::var("LLM_REASONING_SPLIT")
                .ok()
                .and_then(|s| s.parse().ok()),
            safety_check: std::env::var("LLM_SAFETY_CHECK").ok(),
        };
        let model = std::env::var("LLM_MODEL").unwrap_or(default_model);
        let flash_model = std::env::var("LLM_FLASH_MODEL").unwrap_or(default_flash);
        Self {
            provider,
            api_key: std::env::var("LLM_API_KEY").unwrap_or_default(),
            model: model.clone(),
            flash_model: flash_model.clone(),
            base_url: std::env::var("LLM_BASE_URL")
                .ok()
                .or(Some(default_base_url)),
            timeout_seconds: std::env::var("LLM_TIMEOUT_SECONDS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(300),
            max_retries: std::env::var("LLM_MAX_RETRIES")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(3),
            generation_params,
            roles: Self::resolve_roles(&model, &flash_model),
            protocol: std::env::var("LLM_PROTOCOL")
                .ok()
                .and_then(|s| LlmProtocol::parse(&s))
                .unwrap_or_default(),
            provider_params: serde_json::Value::Null,
        }
    }

    /// 角色缺省映射 + env 显式覆盖（`LLM_MODEL_<ROLE>`）。
    /// 缺省：default/task/vision/advisor→flash（task 附 low effort），
    /// slow（复杂任务）→旗舰模型 `model`（high effort / 16384 max_tokens）。
    pub fn resolve_roles(model: &str, flash_model: &str) -> HashMap<ModelRole, RoleModel> {
        use ReasoningEffort::{High, Low};

        let mut roles = HashMap::new();
        // slow：深度推理（复杂任务），旗舰模型档 + high effort + 大 max_tokens
        roles.insert(
            ModelRole::Slow,
            RoleModel {
                model: env_or(&ModelRole::Slow, model),
                generation_params: GenerationParams {
                    reasoning_effort: High,
                    max_tokens: 16384,
                    ..Default::default()
                },
            },
        );
        // task：高频执行，flash 档 + low effort
        roles.insert(
            ModelRole::Task,
            RoleModel {
                model: env_or(&ModelRole::Task, flash_model),
                generation_params: GenerationParams {
                    reasoning_effort: Low,
                    ..Default::default()
                },
            },
        );
        // vision：预留槽位，缺省 flash 档（显式 LLM_MODEL_VISION 优先）
        roles.insert(
            ModelRole::Vision,
            RoleModel {
                model: env_or(&ModelRole::Vision, flash_model),
                generation_params: GenerationParams::default(),
            },
        );
        // advisor：轻量咨询，缺省 flash 档
        roles.insert(
            ModelRole::Advisor,
            RoleModel {
                model: env_or(&ModelRole::Advisor, flash_model),
                generation_params: GenerationParams::default(),
            },
        );
        // default：常规任务缺省走 Flash 档（LLM_MODEL_DEFAULT 显式优先）
        roles.insert(
            ModelRole::Default,
            RoleModel {
                model: env_or(&ModelRole::Default, flash_model),
                generation_params: GenerationParams::default(),
            },
        );
        roles
    }
}

fn env_or(role: &ModelRole, fallback: &str) -> String {
    std::env::var(role.env_var()).unwrap_or_else(|_| fallback.to_string())
}

impl LlmProvider {
    /// 从环境变量 LLM_PROVIDER 解析（单一真相源 = [`LlmProvider::FromStr`]，
    /// MUST NOT 在本函数维护第二份别名表）。未设置/空 ⇒ DeepSeek；已设置但未登记 ⇒
    /// warn 后回落 DeepSeek（`from_env` 签名不返回 Result，调用方见 warn 日志）。
    pub fn from_env() -> Self {
        match std::env::var("LLM_PROVIDER") {
            Ok(raw) if !raw.trim().is_empty() => match raw.parse::<Self>() {
                Ok(provider) => provider,
                Err(_) => {
                    log::warn!(
                        "LLM_PROVIDER='{raw}' 未登记（MUST 使用 LlmProvider::FromStr 已登记 code）——回退 DeepSeek"
                    );
                    Self::DeepSeek
                }
            },
            _ => Self::DeepSeek,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DeepSeek => "deepseek",
            Self::Kimi => "kimi",
            Self::MiniMax => "minimax",
            Self::Glm => "glm",
            Self::Bailian => "bailian",
        }
    }

    /// 默认旗舰模型（复杂任务档，2026-12-23 官方文档核实）
    pub fn default_model(&self) -> &'static str {
        match self {
            Self::DeepSeek => "deepseek-v4-pro",
            // Kimi Code（kimi.ai/help/kimi-code/models）：K3.1 Pro 为现行旗舰（1M 上下文）
            Self::Kimi => "k3.1-pro",
            // MiniMax 开放平台（platform.minimaxi.com/docs/guides/text-generation）：
            // M4 为现行旗舰（1M 上下文）
            Self::MiniMax => "MiniMax-M4",
            // GLM Coding Plan（docs.bigmodel.cn/cn/coding-plan/overview）：
            // 所有套餐支持 GLM-5.4 / GLM-5.3 / GLM-5.3-Flash；Model Code `glm-5.4`
            Self::Glm => "glm-5.4",
            // 百炼当前旗舰（2026-11-16 GA；模型列表见
            // alibabacloud.com/help/zh/model-studio/model-list）
            Self::Bailian => "qwen4-max",
        }
    }
    /// 默认经济模型（Flash 档，常规任务缺省）
    pub fn default_flash_model(&self) -> &'static str {
        match self {
            Self::DeepSeek => "deepseek-flash",
            // Kimi Code 快速档（K2.8 Preview）
            Self::Kimi => "kimi-for-coding",
            // MiniMax Frontier Coding 轻量档（思考深度可调）
            Self::MiniMax => "MiniMax-M3.1-Flash",
            Self::Glm => "glm-5.3-flash",
            Self::Bailian => "qwen3.8-flash",
        }
    }

    /// 默认 API 地址
    pub fn default_base_url(&self) -> &'static str {
        match self {
            Self::DeepSeek => "https://api.deepseek.com",
            Self::Kimi => "https://api.kimi.com/coding",
            // OpenAI 兼容 base_url 为 https://api.minimax.cn/v1（本常量不含 `/v1`）
            Self::MiniMax => "https://api.minimax.cn",
            // Coding Plan 端点（OpenAI 兼容：{base}/chat/completions）
            Self::Glm => "https://open.bigmodel.cn/api/coding/paas/v4",
            // 百炼按量计费 OpenAI 兼容端点（北京）；区域/专属部署经 base_url 覆盖
            Self::Bailian => "https://dashscope.aliyuncs.com/compatible-mode/v1",
        }
    }
}

impl FromStr for LlmProvider {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "deepseek" => Ok(Self::DeepSeek),
            "kimi" | "moonshot" => Ok(Self::Kimi),
            "minimax" => Ok(Self::MiniMax),
            "glm" | "zhipu" => Ok(Self::Glm),
            "bailian" | "dashscope" | "aliyun" => Ok(Self::Bailian),
            _ => Err(format!(
                "Unknown LLM provider '{}'. Supported: deepseek, kimi, minimax, glm, bailian",
                s
            )),
        }
    }
}

impl LlmProvider {
    /// 能力声明（插件面单一真相源）。
    ///
    /// 与 `backends/<provider>.rs` 的实现面对齐：`deepseek_tools()` / `fim()` 仅 DeepSeek
    /// 覆写，其它 provider 调用即 fail-closed；因此只有 DeepSeek 声明工具型能力。
    pub fn capabilities(&self) -> &'static [Capability] {
        use Capability::*;
        match self {
            Self::DeepSeek => &[Chat, Asr, Tts, Ocr, WebTools, Fim],
            Self::Kimi | Self::MiniMax | Self::Glm | Self::Bailian => &[Chat],
        }
    }

    pub fn supports(&self, capability: Capability) -> bool {
        self.capabilities().contains(&capability)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LlmProvider {
    /// DeepSeek (OpenAI-compatible API)
    #[default]
    DeepSeek,
    /// Kimi / Moonshot (OpenAI-compatible API)
    Kimi,
    /// MiniMax (OpenAI-compatible API)
    MiniMax,
    /// GLM / 智谱（OpenAI-compatible API；Coding Plan 端点默认，
    /// 通用 API 经 base_url 覆盖 `https://open.bigmodel.cn/api/paas/v4`）
    Glm,
    /// 阿里云百炼 / Bailian / DashScope（OpenAI 兼容 compatible-mode，按量计费默认；
    /// 区域与专属部署端点经 base_url 覆盖）
    Bailian,
}

/// 模型接口能力（插件式 provider 声明）。
///
/// 消费方按**所需能力**路由（`llm::assist::load_llm_service_for_capability`），
/// 而不是把全部服务绑在同一个 provider 上：语音/OCR/联网工具只有实现了对应 API 的
/// provider 才能提供（当前 = DeepSeek `deepseek_tools()` / `fim()`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    /// 对话/生成（所有 provider）
    Chat,
    /// 语音识别
    Asr,
    /// 语音合成
    Tts,
    /// 文档 OCR
    Ocr,
    /// 联网工具（web_search / web_fetch）
    WebTools,
    /// FIM 补全
    Fim,
}

impl Capability {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Asr => "asr",
            Self::Tts => "tts",
            Self::Ocr => "ocr",
            Self::WebTools => "web-tools",
            Self::Fim => "fim",
        }
    }
}

impl std::fmt::Display for Capability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 默认生成预算（LLM_MAX_TOKENS / settings.max_tokens 未配置时生效）。
/// DeepSeek thinking mode 默认开启且 effort 实际为 high（medium→high 映射），
/// 思考与正文共享此预算——4096 会被高 effort 思考整段吃掉导致空回复
/// （fix-chat-ai-empty-reply），故与 slow 档位对齐取 16384。
pub const DEFAULT_MAX_TOKENS: u64 = 16384;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationParams {
    pub temperature: f64,
    pub max_tokens: u64,
    pub top_p: f64,
    pub frequency_penalty: f64,
    pub presence_penalty: f64,
    /// DeepSeek reasoning effort (low / medium / high).
    #[serde(default = "default_reasoning_effort")]
    pub reasoning_effort: ReasoningEffort,
    /// OpenAI-compatible response_format, e.g. `"json_object"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    /// 思考模式控制:DeepSeek `enabled|disabled`、MiniMax-M3 `adaptive|disabled`、
    /// MiniMax-M4/M3.1-Flash 仅 `adaptive`、Kimi K2.7 固定 `enabled`。
    /// None = 不显式发送(各家默认)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// MiniMax 专属:请求准入服务层级 standard|priority（默认 standard）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// MiniMax-M3 专属:输出拆分开关。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_split: Option<bool>,
    /// DeepSeek 内容安全审阅层级（`low` / `high`）。None = 不发送（上游默认检查）。
    /// 非法值由 DeepSeek backend 丢弃——上游对非法 level 返回 400。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_check: Option<String>,
}

fn default_reasoning_effort() -> ReasoningEffort {
    ReasoningEffort::Medium
}

/// Get the max_tokens ceiling for a given task type (oh-my-pi inspired).
/// Returns a recommended upper bound, not a hard limit.
pub fn recommended_max_tokens(task: &str) -> u64 {
    match task {
        "ontology_planning" => 16384,
        "code_generation" => 32768,
        "semantic_repair" => 4096,
        "format_correction" => 8192,
        _ => 4096,
    }
}

impl GenerationParams {
    /// 将可选覆盖参数合并到此配置中，返回新实例。
    /// 用于 Harness 层按 TaskType 动态调节 temperature/effort/tokens。
    pub fn with_overrides(
        &self,
        temperature: Option<f64>,
        max_tokens: Option<u64>,
        reasoning_effort: Option<&str>,
        response_format: Option<&str>,
    ) -> Self {
        let mut p = self.clone();
        if let Some(t) = temperature {
            p.temperature = t;
        }
        if let Some(t) = max_tokens {
            p.max_tokens = t;
        }
        if let Some(re) = reasoning_effort {
            match re {
                "minimal" => p.reasoning_effort = ReasoningEffort::Minimal,
                "low" => p.reasoning_effort = ReasoningEffort::Low,
                "medium" => p.reasoning_effort = ReasoningEffort::Medium,
                "high" => p.reasoning_effort = ReasoningEffort::High,
                "xhigh" => p.reasoning_effort = ReasoningEffort::XHigh,
                "max" => p.reasoning_effort = ReasoningEffort::Max,
                _ => {}
            }
        }
        if let Some(rf) = response_format {
            p.response_format = Some(rf.to_string());
        }
        p
    }
}

impl Default for GenerationParams {
    fn default() -> Self {
        Self {
            temperature: 1.0,
            max_tokens: DEFAULT_MAX_TOKENS,
            top_p: 1.0,
            frequency_penalty: 0.0,
            presence_penalty: 0.0,
            reasoning_effort: ReasoningEffort::Medium,
            response_format: None,
            thinking: None,
            service_tier: None,
            reasoning_split: None,
            safety_check: None,
        }
    }
}

/// LLM 工具定义（Function Calling Schema）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// LLM 工具调用请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// LLM 响应（文本或工具调用）
#[derive(Debug, Clone)]
pub enum LlmResponse {
    Text(String),
    ToolCalls(Vec<ToolCall>),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 进程级 env 互斥。
    ///
    /// `std::env` 是**进程全局**，而 `cargo test` 默认多线程并行跑同一二进制内的测试：
    /// 一个测试临时 `set_var("LLM_MODEL_VISION", ...)`，另一个测试调 `resolve_roles`
    /// 就会读到别人的值 ⇒ 断言随机失败。实测（2026-11-01）：`cargo test -p llm` 连跑 5 次,
    /// `resolve_roles_maps_defaults_to_tiers` 1 次失败（vision 读成 `vision-model`）。
    /// 所有「写 env」与「读 env 派生配置」的测试 MUST 先取本守卫。
    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with_env<K: AsRef<std::ffi::OsStr>, V: AsRef<std::ffi::OsStr>>(
        key: K,
        val: Option<V>,
        f: impl FnOnce(),
    ) {
        let _g = env_guard();
        let prev = std::env::var_os(key.as_ref());
        match val {
            Some(v) => std::env::set_var(key.as_ref(), v),
            None => std::env::remove_var(key.as_ref()),
        }
        f();
        match prev {
            Some(p) => std::env::set_var(key.as_ref(), p),
            None => std::env::remove_var(key.as_ref()),
        }
    }

    #[test]
    fn resolve_roles_maps_defaults_to_tiers() {
        // 读 env 派生配置 ⇒ MUST 与 with_env 的写侧互斥（见 env_guard 注释）
        let _g = env_guard();
        let roles = LlmServiceConfig::resolve_roles("pro-model", "flash-model");
        assert_eq!(roles[&ModelRole::Default].model, "flash-model");
        assert_eq!(roles[&ModelRole::Slow].model, "pro-model");
        assert_eq!(roles[&ModelRole::Task].model, "flash-model");
        assert_eq!(roles[&ModelRole::Vision].model, "flash-model");
        assert_eq!(roles[&ModelRole::Advisor].model, "flash-model");
        // slow 高推理档 / task 低推理档
        assert_eq!(
            roles[&ModelRole::Slow].generation_params.reasoning_effort,
            ReasoningEffort::High
        );
        assert_eq!(roles[&ModelRole::Slow].generation_params.max_tokens, 16384);
        assert_eq!(
            roles[&ModelRole::Task].generation_params.reasoning_effort,
            ReasoningEffort::Low
        );
        assert_eq!(
            roles[&ModelRole::Default]
                .generation_params
                .reasoning_effort,
            ReasoningEffort::Medium
        );
    }

    #[test]
    fn resolve_roles_honors_env_override() {
        with_env("LLM_MODEL_TASK", Some("task-model"), || {
            let roles = LlmServiceConfig::resolve_roles("pro-model", "flash-model");
            assert_eq!(roles[&ModelRole::Task].model, "task-model");
            assert_eq!(roles[&ModelRole::Slow].model, "pro-model"); // 未覆盖
        });
        with_env("LLM_MODEL_VISION", Some("vision-model"), || {
            let roles = LlmServiceConfig::resolve_roles("pro-model", "flash-model");
            assert_eq!(roles[&ModelRole::Vision].model, "vision-model");
        });
        with_env("LLM_MODEL_DEFAULT", Some("default-model"), || {
            let roles = LlmServiceConfig::resolve_roles("pro-model", "flash-model");
            assert_eq!(roles[&ModelRole::Default].model, "default-model");
        });
    }

    #[test]
    fn role_env_var_names() {
        assert_eq!(ModelRole::Default.env_var(), "LLM_MODEL_DEFAULT");
        assert_eq!(ModelRole::Slow.env_var(), "LLM_MODEL_SLOW");
        assert_eq!(ModelRole::Task.env_var(), "LLM_MODEL_TASK");
        assert_eq!(ModelRole::Vision.env_var(), "LLM_MODEL_VISION");
        assert_eq!(ModelRole::Advisor.env_var(), "LLM_MODEL_ADVISOR");
    }
}
