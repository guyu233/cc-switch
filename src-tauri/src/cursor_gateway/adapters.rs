//! 四类上游协议适配器：OpenAI Chat Completions、OpenAI Responses、
//! Anthropic Messages、Gemini 原生 API。
//!
//! 统一请求路径：稳定模型 ID → 供应商连接（协议 + 地址 + 凭据）→ 本模块的
//! 协议适配器 → 上游请求。每个适配器独立处理：普通消息、图片输入、流式事件、
//! 取消信号（消费端断开即取消上游读取）、错误映射、输入/输出 Token、缓存 Token、
//! 能力声明（请求体按模型声明的能力与高级参数组装）。
//!
//! 本模块只负责「协议 → 规范化事件」；请求记录、用量与诊断由调用方（server/run）负责。
//! 测试请求与真实请求共用同一适配器，但由调用方以不同 `request_source` 区分、测试请求
//! 不进入生产用量表。

use std::collections::BTreeMap;
use std::pin::Pin;

use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::config::{ModelCapabilities, ModelConfig, Protocol};
use super::diagnostics::redact_detail;
use super::proto::{self, agent};
pub use super::tools::{ToolCall, ToolDefinition};
use crate::error::AppError;

pub type FrameSender = mpsc::Sender<Result<Bytes, std::io::Error>>;

#[derive(Debug, Clone, PartialEq)]
pub enum MessagePart {
    Text(String),
    Image { media_type: String, data: String },
}

/// 规范化聊天消息：文本 + 可选图片（base64）+ 工具调用/工具结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    pub role: &'static str,
    pub parts: Vec<MessagePart>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
}

impl ChatMessage {
    pub fn text(role: &'static str, content: impl Into<String>) -> Self {
        Self {
            role,
            parts: vec![MessagePart::Text(content.into())],
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        }
    }

    pub fn user_with_parts(parts: Vec<MessagePart>) -> Self {
        Self {
            role: "user",
            parts,
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        }
    }

    /// assistant 消息携带本轮上游返回的 tool_calls（可同时带文本）。
    pub fn assistant_with_tools(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        let content = content.into();
        let parts = if content.is_empty() {
            Vec::new()
        } else {
            vec![MessagePart::Text(content)]
        };
        Self {
            role: "assistant",
            parts,
            tool_calls,
            tool_call_id: None,
            tool_name: None,
        }
    }

    pub fn tool_result(
        call_id: impl Into<String>,
        name: impl Into<String>,
        content: impl Into<String>,
        _is_error: bool,
    ) -> Self {
        Self {
            role: "tool",
            parts: vec![MessagePart::Text(content.into())],
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.into()),
            tool_name: Some(name.into()),
        }
    }

    pub fn text_content(&self) -> String {
        self.parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::Text(text) => Some(text.as_str()),
                MessagePart::Image { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn has_images(&self) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, MessagePart::Image { .. }))
    }

    pub fn image_parts(&self) -> Vec<(&str, &str)> {
        self.parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::Image { media_type, data } => Some((media_type.as_str(), data.as_str())),
                MessagePart::Text(_) => None,
            })
            .collect()
    }
}

/// 一次调用的用量结果（规范化：`input_tokens` 为**包含缓存**的总输入）。
#[derive(Debug, Default, Clone, PartialEq)]
pub struct UsageOutcome {
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_creation_tokens: Option<i64>,
    pub finish_reason: Option<String>,
    /// 上游请求实际协商到的协议：`http/2` | `http/1.1`；不是客户端协议证据。
    pub upstream_protocol: Option<String>,
    pub http_status: Option<u16>,
}

/// 模型级高级参数（来自目录里的已配置模型）。
#[derive(Debug, Clone, Default)]
pub struct ModelOptions {
    pub max_output_tokens: Option<u64>,
    pub reasoning_effort: Option<String>,
    pub capabilities: ModelCapabilities,
}

impl ModelOptions {
    pub fn from_model(model: &ModelConfig) -> Self {
        Self {
            max_output_tokens: model.max_output_tokens,
            reasoning_effort: model
                .reasoning_effort
                .clone()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
            capabilities: model.capabilities.clone(),
        }
    }
}

pub struct AdapterRequest<'a> {
    pub protocol: Protocol,
    pub base_url: &'a str,
    pub full_url: bool,
    pub api_key: &'a str,
    pub upstream_model: &'a str,
    pub messages: &'a [ChatMessage],
    pub options: &'a ModelOptions,
    pub tools: &'a [ToolDefinition],
}

#[derive(Debug, Clone, PartialEq)]
pub struct AdapterError {
    /// `cancelled` | `authentication` | `rate_limit` | `invalid_request` | `context_length`
    /// | `timeout` | `unsupported` | `network` | `upstream` | `protocol`
    pub kind: &'static str,
    pub status: Option<u16>,
    pub message: String,
}

impl AdapterError {
    pub fn cancelled() -> Self {
        Self {
            kind: "cancelled",
            status: None,
            message: "request cancelled".into(),
        }
    }

    pub fn network(message: impl Into<String>) -> Self {
        Self {
            kind: "network",
            status: None,
            message: redact_detail(&message.into()),
        }
    }

    pub fn protocol(message: impl Into<String>) -> Self {
        Self {
            kind: "protocol",
            status: None,
            message: redact_detail(&message.into()),
        }
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self {
            kind: "unsupported",
            status: None,
            message: message.into(),
        }
    }

    /// 映射成 Cursor 结束帧里的错误 code（Connect 风格小写蛇形）。
    pub fn cursor_code(&self) -> &'static str {
        match self.kind {
            "cancelled" => "cancelled",
            "authentication" => "unauthenticated",
            "rate_limit" => "resource_exhausted",
            "invalid_request" => "invalid_argument",
            "context_length" => "invalid_argument",
            "timeout" => "deadline_exceeded",
            "unsupported" => "unimplemented",
            "not_found" => "not_found",
            _ => "internal",
        }
    }

    pub fn from_status(status: u16, body: &str) -> Self {
        let lower = body.to_ascii_lowercase();
        let kind = if status == 401 || status == 403 {
            "authentication"
        } else if status == 404 {
            "not_found"
        } else if status == 429 {
            "rate_limit"
        } else if status == 408 || status == 504 {
            "timeout"
        } else if matches!(status, 400 | 413 | 422) {
            let mentions_context = lower.contains("context length")
                || lower.contains("context_length")
                || lower.contains("maximum context")
                || lower.contains("context window")
                || lower.contains("prompt is too long")
                || lower.contains("too many tokens")
                || (lower.contains("exceed") && lower.contains("token"));
            if mentions_context {
                "context_length"
            } else {
                "invalid_request"
            }
        } else if status >= 500 {
            "upstream"
        } else {
            "upstream"
        };
        let excerpt: String = body.chars().take(400).collect();
        Self {
            kind,
            status: Some(status),
            message: format!("HTTP {status}: {}", redact_detail(&excerpt)),
        }
    }
}

/// 规范化流式事件解析器（同步、无 IO，便于单测）。
pub trait SseFeed {
    fn feed(&mut self, data: &str) -> FeedOutcome;
    fn outcome(&self) -> UsageOutcome;
    fn take_tool_calls(&mut self) -> Vec<ToolCall> {
        Vec::new()
    }
    fn is_done(&self) -> bool {
        false
    }
}

#[derive(Default)]
pub struct FeedOutcome {
    pub frames: Vec<agent::AgentServerMessage>,
    pub error: Option<AdapterError>,
}

impl FeedOutcome {
    fn text(mut self, text: &str) -> Self {
        if !text.is_empty() {
            self.frames.push(agent::text_delta(text));
        }
        self
    }

    fn thinking(mut self, text: &str) -> Self {
        if !text.is_empty() {
            self.frames.push(agent::thinking_delta(text));
        }
        self
    }
}

// ---- 接口地址构造 ----

fn chat_completions_url(base_url: &str, full_url: bool) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if full_url || base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

fn responses_url(base_url: &str, full_url: bool) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if full_url || base.ends_with("/responses") {
        base.to_string()
    } else {
        format!("{base}/responses")
    }
}

fn anthropic_messages_url(base_url: &str, full_url: bool) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if full_url || base.ends_with("/messages") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    }
}

fn gemini_stream_url(base_url: &str, full_url: bool, model: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if full_url {
        return base.to_string();
    }
    let model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
    if base.ends_with("/v1beta") || base.ends_with("/v1") {
        format!("{base}/models/{model}:streamGenerateContent?alt=sse")
    } else {
        format!("{base}/v1beta/models/{model}:streamGenerateContent?alt=sse")
    }
}

pub fn endpoint_url(request: &AdapterRequest<'_>) -> String {
    match request.protocol {
        Protocol::OpenAiChat => chat_completions_url(request.base_url, request.full_url),
        Protocol::OpenAiResponses => responses_url(request.base_url, request.full_url),
        Protocol::AnthropicMessages => {
            anthropic_messages_url(request.base_url, request.full_url)
        }
        Protocol::GeminiNative => {
            gemini_stream_url(request.base_url, request.full_url, request.upstream_model)
        }
    }
}

fn image_data_url(media_type: &str, data: &str) -> String {
    if data.starts_with("data:") {
        data.to_string()
    } else {
        format!("data:{media_type};base64,{data}")
    }
}

/// 把 `data:image/png;base64,AAAA` 拆成 (media_type, base64)。
pub fn split_data_url(data: &str, fallback_mime: &str) -> (String, String) {
    if let Some(rest) = data.strip_prefix("data:") {
        if let Some((header, payload)) = rest.split_once(',') {
            let mime = header.split(';').next().unwrap_or(fallback_mime);
            return (mime.to_string(), payload.to_string());
        }
    }
    (fallback_mime.to_string(), data.to_string())
}

fn reasoning_budget(effort: &str) -> Option<u64> {
    match effort.trim().to_ascii_lowercase().as_str() {
        "" | "none" | "off" | "disabled" => None,
        "minimal" | "low" => Some(1024),
        "medium" => Some(4096),
        "high" => Some(8192),
        "xhigh" | "max" => Some(16384),
        _ => Some(4096),
    }
}

// ---- 请求体 ----

pub fn build_request_body(request: &AdapterRequest<'_>) -> Result<Value, AdapterError> {
    if request.messages.is_empty() {
        return Err(AdapterError::unsupported("no messages to send"));
    }
    match request.protocol {
        Protocol::OpenAiChat => Ok(openai_chat_body(request)),
        Protocol::OpenAiResponses => Ok(openai_responses_body(request)),
        Protocol::AnthropicMessages => Ok(anthropic_body(request)),
        Protocol::GeminiNative => Ok(gemini_body(request)),
    }
}

fn openai_content(message: &ChatMessage) -> Value {
    if !message.has_images() {
        return Value::String(message.text_content());
    }
    let mut parts = Vec::new();
    let text = message.text_content();
    if !text.is_empty() {
        parts.push(json!({ "type": "text", "text": text }));
    }
    for (media_type, data) in message.image_parts() {
        parts.push(json!({
            "type": "image_url",
            "image_url": { "url": image_data_url(media_type, data) }
        }));
    }
    Value::Array(parts)
}

fn openai_chat_messages(request: &AdapterRequest<'_>) -> Vec<Value> {
    request
        .messages
        .iter()
        .map(|message| {
            if message.role == "tool" {
                return json!({
                    "role": "tool",
                    "tool_call_id": message.tool_call_id.clone().unwrap_or_default(),
                    "content": message.text_content(),
                });
            }
            if message.role == "assistant" && !message.tool_calls.is_empty() {
                let text = message.text_content();
                let content = if text.is_empty() { Value::Null } else { Value::String(text) };
                return json!({
                    "role": "assistant",
                    "content": content,
                    "tool_calls": message
                        .tool_calls
                        .iter()
                        .map(|call| json!({
                            "id": call.id,
                            "type": "function",
                            "function": { "name": call.name, "arguments": call.arguments },
                        }))
                        .collect::<Vec<_>>(),
                });
            }
            json!({ "role": message.role, "content": openai_content(message) })
        })
        .collect()
}

fn openai_chat_body(request: &AdapterRequest<'_>) -> Value {
    let mut body = json!({
        "model": request.upstream_model,
        "messages": openai_chat_messages(request),
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if !request.tools.is_empty() {
        body["tools"] = json!(request
            .tools
            .iter()
            .map(|tool| json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                }
            }))
            .collect::<Vec<_>>());
        body["tool_choice"] = json!("auto");
    }
    if let Some(max) = request.options.max_output_tokens {
        body["max_tokens"] = json!(max);
    }
    if let Some(effort) = &request.options.reasoning_effort {
        let lower = effort.to_ascii_lowercase();
        if !matches!(lower.as_str(), "none" | "off" | "disabled") {
            body["reasoning_effort"] = json!(effort);
        }
    }
    body
}

fn openai_responses_content(message: &ChatMessage) -> Vec<Value> {
    let text_type = if message.role == "assistant" {
        "output_text"
    } else {
        "input_text"
    };
    let mut parts = Vec::new();
    let text = message.text_content();
    if !text.is_empty() {
        parts.push(json!({ "type": text_type, "text": text }));
    }
    for (media_type, data) in message.image_parts() {
        parts.push(json!({
            "type": "input_image",
            "image_url": image_data_url(media_type, data)
        }));
    }
    parts
}

fn openai_responses_input(request: &AdapterRequest<'_>) -> Vec<Value> {
    let mut items = Vec::new();
    for message in request.messages {
        if message.role == "tool" {
            items.push(json!({
                "type": "function_call_output",
                "call_id": message.tool_call_id.clone().unwrap_or_default(),
                "output": message.text_content(),
            }));
            continue;
        }
        if message.role == "assistant" && !message.tool_calls.is_empty() {
            let text = message.text_content();
            if !text.is_empty() {
                items.push(json!({
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": text }],
                }));
            }
            for call in &message.tool_calls {
                items.push(json!({
                    "type": "function_call",
                    "call_id": call.id,
                    "name": call.name,
                    "arguments": call.arguments,
                }));
            }
            continue;
        }
        items.push(json!({
            "role": message.role,
            "content": openai_responses_content(message),
        }));
    }
    items
}

fn openai_responses_body(request: &AdapterRequest<'_>) -> Value {
    let mut body = json!({
        "model": request.upstream_model,
        "input": openai_responses_input(request),
        "stream": true,
    });
    if !request.tools.is_empty() {
        body["tools"] = json!(request
            .tools
            .iter()
            .map(|tool| json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
            }))
            .collect::<Vec<_>>());
        body["tool_choice"] = json!("auto");
    }
    if let Some(max) = request.options.max_output_tokens {
        body["max_output_tokens"] = json!(max);
    }
    if let Some(effort) = &request.options.reasoning_effort {
        let lower = effort.to_ascii_lowercase();
        if !matches!(lower.as_str(), "none" | "off" | "disabled") {
            body["reasoning"] = json!({ "effort": effort });
        }
    }
    body
}

fn anthropic_block(part: &MessagePart) -> Value {
    match part {
        MessagePart::Text(text) => json!({ "type": "text", "text": text }),
        MessagePart::Image { media_type, data } => {
            let (mime, payload) = split_data_url(data, media_type);
            json!({
                "type": "image",
                "source": { "type": "base64", "media_type": mime, "data": payload }
            })
        }
    }
}

fn anthropic_body(request: &AdapterRequest<'_>) -> Value {
    let system: Vec<String> = request
        .messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.text_content())
        .filter(|text| !text.is_empty())
        .collect();
    let mut messages: Vec<Value> = Vec::new();
    for message in request.messages.iter().filter(|m| m.role != "system") {
        if message.role == "tool" {
            let block = json!({
                "type": "tool_result",
                "tool_use_id": message.tool_call_id.clone().unwrap_or_default(),
                "content": message.text_content(),
            });
            // 连续的工具结果必须并到同一个 user 消息里，Anthropic 要求 user/assistant 交替。
            if let Some(last) = messages.last_mut().filter(|m| m["role"] == "user") {
                if let Some(blocks) = last["content"].as_array_mut() {
                    blocks.push(block);
                    continue;
                }
            }
            messages.push(json!({ "role": "user", "content": [block] }));
            continue;
        }
        let role = if message.role == "assistant" { "assistant" } else { "user" };
        let mut blocks: Vec<Value> = message.parts.iter().map(anthropic_block).collect();
        for call in &message.tool_calls {
            let input: Value = serde_json::from_str(call.arguments.trim()).unwrap_or_else(|_| json!({}));
            blocks.push(json!({
                "type": "tool_use",
                "id": call.id,
                "name": call.name,
                "input": input,
            }));
        }
        if let Some(last) = messages.last_mut().filter(|m| m["role"] == role) {
            if let Some(existing) = last["content"].as_array_mut() {
                existing.extend(blocks);
                continue;
            }
        }
        messages.push(json!({ "role": role, "content": blocks }));
    }
    let mut max_tokens = request.options.max_output_tokens.unwrap_or(8192);
    let mut body = json!({
        "model": request.upstream_model,
        "max_tokens": max_tokens,
        "messages": messages,
        "stream": true,
    });
    if !request.tools.is_empty() {
        body["tools"] = json!(request
            .tools
            .iter()
            .map(|tool| json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.parameters,
            }))
            .collect::<Vec<_>>());
        body["tool_choice"] = json!({ "type": "auto" });
    }
    if !system.is_empty() {
        body["system"] = json!(system.join("\n\n"));
    }
    if let Some(effort) = &request.options.reasoning_effort {
        if let Some(budget) = reasoning_budget(effort) {
            // thinking budget 必须小于 max_tokens。
            if max_tokens <= budget {
                max_tokens = budget + 1024;
                body["max_tokens"] = json!(max_tokens);
            }
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
        }
    }
    body
}

fn gemini_body(request: &AdapterRequest<'_>) -> Value {
    let system: Vec<String> = request
        .messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.text_content())
        .filter(|text| !text.is_empty())
        .collect();
    let mut contents: Vec<Value> = Vec::new();
    for message in request.messages.iter().filter(|m| m.role != "system") {
        if message.role == "tool" {
            let response = json!({
                "functionResponse": {
                    "name": message.tool_name.clone().unwrap_or_default(),
                    "response": { "content": message.text_content() },
                }
            });
            if let Some(last) = contents.last_mut().filter(|c| c["role"] == "user") {
                if let Some(parts) = last["parts"].as_array_mut() {
                    parts.push(response);
                    continue;
                }
            }
            contents.push(json!({ "role": "user", "parts": [response] }));
            continue;
        }
        let role = if message.role == "assistant" { "model" } else { "user" };
        let mut parts: Vec<Value> = message
            .parts
            .iter()
            .map(|part| match part {
                MessagePart::Text(text) => json!({ "text": text }),
                MessagePart::Image { media_type, data } => {
                    let (mime, payload) = split_data_url(data, media_type);
                    json!({ "inline_data": { "mime_type": mime, "data": payload } })
                }
            })
            .collect();
        for call in &message.tool_calls {
            let args: Value = serde_json::from_str(call.arguments.trim()).unwrap_or_else(|_| json!({}));
            parts.push(json!({ "functionCall": { "name": call.name, "args": args } }));
        }
        if let Some(last) = contents.last_mut().filter(|c| c["role"] == role) {
            if let Some(existing) = last["parts"].as_array_mut() {
                existing.extend(parts);
                continue;
            }
        }
        contents.push(json!({ "role": role, "parts": parts }));
    }
    let mut body = json!({ "contents": contents });
    if !request.tools.is_empty() {
        body["tools"] = json!([{
            "functionDeclarations": request
                .tools
                .iter()
                .map(|tool| json!({
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                }))
                .collect::<Vec<_>>()
        }]);
    }
    if !system.is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": system.join("\n\n") }] });
    }
    let mut generation = serde_json::Map::new();
    if let Some(max) = request.options.max_output_tokens {
        generation.insert("maxOutputTokens".into(), json!(max));
    }
    if let Some(effort) = &request.options.reasoning_effort {
        if let Some(budget) = reasoning_budget(effort) {
            generation.insert("thinkingConfig".into(), json!({ "thinkingBudget": budget }));
        }
    }
    if !generation.is_empty() {
        body["generationConfig"] = Value::Object(generation);
    }
    body
}

// ---- SSE 解析器 ----

#[derive(Default)]
pub struct OpenAiChatParser {
    pub usage: UsageOutcome,
    done: bool,
    saw_usage_only_chunk: bool,
    tool_calls: BTreeMap<u64, ToolCall>,
}

impl OpenAiChatParser {
    fn apply_usage(usage: &Value, outcome: &mut UsageOutcome) {
        if let Some(prompt) = usage.get("prompt_tokens").and_then(Value::as_i64) {
            outcome.input_tokens = Some(prompt);
        }
        if let Some(completion) = usage.get("completion_tokens").and_then(Value::as_i64) {
            outcome.output_tokens = Some(completion);
        }
        if let Some(cached) = usage
            .pointer("/prompt_tokens_details/cached_tokens")
            .and_then(Value::as_i64)
        {
            outcome.cache_read_tokens = Some(cached);
        }
        if let Some(reasoning) = usage
            .pointer("/completion_tokens_details/reasoning_tokens")
            .and_then(Value::as_i64)
        {
            outcome.reasoning_tokens = Some(reasoning);
        }
    }
}

impl SseFeed for OpenAiChatParser {
    fn feed(&mut self, data: &str) -> FeedOutcome {
        let mut out = FeedOutcome::default();
        if data.trim() == "[DONE]" {
            self.done = true;
            return out;
        }
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            return out;
        };
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("upstream error");
            let status = error.get("code").and_then(Value::as_u64).map(|v| v as u16);
            out.error = Some(AdapterError {
                kind: if status == Some(429) {
                    "rate_limit"
                } else if status == Some(401) || status == Some(403) {
                    "authentication"
                } else {
                    "upstream"
                },
                status,
                message: redact_detail(&message.chars().take(300).collect::<String>()),
            });
            return out;
        }
        if let Some(usage) = value.get("usage").filter(|value| value.is_object()) {
            Self::apply_usage(usage, &mut self.usage);
        }
        let Some(choice) = value.pointer("/choices/0") else {
            return out;
        };
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.usage.finish_reason = Some(reason.to_string());
        }
        let delta = choice.get("delta").or_else(|| choice.get("message"));
        let Some(delta) = delta else {
            return out;
        };
        let thinking = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        out = out.thinking(thinking);
        if let Some(content) = delta.get("content").and_then(Value::as_str) {
            out = out.text(content);
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for (position, call) in calls.iter().enumerate() {
                let index = call
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or(position as u64);
                let entry = self.tool_calls.entry(index).or_default();
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    if !id.is_empty() {
                        entry.id = id.to_string();
                    }
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    if !name.is_empty() && entry.name.is_empty() {
                        entry.name = name.to_string();
                    }
                }
                if let Some(arguments) =
                    call.pointer("/function/arguments").and_then(Value::as_str)
                {
                    entry.arguments.push_str(arguments);
                }
            }
        }
        out
    }

    fn outcome(&self) -> UsageOutcome {
        self.usage.clone()
    }

    fn take_tool_calls(&mut self) -> Vec<ToolCall> {
        let calls = std::mem::take(&mut self.tool_calls)
            .into_values()
            .filter(|call| !call.name.is_empty())
            .map(|mut call| {
                if call.id.is_empty() {
                    call.id = format!("call_{}", uuid_like());
                }
                call
            })
            .collect();
        calls
    }

    fn is_done(&self) -> bool {
        self.done || self.saw_usage_only_chunk
    }
}

fn uuid_like() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

#[derive(Default)]
pub struct OpenAiResponsesParser {
    pub usage: UsageOutcome,
    done: bool,
    tool_calls: BTreeMap<u64, ToolCall>,
}

impl OpenAiResponsesParser {
    fn upsert_response_function_call(&mut self, value: &Value) {
        let Some(item) = value.get("item") else {
            return;
        };
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            return;
        }
        let index = value
            .get("output_index")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let entry = self.tool_calls.entry(index).or_default();
        if let Some(call_id) = item.get("call_id").and_then(Value::as_str) {
            entry.id = call_id.to_string();
        } else if let Some(id) = item.get("id").and_then(Value::as_str) {
            entry.id = id.to_string();
        }
        if let Some(name) = item.get("name").and_then(Value::as_str) {
            entry.name = name.to_string();
        }
        if let Some(arguments) = item.get("arguments").and_then(Value::as_str) {
            if !arguments.is_empty() {
                entry.arguments = arguments.to_string();
            }
        }
    }

    fn apply_usage(usage: &Value, outcome: &mut UsageOutcome) {
        if let Some(input) = usage.get("input_tokens").and_then(Value::as_i64) {
            outcome.input_tokens = Some(input);
        }
        if let Some(output) = usage.get("output_tokens").and_then(Value::as_i64) {
            outcome.output_tokens = Some(output);
        }
        if let Some(cached) = usage
            .pointer("/input_tokens_details/cached_tokens")
            .and_then(Value::as_i64)
        {
            outcome.cache_read_tokens = Some(cached);
        }
        if let Some(reasoning) = usage
            .pointer("/output_tokens_details/reasoning_tokens")
            .and_then(Value::as_i64)
        {
            outcome.reasoning_tokens = Some(reasoning);
        }
    }
}

impl SseFeed for OpenAiResponsesParser {
    fn feed(&mut self, data: &str) -> FeedOutcome {
        let mut out = FeedOutcome::default();
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            return out;
        };
        let event_type = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match event_type {
            "response.output_item.added" => {
                self.upsert_response_function_call(&value);
            }
            "response.function_call_arguments.delta" => {
                let index = value
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let entry = self.tool_calls.entry(index).or_default();
                if let Some(call_id) = value.get("call_id").and_then(Value::as_str) {
                    entry.id = call_id.to_string();
                }
                if let Some(item_id) = value.get("item_id").and_then(Value::as_str) {
                    if entry.id.is_empty() {
                        entry.id = item_id.to_string();
                    }
                }
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    entry.arguments.push_str(delta);
                }
            }
            "response.output_item.done" => {
                self.upsert_response_function_call(&value);
            }
            "response.output_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    out = out.text(delta);
                }
            }
            "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    out = out.thinking(delta);
                }
            }
            "response.completed" | "response.incomplete" => {
                if let Some(response) = value.get("response") {
                    if let Some(output) = response.get("output").and_then(Value::as_array) {
                        for (index, item) in output.iter().enumerate() {
                            if item.get("type").and_then(Value::as_str) == Some("function_call") {
                                let entry = self.tool_calls.entry(index as u64).or_default();
                                if let Some(call_id) = item.get("call_id").and_then(Value::as_str) {
                                    entry.id = call_id.to_string();
                                } else if let Some(id) = item.get("id").and_then(Value::as_str) {
                                    entry.id = id.to_string();
                                }
                                if let Some(name) = item.get("name").and_then(Value::as_str) {
                                    entry.name = name.to_string();
                                }
                                if let Some(arguments) =
                                    item.get("arguments").and_then(Value::as_str)
                                {
                                    if !arguments.is_empty() {
                                        entry.arguments = arguments.to_string();
                                    }
                                }
                            }
                        }
                    }
                    if let Some(usage) = response.get("usage") {
                        Self::apply_usage(usage, &mut self.usage);
                    }
                    if event_type == "response.incomplete" {
                        if let Some(reason) = response
                            .pointer("/incomplete_details/reason")
                            .and_then(Value::as_str)
                        {
                            self.usage.finish_reason = Some(reason.to_string());
                        }
                    }
                    if let Some(status) = response.get("status").and_then(Value::as_str) {
                        self.usage.finish_reason
                            .get_or_insert_with(|| status.to_string());
                    }
                }
                self.done = true;
            }
            "response.failed" | "error" => {
                let message = value
                    .pointer("/response/error/message")
                    .or_else(|| value.pointer("/error/message"))
                    .or_else(|| value.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("response failed");
                out.error = Some(AdapterError {
                    kind: "upstream",
                    status: None,
                    message: redact_detail(&message.chars().take(300).collect::<String>()),
                });
            }
            _ => {}
        }
        out
    }

    fn outcome(&self) -> UsageOutcome {
        self.usage.clone()
    }

    fn take_tool_calls(&mut self) -> Vec<ToolCall> {
        std::mem::take(&mut self.tool_calls)
            .into_values()
            .filter(|call| !call.name.is_empty())
            .map(|mut call| {
                if call.id.is_empty() {
                    call.id = format!("call_{}", uuid_like());
                }
                call
            })
            .collect()
    }

    fn is_done(&self) -> bool {
        self.done
    }
}

#[derive(Default)]
pub struct AnthropicMessagesParser {
    pub usage: UsageOutcome,
    fresh_input: Option<i64>,
    cache_read: Option<i64>,
    cache_creation: Option<i64>,
    done: bool,
    tool_calls: BTreeMap<u64, ToolCall>,
}

impl AnthropicMessagesParser {
    fn finalize_input(&mut self) {
        let fresh = self.fresh_input.unwrap_or(0);
        let read = self.cache_read.unwrap_or(0);
        let creation = self.cache_creation.unwrap_or(0);
        if self.fresh_input.is_some() || self.cache_read.is_some() || self.cache_creation.is_some() {
            self.usage.input_tokens = Some(fresh + read + creation);
            self.usage.cache_read_tokens = self.cache_read;
            self.usage.cache_creation_tokens = self.cache_creation;
        }
    }
}

impl SseFeed for AnthropicMessagesParser {
    fn feed(&mut self, data: &str) -> FeedOutcome {
        let mut out = FeedOutcome::default();
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            return out;
        };
        let event_type = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match event_type {
            "message_start" => {
                if let Some(usage) = value.pointer("/message/usage") {
                    self.fresh_input = usage.get("input_tokens").and_then(Value::as_i64);
                    self.cache_read = usage
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_i64);
                    self.cache_creation = usage
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_i64);
                    if let Some(output) = usage.get("output_tokens").and_then(Value::as_i64) {
                        self.usage.output_tokens = Some(output);
                    }
                    self.finalize_input();
                }
            }
            "content_block_start" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                if let Some(block) = value.get("content_block") {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        let entry = self.tool_calls.entry(index).or_default();
                        if let Some(id) = block.get("id").and_then(Value::as_str) {
                            entry.id = id.to_string();
                        }
                        if let Some(name) = block.get("name").and_then(Value::as_str) {
                            entry.name = name.to_string();
                        }
                        if let Some(input) = block.get("input") {
                            if input.as_object().is_some_and(|map| !map.is_empty()) {
                                entry.arguments = input.to_string();
                            }
                        }
                    }
                }
            }
            "content_block_delta" => {
                let delta = value.get("delta");
                let delta_type = delta
                    .and_then(|delta| delta.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match delta_type {
                    "input_json_delta" => {
                        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                        if let Some(partial) =
                            delta.and_then(|d| d.get("partial_json")).and_then(Value::as_str)
                        {
                            self.tool_calls
                                .entry(index)
                                .or_default()
                                .arguments
                                .push_str(partial);
                        }
                    }
                    "text_delta" => {
                        if let Some(text) = delta.and_then(|d| d.get("text")).and_then(Value::as_str)
                        {
                            out = out.text(text);
                        }
                    }
                    "thinking_delta" => {
                        if let Some(text) = delta
                            .and_then(|d| d.get("thinking"))
                            .and_then(Value::as_str)
                        {
                            out = out.thinking(text);
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.usage.finish_reason = Some(reason.to_string());
                }
                if let Some(output) = value.pointer("/usage/output_tokens").and_then(Value::as_i64)
                {
                    self.usage.output_tokens = Some(output);
                }
            }
            "message_stop" => {
                self.done = true;
            }
            "error" => {
                let error = value.get("error");
                let message = error
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("anthropic error");
                let message_type = error
                    .and_then(|e| e.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let kind = match message_type {
                    "authentication_error" | "permission_error" => "authentication",
                    "rate_limit_error" => "rate_limit",
                    "invalid_request_error" => "invalid_request",
                    "overloaded_error" => "upstream",
                    _ => "upstream",
                };
                out.error = Some(AdapterError {
                    kind,
                    status: None,
                    message: redact_detail(&message.chars().take(300).collect::<String>()),
                });
            }
            _ => {}
        }
        out
    }

    fn outcome(&self) -> UsageOutcome {
        let mut usage = self.usage.clone();
        let fresh = self.fresh_input.unwrap_or(0);
        let read = self.cache_read.unwrap_or(0);
        let creation = self.cache_creation.unwrap_or(0);
        if self.fresh_input.is_some() || self.cache_read.is_some() || self.cache_creation.is_some() {
            usage.input_tokens = Some(fresh + read + creation);
            usage.cache_read_tokens = self.cache_read;
            usage.cache_creation_tokens = self.cache_creation;
        }
        usage
    }

    fn take_tool_calls(&mut self) -> Vec<ToolCall> {
        std::mem::take(&mut self.tool_calls)
            .into_values()
            .filter(|call| !call.name.is_empty())
            .map(|mut call| {
                if call.id.is_empty() {
                    call.id = format!("call_{}", uuid_like());
                }
                call
            })
            .collect()
    }

    fn is_done(&self) -> bool {
        self.done
    }
}

#[derive(Default)]
pub struct GeminiParser {
    pub usage: UsageOutcome,
    done: bool,
    tool_calls: Vec<ToolCall>,
}

impl SseFeed for GeminiParser {
    fn feed(&mut self, data: &str) -> FeedOutcome {
        let mut out = FeedOutcome::default();
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            return out;
        };
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("gemini error");
            let code = error.get("code").and_then(Value::as_u64).map(|v| v as u16);
            out.error = Some(AdapterError {
                kind: if code == Some(429) {
                    "rate_limit"
                } else if code == Some(403) || code == Some(401) {
                    "authentication"
                } else {
                    "upstream"
                },
                status: code,
                message: redact_detail(&message.chars().take(300).collect::<String>()),
            });
            return out;
        }
        if let Some(candidates) = value.get("candidates").and_then(Value::as_array) {
            if let Some(candidate) = candidates.first() {
                if let Some(parts) = candidate
                    .pointer("/content/parts")
                    .and_then(Value::as_array)
                {
                    for part in parts {
                        if let Some(function_call) = part.get("functionCall") {
                            let name = function_call
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if !name.is_empty() {
                                let args = function_call
                                    .get("args")
                                    .cloned()
                                    .unwrap_or_else(|| json!({}));
                                self.tool_calls.push(ToolCall {
                                    id: format!("call_{}_{}", uuid_like(), self.tool_calls.len()),
                                    name: name.to_string(),
                                    arguments: args.to_string(),
                                });
                            }
                            continue;
                        }
                        let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
                        if text.is_empty() {
                            continue;
                        }
                        let is_thought = part
                            .get("thought")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        out = if is_thought {
                            out.thinking(text)
                        } else {
                            out.text(text)
                        };
                    }
                }
                if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
                    self.usage.finish_reason = Some(reason.to_string());
                }
            }
        }
        if let Some(usage) = value.get("usageMetadata") {
            if let Some(prompt) = usage.get("promptTokenCount").and_then(Value::as_i64) {
                self.usage.input_tokens = Some(prompt);
            }
            if let Some(candidates) = usage.get("candidatesTokenCount").and_then(Value::as_i64) {
                self.usage.output_tokens = Some(candidates);
            }
            if let Some(thoughts) = usage.get("thoughtsTokenCount").and_then(Value::as_i64) {
                self.usage.reasoning_tokens = Some(thoughts);
            }
            if let Some(cached) = usage.get("cachedContentTokenCount").and_then(Value::as_i64) {
                self.usage.cache_read_tokens = Some(cached);
            }
            if self.usage.finish_reason.is_some() {
                self.done = true;
            }
        }
        out
    }

    fn outcome(&self) -> UsageOutcome {
        self.usage.clone()
    }

    fn take_tool_calls(&mut self) -> Vec<ToolCall> {
        std::mem::take(&mut self.tool_calls)
    }

    fn is_done(&self) -> bool {
        self.done
    }
}

// ---- 发送 + 读取 ----

async fn send_frame(tx: &FrameSender, message: &agent::AgentServerMessage) -> Result<(), AdapterError> {
    tx.send(Ok(proto::encode_message(message)))
        .await
        .map_err(|_| AdapterError::cancelled())
}

/// 解析 `text/event-stream`（或整包 JSON）响应并逐帧写回 `tx`。
/// `tx.closed()` 触发取消：立即中止读取上游流并返回 `cancelled`。
#[derive(Debug, Default, Clone)]
pub struct ToolTurn {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub outcome: UsageOutcome,
}

fn frame_text(message: &agent::AgentServerMessage) -> Option<&str> {
    let agent::agent_server_message::Message::InteractionUpdate(update) = message.message.as_ref()?
    else {
        return None;
    };
    match update.message.as_ref()? {
        agent::interaction_update::Message::TextDelta(delta) => Some(delta.text.as_str()),
        _ => None,
    }
}

async fn pump_response_collect(
    response: reqwest::Response,
    tx: &FrameSender,
    mut parser: Box<dyn SseFeed + Send>,
) -> Result<ToolTurn, AdapterError> {
    let mut text = String::new();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !content_type.contains("text/event-stream") {
        // 非流式响应（有些兼容网关会整包返回 JSON）：读完整体交给同一个解析器。
        let body_text = tokio::select! {
            _ = tx.closed() => return Err(AdapterError::cancelled()),
            body = response.text() => body.map_err(|error| AdapterError::network(error.to_string()))?,
        };
        let feed = parser.feed(body_text.trim());
        for frame in feed.frames {
            if let Some(delta) = frame_text(&frame) {
                text.push_str(delta);
            }
            send_frame(tx, &frame).await?;
        }
        if let Some(error) = feed.error {
            return Err(error);
        }
        let outcome = parser.outcome();
        let tool_calls = parser.take_tool_calls();
        return Ok(ToolTurn {
            text,
            tool_calls,
            outcome,
        });
    }

    let mut buffer: Vec<u8> = Vec::new();
    let mut stream = response.bytes_stream();
    loop {
        let next = tokio::select! {
            _ = tx.closed() => return Err(AdapterError::cancelled()),
            item = stream.next() => item,
        };
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|error| AdapterError::network(error.to_string()))?;
        buffer.extend_from_slice(&chunk);
        while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=position).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            let feed = parser.feed(data);
            for frame in feed.frames {
                if let Some(delta) = frame_text(&frame) {
                    text.push_str(delta);
                }
                send_frame(tx, &frame).await?;
            }
            if let Some(error) = feed.error {
                return Err(error);
            }
            if parser.is_done() {
                let outcome = parser.outcome();
                let tool_calls = parser.take_tool_calls();
                return Ok(ToolTurn {
                    text,
                    tool_calls,
                    outcome,
                });
            }
        }
    }
    let tail = String::from_utf8_lossy(&buffer);
    let tail = tail.trim();
    if let Some(data) = tail.strip_prefix("data:") {
        let data = data.trim();
        if !data.is_empty() {
            let feed = parser.feed(data);
            for frame in feed.frames {
                if let Some(delta) = frame_text(&frame) {
                    text.push_str(delta);
                }
                send_frame(tx, &frame).await?;
            }
            if let Some(error) = feed.error {
                return Err(error);
            }
        }
    }
    let outcome = parser.outcome();
    let tool_calls = parser.take_tool_calls();
    Ok(ToolTurn {
        text,
        tool_calls,
        outcome,
    })
}

fn parser_for(request: &AdapterRequest<'_>) -> Box<dyn SseFeed + Send> {
    match request.protocol {
        Protocol::OpenAiChat => Box::new(OpenAiChatParser::default()),
        Protocol::OpenAiResponses => Box::new(OpenAiResponsesParser::default()),
        Protocol::AnthropicMessages => Box::new(AnthropicMessagesParser::default()),
        Protocol::GeminiNative => Box::new(GeminiParser::default()),
    }
}

/// 带工具的一轮流式调用：文本/思考仍实时写回 Cursor 帧，同时收集完整文本与 tool_calls。
pub async fn stream_tool_turn(
    http: &reqwest::Client,
    request: &AdapterRequest<'_>,
    tx: &FrameSender,
) -> Result<ToolTurn, AdapterError> {
    let body = build_request_body(request)?;
    let response = tokio::select! {
        _ = tx.closed() => return Err(AdapterError::cancelled()),
        response = send_request(http, request, &body).send() => {
            response.map_err(|error| AdapterError::network(format!("provider request failed: {error}")))?
        }
    };
    let status = response.status();
    let upstream_protocol = protocol_label(response.version()).to_string();
    let http_status = Some(status.as_u16());
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        let mut error = AdapterError::from_status(status.as_u16(), &text);
        error.status = Some(status.as_u16());
        return Err(error);
    }
    let parser = parser_for(request);
    let mut turn = pump_response_collect(response, tx, parser).await?;
    turn.outcome.upstream_protocol = Some(upstream_protocol);
    turn.outcome.http_status = http_status;
    Ok(turn)
}

fn protocol_label(version: reqwest::Version) -> &'static str {
    match version {
        reqwest::Version::HTTP_2 => "http/2",
        reqwest::Version::HTTP_11 => "http/1.1",
        reqwest::Version::HTTP_10 => "http/1.0",
        _ => "unknown",
    }
}

fn send_request(
    http: &reqwest::Client,
    request: &AdapterRequest<'_>,
    body: &Value,
) -> reqwest::RequestBuilder {
    let url = endpoint_url(request);
    let builder = http
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .json(body);
    match request.protocol {
        Protocol::OpenAiChat | Protocol::OpenAiResponses => {
            if request.api_key.trim().is_empty() {
                builder
            } else {
                builder.bearer_auth(request.api_key.trim())
            }
        }
        Protocol::AnthropicMessages => builder
            .header("x-api-key", request.api_key.trim())
            .header("anthropic-version", "2023-06-01"),
        Protocol::GeminiNative => builder.header("x-goog-api-key", request.api_key.trim()),
    }
}

/// 发起一次流式调用，把规范化事件写回 `tx`，返回用量与协商协议。
pub async fn stream(
    http: &reqwest::Client,
    request: &AdapterRequest<'_>,
    tx: &FrameSender,
) -> Result<UsageOutcome, AdapterError> {
    let body = build_request_body(request)?;
    let response = tokio::select! {
        _ = tx.closed() => return Err(AdapterError::cancelled()),
        response = send_request(http, request, &body).send() => {
            response.map_err(|error| AdapterError::network(format!("provider request failed: {error}")))?
        }
    };
    let status = response.status();
    let upstream_protocol = protocol_label(response.version()).to_string();
    let http_status = Some(status.as_u16());
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        let mut error = AdapterError::from_status(status.as_u16(), &text);
        error.status = Some(status.as_u16());
        return Err(error);
    }
    let parser = parser_for(request);
    let mut outcome = pump_response_collect(response, tx, parser).await?.outcome;
    outcome.upstream_protocol = Some(upstream_protocol);
    outcome.http_status = http_status;
    Ok(outcome)
}

/// 一次性测试调用（不写任何帧到 Cursor 客户端，只收集结果），用于「测试」按钮/自检。
pub async fn test_request(
    http: &reqwest::Client,
    request: &AdapterRequest<'_>,
) -> Result<UsageOutcome, AdapterError> {
    let (tx, mut rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let result = stream(http, request, &tx).await;
    drop(tx);
    let _ = drain.await;
    result
}

/// 给 `test_request` 用的最小消息列表。
pub fn test_messages() -> Vec<ChatMessage> {
    vec![
        ChatMessage::text("system", "You are a connectivity check. Reply with OK."),
        ChatMessage::text("user", "ping"),
    ]
}

/// 记录一次 `test_request` 的简要结果（诊断用，不含密钥与正文）。
pub fn describe_usage(outcome: &UsageOutcome) -> String {
    format!(
        "input={:?} output={:?} cacheRead={:?} cacheWrite={:?} reasoning={:?} finish={:?} upstream={:?} status={:?}",
        outcome.input_tokens,
        outcome.output_tokens,
        outcome.cache_read_tokens,
        outcome.cache_creation_tokens,
        outcome.reasoning_tokens,
        outcome.finish_reason,
        outcome.upstream_protocol,
        outcome.http_status
    )
}

/// 兼容旧调用：Chat Completions 的 URL。
pub fn chat_completions_url_compat(base_url: &str, full_url: bool) -> String {
    chat_completions_url(base_url, full_url)
}

#[allow(dead_code)]
pub fn ensure_send<T: Send>(value: T) -> T {
    value
}

#[allow(dead_code)]
type _AssertStream = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

pub fn build_error_for_unsupported_protocol(protocol: Protocol) -> AppError {
    AppError::Config(format!("unsupported Cursor provider protocol: {}", protocol.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request<'a>(
        protocol: Protocol,
        base_url: &'a str,
        api_key: &'a str,
        messages: &'a [ChatMessage],
        options: &'a ModelOptions,
    ) -> AdapterRequest<'a> {
        AdapterRequest {
            protocol,
            base_url,
            full_url: false,
            api_key,
            upstream_model: "upstream-model",
            messages,
            options,
            tools: &[],
        }
    }

    #[test]
    fn endpoints_follow_protocol_rules() {
        let messages = vec![ChatMessage::text("user", "hi")];
        let options = ModelOptions::default();
        let chat = request(Protocol::OpenAiChat, "https://api.example.com/v1/", "k", &messages, &options);
        assert_eq!(endpoint_url(&chat), "https://api.example.com/v1/chat/completions");
        let responses = request(Protocol::OpenAiResponses, "https://api.example.com/v1", "k", &messages, &options);
        assert_eq!(endpoint_url(&responses), "https://api.example.com/v1/responses");
        let anthropic = request(Protocol::AnthropicMessages, "https://api.anthropic.com", "k", &messages, &options);
        assert_eq!(endpoint_url(&anthropic), "https://api.anthropic.com/v1/messages");
        let gemini = request(Protocol::GeminiNative, "https://generativelanguage.googleapis.com", "k", &messages, &options);
        assert_eq!(
            endpoint_url(&gemini),
            "https://generativelanguage.googleapis.com/v1beta/models/upstream-model:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn request_bodies_declare_images_and_advanced_options() {
        let messages = vec![
            ChatMessage::text("system", "be brief"),
            ChatMessage::user_with_parts(vec![
                    MessagePart::Text("what is in this image?".into()),
                    MessagePart::Image {
                        media_type: "image/png".into(),
                        data: "QUJD".into(),
                    },
                ]),
        ];
        let options = ModelOptions {
            max_output_tokens: Some(256),
            reasoning_effort: Some("high".into()),
            capabilities: ModelCapabilities::default(),
        };

        let chat = build_request_body(&request(Protocol::OpenAiChat, "https://x", "k", &messages, &options)).unwrap();
        assert_eq!(chat["max_tokens"], json!(256));
        assert_eq!(chat["reasoning_effort"], json!("high"));
        assert_eq!(chat["messages"][1]["content"][1]["image_url"]["url"], json!("data:image/png;base64,QUJD"));

        let responses = build_request_body(&request(Protocol::OpenAiResponses, "https://x", "k", &messages, &options)).unwrap();
        assert_eq!(responses["max_output_tokens"], json!(256));
        assert_eq!(responses["reasoning"]["effort"], json!("high"));
        assert_eq!(responses["input"][0]["content"][0]["type"], json!("input_text"));
        assert_eq!(responses["input"][1]["content"][1]["type"], json!("input_image"));

        let anthropic = build_request_body(&request(Protocol::AnthropicMessages, "https://x", "k", &messages, &options)).unwrap();
        assert_eq!(anthropic["system"], json!("be brief"));
        assert_eq!(anthropic["thinking"]["type"], json!("enabled"));
        assert!(anthropic["max_tokens"].as_u64().unwrap() > 8192);
        assert_eq!(anthropic["messages"][0]["content"][1]["source"]["media_type"], json!("image/png"));
        assert_eq!(anthropic["messages"][0]["content"][1]["source"]["data"], json!("QUJD"));

        let gemini = build_request_body(&request(Protocol::GeminiNative, "https://x", "k", &messages, &options)).unwrap();
        assert_eq!(gemini["systemInstruction"]["parts"][0]["text"], json!("be brief"));
        assert_eq!(gemini["contents"][0]["role"], json!("user"));
        assert_eq!(gemini["contents"][0]["parts"][1]["inline_data"]["mime_type"], json!("image/png"));
        assert_eq!(gemini["generationConfig"]["maxOutputTokens"], json!(256));
        assert_eq!(gemini["generationConfig"]["thinkingConfig"]["thinkingBudget"], json!(8192));
    }

    #[test]
    fn chat_parser_collects_text_thinking_usage_and_cache() {
        let mut parser = OpenAiChatParser::default();
        let f1 = parser.feed(r#"{"choices":[{"delta":{"reasoning_content":"hmm"}}]}"#);
        assert_eq!(f1.frames, vec![agent::thinking_delta("hmm")]);
        let f2 = parser.feed(r#"{"choices":[{"delta":{"content":"Hi"},"finish_reason":"stop"}]}"#);
        assert_eq!(f2.frames, vec![agent::text_delta("Hi")]);
        let f3 = parser.feed(
            r#"{"choices":[],"usage":{"prompt_tokens":120,"completion_tokens":8,"prompt_tokens_details":{"cached_tokens":100},"completion_tokens_details":{"reasoning_tokens":3}}}"#,
        );
        assert!(f3.frames.is_empty());
        let final_feed = parser.feed("[DONE]");
        assert!(final_feed.error.is_none());
        assert!(parser.is_done());
        let outcome = parser.outcome();
        assert_eq!(outcome.input_tokens, Some(120));
        assert_eq!(outcome.output_tokens, Some(8));
        assert_eq!(outcome.cache_read_tokens, Some(100));
        assert_eq!(outcome.reasoning_tokens, Some(3));
        assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn responses_parser_reads_completed_usage() {
        let mut parser = OpenAiResponsesParser::default();
        let delta = parser.feed(r#"{"type":"response.output_text.delta","delta":"Hel"}"#);
        assert_eq!(delta.frames, vec![agent::text_delta("Hel")]);
        let reasoning = parser.feed(r#"{"type":"response.reasoning_summary_text.delta","delta":"plan"}"#);
        assert_eq!(reasoning.frames, vec![agent::thinking_delta("plan")]);
        let done = parser.feed(
            r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":50,"output_tokens":12,"input_tokens_details":{"cached_tokens":40},"output_tokens_details":{"reasoning_tokens":5}}}}"#,
        );
        assert!(done.error.is_none());
        assert!(parser.is_done());
        let outcome = parser.outcome();
        assert_eq!(outcome.input_tokens, Some(50));
        assert_eq!(outcome.output_tokens, Some(12));
        assert_eq!(outcome.cache_read_tokens, Some(40));
        assert_eq!(outcome.reasoning_tokens, Some(5));
    }

    #[test]
    fn anthropic_parser_normalizes_total_input_and_cache() {
        let mut parser = AnthropicMessagesParser::default();
        let start = parser.feed(
            r#"{"type":"message_start","message":{"usage":{"input_tokens":20,"cache_read_input_tokens":30,"cache_creation_input_tokens":10,"output_tokens":1}}}"#,
        );
        assert!(start.frames.is_empty());
        let text = parser.feed(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,
        );
        assert_eq!(text.frames, vec![agent::text_delta("Hello")]);
        let thinking = parser.feed(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}"#,
        );
        assert_eq!(thinking.frames, vec![agent::thinking_delta("hmm")]);
        let delta = parser.feed(r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":9}}"#);
        assert!(delta.frames.is_empty());
        parser.feed(r#"{"type":"message_stop"}"#);
        assert!(parser.is_done());
        let outcome = parser.outcome();
        assert_eq!(outcome.input_tokens, Some(60)); // 20 + 30 + 10
        assert_eq!(outcome.output_tokens, Some(9));
        assert_eq!(outcome.cache_read_tokens, Some(30));
        assert_eq!(outcome.cache_creation_tokens, Some(10));
        assert_eq!(outcome.finish_reason.as_deref(), Some("end_turn"));
    }

    #[test]
    fn gemini_parser_handles_thought_parts_and_usage() {
        let mut parser = GeminiParser::default();
        let chunk = parser.feed(
            r#"{"candidates":[{"content":{"parts":[{"text":"thinking...","thought":true},{"text":"Answer"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":15,"candidatesTokenCount":7,"thoughtsTokenCount":4,"cachedContentTokenCount":5}}"#,
        );
        assert_eq!(
            chunk.frames,
            vec![agent::thinking_delta("thinking..."), agent::text_delta("Answer")]
        );
        assert!(parser.is_done());
        let outcome = parser.outcome();
        assert_eq!(outcome.input_tokens, Some(15));
        assert_eq!(outcome.output_tokens, Some(7));
        assert_eq!(outcome.reasoning_tokens, Some(4));
        assert_eq!(outcome.cache_read_tokens, Some(5));
        assert_eq!(outcome.finish_reason.as_deref(), Some("STOP"));
    }

    #[test]
    fn error_mapping_covers_auth_rate_limit_context_and_cancel() {
        assert_eq!(AdapterError::from_status(401, "bad key").kind, "authentication");
        assert_eq!(AdapterError::from_status(429, "slow down").kind, "rate_limit");
        assert_eq!(
            AdapterError::from_status(400, "This model's maximum context length is 8192").kind,
            "context_length"
        );
        assert_eq!(AdapterError::from_status(400, "bad request").kind, "invalid_request");
        assert_eq!(AdapterError::from_status(503, "overloaded").kind, "upstream");
        let error = AdapterError::from_status(401, "invalid api key sk-secret1234567890");
        assert!(!error.message.contains("sk-secret1234567890"));
        assert_eq!(AdapterError::cancelled().cursor_code(), "cancelled");
        assert_eq!(AdapterError::from_status(429, "x").cursor_code(), "resource_exhausted");
    }

    use axum::routing::post;
    use axum::Router;
    use tokio::net::TcpListener;

    async fn spawn_mock(status: u16, content_type: &str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body_owned = body.to_string();
        let content_type = content_type.to_string();
        let app = Router::new().route(
            "/*path",
            post(move || {
                let body = body_owned.clone();
                let content_type = content_type.clone();
                async move {
                    (
                        axum::http::StatusCode::from_u16(status).unwrap(),
                        [(axum::http::header::CONTENT_TYPE, content_type)],
                        body,
                    )
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn chat_adapters_stream_frames_and_usage_through_http() {
        let base = spawn_mock(
            200,
            "text/event-stream",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"prompt_tokens_details\":{\"cached_tokens\":1}}}\n\n\
             data: [DONE]\n\n",
        )
        .await;
        let messages = vec![ChatMessage::text("user", "hi")];
        let options = ModelOptions::default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (tx, mut rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(32);
        let base_url = format!("{base}/v1");
        let adapter_request = request(Protocol::OpenAiChat, &base_url, "k", &messages, &options);
        let outcome = stream(&http, &adapter_request, &tx).await.unwrap();
        drop(tx);
        let mut text = String::new();
        while let Some(item) = rx.recv().await {
            let bytes = item.unwrap();
            let (_, payload) = proto::unary_payload(&bytes);
            if let Ok(message) = <agent::AgentServerMessage as prost::Message>::decode(payload) {
                if let Some(agent::agent_server_message::Message::InteractionUpdate(update)) = message.message {
                    if let Some(agent::interaction_update::Message::TextDelta(delta)) = update.message {
                        text.push_str(&delta.text);
                    }
                }
            }
        }
        assert_eq!(text, "Hello world");
        assert_eq!(outcome.input_tokens, Some(5));
        assert_eq!(outcome.output_tokens, Some(2));
        assert_eq!(outcome.cache_read_tokens, Some(1));
        assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
        assert!(outcome.upstream_protocol.is_some());
    }

    #[tokio::test]
    async fn http_error_is_mapped_without_leaking_body_secrets() {
        let base = spawn_mock(429, "application/json", r#"{"error":{"message":"rate limited for sk-secret1234567890abcdef"}}"#).await;
        let messages = vec![ChatMessage::text("user", "hi")];
        let options = ModelOptions::default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (tx, _rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
        let adapter_request = request(Protocol::AnthropicMessages, &base, "k", &messages, &options);
        let error = stream(&http, &adapter_request, &tx).await.unwrap_err();
        assert_eq!(error.kind, "rate_limit");
        assert_eq!(error.status, Some(429));
        assert!(!error.message.contains("sk-secret1234567890abcdef"));
    }

    #[tokio::test]
    async fn dropping_the_consumer_cancels_the_request() {
        // 上游先吐一帧然后一直保持连接；消费端收到第一帧后丢掉接收端 → 适配器应以 cancelled 结束。
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/*path",
            post(|| async {
                let first = futures::stream::once(async {
                    Ok::<Bytes, std::io::Error>(Bytes::from_static(
                        b"data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n",
                    ))
                });
                let body = axum::body::Body::from_stream(first.chain(futures::stream::pending()));
                axum::http::Response::builder()
                    .status(200)
                    .header("content-type", "text/event-stream")
                    .body(body)
                    .unwrap()
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base = format!("http://{addr}");
        let messages = vec![ChatMessage::text("user", "hi")];
        let options = ModelOptions::default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
        let base_url = format!("{base}/v1");
        let adapter_request = request(Protocol::OpenAiChat, &base_url, "k", &messages, &options);
        let adapter = stream(&http, &adapter_request, &tx);
        let consumer = async move {
            let mut rx = rx;
            let _first = rx.recv().await;
            drop(rx);
        };
        let (result, _) = tokio::join!(adapter, consumer);
        assert!(matches!(result, Err(error) if error.kind == "cancelled"));
    }

    #[test]
    fn openai_chat_body_maps_tools_and_tool_results() {
        let tool = ToolDefinition {
            name: "read_file".into(),
            description: "Read a file".into(),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        };
        let call = ToolCall {
            id: "call_1".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"a.txt"}"#.into(),
        };
        let messages = vec![
            ChatMessage::text("user", "看看 a.txt"),
            ChatMessage::assistant_with_tools("", vec![call]),
            ChatMessage::tool_result("call_1", "read_file", "hello", false),
        ];
        let options = ModelOptions::default();
        let mut req = request(Protocol::OpenAiChat, "https://x", "k", &messages, &options);
        req.tools = std::slice::from_ref(&tool);
        let body = build_request_body(&req).unwrap();
        assert_eq!(body["tools"][0]["function"]["name"], json!("read_file"));
        assert_eq!(body["tool_choice"], json!("auto"));
        assert_eq!(body["messages"][1]["tool_calls"][0]["id"], json!("call_1"));
        assert_eq!(body["messages"][1]["tool_calls"][0]["function"]["name"], json!("read_file"));
        assert_eq!(body["messages"][2]["role"], json!("tool"));
        assert_eq!(body["messages"][2]["tool_call_id"], json!("call_1"));
        assert_eq!(body["messages"][2]["content"], json!("hello"));
    }

    #[test]
    fn parsers_collect_streamed_tool_calls() {
        let mut chat = OpenAiChatParser::default();
        chat.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}"#);
        chat.feed(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]},"finish_reason":"tool_calls"}]}"#);
        let calls = chat.take_tool_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_a");
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments, r#"{"path":"a.txt"}"#);

        let mut anthropic = AnthropicMessagesParser::default();
        anthropic.feed(r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"grep","input":{}}}"#);
        anthropic.feed(r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"pattern\":\"foo\"}"}}"#);
        let calls = anthropic.take_tool_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "toolu_1");
        assert_eq!(calls[0].name, "grep");
        assert_eq!(calls[0].arguments, r#"{"pattern":"foo"}"#);

        let mut responses = OpenAiResponsesParser::default();
        responses.feed(r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"fc_1","name":"list_dir","arguments":""}}"#);
        responses.feed(r#"{"type":"response.function_call_arguments.delta","output_index":1,"delta":"{\"path\":\".\"}"}"#);
        let calls = responses.take_tool_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "fc_1");
        assert_eq!(calls[0].name, "list_dir");
        assert_eq!(calls[0].arguments, r#"{"path":"."}"#);
    }

    #[test]
    fn anthropic_body_maps_tools_results_and_images() {
        let tool = ToolDefinition {
            name: "grep".into(),
            description: "Search".into(),
            parameters: json!({"type": "object"}),
        };
        let call = ToolCall {
            id: "toolu_1".into(),
            name: "grep".into(),
            arguments: r#"{"pattern":"foo"}"#.into(),
        };
        let messages = vec![
            ChatMessage::text("system", "rules"),
            ChatMessage::text("user", "find foo"),
            ChatMessage::assistant_with_tools("", vec![call]),
            ChatMessage::tool_result("toolu_1", "grep", "a.rs:1: foo", false),
        ];
        let options = ModelOptions::default();
        let mut req = request(Protocol::AnthropicMessages, "https://x", "k", &messages, &options);
        req.tools = std::slice::from_ref(&tool);
        let body = build_request_body(&req).unwrap();
        assert_eq!(body["tools"][0]["name"], json!("grep"));
        assert_eq!(body["messages"][1]["content"][0]["type"], json!("tool_use"));
        assert_eq!(body["messages"][1]["content"][0]["input"]["pattern"], json!("foo"));
        assert_eq!(body["messages"][2]["role"], json!("user"));
        assert_eq!(body["messages"][2]["content"][0]["type"], json!("tool_result"));
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], json!("toolu_1"));
    }
}