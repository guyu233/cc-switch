//! Run 引擎：把 Cursor 的 AgentRunRequest 变成一次上游流式调用，并把规范化增量
//! 翻译回 Cursor 的 AgentServerMessage 帧。
//!
//! 协议细节（OpenAI Chat / OpenAI Responses / Anthropic Messages / Gemini 原生）都在
//! `adapters` 里；这里负责消息构造、取消传播、结束帧与用量/错误收尾。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::mpsc;

pub use super::adapters::{
    AdapterError, AdapterRequest, ChatMessage, FrameSender, MessagePart, ModelOptions, UsageOutcome,
};
use super::adapters::{self};
use super::config::{ModelConfig, ProviderConfig};
use super::proto::{self, agent};

pub const SYSTEM_PROMPT: &str =
    "You are a coding assistant embedded in the user's IDE. Answer concisely in Markdown.";

fn image_part(image: &agent::ConversationHistoryImageContent) -> MessagePart {
    let fallback = image.mime_type.as_deref().unwrap_or("image/png");
    let (media_type, data) = adapters::split_data_url(&image.data, fallback);
    MessagePart::Image { media_type, data }
}

/// 历史消息在前，本轮用户消息在后；跳过空消息与与本轮重复的历史尾项。
pub fn build_messages(request: &agent::AgentRunRequest) -> Vec<ChatMessage> {
    let mut messages = vec![ChatMessage::text("system", SYSTEM_PROMPT)];
    let Some(user_action) = request
        .action
        .as_ref()
        .and_then(|action| action.action.as_ref())
        .map(|action| match action {
            agent::conversation_action::Action::UserMessageAction(action) => action,
        })
    else {
        return messages;
    };

    if let Some(history) = &user_action.conversation_history {
        for message in &history.messages {
            match message.message.as_ref() {
                Some(agent::conversation_history_message::Message::User(user)) => {
                    let parts = user_message_parts(user);
                    if !parts.is_empty() {
                        messages.push(ChatMessage {
                            role: "user",
                            parts,
                        });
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

/// 给一条本地 Run 推流：思考耗时 → 文本/思考增量 → TurnEnded → 结束帧。
/// 任何失败都以 Connect 错误结束帧收尾，不向客户端假报成功。
pub async fn drive_local_run(
    http: &reqwest::Client,
    provider: &ProviderConfig,
    model: &ModelConfig,
    api_key: &str,
    messages: &[ChatMessage],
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
    let request = AdapterRequest {
        protocol: provider.protocol,
        base_url: &provider.base_url,
        full_url: provider.full_url,
        api_key,
        upstream_model: &model.upstream_model,
        messages,
        options: &options,
    };
    let result = adapters::stream(http, &request, &inner_tx).await;
    drop(inner_tx);
    let _ = forward.await;

    let raw_first = first_token.load(Ordering::Acquire);
    let first_token_ms = if raw_first == 0 { None } else { Some(raw_first - 1) };
    let duration_ms = started.elapsed().as_millis() as u64;

    match result {
        Ok(outcome) => {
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
            }
        }
        Err(error) => {
            let cancelled = error.kind == "cancelled";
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
                cancelled,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor_gateway::proto::agent;

    #[test]
    fn builds_history_then_current_user_message() {
        let request = agent::AgentRunRequest {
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
}