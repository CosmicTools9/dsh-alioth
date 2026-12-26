//! LLM service framework.
//!
//! Each provider (DeepSeek / Kimi / MiniMax / GLM / Bailian) has its own dedicated
//! backend implementation under `backends/`. The high-level [`LlmService`] façade
//! dispatches to the backend based on `LlmProvider`.

pub mod assist;
pub mod audio_tools;
pub mod backends;
pub mod deepseek_tools;
pub mod image;
pub mod service;
pub mod types;

pub use audio_tools::OpenAiAudio;
pub use deepseek_tools::{
    AsrResult, DeepSeekTools, FetchedPage, OcrPage, OcrResult, SearchResult, UploadedFile,
};

pub use backends::{
    BackendError, ChatMessage, CompletionRequest, CompletionResponse, ImageContent, LlmBackend,
    MessageContent, StreamToolCallOutcome, ToolCallResult, UrlCitation, UsageDetails, WebTools,
};
pub use service::{LlmError, LlmService, RichRequest};
pub use types::{
    Capability, GenerationParams, LlmProtocol, LlmProvider, LlmResponse, LlmServiceConfig,
    ModelRole, ReasoningEffort, RoleModel, TokenUsage, ToolCall, ToolDefinition,
    DEFAULT_MAX_TOKENS,
};
