//! Cursor 私有协议里原型阶段用到的最小 protobuf 子集与 Connect 帧编解码。
//!
//! 字段号来自对 Cursor 客户端 wire 流量的逆向（公开整理于 crbyok 的
//! `protocols/cursor/*.proto`），这里只保留「列出模型 → 发起一次文本会话」
//! 主链路真正读写的消息，其余字段由 prost 作为未知字段跳过。

use bytes::{BufMut, Bytes, BytesMut};
use prost::Message;

use crate::error::AppError;

/// Connect 流式帧的结束标志位。
pub const END_STREAM_FLAG: u8 = 0x02;

fn protocol(detail: impl std::fmt::Display) -> AppError {
    AppError::Config(format!("Cursor protocol: {detail}"))
}

pub fn encode_message<M: Message>(message: &M) -> Bytes {
    let mut output = BytesMut::with_capacity(5 + message.encoded_len());
    output.put_u8(0);
    output.put_u32(message.encoded_len() as u32);
    message.encode(&mut output).expect("encode into BytesMut");
    output.freeze()
}

fn encode_end_stream_payload(payload: &[u8]) -> Bytes {
    let mut output = BytesMut::with_capacity(5 + payload.len());
    output.put_u8(END_STREAM_FLAG);
    output.put_u32(payload.len() as u32);
    output.extend_from_slice(payload);
    output.freeze()
}

pub fn encode_end_stream() -> Bytes {
    encode_end_stream_payload(b"{}")
}

pub fn encode_error_end_stream(code: &str, message: &str) -> Bytes {
    let payload = serde_json::json!({ "error": { "code": code, "message": message } });
    encode_end_stream_payload(payload.to_string().as_bytes())
}

/// 解出 Connect unary 响应体里的 protobuf 负载；也接受裸 protobuf。
pub fn unary_payload(body: &[u8]) -> (bool, &[u8]) {
    if body.len() >= 5 {
        let flags = body[0];
        let length = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        if flags == 0 && length == body.len() - 5 {
            return (true, &body[5..]);
        }
    }
    (false, body)
}

/// 兼容带 Connect 帧头的 unary 请求体与裸 protobuf 请求体。
pub fn decode_unary<M: Message + Default>(body: &[u8]) -> Result<M, AppError> {
    let (framed, payload) = unary_payload(body);
    let _ = framed;
    M::decode(payload).map_err(|error| protocol(format!("decode request: {error}")))
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>, AppError> {
    let bytes = text.as_bytes();
    if bytes.len() % 2 != 0 {
        return Err(protocol("BidiAppend hex payload has odd length"));
    }
    (0..bytes.len())
        .step_by(2)
        .map(|index| {
            let pair = std::str::from_utf8(&bytes[index..index + 2])
                .map_err(|_| protocol("BidiAppend hex payload is not UTF-8"))?;
            u8::from_str_radix(pair, 16)
                .map_err(|_| protocol("BidiAppend hex payload is not hexadecimal"))
        })
        .collect()
}

pub mod aiserver {
    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct BidiRequestId {
        #[prost(string, tag = "1")]
        pub request_id: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct BidiAppendRequest {
        #[prost(string, tag = "1")]
        pub data: String,
        #[prost(message, optional, tag = "2")]
        pub request_id: Option<BidiRequestId>,
        #[prost(int64, tag = "3")]
        pub append_seqno: i64,
        #[prost(bytes = "vec", tag = "4")]
        pub data_binary: Vec<u8>,
    }

    #[derive(Clone, Copy, PartialEq, ::prost::Message)]
    pub struct BidiAppendResponse {}

    #[derive(Clone, Copy, PartialEq, ::prost::Message)]
    pub struct IsConnectedResponse {}

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct BootstrapStatsigResponse {
        #[prost(string, tag = "1")]
        pub config: String,
        #[prost(uint64, tag = "2")]
        pub generated_at_ms: u64,
    }

    /// `AiService/GetServerConfig` 与 `ServerConfigService/GetServerConfig` 的响应子集。
    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ServerConfigResponse {
        #[prost(string, tag = "6")]
        pub config_version: String,
        #[prost(int32, tag = "7")]
        pub http2_config: i32,
        #[prost(bool, optional, tag = "28")]
        pub cli_sandbox_default_enabled: Option<bool>,
    }

    /// `AiService/WriteGitCommitMessage` 请求子集：只要 diffs 和最近提交记录，
    /// `explicit_context` / credentials 作为未知字段跳过。
    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct WriteGitCommitMessageRequest {
        #[prost(string, repeated, tag = "1")]
        pub diffs: Vec<String>,
        #[prost(string, repeated, tag = "2")]
        pub previous_commit_messages: Vec<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct WriteGitCommitMessageResponse {
        #[prost(string, tag = "1")]
        pub commit_message: String,
    }
}

pub mod agent {
    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentClientMessage {
        #[prost(oneof = "agent_client_message::Message", tags = "1")]
        pub message: Option<agent_client_message::Message>,
    }

    pub mod agent_client_message {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Message {
            #[prost(message, tag = "1")]
            RunRequest(super::AgentRunRequest),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentRunRequest {
        #[prost(message, optional, tag = "1")]
        pub conversation_state: Option<ConversationStateStructure>,
        #[prost(message, optional, tag = "2")]
        pub action: Option<ConversationAction>,
        #[prost(message, optional, tag = "3")]
        pub model_details: Option<ModelDetails>,
        #[prost(message, optional, tag = "4")]
        pub mcp_tools: Option<McpTools>,
        #[prost(message, optional, tag = "9")]
        pub requested_model: Option<RequestedModel>,
        #[prost(string, optional, tag = "8")]
        pub custom_system_prompt: Option<String>,
        #[prost(string, optional, tag = "5")]
        pub conversation_id: Option<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ConversationStateStructure {
        #[prost(bytes = "vec", repeated, tag = "1")]
        pub root_prompt_messages_json: Vec<Vec<u8>>,
        #[prost(bytes = "vec", repeated, tag = "8")]
        pub turns: Vec<Vec<u8>>,
        #[prost(optional, enumeration = "i32", tag = "10")]
        pub mode: Option<i32>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpTools {
        #[prost(message, repeated, tag = "1")]
        pub mcp_tools: Vec<McpToolDefinition>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpToolDefinition {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(string, tag = "2")]
        pub description: String,
        #[prost(string, tag = "5")]
        pub tool_name: String,
        #[prost(string, optional, tag = "6")]
        pub input_schema_json: Option<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct RequestedModel {
        #[prost(string, tag = "1")]
        pub model_id: String,
        #[prost(bool, tag = "2")]
        pub max_mode: bool,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ModelDetails {
        #[prost(string, tag = "1")]
        pub model_id: String,
        #[prost(message, optional, tag = "2")]
        pub thinking_details: Option<ThinkingDetails>,
        #[prost(string, tag = "3")]
        pub display_model_id: String,
        #[prost(string, tag = "4")]
        pub display_name: String,
        #[prost(string, tag = "5")]
        pub display_name_short: String,
        #[prost(oneof = "model_details::Credentials", tags = "8")]
        pub credentials: Option<model_details::Credentials>,
    }

    pub mod model_details {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Credentials {
            #[prost(message, tag = "8")]
            ApiKeyCredentials(super::ApiKeyCredentials),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ApiKeyCredentials {
        #[prost(string, tag = "1")]
        pub api_key: String,
        #[prost(string, optional, tag = "2")]
        pub base_url: Option<String>,
    }

    #[derive(Clone, Copy, PartialEq, ::prost::Message)]
    pub struct ThinkingDetails {}

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ConversationAction {
        #[prost(oneof = "conversation_action::Action", tags = "1")]
        pub action: Option<conversation_action::Action>,
    }

    pub mod conversation_action {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Action {
            #[prost(message, tag = "1")]
            UserMessageAction(super::UserMessageAction),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct UserMessageAction {
        #[prost(message, optional, tag = "1")]
        pub user_message: Option<UserMessage>,
        #[prost(message, optional, tag = "2")]
        pub request_context: Option<RequestContext>,
        #[prost(message, repeated, tag = "4")]
        pub prepend_user_messages: Vec<UserMessage>,
        #[prost(message, optional, tag = "7")]
        pub conversation_history: Option<ConversationHistory>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct RequestContext {
        #[prost(message, repeated, tag = "2")]
        pub rules: Vec<CursorRule>,
        #[prost(message, optional, tag = "4")]
        pub env: Option<RequestContextEnv>,
        #[prost(map = "string, string", tag = "20")]
        pub file_contents: std::collections::HashMap<String, String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct RequestContextEnv {
        #[prost(string, repeated, tag = "2")]
        pub workspace_paths: Vec<String>,
        #[prost(string, tag = "11")]
        pub project_folder: String,
        #[prost(string, optional, tag = "21")]
        pub process_working_directory: Option<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct CursorRule {
        #[prost(string, tag = "1")]
        pub full_path: String,
        #[prost(string, tag = "2")]
        pub content: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct UserMessage {
        #[prost(string, tag = "1")]
        pub text: String,
        #[prost(string, tag = "2")]
        pub message_id: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ConversationHistory {
        #[prost(message, repeated, tag = "1")]
        pub messages: Vec<ConversationHistoryMessage>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ConversationHistoryMessage {
        #[prost(oneof = "conversation_history_message::Message", tags = "1, 2")]
        pub message: Option<conversation_history_message::Message>,
    }

    pub mod conversation_history_message {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Message {
            #[prost(message, tag = "1")]
            User(super::ConversationHistoryUserMessage),
            #[prost(message, tag = "2")]
            Assistant(super::ConversationHistoryAssistantMessage),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ConversationHistoryUserMessage {
        #[prost(message, repeated, tag = "1")]
        pub content: Vec<ConversationHistoryUserContent>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ConversationHistoryUserContent {
        #[prost(oneof = "conversation_history_user_content::Content", tags = "1, 2")]
        pub content: Option<conversation_history_user_content::Content>,
    }

    pub mod conversation_history_user_content {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Content {
            #[prost(message, tag = "1")]
            Text(super::ConversationHistoryTextContent),
            #[prost(message, tag = "2")]
            Image(super::ConversationHistoryImageContent),
        }
    }

    /// 历史消息里的图片：`data` 是 base64（可能带 data: URL 前缀）。
    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ConversationHistoryImageContent {
        #[prost(string, tag = "1")]
        pub data: String,
        #[prost(string, optional, tag = "2")]
        pub mime_type: Option<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ConversationHistoryAssistantMessage {
        #[prost(message, repeated, tag = "1")]
        pub content: Vec<ConversationHistoryAssistantContent>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ConversationHistoryAssistantContent {
        #[prost(oneof = "conversation_history_assistant_content::Content", tags = "1")]
        pub content: Option<conversation_history_assistant_content::Content>,
    }

    pub mod conversation_history_assistant_content {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Content {
            #[prost(message, tag = "1")]
            Text(super::ConversationHistoryTextContent),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ConversationHistoryTextContent {
        #[prost(string, tag = "1")]
        pub text: String,
    }

    // ---- 服务端下行消息 ----

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentServerMessage {
        #[prost(oneof = "agent_server_message::Message", tags = "1")]
        pub message: Option<agent_server_message::Message>,
    }

    pub mod agent_server_message {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Message {
            #[prost(message, tag = "1")]
            InteractionUpdate(super::InteractionUpdate),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct InteractionUpdate {
        #[prost(oneof = "interaction_update::Message", tags = "1, 4, 5, 13, 14")]
        pub message: Option<interaction_update::Message>,
    }

    pub mod interaction_update {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Message {
            #[prost(message, tag = "1")]
            TextDelta(super::TextDeltaUpdate),
            #[prost(message, tag = "4")]
            ThinkingDelta(super::ThinkingDeltaUpdate),
            #[prost(message, tag = "5")]
            ThinkingCompleted(super::ThinkingCompletedUpdate),
            #[prost(message, tag = "13")]
            Heartbeat(super::HeartbeatUpdate),
            #[prost(message, tag = "14")]
            TurnEnded(super::TurnEndedUpdate),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct TextDeltaUpdate {
        #[prost(string, tag = "1")]
        pub text: String,
        #[prost(bool, tag = "2")]
        pub is_server_notice: bool,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ThinkingDeltaUpdate {
        #[prost(string, tag = "1")]
        pub text: String,
        #[prost(int32, optional, tag = "2")]
        pub thinking_style: Option<i32>,
    }

    #[derive(Clone, Copy, PartialEq, ::prost::Message)]
    pub struct ThinkingCompletedUpdate {
        #[prost(int32, tag = "1")]
        pub thinking_duration_ms: i32,
    }

    #[derive(Clone, Copy, PartialEq, ::prost::Message)]
    pub struct HeartbeatUpdate {}

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct TurnEndedUpdate {
        #[prost(int64, optional, tag = "1")]
        pub input_tokens: Option<i64>,
        #[prost(int64, optional, tag = "2")]
        pub output_tokens: Option<i64>,
        #[prost(int64, optional, tag = "3")]
        pub cache_read_tokens: Option<i64>,
        #[prost(int64, optional, tag = "4")]
        pub cache_write_tokens: Option<i64>,
        #[prost(int64, optional, tag = "5")]
        pub reasoning_tokens: Option<i64>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GetDefaultModelForCliResponse {
        #[prost(message, optional, tag = "1")]
        pub model: Option<ModelDetails>,
    }

    pub fn interaction_message(message: interaction_update::Message) -> AgentServerMessage {
        AgentServerMessage {
            message: Some(agent_server_message::Message::InteractionUpdate(
                InteractionUpdate {
                    message: Some(message),
                },
            )),
        }
    }

    pub fn text_delta(text: impl Into<String>) -> AgentServerMessage {
        interaction_message(interaction_update::Message::TextDelta(TextDeltaUpdate {
            text: text.into(),
            is_server_notice: false,
        }))
    }

    pub fn thinking_delta(text: impl Into<String>) -> AgentServerMessage {
        interaction_message(interaction_update::Message::ThinkingDelta(
            ThinkingDeltaUpdate {
                text: text.into(),
                thinking_style: Some(0),
            },
        ))
    }

    pub fn thinking_completed(elapsed_ms: i32) -> AgentServerMessage {
        interaction_message(interaction_update::Message::ThinkingCompleted(
            ThinkingCompletedUpdate {
                thinking_duration_ms: elapsed_ms.max(1),
            },
        ))
    }

    pub fn heartbeat() -> AgentServerMessage {
        interaction_message(interaction_update::Message::Heartbeat(HeartbeatUpdate {}))
    }

    pub fn turn_ended(outcome: &crate::cursor_gateway::run::UsageOutcome) -> AgentServerMessage {
        interaction_message(interaction_update::Message::TurnEnded(TurnEndedUpdate {
            input_tokens: outcome.input_tokens,
            output_tokens: outcome.output_tokens,
            cache_read_tokens: outcome.cache_read_tokens,
            cache_write_tokens: outcome.cache_creation_tokens,
            reasoning_tokens: outcome.reasoning_tokens,
        }))
    }

    // ---- 模型目录（AvailableModels / GetUsableModels 追加段，与上游响应同字段号可直接拼接） ----

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AvailableModelsAddition {
        #[prost(string, repeated, tag = "1")]
        pub model_names: Vec<String>,
        #[prost(message, repeated, tag = "2")]
        pub models: Vec<AvailableModel>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AvailableModel {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(bool, tag = "2")]
        pub default_on: bool,
        #[prost(bool, optional, tag = "5")]
        pub supports_agent: Option<bool>,
        #[prost(int32, optional, tag = "6")]
        pub degradation_status: Option<i32>,
        #[prost(message, optional, tag = "8")]
        pub tooltip_data: Option<TooltipData>,
        #[prost(bool, optional, tag = "9")]
        pub supports_thinking: Option<bool>,
        #[prost(bool, optional, tag = "10")]
        pub supports_images: Option<bool>,
        #[prost(string, optional, tag = "17")]
        pub client_display_name: Option<String>,
        #[prost(string, optional, tag = "18")]
        pub server_model_name: Option<String>,
        #[prost(bool, optional, tag = "22")]
        pub supports_plan_mode: Option<bool>,
        #[prost(string, optional, tag = "24")]
        pub inputbox_short_model_name: Option<String>,
        #[prost(bool, optional, tag = "26")]
        pub supports_cmd_k: Option<bool>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct TooltipData {
        #[prost(string, optional, tag = "7")]
        pub markdown_content: Option<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct UsableModelsAddition {
        #[prost(message, repeated, tag = "1")]
        pub models: Vec<ModelDetails>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct DefaultModelResponse {
        #[prost(string, tag = "1")]
        pub model: String,
        #[prost(string, tag = "2")]
        pub thinking_model: String,
        #[prost(bool, tag = "3")]
        pub max_mode: bool,
        #[prost(string, tag = "4")]
        pub next_default_set_date: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct DefaultModelNudgeDataResponse {
        #[prost(string, tag = "1")]
        pub nudge_date: String,
        #[prost(bool, tag = "2")]
        pub should_default_switch_on_new_chat: bool,
        #[prost(string, repeated, tag = "3")]
        pub models_with_no_default_switch: Vec<String>,
        #[prost(string, tag = "4")]
        pub conversion_model_override: String,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_frames_round_trip_through_unary_payload() {
        let message = agent::text_delta("hello");
        let frame = encode_message(&message);
        assert_eq!(frame[0], 0);
        let (framed, payload) = unary_payload(&frame);
        assert!(framed);
        assert_eq!(agent::AgentServerMessage::decode(payload).unwrap(), message);
    }

    #[test]
    fn end_stream_frames_carry_flags_and_json() {
        let frame = encode_end_stream();
        assert_eq!(frame[0], END_STREAM_FLAG);
        let length = u32::from_be_bytes([frame[1], frame[2], frame[3], frame[4]]) as usize;
        assert_eq!(length, frame.len() - 5);
        assert_eq!(&frame[5..], b"{}");
    }

    #[test]
    fn hex_payload_decodes_and_rejects_garbage() {
        assert_eq!(hex_decode("0a026869").unwrap(), b"\x0a\x02hi");
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode("zz").is_err());
    }
}
