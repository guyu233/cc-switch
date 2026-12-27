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

use std::pin::Pin;

use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::config::{ModelCapabilities, ModelConfig, Protocol};
use super::diagnostics::redact_detail;
use super::proto::{self, agent};
use crate::error::AppError;

pub type FrameSender = mpsc::Sender<Result<Bytes, std::io::Error>>;

#[derive(Debug, Clone, PartialEq)]
pub enum MessagePart {
    Text(String),
    Image { media_type: String, data: String },
}

/// 规范化聊天消息：文本 + 可选图片（base64）。
#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    pub role: &'static str,
    pub parts: Vec<MessagePart>,
}

impl ChatMessage {
    pub fn text(role: &'static str, content: impl Into<String>) -> Self {
        Self {
            role,
            parts: vec![MessagePart::Text(content.into())],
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

fn openai_chat_body(request: &AdapterRequest<'_>) -> Value {
    let mut body = json!({
        "model": request.upstream_model,
        "messages": request
            .messages
            .iter()
            .map(|message| json!({ "role": message.role, "content": openai_content(message) }))
            .collect::<Vec<_>>(),
        "stream": true,
        "stream_options": { "include_usage": true },
    });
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

fn openai_responses_body(request: &AdapterRequest<'_>) -> Value {
    let mut body = json!({
        "model": request.upstream_model,
        "input": request
            .messages
            .iter()
            .map(|message| json!({
                "role": message.role,
                "content": openai_responses_content(message),
            }))
            .collect::<Vec<_>>(),
        "stream": true,
    });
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
    let messages: Vec<Value> = request
        .messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|message| {
            let role = if message.role == "assistant" {
                "assistant"
            } else {
                "user"
            };
            json!({
                "role": role,
                "content": message.parts.iter().map(anthropic_block).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut max_tokens = request.options.max_output_tokens.unwrap_or(8192);
    let mut body = json!({
        "model": request.upstream_model,
        "max_tokens": max_tokens,
        "messages": messages,
        "stream": true,
    });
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
    let contents: Vec<Value> = request
        .messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|message| {
            let role = if message.role == "assistant" { "model" } else { "user" };
            let parts: Vec<Value> = message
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
            json!({ "role": role, "parts": parts })
        })
        .collect();
    let mut body = json!({ "contents": contents });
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
        out
    }

    fn outcome(&self) -> UsageOutcome {
        self.usage.clone()
    }

    fn is_done(&self) -> bool {
        self.done || self.saw_usage_only_chunk
    }
}

#[derive(Default)]
pub struct OpenAiResponsesParser {
    pub usage: UsageOutcome,
    done: bool,
}

impl OpenAiResponsesParser {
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
            "content_block_delta" => {
                let delta = value.get("delta");
                let delta_type = delta
                    .and_then(|delta| delta.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match delta_type {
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

    fn is_done(&self) -> bool {
        self.done
    }
}

#[derive(Default)]
pub struct GeminiParser {
    pub usage: UsageOutcome,
    done: bool,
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
async fn pump_response(
    response: reqwest::Response,
    tx: &FrameSender,
    mut parser: Box<dyn SseFeed + Send>,
) -> Result<UsageOutcome, AdapterError> {
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !content_type.contains("text/event-stream") {
        // 非流式响应（有些兼容网关会整包返回 JSON）：读完整体交给同一个解析器。
        let text = tokio::select! {
            _ = tx.closed() => return Err(AdapterError::cancelled()),
            body = response.text() => body.map_err(|error| AdapterError::network(error.to_string()))?,
        };
        let feed = parser.feed(text.trim());
        for frame in feed.frames {
            send_frame(tx, &frame).await?;
        }
        if let Some(error) = feed.error {
            return Err(error);
        }
        return Ok(parser.outcome());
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
                send_frame(tx, &frame).await?;
            }
            if let Some(error) = feed.error {
                return Err(error);
            }
            if parser.is_done() {
                return Ok(parser.outcome());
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
                send_frame(tx, &frame).await?;
            }
            if let Some(error) = feed.error {
                return Err(error);
            }
        }
    }
    Ok(parser.outcome())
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
    let parser: Box<dyn SseFeed + Send> = match request.protocol {
        Protocol::OpenAiChat => Box::new(OpenAiChatParser::default()),
        Protocol::OpenAiResponses => Box::new(OpenAiResponsesParser::default()),
        Protocol::AnthropicMessages => Box::new(AnthropicMessagesParser::default()),
        Protocol::GeminiNative => Box::new(GeminiParser::default()),
    };
    let mut outcome = pump_response(response, tx, parser).await?;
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
            ChatMessage {
                role: "user",
                parts: vec![
                    MessagePart::Text("what is in this image?".into()),
                    MessagePart::Image {
                        media_type: "image/png".into(),
                        data: "QUJD".into(),
                    },
                ],
            },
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
}