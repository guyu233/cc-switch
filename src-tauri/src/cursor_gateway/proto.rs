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

/// 直接封装一段已编码 protobuf 负载（用于原样透传保留未知字段的子消息）。
pub fn encode_message_payload(payload: &[u8]) -> Bytes {
    let mut output = BytesMut::with_capacity(5 + payload.len());
    output.put_u8(0);
    output.put_u32(payload.len() as u32);
    output.extend_from_slice(payload);
    output.freeze()
}

fn encode_varint(mut value: u64, output: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        output.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn decode_varint(input: &[u8], cursor: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
    while *cursor < input.len() && shift < 64 {
        let byte = input[*cursor];
        *cursor += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

/// 从 protobuf 负载里提取指定字段的 wire bytes；当前只需要 length-delimited 字段
/// （AgentClientMessage.RunRequest 与 AgentRunRequest.conversation_state 都是嵌套消息）。
pub fn extract_len_field(payload: &[u8], field_number: u32) -> Option<Vec<u8>> {
    let mut cursor = 0usize;
    while cursor < payload.len() {
        let key = decode_varint(payload, &mut cursor)?;
        let field = (key >> 3) as u32;
        let wire = (key & 0x07) as u8;
        match wire {
            0 => {
                decode_varint(payload, &mut cursor)?;
            }
            1 => {
                if cursor + 8 > payload.len() {
                    return None;
                }
                cursor += 8;
            }
            2 => {
                let length = decode_varint(payload, &mut cursor)? as usize;
                if cursor + length > payload.len() {
                    return None;
                }
                let value = payload[cursor..cursor + length].to_vec();
                cursor += length;
                if field == field_number {
                    return Some(value);
                }
            }
            5 => {
                if cursor + 4 > payload.len() {
                    return None;
                }
                cursor += 4;
            }
            _ => return None,
        }
    }
    None
}

/// 构造 `AgentServerMessage { conversation_checkpoint_update: <原始 state bytes> }`
/// 的完整流帧。原始字节保留所有未建模字段，避免缩小版 proto 重编码剥掉客户端状态。
pub fn encode_raw_checkpoint_frame(state_payload: Option<&[u8]>) -> Bytes {
    let state = state_payload.unwrap_or(&[]);
    let mut message = Vec::with_capacity(state.len() + 10);
    // field 3, wire type 2
    encode_varint((3 << 3) | 2, &mut message);
    encode_varint(state.len() as u64, &mut message);
    message.extend_from_slice(state);
    encode_message_payload(&message)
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
        #[prost(oneof = "agent_client_message::Message", tags = "1, 2")]
        pub message: Option<agent_client_message::Message>,
    }

    pub mod agent_client_message {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Message {
            #[prost(message, tag = "1")]
            RunRequest(super::AgentRunRequest),
            #[prost(message, tag = "2")]
            ExecClientMessage(super::ExecClientMessage),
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
        #[prost(bytes = "vec", repeated, tag = "3")]
        pub todos: Vec<Vec<u8>>,
        #[prost(string, repeated, tag = "4")]
        pub pending_tool_calls: Vec<String>,
        #[prost(message, optional, tag = "5")]
        pub token_details: Option<ConversationTokenDetails>,
        #[prost(bytes = "vec", optional, tag = "6")]
        pub summary: Option<Vec<u8>>,
        #[prost(bytes = "vec", repeated, tag = "8")]
        pub turns: Vec<Vec<u8>>,
        #[prost(optional, enumeration = "i32", tag = "10")]
        pub mode: Option<i32>,
        #[prost(bytes = "vec", repeated, tag = "13")]
        pub summary_archives: Vec<Vec<u8>>,
        #[prost(string, repeated, tag = "18")]
        pub read_paths: Vec<String>,
        #[prost(uint32, tag = "17")]
        pub self_summary_count: u32,
    }

    #[derive(Clone, Copy, PartialEq, ::prost::Message)]
    pub struct ConversationTokenDetails {
        #[prost(uint32, tag = "1")]
        pub used_tokens: u32,
        #[prost(uint32, tag = "2")]
        pub max_tokens: u32,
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
        #[prost(string, tag = "4")]
        pub provider_identifier: String,
        #[prost(string, tag = "5")]
        pub tool_name: String,
        #[prost(string, optional, tag = "6")]
        pub input_schema_json: Option<String>,
    }

    /// `google.protobuf.Value` 的最小等价实现（避免为 MCP 参数额外引入依赖）。
    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ProtoValue {
        #[prost(oneof = "proto_value::Kind", tags = "1, 2, 3, 4, 5, 6")]
        pub kind: Option<proto_value::Kind>,
    }

    pub mod proto_value {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Kind {
            #[prost(enumeration = "super::ProtoNullValue", tag = "1")]
            Null(i32),
            #[prost(double, tag = "2")]
            Number(f64),
            #[prost(string, tag = "3")]
            StringValue(String),
            #[prost(bool, tag = "4")]
            BoolValue(bool),
            #[prost(message, tag = "5")]
            StructValue(super::ProtoStruct),
            #[prost(message, tag = "6")]
            ListValue(super::ProtoList),
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
    #[repr(i32)]
    pub enum ProtoNullValue {
        NullValue = 0,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ProtoStruct {
        #[prost(map = "string, message", tag = "1")]
        pub fields: std::collections::HashMap<String, ProtoValue>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ProtoList {
        #[prost(message, repeated, tag = "1")]
        pub values: Vec<ProtoValue>,
    }

    pub fn mcp_args_from_json(value: &serde_json::Value) -> ProtoStruct {
        fn convert(value: &serde_json::Value) -> ProtoValue {
            let kind = match value {
                serde_json::Value::Null => proto_value::Kind::Null(0),
                serde_json::Value::Bool(boolean) => proto_value::Kind::BoolValue(*boolean),
                serde_json::Value::Number(number) => {
                    proto_value::Kind::Number(number.as_f64().unwrap_or_default())
                }
                serde_json::Value::String(text) => proto_value::Kind::StringValue(text.clone()),
                serde_json::Value::Array(items) => proto_value::Kind::ListValue(ProtoList {
                    values: items.iter().map(convert).collect(),
                }),
                serde_json::Value::Object(map) => proto_value::Kind::StructValue(ProtoStruct {
                    fields: map
                        .iter()
                        .map(|(key, value)| (key.clone(), convert(value)))
                        .collect(),
                }),
            };
            ProtoValue { kind: Some(kind) }
        }
        match value.as_object() {
            Some(map) => ProtoStruct {
                fields: map
                    .iter()
                    .map(|(key, value)| (key.clone(), convert(value)))
                    .collect(),
            },
            None => ProtoStruct {
                fields: Default::default(),
            },
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct RequestedModel {
        #[prost(string, tag = "1")]
        pub model_id: String,
        #[prost(bool, tag = "2")]
        pub max_mode: bool,
        #[prost(message, repeated, tag = "3")]
        pub parameters: Vec<ModelParameterValue>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ModelParameterValue {
        #[prost(string, tag = "1")]
        pub id: String,
        #[prost(string, tag = "2")]
        pub value: String,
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
    pub struct ToolCall {
        #[prost(oneof = "tool_call::Tool", tags = "5, 8, 12, 13, 15")]
        pub tool: Option<tool_call::Tool>,
        #[prost(string, optional, tag = "57")]
        pub tool_call_id: Option<String>,
        #[prost(uint64, optional, tag = "59")]
        pub started_at_ms: Option<u64>,
        #[prost(uint64, optional, tag = "60")]
        pub completed_at_ms: Option<u64>,
    }

    pub mod tool_call {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Tool {
            #[prost(message, tag = "5")]
            GrepToolCall(super::GrepToolCall),
            #[prost(message, tag = "8")]
            ReadToolCall(super::ReadToolCall),
            #[prost(message, tag = "12")]
            EditToolCall(super::EditToolCall),
            #[prost(message, tag = "13")]
            LsToolCall(super::LsToolCall),
            #[prost(message, tag = "15")]
            McpToolCall(super::McpToolCall),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpArgs {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(map = "string, message", tag = "2")]
        pub args: std::collections::HashMap<String, ProtoValue>,
        #[prost(string, tag = "3")]
        pub tool_call_id: String,
        #[prost(string, tag = "4")]
        pub provider_identifier: String,
        #[prost(string, tag = "5")]
        pub tool_name: String,
        #[prost(bool, tag = "7")]
        pub smart_mode_approval_only: bool,
        #[prost(bool, tag = "8")]
        pub skip_approval: bool,
        #[prost(string, tag = "9")]
        pub server_identifier: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpToolCall {
        #[prost(message, optional, tag = "1")]
        pub args: Option<McpArgs>,
        #[prost(message, optional, tag = "2")]
        pub result: Option<McpToolResult>,
        #[prost(string, optional, tag = "3")]
        pub description: Option<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpToolResult {
        #[prost(oneof = "mcp_tool_result::Result", tags = "1, 2, 3, 4")]
        pub result: Option<mcp_tool_result::Result>,
    }

    pub mod mcp_tool_result {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Result {
            #[prost(message, tag = "1")]
            Success(super::McpSuccess),
            #[prost(message, tag = "2")]
            Error(super::McpToolError),
            #[prost(message, tag = "3")]
            Rejected(super::McpRejected),
            #[prost(message, tag = "4")]
            PermissionDenied(super::McpPermissionDenied),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpResult {
        #[prost(oneof = "mcp_result::Result", tags = "1, 2, 3, 4, 5, 6, 7")]
        pub result: Option<mcp_result::Result>,
    }

    pub mod mcp_result {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Result {
            #[prost(message, tag = "1")]
            Success(super::McpSuccess),
            #[prost(message, tag = "2")]
            Error(super::McpError),
            #[prost(message, tag = "3")]
            Rejected(super::McpRejected),
            #[prost(message, tag = "4")]
            PermissionDenied(super::McpPermissionDenied),
            #[prost(message, tag = "5")]
            ToolNotFound(super::McpToolNotFound),
            #[prost(message, tag = "6")]
            ServerNotFound(super::McpServerNotFound),
            #[prost(message, tag = "7")]
            Approved(super::McpApproved),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpSuccess {
        #[prost(message, repeated, tag = "1")]
        pub content: Vec<McpToolResultContentItem>,
        #[prost(bool, tag = "2")]
        pub is_error: bool,
        #[prost(message, optional, tag = "3")]
        pub structured_content: Option<ProtoStruct>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpError {
        #[prost(string, tag = "1")]
        pub error: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpToolError {
        #[prost(string, tag = "1")]
        pub error: String,
        #[prost(string, tag = "2")]
        pub read_tool_def_reminder: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpRejected {
        #[prost(string, tag = "1")]
        pub reason: String,
        #[prost(bool, tag = "2")]
        pub is_readonly: bool,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpPermissionDenied {
        #[prost(string, tag = "1")]
        pub error: String,
        #[prost(bool, tag = "2")]
        pub is_readonly: bool,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpToolNotFound {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(string, repeated, tag = "2")]
        pub available_tools: Vec<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpServerNotFound {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(string, repeated, tag = "2")]
        pub available_servers: Vec<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpApproved {}

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpToolResultContentItem {
        #[prost(oneof = "mcp_tool_result_content_item::Content", tags = "1, 2")]
        pub content: Option<mcp_tool_result_content_item::Content>,
    }

    pub mod mcp_tool_result_content_item {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Content {
            #[prost(message, tag = "1")]
            Text(super::McpTextContent),
            #[prost(message, tag = "2")]
            Image(super::McpImageContent),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpTextContent {
        #[prost(string, tag = "1")]
        pub text: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct McpImageContent {
        #[prost(bytes = "vec", tag = "1")]
        pub data: Vec<u8>,
        #[prost(string, tag = "2")]
        pub mime_type: String,
    }

    /// 下行 ExecServerMessage：当前仅用于让 Cursor 客户端执行 MCP 工具。
    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ExecServerMessage {
        #[prost(uint32, tag = "1")]
        pub id: u32,
        #[prost(string, tag = "15")]
        pub exec_id: String,
        #[prost(bool, optional, tag = "55")]
        pub accept_hook_additional_contexts: Option<bool>,
        #[prost(oneof = "exec_server_message::Message", tags = "11")]
        pub message: Option<exec_server_message::Message>,
    }

    pub mod exec_server_message {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Message {
            #[prost(message, tag = "11")]
            McpArgs(super::McpArgs),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ExecServerControlMessage {
        #[prost(oneof = "exec_server_control_message::Message", tags = "1")]
        pub message: Option<exec_server_control_message::Message>,
    }

    pub mod exec_server_control_message {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Message {
            #[prost(message, tag = "1")]
            Abort(super::ExecServerAbort),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ExecServerAbort {
        #[prost(uint32, tag = "1")]
        pub id: u32,
    }

    /// 上行 ExecClientMessage：解析 Cursor 客户端返回的 MCP 结果。
    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ExecClientMessage {
        #[prost(uint32, tag = "1")]
        pub id: u32,
        #[prost(string, tag = "15")]
        pub exec_id: String,
        #[prost(oneof = "exec_client_message::Message", tags = "11")]
        pub message: Option<exec_client_message::Message>,
    }

    pub mod exec_client_message {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Message {
            #[prost(message, tag = "11")]
            McpResult(super::McpResult),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ReadToolArgs {
        #[prost(string, tag = "1")]
        pub path: String,
        #[prost(int32, optional, tag = "2")]
        pub offset: Option<i32>,
        #[prost(int32, optional, tag = "3")]
        pub limit: Option<i32>,
        #[prost(bool, optional, tag = "5")]
        pub include_line_numbers: Option<bool>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ReadToolCall {
        #[prost(message, optional, tag = "1")]
        pub args: Option<ReadToolArgs>,
        #[prost(message, optional, tag = "2")]
        pub result: Option<ReadToolResult>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ReadToolResult {
        #[prost(oneof = "read_tool_result::Result", tags = "1, 2")]
        pub result: Option<read_tool_result::Result>,
    }

    pub mod read_tool_result {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Result {
            #[prost(message, tag = "1")]
            Success(super::ReadToolSuccess),
            #[prost(message, tag = "2")]
            Error(super::ReadToolError),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ReadToolSuccess {
        #[prost(string, tag = "1")]
        pub path: String,
        #[prost(string, tag = "2")]
        pub content: String,
        #[prost(int32, tag = "3")]
        pub total_lines: i32,
        #[prost(int64, tag = "4")]
        pub file_size: i64,
        #[prost(bool, tag = "6")]
        pub truncated: bool,
        #[prost(bool, tag = "8")]
        pub range_applied: bool,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ReadToolError {
        #[prost(string, tag = "1")]
        pub error_message: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EditArgs {
        #[prost(string, tag = "1")]
        pub path: String,
        #[prost(string, optional, tag = "6")]
        pub stream_content: Option<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EditToolCall {
        #[prost(message, optional, tag = "1")]
        pub args: Option<EditArgs>,
        #[prost(message, optional, tag = "2")]
        pub result: Option<EditResult>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EditResult {
        #[prost(oneof = "edit_result::Result", tags = "1, 2, 3, 4, 6, 7")]
        pub result: Option<edit_result::Result>,
    }

    pub mod edit_result {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Result {
            #[prost(message, tag = "1")]
            Success(super::EditSuccess),
            #[prost(message, tag = "2")]
            FileNotFound(super::EditFileNotFound),
            #[prost(message, tag = "3")]
            ReadPermissionDenied(super::EditReadPermissionDenied),
            #[prost(message, tag = "4")]
            WritePermissionDenied(super::EditWritePermissionDenied),
            #[prost(message, tag = "6")]
            Rejected(super::EditRejected),
            #[prost(message, tag = "7")]
            Error(super::EditError),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EditSuccess {
        #[prost(string, tag = "1")]
        pub path: String,
        #[prost(int32, optional, tag = "3")]
        pub lines_added: Option<i32>,
        #[prost(int32, optional, tag = "4")]
        pub lines_removed: Option<i32>,
        #[prost(string, optional, tag = "5")]
        pub diff_string: Option<String>,
        #[prost(string, optional, tag = "6")]
        pub before_full_file_content: Option<String>,
        #[prost(string, tag = "7")]
        pub after_full_file_content: String,
        #[prost(string, optional, tag = "8")]
        pub message: Option<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EditFileNotFound {
        #[prost(string, tag = "1")]
        pub path: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EditReadPermissionDenied {
        #[prost(string, tag = "1")]
        pub path: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EditWritePermissionDenied {
        #[prost(string, tag = "1")]
        pub path: String,
        #[prost(string, tag = "2")]
        pub error: String,
        #[prost(bool, tag = "3")]
        pub is_readonly: bool,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EditRejected {
        #[prost(string, tag = "1")]
        pub path: String,
        #[prost(string, tag = "2")]
        pub reason: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EditError {
        #[prost(string, tag = "1")]
        pub path: String,
        #[prost(string, tag = "2")]
        pub error: String,
        #[prost(string, optional, tag = "5")]
        pub model_visible_error: Option<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct LsArgs {
        #[prost(string, tag = "1")]
        pub path: String,
        #[prost(string, repeated, tag = "2")]
        pub ignore: Vec<String>,
        #[prost(string, tag = "3")]
        pub tool_call_id: String,
        #[prost(uint32, optional, tag = "5")]
        pub timeout_ms: Option<u32>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct LsToolCall {
        #[prost(message, optional, tag = "1")]
        pub args: Option<LsArgs>,
        #[prost(message, optional, tag = "2")]
        pub result: Option<LsResult>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct LsResult {
        #[prost(oneof = "ls_result::Result", tags = "1, 2, 3, 4")]
        pub result: Option<ls_result::Result>,
    }

    pub mod ls_result {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Result {
            #[prost(message, tag = "1")]
            Success(super::LsSuccess),
            #[prost(message, tag = "2")]
            Error(super::LsError),
            #[prost(message, tag = "3")]
            Rejected(super::LsRejected),
            #[prost(message, tag = "4")]
            Timeout(super::LsTimeout),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct LsSuccess {
        #[prost(message, optional, tag = "1")]
        pub directory_tree_root: Option<LsDirectoryTreeNode>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct LsDirectoryTreeNode {
        #[prost(string, tag = "1")]
        pub abs_path: String,
        #[prost(message, repeated, tag = "2")]
        pub children_dirs: Vec<LsDirectoryTreeNode>,
        #[prost(message, repeated, tag = "3")]
        pub children_files: Vec<ls_directory_tree_node::File>,
        #[prost(bool, tag = "4")]
        pub children_were_processed: bool,
        #[prost(map = "string, int32", tag = "5")]
        pub full_subtree_extension_counts: std::collections::HashMap<String, i32>,
        #[prost(int32, tag = "6")]
        pub num_files: i32,
    }

    pub mod ls_directory_tree_node {
        #[derive(Clone, PartialEq, ::prost::Message)]
        pub struct File {
            #[prost(string, tag = "1")]
            pub name: String,
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct LsError {
        #[prost(string, tag = "1")]
        pub path: String,
        #[prost(string, tag = "2")]
        pub error: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct LsRejected {
        #[prost(string, tag = "1")]
        pub path: String,
        #[prost(string, tag = "2")]
        pub reason: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct LsTimeout {
        #[prost(message, optional, tag = "1")]
        pub directory_tree_root: Option<LsDirectoryTreeNode>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepArgs {
        #[prost(string, tag = "1")]
        pub pattern: String,
        #[prost(string, optional, tag = "2")]
        pub path: Option<String>,
        #[prost(string, optional, tag = "3")]
        pub glob: Option<String>,
        #[prost(string, optional, tag = "4")]
        pub output_mode: Option<String>,
        #[prost(int32, optional, tag = "5")]
        pub context_before: Option<i32>,
        #[prost(int32, optional, tag = "6")]
        pub context_after: Option<i32>,
        #[prost(int32, optional, tag = "7")]
        pub context: Option<i32>,
        #[prost(bool, optional, tag = "8")]
        pub case_insensitive: Option<bool>,
        #[prost(string, optional, tag = "9")]
        pub r#type: Option<String>,
        #[prost(int32, optional, tag = "10")]
        pub head_limit: Option<i32>,
        #[prost(bool, optional, tag = "11")]
        pub multiline: Option<bool>,
        #[prost(string, optional, tag = "12")]
        pub sort: Option<String>,
        #[prost(bool, optional, tag = "13")]
        pub sort_ascending: Option<bool>,
        #[prost(string, tag = "14")]
        pub tool_call_id: String,
        #[prost(int32, optional, tag = "16")]
        pub offset: Option<i32>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepToolCall {
        #[prost(message, optional, tag = "1")]
        pub args: Option<GrepArgs>,
        #[prost(message, optional, tag = "2")]
        pub result: Option<GrepResult>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepResult {
        #[prost(oneof = "grep_result::Result", tags = "1, 2")]
        pub result: Option<grep_result::Result>,
    }

    pub mod grep_result {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Result {
            #[prost(message, tag = "1")]
            Success(super::GrepSuccess),
            #[prost(message, tag = "2")]
            Error(super::GrepError),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepSuccess {
        #[prost(string, tag = "1")]
        pub pattern: String,
        #[prost(string, tag = "2")]
        pub path: String,
        #[prost(string, tag = "3")]
        pub output_mode: String,
        #[prost(map = "string, message", tag = "4")]
        pub workspace_results: std::collections::HashMap<String, GrepUnionResult>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepUnionResult {
        #[prost(oneof = "grep_union_result::Result", tags = "1, 2, 3")]
        pub result: Option<grep_union_result::Result>,
    }

    pub mod grep_union_result {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Result {
            #[prost(message, tag = "1")]
            Count(super::GrepCountResult),
            #[prost(message, tag = "2")]
            Files(super::GrepFilesResult),
            #[prost(message, tag = "3")]
            Content(super::GrepContentResult),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepCountResult {
        #[prost(int32, tag = "2")]
        pub total_files: i32,
        #[prost(int32, tag = "3")]
        pub total_matches: i32,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepFilesResult {
        #[prost(string, repeated, tag = "1")]
        pub files: Vec<String>,
        #[prost(int32, tag = "2")]
        pub total_files: i32,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepContentResult {
        #[prost(message, repeated, tag = "1")]
        pub matches: Vec<GrepFileMatch>,
        #[prost(int32, tag = "2")]
        pub total_lines: i32,
        #[prost(int32, tag = "3")]
        pub total_matched_lines: i32,
        #[prost(bool, tag = "4")]
        pub client_truncated: bool,
        #[prost(bool, tag = "5")]
        pub ripgrep_truncated: bool,
        #[prost(int32, optional, tag = "6")]
        pub head_limit_applied: Option<i32>,
        #[prost(int32, optional, tag = "7")]
        pub offset_applied: Option<i32>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepFileMatch {
        #[prost(string, tag = "1")]
        pub file: String,
        #[prost(message, repeated, tag = "2")]
        pub matches: Vec<GrepContentMatch>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepContentMatch {
        #[prost(int32, tag = "1")]
        pub line_number: i32,
        #[prost(string, tag = "2")]
        pub content: String,
        #[prost(bool, tag = "3")]
        pub content_truncated: bool,
        #[prost(bool, tag = "4")]
        pub is_context_line: bool,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct GrepError {
        #[prost(string, tag = "1")]
        pub error: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ToolCallStartedUpdate {
        #[prost(string, tag = "1")]
        pub call_id: String,
        #[prost(message, optional, tag = "2")]
        pub tool_call: Option<ToolCall>,
        #[prost(string, tag = "3")]
        pub model_call_id: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ToolCallCompletedUpdate {
        #[prost(string, tag = "1")]
        pub call_id: String,
        #[prost(message, optional, tag = "2")]
        pub tool_call: Option<ToolCall>,
        #[prost(string, tag = "3")]
        pub model_call_id: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentServerMessage {
        #[prost(oneof = "agent_server_message::Message", tags = "1, 2, 3, 5")]
        pub message: Option<agent_server_message::Message>,
    }

    pub mod agent_server_message {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Message {
            #[prost(message, tag = "1")]
            InteractionUpdate(super::InteractionUpdate),
            #[prost(message, tag = "2")]
            ExecServerMessage(super::ExecServerMessage),
            #[prost(message, tag = "3")]
            ConversationCheckpointUpdate(super::ConversationStateStructure),
            #[prost(message, tag = "5")]
            ExecServerControlMessage(super::ExecServerControlMessage),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct InteractionUpdate {
        #[prost(
            oneof = "interaction_update::Message",
            tags = "1, 2, 3, 4, 5, 13, 14"
        )]
        pub message: Option<interaction_update::Message>,
    }

    pub mod interaction_update {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Message {
            #[prost(message, tag = "1")]
            TextDelta(super::TextDeltaUpdate),
            #[prost(message, tag = "2")]
            ToolCallStarted(super::ToolCallStartedUpdate),
            #[prost(message, tag = "3")]
            ToolCallCompleted(super::ToolCallCompletedUpdate),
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
        #[prost(bool, optional, tag = "14")]
        pub supports_max_mode: Option<bool>,
        #[prost(int32, optional, tag = "15")]
        pub context_token_limit: Option<i32>,
        #[prost(string, optional, tag = "17")]
        pub client_display_name: Option<String>,
        #[prost(string, optional, tag = "18")]
        pub server_model_name: Option<String>,
        #[prost(bool, optional, tag = "19")]
        pub supports_non_max_mode: Option<bool>,
        #[prost(message, optional, tag = "20")]
        pub tooltip_data_for_max_mode: Option<TooltipData>,
        #[prost(bool, optional, tag = "21")]
        pub is_recommended_for_background_composer: Option<bool>,
        #[prost(bool, optional, tag = "22")]
        pub supports_plan_mode: Option<bool>,
        #[prost(bool, optional, tag = "23")]
        pub is_user_added: Option<bool>,
        #[prost(string, optional, tag = "24")]
        pub inputbox_short_model_name: Option<String>,
        #[prost(bool, optional, tag = "25")]
        pub supports_sandboxing: Option<bool>,
        #[prost(bool, optional, tag = "26")]
        pub supports_cmd_k: Option<bool>,
        #[prost(message, repeated, tag = "29")]
        pub parameter_definitions: Vec<ModelParameterDefinition>,
        #[prost(message, repeated, tag = "30")]
        pub variants: Vec<ModelVariantConfig>,
        #[prost(bool, optional, tag = "35")]
        pub is_hidden: Option<bool>,
        #[prost(string, repeated, tag = "36")]
        pub legacy_slugs: Vec<String>,
        #[prost(int32, optional, tag = "38")]
        pub named_model_section_index: Option<i32>,
        #[prost(bool, optional, tag = "40")]
        pub visible_in_routed_model_view: Option<bool>,
        #[prost(string, optional, tag = "41")]
        pub vendor_name: Option<String>,
        #[prost(message, repeated, tag = "48")]
        pub model_picker_badges: Vec<ModelPickerBadge>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ModelParameterDefinition {
        #[prost(string, tag = "1")]
        pub id: String,
        #[prost(string, tag = "2")]
        pub name: String,
        #[prost(string, optional, tag = "3")]
        pub markdown_tooltip: Option<String>,
        #[prost(message, optional, tag = "4")]
        pub parameter_type: Option<ModelParameterType>,
        #[prost(bool, optional, tag = "5")]
        pub is_cycleable_by_hotkey: Option<bool>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ModelParameterType {
        #[prost(message, optional, tag = "1")]
        pub boolean_parameter: Option<BooleanParameterDefinition>,
        #[prost(message, optional, tag = "2")]
        pub enum_parameter: Option<EnumParameterDefinition>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct BooleanParameterDefinition {
        #[prost(message, repeated, tag = "1")]
        pub values: Vec<BooleanParameterValue>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct BooleanParameterValue {
        #[prost(string, tag = "1")]
        pub value: String,
        #[prost(string, optional, tag = "2")]
        pub display_name: Option<String>,
        #[prost(bool, optional, tag = "3")]
        pub increases_model_cost: Option<bool>,
        #[prost(bool, optional, tag = "4")]
        pub default_blocked_in_admin_allowlist: Option<bool>,
        #[prost(bool, optional, tag = "5")]
        pub hide_from_user_picker_when_admin_blocked: Option<bool>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EnumParameterDefinition {
        #[prost(message, repeated, tag = "1")]
        pub values: Vec<EnumParameterValue>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct EnumParameterValue {
        #[prost(string, tag = "1")]
        pub value: String,
        #[prost(string, optional, tag = "2")]
        pub display_name: Option<String>,
        #[prost(bool, optional, tag = "3")]
        pub increases_model_cost: Option<bool>,
        #[prost(bool, optional, tag = "4")]
        pub blocked_by_admin_allowlist: Option<bool>,
        #[prost(string, optional, tag = "5")]
        pub markdown_tooltip: Option<String>,
        #[prost(message, repeated, tag = "6")]
        pub model_picker_badges: Vec<ModelPickerBadge>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ModelVariantConfig {
        #[prost(message, repeated, tag = "1")]
        pub parameter_values: Vec<ModelParameterValue>,
        #[prost(string, tag = "2")]
        pub display_name: String,
        #[prost(bool, tag = "3")]
        pub is_max_mode: bool,
        #[prost(bool, optional, tag = "4")]
        pub is_default_max_config: Option<bool>,
        #[prost(bool, optional, tag = "5")]
        pub is_default_non_max_config: Option<bool>,
        #[prost(message, optional, tag = "6")]
        pub tooltip_data: Option<TooltipData>,
        #[prost(string, optional, tag = "7")]
        pub tagline: Option<String>,
        #[prost(string, optional, tag = "8")]
        pub display_name_outside_picker: Option<String>,
        #[prost(string, optional, tag = "9")]
        pub variant_string_representation: Option<String>,
        #[prost(string, optional, tag = "11")]
        pub legacy_slug: Option<String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct ModelPickerBadge {
        #[prost(string, tag = "1")]
        pub label: String,
        #[prost(int32, tag = "2")]
        pub variant: i32,
        #[prost(bool, tag = "3")]
        pub dismiss_on_selection: bool,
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

/// `/agent/v1/run` WebSocket 传输帧（Cursor 3.36.4 `agent.v1.AgentWebSocket*`）。
/// 字段号对齐客户端 `cursor-agent-host/dist/254.js` 中的 `$()` 定义。
pub mod agent_ws {
    use super::agent;

    pub const PROTOCOL_V1: i32 = 1;
    pub const CODE_CANCELED: i32 = 1;
    pub const CODE_UNKNOWN: i32 = 2;
    pub const CODE_INVALID_ARGUMENT: i32 = 3;
    pub const CODE_DEADLINE_EXCEEDED: i32 = 4;
    pub const CODE_NOT_FOUND: i32 = 5;
    pub const CODE_ALREADY_EXISTS: i32 = 6;
    pub const CODE_PERMISSION_DENIED: i32 = 7;
    pub const CODE_RESOURCE_EXHAUSTED: i32 = 8;
    pub const CODE_FAILED_PRECONDITION: i32 = 9;
    pub const CODE_ABORTED: i32 = 10;
    pub const CODE_OUT_OF_RANGE: i32 = 11;
    pub const CODE_UNIMPLEMENTED: i32 = 12;
    pub const CODE_INTERNAL: i32 = 13;
    pub const CODE_UNAVAILABLE: i32 = 14;
    pub const CODE_DATA_LOSS: i32 = 15;
    pub const CODE_UNAUTHENTICATED: i32 = 16;

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketHello {
        #[prost(int32, tag = "1")]
        pub protocol_version: i32,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketRunIdentity {
        #[prost(string, tag = "1")]
        pub run_id: String,
        #[prost(string, tag = "2")]
        pub request_id: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketHeader {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(string, tag = "2")]
        pub value: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketRunStart {
        #[prost(message, optional, tag = "1")]
        pub identity: Option<AgentWebSocketRunIdentity>,
        #[prost(message, repeated, tag = "2")]
        pub headers: Vec<AgentWebSocketHeader>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketClientMessage {
        #[prost(string, tag = "1")]
        pub run_id: String,
        #[prost(int64, tag = "2")]
        pub sequence: i64,
        #[prost(bytes = "vec", tag = "3")]
        pub message: Vec<u8>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketClientHalfClose {
        #[prost(string, tag = "1")]
        pub run_id: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketCancelRun {
        #[prost(string, tag = "1")]
        pub run_id: String,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketRunAccepted {
        #[prost(message, optional, tag = "1")]
        pub identity: Option<AgentWebSocketRunIdentity>,
        #[prost(message, repeated, tag = "2")]
        pub headers: Vec<AgentWebSocketHeader>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketServerMessage {
        #[prost(string, tag = "1")]
        pub run_id: String,
        #[prost(int64, tag = "2")]
        pub sequence: i64,
        #[prost(bytes = "vec", tag = "3")]
        pub message: Vec<u8>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketConnectErrorDetail {
        #[prost(string, tag = "1")]
        pub type_name: String,
        #[prost(bytes = "vec", tag = "2")]
        pub binary_value: Vec<u8>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketConnectError {
        #[prost(int32, tag = "1")]
        pub code: i32,
        #[prost(string, tag = "2")]
        pub raw_message: String,
        #[prost(message, repeated, tag = "3")]
        pub metadata: Vec<AgentWebSocketHeader>,
        #[prost(message, repeated, tag = "4")]
        pub details: Vec<AgentWebSocketConnectErrorDetail>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketRunEnd {
        #[prost(message, optional, tag = "1")]
        pub identity: Option<AgentWebSocketRunIdentity>,
        #[prost(message, repeated, tag = "2")]
        pub trailers: Vec<AgentWebSocketHeader>,
        #[prost(message, optional, tag = "3")]
        pub error: Option<AgentWebSocketConnectError>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketRunRejected {
        #[prost(message, optional, tag = "1")]
        pub identity: Option<AgentWebSocketRunIdentity>,
        #[prost(message, optional, tag = "2")]
        pub error: Option<AgentWebSocketConnectError>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketClientFrame {
        #[prost(oneof = "agent_web_socket_client_frame::Frame", tags = "1, 2, 3, 4, 5")]
        pub frame: Option<agent_web_socket_client_frame::Frame>,
    }

    pub mod agent_web_socket_client_frame {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Frame {
            #[prost(message, tag = "1")]
            Hello(super::AgentWebSocketHello),
            #[prost(message, tag = "2")]
            RunStart(super::AgentWebSocketRunStart),
            #[prost(message, tag = "3")]
            ClientMessage(super::AgentWebSocketClientMessage),
            #[prost(message, tag = "4")]
            HalfClose(super::AgentWebSocketClientHalfClose),
            #[prost(message, tag = "5")]
            CancelRun(super::AgentWebSocketCancelRun),
        }
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct AgentWebSocketServerFrame {
        #[prost(oneof = "agent_web_socket_server_frame::Frame", tags = "1, 2, 3, 4, 5")]
        pub frame: Option<agent_web_socket_server_frame::Frame>,
    }

    pub mod agent_web_socket_server_frame {
        #[derive(Clone, PartialEq, ::prost::Oneof)]
        pub enum Frame {
            #[prost(message, tag = "1")]
            Hello(super::AgentWebSocketHello),
            #[prost(message, tag = "2")]
            RunAccepted(super::AgentWebSocketRunAccepted),
            #[prost(message, tag = "3")]
            ServerMessage(super::AgentWebSocketServerMessage),
            #[prost(message, tag = "4")]
            RunEnd(super::AgentWebSocketRunEnd),
            #[prost(message, tag = "5")]
            RunRejected(super::AgentWebSocketRunRejected),
        }
    }

    // 保留到 `agent` 的引用，避免未来拆分模块时忘掉两边共享的请求类型。
    #[allow(dead_code)]
    pub type RunRequest = agent::AgentRunRequest;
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
