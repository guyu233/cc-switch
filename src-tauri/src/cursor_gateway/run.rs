//! Run 引擎：把 Cursor 的 AgentRunRequest 变成一次上游流式调用，并把规范化增量
//! 翻译回 Cursor 的 AgentServerMessage 帧。
//!
//! 协议细节（OpenAI Chat / OpenAI Responses / Anthropic Messages / Gemini 原生）都在
//! `adapters` 里；这里负责消息构造、取消传播、结束帧与用量/错误收尾。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use prost::Message as _;
use tokio::sync::mpsc;

pub use super::adapters::{
    AdapterError, AdapterRequest, ChatMessage, FrameSender, MessagePart, ModelOptions, ToolCall,
    ToolDefinition, UsageOutcome,
};
use super::adapters::{self};
use super::config::{ModelConfig, ProviderConfig};
use super::proto::{self, agent};
use super::tool_frames;
use super::tools;

pub const SYSTEM_PROMPT: &str = "You are Cursor's AI coding agent, running inside the user's IDE workspace. \
You can inspect and modify files in the workspace through the provided tools (read_file, write_file, \
edit_file, list_dir, grep). Use tools whenever the answer depends on the actual contents of the workspace; \
prefer relative paths inside the workspace. After the tools finish, answer the user concisely in Markdown. \
Never invent file contents you have not read.";

/// 单个任务里最多允许的工具回合数，避免模型死循环消耗额度。
pub const MAX_TOOL_ROUNDS: usize = 8;
const MAX_RULE_CHARS: usize = 24_000;

fn image_part(image: &agent::ConversationHistoryImageContent) -> MessagePart {
    let fallback = image.mime_type.as_deref().unwrap_or("image/png");
    let (media_type, data) = adapters::split_data_url(&image.data, fallback);
    MessagePart::Image { media_type, data }
}

fn user_action_of(request: &agent::AgentRunRequest) -> Option<&agent::UserMessageAction> {
    request
        .action
        .as_ref()
        .and_then(|action| action.action.as_ref())
        .map(|action| match action {
            agent::conversation_action::Action::UserMessageAction(action) => action,
        })
}

/// 从 Cursor 请求的 `request_context.env` 解析工作区根目录（供本地工具限定范围）。
pub fn workspace_root_for(request: &agent::AgentRunRequest) -> Option<PathBuf> {
    let env = user_action_of(request)?.request_context.as_ref()?.env.as_ref()?;
    let project_folder = env.project_folder.trim();
    let cwd = env
        .process_working_directory
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let has_workspace = env.workspace_paths.iter().any(|path| !path.trim().is_empty())
        || !project_folder.is_empty()
        || cwd.is_some();
    if !has_workspace {
        return None;
    }
    let root = tools::workspace_root(
        &env.workspace_paths,
        (!project_folder.is_empty()).then_some(project_folder),
        cwd,
    );
    root.is_dir().then_some(root)
}

/// 本地工具定义 + Cursor 下发的 MCP 工具定义。
/// 工作区工具只在 Cursor 提供了有效工作区路径时暴露；MCP 工具由 Cursor 客户端执行。
pub fn tool_definitions_for(request: &agent::AgentRunRequest) -> Vec<ToolDefinition> {
    let mut definitions = if workspace_root_for(request).is_some() {
        tools::definitions()
    } else {
        Vec::new()
    };
    if let Some(mcp) = &request.mcp_tools {
        for definition in &mcp.mcp_tools {
            let name = definition.name.trim();
            if name.is_empty() {
                continue;
            }
            let parameters = definition
                .input_schema_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
                .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));
            let description = if definition.description.trim().is_empty() {
                format!("MCP tool {}", definition.tool_name)
            } else {
                definition.description.clone()
            };
            definitions.push(ToolDefinition {
                name: name.to_string(),
                description,
                parameters,
            });
        }
    }
    definitions
}

/// 组装 system 提示词：CCS 基线 + Cursor 下发的自定义提示词 + 项目规则 + 工作区路径。
fn system_prompt_for(request: &agent::AgentRunRequest, action: &agent::UserMessageAction) -> String {
    let mut prompt = String::from(SYSTEM_PROMPT);
    if let Some(custom) = request
        .custom_system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        prompt.push_str("\n\n## Cursor 提供的附加指令\n");
        prompt.push_str(&custom.chars().take(MAX_RULE_CHARS).collect::<String>());
    }
    if let Some(context) = &action.request_context {
        let mut rule_budget = MAX_RULE_CHARS;
        let mut rules = String::new();
        for rule in &context.rules {
            if rule_budget == 0 {
                break;
            }
            let content = rule.content.trim();
            if content.is_empty() {
                continue;
            }
            let clipped: String = content.chars().take(rule_budget).collect();
            rule_budget = rule_budget.saturating_sub(clipped.chars().count());
            rules.push_str(&format!("\n### {}\n{}\n", rule.full_path, clipped));
        }
        if !rules.is_empty() {
            prompt.push_str("\n\n## 项目规则（来自工作区）\n");
            prompt.push_str(rules.trim());
        }
        if let Some(env) = &context.env {
            if let Some(root) = env
                .workspace_paths
                .iter()
                .find(|path| !path.trim().is_empty())
                .map(String::as_str)
                .or_else(|| (!env.project_folder.trim().is_empty()).then_some(env.project_folder.as_str()))
            {
                prompt.push_str("\n\n## 工作区\n工作区根目录：`");
                prompt.push_str(root.trim());
                prompt.push_str("`。工具路径均相对于该目录。");
            }
        }
    }
    prompt
}

/// 历史消息在前，本轮用户消息在后；跳过空消息与与本轮重复的历史尾项。
pub fn build_messages(request: &agent::AgentRunRequest) -> Vec<ChatMessage> {
    let mut messages = Vec::new();
    let Some(user_action) = user_action_of(request) else {
        messages.push(ChatMessage::text("system", SYSTEM_PROMPT));
        return messages;
    };
    messages.push(ChatMessage::text(
        "system",
        system_prompt_for(request, user_action),
    ));

    for prepend in &user_action.prepend_user_messages {
        let text = prepend.text.trim();
        if !text.is_empty() {
            messages.push(ChatMessage::text("user", text.to_string()));
        }
    }

    if let Some(history) = &user_action.conversation_history {
        for message in &history.messages {
            match message.message.as_ref() {
                Some(agent::conversation_history_message::Message::User(user)) => {
                    let parts = user_message_parts(user);
                    if !parts.is_empty() {
                        messages.push(ChatMessage::user_with_parts(parts));
                    }
                }
                Some(agent::conversation_history_message::Message::Assistant(assistant)) => {
                    let text = join_assistant_text(assistant);
                    if !text.is_empty() {
                        messages.push(ChatMessage::text("assistant", text));
                    }
                }
                None => {}
            }
        }
    }

    if let Some(user) = &user_action.user_message {
        let text = user.text.trim();
        if !text.is_empty()
            && !messages.last().is_some_and(|last| {
                last.role == "user" && !last.has_images() && last.text_content().trim() == text
            })
        {
            messages.push(ChatMessage::text("user", text.to_string()));
        }
    }
    messages
}

fn user_message_parts(message: &agent::ConversationHistoryUserMessage) -> Vec<MessagePart> {
    let mut parts = Vec::new();
    for content in &message.content {
        match content.content.as_ref() {
            Some(agent::conversation_history_user_content::Content::Text(text)) => {
                let trimmed = text.text.trim();
                if !trimmed.is_empty() {
                    parts.push(MessagePart::Text(trimmed.to_string()));
                }
            }
            Some(agent::conversation_history_user_content::Content::Image(image)) => {
                if !image.data.trim().is_empty() {
                    parts.push(image_part(image));
                }
            }
            None => {}
        }
    }
    parts
}

fn join_assistant_text(message: &agent::ConversationHistoryAssistantMessage) -> String {
    message
        .content
        .iter()
        .filter_map(|content| match content.content.as_ref() {
            Some(agent::conversation_history_assistant_content::Content::Text(text)) => {
                Some(text.text.trim())
            }
            _ => None,
        })
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn chat_completions_url(base_url: &str) -> String {
    adapters::chat_completions_url_compat(base_url, false)
}

/// 一次本地 Run 的结果，供调用方写诊断与用量。
#[derive(Debug, Clone)]
pub struct RunReport {
    pub outcome: Option<UsageOutcome>,
    pub error: Option<AdapterError>,
    pub duration_ms: u64,
    pub first_token_ms: Option<u64>,
    pub cancelled: bool,
    /// 最后一次模型回合输出的最终文本（用于内存长会话状态，不落盘/日志）。
    pub final_text: String,
}

impl RunReport {
    pub fn status_code(&self) -> u16 {
        if self.cancelled {
            return 499;
        }
        if let Some(error) = &self.error {
            return error.status.unwrap_or(match error.kind {
                "cancelled" => 499,
                "timeout" => 504,
                "network" => 502,
                _ => 500,
            });
        }
        self.outcome
            .as_ref()
            .and_then(|outcome| outcome.http_status)
            .unwrap_or(200)
    }
}

/// 合并多轮工具回合的用量（多轮请求的输入 token 累加，缓存字段同步累加）。
fn merge_usage(acc: &mut Option<UsageOutcome>, next: &UsageOutcome) {
    let add = |slot: &mut Option<i64>, value: Option<i64>| {
        if let Some(value) = value {
            *slot = Some(slot.unwrap_or(0).saturating_add(value));
        }
    };
    match acc {
        Some(current) => {
            add(&mut current.input_tokens, next.input_tokens);
            add(&mut current.output_tokens, next.output_tokens);
            add(&mut current.reasoning_tokens, next.reasoning_tokens);
            add(&mut current.cache_read_tokens, next.cache_read_tokens);
            add(&mut current.cache_creation_tokens, next.cache_creation_tokens);
            if next.finish_reason.is_some() {
                current.finish_reason = next.finish_reason.clone();
            }
            if next.upstream_protocol.is_some() {
                current.upstream_protocol = next.upstream_protocol.clone();
            }
            if next.http_status.is_some() {
                current.http_status = next.http_status;
            }
        }
        None => *acc = Some(next.clone()),
    }
}

/// 给一条本地 Run 推流：思考耗时 → 文本/思考增量 →（工具回合）→ TurnEnded → 结束帧。
/// 任何失败都以 Connect 错误结束帧收尾，不向客户端假报成功。
pub async fn drive_local_run(
    http: &reqwest::Client,
    provider: &ProviderConfig,
    model: &ModelConfig,
    api_key: &str,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    mcp_tools: &[agent::McpToolDefinition],
    workspace_root: Option<&Path>,
    checkpoint_state: Option<&[u8]>,
    mut followup_rx: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
    tx: FrameSender,
) -> RunReport {
    let started = Instant::now();
    let (inner_tx, mut inner_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    let first_token = Arc::new(AtomicU64::new(0));
    let first_token_flag = first_token.clone();
    let outer = tx.clone();
    // 转发任务：外部队列关闭（客户端取消）时停止读取，内层发送端随之 closed → 适配器取消上游。
    let forward = tokio::spawn(async move {
        while let Some(item) = inner_rx.recv().await {
            if first_token_flag.load(Ordering::Acquire) == 0 {
                let elapsed = started.elapsed().as_millis() as u64;
                first_token_flag.store(elapsed + 1, Ordering::Release);
            }
            if outer.send(item).await.is_err() {
                break;
            }
        }
    });

    let options = ModelOptions::from_model(model);
    // 本地工具在构造定义时已按工作区过滤；MCP 工具始终可用（由 Cursor 客户端执行）。
    let active_tools: &[ToolDefinition] = tools;
    let mut conversation: Vec<ChatMessage> = messages.to_vec();
    let mut merged: Option<UsageOutcome> = None;
    let mut failure: Option<AdapterError> = None;
    let mut final_text = String::new();
    let mut exec_seq = 1u32;

    for round in 0..MAX_TOOL_ROUNDS {
        let request = AdapterRequest {
            protocol: provider.protocol,
            base_url: &provider.base_url,
            full_url: provider.full_url,
            api_key,
            upstream_model: &model.upstream_model,
            messages: &conversation,
            options: &options,
            tools: active_tools,
        };
        let turn = match adapters::stream_tool_turn(http, &request, &inner_tx).await {
            Ok(turn) => turn,
            Err(error) => {
                failure = Some(error);
                break;
            }
        };
        merge_usage(&mut merged, &turn.outcome);
        if turn.tool_calls.is_empty() {
            final_text = turn.text.clone();
            break;
        }
        if round + 1 >= MAX_TOOL_ROUNDS {
            failure = Some(AdapterError {
                kind: "tool_loop",
                status: None,
                message: format!("tool loop exceeded {MAX_TOOL_ROUNDS} rounds"),
            });
            break;
        }
        conversation.push(ChatMessage::assistant_with_tools(
            turn.text.clone(),
            turn.tool_calls.clone(),
        ));
        for call in &turn.tool_calls {
            if let Some(definition) = mcp_tools.iter().find(|item| item.name == call.name) {
                // MCP 工具没有本地实现：走 Cursor 客户端 ExecServer 请求/结果回传。
                let _ = tx
                    .send(Ok(proto::encode_message(&tool_frames::mcp_tool_started(
                        call, definition,
                    ))))
                    .await;
                let (content, is_error) = execute_mcp_tool(
                    call,
                    definition,
                    &tx,
                    followup_rx.as_mut(),
                    &mut exec_seq,
                )
                .await;
                let _ = tx
                    .send(Ok(proto::encode_message(
                        &tool_frames::mcp_tool_completed(
                            call, definition, &content, is_error,
                        ),
                    )))
                    .await;
                conversation.push(ChatMessage::tool_result(
                    call.id.clone(),
                    call.name.clone(),
                    content,
                    is_error,
                ));
                continue;
            }
            let Some(root) = workspace_root else {
                failure = Some(AdapterError {
                    kind: "tool_loop",
                    status: None,
                    message: "model requested workspace tools but Cursor did not provide a workspace path".into(),
                });
                break;
            };
            // 先告诉 Cursor「工具开始」，本地执行完再发「工具完成 + 结构化结果」。
            let _ = tx
                .send(Ok(proto::encode_message(&tool_frames::tool_started(
                    call, root,
                ))))
                .await;
            let result = tools::execute(call, root).await;
            let _ = tx
                .send(Ok(proto::encode_message(&tool_frames::tool_completed(
                    call, &result, root,
                ))))
                .await;
            conversation.push(ChatMessage::tool_result(
                result.call_id,
                result.name,
                result.content,
                result.is_error,
            ));
        }
        if failure.is_some() {
            break;
        }
    }
    drop(inner_tx);
    let _ = forward.await;

    let raw_first = first_token.load(Ordering::Acquire);
    let first_token_ms = if raw_first == 0 { None } else { Some(raw_first - 1) };
    let duration_ms = started.elapsed().as_millis() as u64;

    if let Some(error) = failure {
        let cancelled = error.kind == "cancelled";
        let _ = tx
            .send(Ok(proto::encode_error_end_stream(
                error.cursor_code(),
                &error.message,
            )))
            .await;
        return RunReport {
            outcome: merged,
            error: Some(error),
            duration_ms,
            first_token_ms,
            cancelled,
            final_text,
        };
    }

    match merged {
        Some(outcome) => {
            // 工具轮次结束后同步一份 checkpoint 更新；原始 state 字节透传，不丢客户端字段。
            if let Some(state) = checkpoint_state {
                let _ = tx
                    .send(Ok(proto::encode_raw_checkpoint_frame(Some(state))))
                    .await;
            }
            let elapsed_ms = started.elapsed().min(Duration::from_secs(3600)).as_millis() as i32;
            let _ = tx
                .send(Ok(proto::encode_message(&agent::thinking_completed(
                    elapsed_ms,
                ))))
                .await;
            let _ = tx
                .send(Ok(proto::encode_message(&agent::turn_ended(&outcome))))
                .await;
            let _ = tx.send(Ok(proto::encode_end_stream())).await;
            RunReport {
                outcome: Some(outcome),
                error: None,
                duration_ms,
                first_token_ms,
                cancelled: false,
                final_text,
            }
        }
        None => {
            let error = AdapterError {
                kind: "upstream",
                status: None,
                message: "no upstream response received".into(),
            };
            let _ = tx
                .send(Ok(proto::encode_error_end_stream(
                    error.cursor_code(),
                    &error.message,
                )))
                .await;
            RunReport {
                outcome: None,
                error: Some(error),
                duration_ms,
                first_token_ms,
                cancelled: false,
                final_text,
            }
        }
    }
}

/// 通过 Cursor 客户端的 ExecServer 通道执行一个 MCP 工具并等待对应的 ExecClientMessage。
async fn execute_mcp_tool(
    call: &ToolCall,
    definition: &agent::McpToolDefinition,
    tx: &FrameSender,
    followup_rx: Option<&mut mpsc::UnboundedReceiver<Vec<u8>>>,
    exec_seq: &mut u32,
) -> (String, bool) {
    let id = *exec_seq;
    *exec_seq = exec_seq.wrapping_add(1);
    let arguments: serde_json::Value = serde_json::from_str(&call.arguments)
        .unwrap_or_else(|_| serde_json::Value::Object(Default::default()));
    let request = agent::AgentServerMessage {
        message: Some(agent::agent_server_message::Message::ExecServerMessage(
            agent::ExecServerMessage {
                id,
                exec_id: call.id.clone(),
                accept_hook_additional_contexts: None,
                message: Some(agent::exec_server_message::Message::McpArgs(
                    agent::McpArgs {
                        name: definition.name.clone(),
                        args: agent::mcp_args_from_json(&arguments).fields,
                        tool_call_id: call.id.clone(),
                        provider_identifier: definition.provider_identifier.clone(),
                        tool_name: definition.tool_name.clone(),
                        smart_mode_approval_only: false,
                        skip_approval: false,
                        server_identifier: definition.provider_identifier.clone(),
                    },
                )),
            },
        )),
    };
    if tx
        .send(Ok(proto::encode_message(&request)))
        .await
        .is_err()
    {
        return ("MCP 工具调用已取消：客户端流已关闭".into(), true);
    }
    let Some(rx) = followup_rx else {
        return ("MCP 工具需要活动的 Cursor 客户端连接".into(), true);
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    loop {
        let payload = match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(payload)) => payload,
            Ok(None) => return ("MCP 工具调用已取消：客户端连接结束".into(), true),
            Err(_) => {
                let abort = agent::AgentServerMessage {
                    message: Some(
                        agent::agent_server_message::Message::ExecServerControlMessage(
                            agent::ExecServerControlMessage {
                                message: Some(
                                    agent::exec_server_control_message::Message::Abort(
                                        agent::ExecServerAbort { id },
                                    ),
                                ),
                            },
                        ),
                    ),
                };
                let _ = tx.send(Ok(proto::encode_message(&abort))).await;
                return ("MCP 工具执行超时（180 秒），已发送中止请求".into(), true);
            }
        };
        let Ok(message) = agent::AgentClientMessage::decode(payload.as_slice()) else {
            continue;
        };
        let Some(agent::agent_client_message::Message::ExecClientMessage(exec)) = message.message
        else {
            continue;
        };
        if exec.id != id && exec.exec_id != call.id {
            continue;
        }
        let Some(agent::exec_client_message::Message::McpResult(result)) = exec.message else {
            continue;
        };
        return mcp_result_text(result);
    }
}

fn mcp_result_text(result: agent::McpResult) -> (String, bool) {
    match result.result {
        Some(agent::mcp_result::Result::Success(success)) => {
            let mut parts = Vec::new();
            for item in success.content {
                match item.content {
                    Some(agent::mcp_tool_result_content_item::Content::Text(text)) => {
                        parts.push(text.text)
                    }
                    Some(agent::mcp_tool_result_content_item::Content::Image(image)) => {
                        parts.push(format!("[image: {}]", image.mime_type))
                    }
                    None => {}
                }
            }
            if parts.is_empty() {
                (format!("MCP 工具执行完成（无文本输出）"), success.is_error)
            } else {
                (parts.join("\n"), success.is_error)
            }
        }
        Some(agent::mcp_result::Result::Error(error)) => (error.error, true),
        Some(agent::mcp_result::Result::Rejected(rejected)) => {
            (format!("MCP 工具调用被拒绝：{}", rejected.reason), true)
        }
        Some(agent::mcp_result::Result::PermissionDenied(denied)) => {
            (format!("MCP 工具调用缺少权限：{}", denied.error), true)
        }
        Some(agent::mcp_result::Result::ToolNotFound(missing)) => (
            format!("MCP 工具不存在：{}", missing.name),
            true,
        ),
        Some(agent::mcp_result::Result::ServerNotFound(missing)) => {
            (format!("MCP 服务不存在：{}", missing.name), true)
        }
        Some(agent::mcp_result::Result::Approved(_)) => {
            ("MCP 工具调用已批准但未返回结果".into(), true)
        }
        None => ("MCP 工具返回空结果".into(), true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor_gateway::proto::agent;

    #[test]
    fn builds_history_then_current_user_message() {
        let request = agent::AgentRunRequest {
            conversation_state: None,
            custom_system_prompt: None,
            mcp_tools: None,
            action: Some(agent::ConversationAction {
                action: Some(agent::conversation_action::Action::UserMessageAction(
                    agent::UserMessageAction {
                        user_message: Some(agent::UserMessage {
                            text: "second question".into(),
                            message_id: String::new(),
                        }),
                        conversation_history: Some(agent::ConversationHistory {
                            messages: vec![
                                agent::ConversationHistoryMessage {
                                    message: Some(
                                        agent::conversation_history_message::Message::User(
                                            agent::ConversationHistoryUserMessage {
                                                content: vec![
                                                    agent::ConversationHistoryUserContent {
                                                        content: Some(
                                                            agent::conversation_history_user_content::Content::Text(
                                                                agent::ConversationHistoryTextContent {
                                                                    text: "first question".into(),
                                                                },
                                                            ),
                                                        ),
                                                    },
                                                    agent::ConversationHistoryUserContent {
                                                        content: Some(
                                                            agent::conversation_history_user_content::Content::Image(
                                                                agent::ConversationHistoryImageContent {
                                                                    data: "data:image/png;base64,QUJD".into(),
                                                                    mime_type: None,
                                                                },
                                                            ),
                                                        ),
                                                    },
                                                ],
                                            },
                                        ),
                                    ),
                                },
                                agent::ConversationHistoryMessage {
                                    message: Some(
                                        agent::conversation_history_message::Message::Assistant(
                                            agent::ConversationHistoryAssistantMessage {
                                                content: vec![agent::ConversationHistoryAssistantContent {
                                                    content: Some(
                                                        agent::conversation_history_assistant_content::Content::Text(
                                                            agent::ConversationHistoryTextContent {
                                                                text: "first answer".into(),
                                                            },
                                                        ),
                                                    ),
                                                }],
                                            },
                                        ),
                                    ),
                                },
                            ],
                        }),
                        ..Default::default()
                    },
                )),
            }),
            model_details: None,
            requested_model: None,
            conversation_id: None,
        };
        let messages = build_messages(&request);
        let roles: Vec<&str> = messages.iter().map(|message| message.role).collect();
        assert_eq!(roles, ["system", "user", "assistant", "user"]);
        assert_eq!(messages[1].text_content(), "first question");
        assert_eq!(messages[3].text_content(), "second question");
        // 图片输入：历史里的图片保留为 base64，并拆掉 data URL 前缀。
        assert!(messages[1].has_images());
        assert_eq!(messages[1].image_parts(), vec![("image/png", "QUJD")]);
        assert!(!messages[3].has_images());
    }

    #[test]
    fn chat_url_is_normalized() {
        assert_eq!(
            chat_completions_url("https://api.example.com/v1/"),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.example.com/v1/chat/completions"),
            "https://api.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn system_prompt_includes_cursor_instructions_rules_and_workspace() {
        let workspace = std::env::temp_dir();
        let workspace_str = workspace.to_string_lossy().to_string();
        let request = agent::AgentRunRequest {
            conversation_state: None,
            custom_system_prompt: Some("Always answer in Chinese.".into()),
            mcp_tools: None,
            action: Some(agent::ConversationAction {
                action: Some(agent::conversation_action::Action::UserMessageAction(
                    agent::UserMessageAction {
                        user_message: Some(agent::UserMessage {
                            text: "hi".into(),
                            message_id: String::new(),
                        }),
                        conversation_history: None,
                        request_context: Some(agent::RequestContext {
                            rules: vec![agent::CursorRule {
                                full_path: ".cursor/rules/style.mdc".into(),
                                content: "Use tabs.".into(),
                            }],
                            env: Some(agent::RequestContextEnv {
                                workspace_paths: vec![workspace_str.clone()],
                                project_folder: String::new(),
                                process_working_directory: None,
                            }),
                            file_contents: Default::default(),
                        }),
                        prepend_user_messages: vec![agent::UserMessage {
                            text: "prepended context".into(),
                            message_id: String::new(),
                        }],
                    },
                )),
            }),
            model_details: None,
            requested_model: None,
            conversation_id: None,
        };
        let messages = build_messages(&request);
        assert_eq!(messages[0].role, "system");
        let system = messages[0].text_content();
        assert!(system.contains("read_file"), "{system}");
        assert!(system.contains("Always answer in Chinese."), "{system}");
        assert!(system.contains("Use tabs."), "{system}");
        assert!(system.contains(&workspace_str), "{system}");
        assert_eq!(messages[1].text_content(), "prepended context");
        assert_eq!(messages[2].text_content(), "hi");
        assert!(workspace_root_for(&request).is_some());
        assert!(!tool_definitions_for(&request).is_empty());
    }
}