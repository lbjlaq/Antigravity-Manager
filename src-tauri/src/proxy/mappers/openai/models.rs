// OpenAI 数据模型

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenAIRequest {
    pub model: String,
    #[serde(default)]
    pub messages: Vec<OpenAIMessage>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub n: Option<u32>, // [NEW] 支持多候选结果数量
    #[serde(
        default,
        rename = "max_tokens",
        alias = "max_completion_tokens",
        alias = "maxCompletionTokens",
        alias = "maxTokens",
        alias = "max_output_tokens",
        alias = "maxOutputTokens"
    )]
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    #[serde(rename = "top_p")]
    pub top_p: Option<f64>,
    #[serde(rename = "presence_penalty")]
    pub presence_penalty: Option<f64>,
    #[serde(rename = "frequency_penalty")]
    pub frequency_penalty: Option<f64>,
    pub seed: Option<i64>,
    pub stop: Option<Value>,
    pub response_format: Option<ResponseFormat>,
    #[serde(default)]
    pub tools: Option<Vec<Value>>,
    #[serde(rename = "tool_choice")]
    pub tool_choice: Option<Value>,
    #[serde(rename = "parallel_tool_calls")]
    pub parallel_tool_calls: Option<bool>,
    // Codex proprietary fields
    pub instructions: Option<String>,
    pub input: Option<Value>,
    // [NEW] Image generation parameters (for Chat API compatibility)
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub quality: Option<String>,
    #[serde(default, rename = "personGeneration")]
    pub person_generation: Option<String>,
    // [NEW] Thinking/Extended Thinking 支持 (兼容 Anthropic/Claude 协议)
    #[serde(default)]
    pub thinking: Option<ThinkingConfig>,
    // Codex Responses API reasoning controls. Applied only to tiered Flash models.
    #[serde(default)]
    pub reasoning: Option<ReasoningConfig>,
    // [NEW] OpenAI o1/o3/o4 reasoning_effort (and aliases) support
    #[serde(
        default,
        rename = "reasoning_effort",
        alias = "reasoningEffort",
        alias = "thinkingLevel",
        alias = "thinking_level"
    )]
    pub reasoning_effort: Option<String>,
    // [NEW] Direct imageSize support (for Gemini native parameter)
    #[serde(default, rename = "imageSize")]
    pub image_size: Option<String>,
    /// Client/session id used to store and restore full thinking blocks.
    #[serde(default, rename = "session_id")]
    pub session_id: Option<String>,
    // [NEW] OpenAI stream_options support (include_usage gate)
    #[serde(default, rename = "stream_options")]
    pub stream_options: Option<StreamOptions>,
    // Responses API Structured Outputs / text config (e.g. text.format)
    #[serde(default)]
    pub text: Option<Value>,
    // OpenAI SDK `extra_body={"google": {"thinking_config": ...}}` 透传嵌套结构
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google: Option<Value>,
}

/// 从 OpenAI / Responses / `extra_body.google` 统一提取的原始思考意图输入
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenAIThinkingInputs {
    pub thinking_type: Option<String>,
    pub switch_budget: Option<u64>,
    pub pipeline_budget: Option<u64>,
    pub raw_budget: Option<i64>,
    pub effort: Option<String>,
}

impl OpenAIThinkingInputs {
    pub fn client_switch(&self) -> crate::proxy::pipeline::ClientThinkingSwitch {
        crate::proxy::pipeline::extract_client_thinking_switch(
            self.thinking_type.as_deref(),
            self.switch_budget,
            self.effort.as_deref(),
        )
    }
}

impl OpenAIRequest {
    pub fn extract_thinking_inputs(&self) -> OpenAIThinkingInputs {
        let google_tc = self
            .google
            .as_ref()
            .and_then(|g| g.get("thinking_config").or_else(|| g.get("thinkingConfig")));

        let effort = self
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                self.reasoning
                    .as_ref()
                    .and_then(|r| r.effort.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                self.thinking
                    .as_ref()
                    .and_then(|t| t.effort.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                google_tc
                    .and_then(|tc| {
                        tc.get("thinkingLevel")
                            .or_else(|| tc.get("thinking_level"))
                            .or_else(|| tc.get("reasoning_effort"))
                            .or_else(|| tc.get("reasoningEffort"))
                            .or_else(|| tc.get("effort"))
                    })
                    .and_then(crate::proxy::pipeline::extract_thinking_level_str)
            });

        let raw_budget = self
            .thinking
            .as_ref()
            .and_then(|t| t.budget_tokens)
            .or_else(|| self.reasoning.as_ref().and_then(|r| r.max_tokens))
            .or_else(|| {
                google_tc
                    .and_then(|tc| {
                        tc.get("thinkingBudget")
                            .or_else(|| tc.get("thinking_budget"))
                            .or_else(|| tc.get("budget_tokens"))
                            .or_else(|| tc.get("budgetTokens"))
                            .or_else(|| tc.get("max_tokens"))
                            .or_else(|| tc.get("maxTokens"))
                    })
                    .and_then(|v| v.as_i64())
            });

        let google_include_thoughts = google_tc
            .and_then(|tc| {
                tc.get("includeThoughts")
                    .or_else(|| tc.get("include_thoughts"))
            })
            .and_then(|v| v.as_bool());

        let thinking_type = self
            .thinking
            .as_ref()
            .and_then(|t| t.thinking_type.clone())
            .or_else(|| match (google_include_thoughts, raw_budget) {
                (Some(false), _) => Some("disabled".to_string()),
                (_, Some(b)) if b < 0 => Some("enabled".to_string()),
                (Some(true), _) => Some("enabled".to_string()),
                _ => None,
            });

        let switch_budget = raw_budget.and_then(|b| if b < 0 { None } else { Some(b as u64) });
        let pipeline_budget = raw_budget.and_then(|b| if b > 0 { Some(b as u64) } else { None });

        OpenAIThinkingInputs {
            thinking_type,
            switch_budget,
            pipeline_budget,
            raw_budget,
            effort,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StreamOptions {
    #[serde(default)]
    pub include_usage: bool,
}

/// Thinking 配置 (兼容 Anthropic 和 OpenAI 扩展协议)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ThinkingConfig {
    #[serde(rename = "type")]
    pub thinking_type: Option<String>, // "enabled", "disabled", or "adaptive"
    #[serde(
        default,
        rename = "budget_tokens",
        alias = "budgetTokens",
        alias = "max_tokens",
        alias = "maxTokens"
    )]
    pub budget_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>, // "low", "high", or "max"
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReasoningConfig {
    pub effort: Option<String>,
    #[serde(
        default,
        rename = "max_tokens",
        alias = "maxTokens",
        alias = "budget_tokens",
        alias = "budgetTokens"
    )]
    pub max_tokens: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResponseFormatJSONSchema {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum ResponseFormat {
    TypeObject {
        r#type: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        json_schema: Option<ResponseFormatJSONSchema>,
    },
    TypeString(String),
}

impl ResponseFormat {
    pub fn r#type(&self) -> &str {
        match self {
            ResponseFormat::TypeObject { r#type, .. } => r#type.as_str(),
            ResponseFormat::TypeString(s) => s.as_str(),
        }
    }

    pub fn json_schema(&self) -> Option<&ResponseFormatJSONSchema> {
        match self {
            ResponseFormat::TypeObject { json_schema, .. } => json_schema.as_ref(),
            ResponseFormat::TypeString(_) => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum OpenAIContent {
    String(String),
    Array(Vec<OpenAIContentBlock>),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type")]
pub enum OpenAIContentBlock {
    #[serde(rename = "text", alias = "input_text")]
    Text { text: String },
    #[serde(rename = "image_url")]
    ImageUrl { image_url: OpenAIImageUrl },
    #[serde(rename = "audio_url")]
    AudioUrl { audio_url: AudioUrlContent },
    // [NEW] OpenAI 官方多模态音频入参: {"type":"input_audio","input_audio":{"data":"<base64>","format":"wav"}}
    #[serde(rename = "input_audio", alias = "audio")]
    InputAudio { input_audio: OpenAIInputAudio },
    // [NEW] 视频多模态输入: {"type":"video_url","video_url":{"url":"..."}}
    #[serde(rename = "video_url")]
    VideoUrl { video_url: OpenAIVideoUrl },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenAIVideoUrl {
    pub url: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "mimeType",
        alias = "mime_type",
        alias = "format"
    )]
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenAIImageUrl {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioUrlContent {
    pub url: String,
    /// 可选的显式 MIME/格式 (如 "audio/wav" 或 "wav")，缺省时从 data URL / 扩展名推断
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "mimeType",
        alias = "mime_type",
        alias = "format"
    )]
    pub mime_type: Option<String>,
}

/// OpenAI `input_audio` 内容块: base64 音频 + 格式标识
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenAIInputAudio {
    /// base64 编码的音频数据 (也兼容传入 data: URL)
    pub data: String,
    /// "wav" | "mp3" | "m4a" | "ogg" | "flac" | "aiff" ... 亦接受完整 MIME
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "mimeType",
        alias = "mime_type"
    )]
    pub format: Option<String>,
}

impl OpenAIInputAudio {
    /// 归一化后的 Gemini MIME 类型
    pub fn mime_type(&self) -> String {
        crate::proxy::audio::normalize_audio_mime(self.format.as_deref().unwrap_or("mp3"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenAIMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<OpenAIContent>,
    #[serde(skip_serializing_if = "Option::is_none", alias = "thought")]
    pub reasoning_content: Option<String>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        alias = "thoughtSignature",
        alias = "thought_signature"
    )]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ToolCall {
    pub id: String,
    pub r#type: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<ToolFunction>,

    #[serde(
        skip_serializing_if = "Option::is_none",
        alias = "thoughtSignature",
        alias = "thought_signature"
    )]
    pub signature: Option<String>,

    // [NEW] Fields for apply_patch_call
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<ApplyPatchOperation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyPatchOperation {
    pub r#type: String,
    pub diff: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIResponse {
    pub id: String,
    pub object: String,
    pub created: u64,
    pub model: String,
    pub choices: Vec<Choice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<OpenAIUsage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Choice {
    pub index: u32,
    pub message: OpenAIMessage,
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_rejection: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_tokens_details: Option<CompletionTokensDetails>,
    #[serde(skip)]
    pub input_tokens_by_modality: Option<Value>,
    #[serde(skip)]
    pub raw_output_tokens: Option<u32>,
    #[serde(skip)]
    pub total_thought_tokens: Option<u32>,
    #[serde(skip)]
    pub total_tool_use_tokens: Option<u32>,
    #[serde(skip)]
    pub gemini_total_tokens: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptTokensDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionTokensDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u32>,
}

impl OpenAIUsage {
    pub fn to_responses_usage_value(&self) -> Value {
        let cached_tokens = self
            .prompt_tokens_details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .unwrap_or(0);
        let reasoning_tokens = self
            .completion_tokens_details
            .as_ref()
            .and_then(|details| details.reasoning_tokens)
            .unwrap_or(0);

        json!({
            "input_tokens": self.prompt_tokens,
            "input_tokens_details": {
                "cached_tokens": cached_tokens
            },
            "output_tokens": self.completion_tokens,
            "output_tokens_details": {
                "reasoning_tokens": reasoning_tokens
            },
            "total_tokens": self.total_tokens
        })
    }
}

impl From<&crate::proxy::pipeline::CanonicalUsage> for OpenAIUsage {
    fn from(c: &crate::proxy::pipeline::CanonicalUsage) -> Self {
        Self {
            prompt_tokens: c.total_input_tokens,
            completion_tokens: c.output_tokens,
            total_tokens: c.total_tokens,
            prompt_tokens_details: if c.cached_tokens > 0 {
                Some(PromptTokensDetails {
                    cached_tokens: Some(c.cached_tokens),
                })
            } else {
                None
            },
            completion_tokens_details: if c.reasoning_tokens > 0 {
                Some(CompletionTokensDetails {
                    reasoning_tokens: Some(c.reasoning_tokens),
                })
            } else {
                None
            },
            input_tokens_by_modality: None,
            raw_output_tokens: Some(c.output_tokens),
            total_thought_tokens: if c.reasoning_tokens > 0 {
                Some(c.reasoning_tokens)
            } else {
                None
            },
            total_tool_use_tokens: None,
            gemini_total_tokens: Some(c.total_tokens),
        }
    }
}
