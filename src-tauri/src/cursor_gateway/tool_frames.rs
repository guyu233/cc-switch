//! 把 CC Switch 本地工具调用/结果渲染成 Cursor 原生 ToolCall 更新帧。
//!
//! 字段号对齐 crbyok `protocols/cursor/agent_v1.proto`（ToolCall/ReadToolCall/
//! EditToolCall/LsToolCall/GrepToolCall 及对应 Result）。这样客户端能在会话里显示
//! 真实的工具卡片与结果，而不是只看到最终文本。

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::proto::agent::{self, McpToolDefinition};
use super::tools::{ToolCall, ToolResult};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn parse_args(call: &ToolCall) -> Value {
    if call.arguments.trim().is_empty() {
        return Value::Object(Default::default());
    }
    serde_json::from_str(&call.arguments).unwrap_or_else(|_| Value::Object(Default::default()))
}

fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn arg_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

fn read_tool_call(call: &ToolCall, result: Option<&ToolResult>) -> agent::tool_call::Tool {
    let args = parse_args(call);
    let path = arg(&args, "path").unwrap_or_default().to_string();
    let start = arg_u64(&args, "start_line");
    let end = arg_u64(&args, "end_line");
    let offset = start.map(|line| line.saturating_sub(1) as i32);
    let limit = match (start, end) {
        (Some(start), Some(end)) if end >= start => Some((end - start + 1) as i32),
        _ => None,
    };
    let result = result.map(|result| {
        let inner = if result.is_error {
            agent::read_tool_result::Result::Error(agent::ReadToolError {
                error_message: result.content.clone(),
            })
        } else {
            agent::read_tool_result::Result::Success(agent::ReadToolSuccess {
                path: path.clone(),
                total_lines: result.content.lines().count() as i32,
                file_size: result.content.len() as i64,
                truncated: result.content.contains("[truncated"),
                range_applied: offset.is_some() || limit.is_some(),
                content: result.content.clone(),
            })
        };
        agent::ReadToolResult {
            result: Some(inner),
        }
    });
    agent::tool_call::Tool::ReadToolCall(agent::ReadToolCall {
        args: Some(agent::ReadToolArgs {
            path,
            offset,
            limit,
            include_line_numbers: Some(true),
        }),
        result,
    })
}

fn edit_tool_call(
    call: &ToolCall,
    result: Option<&ToolResult>,
    root: &Path,
) -> agent::tool_call::Tool {
    let args = parse_args(call);
    let path = arg(&args, "path").unwrap_or_default().to_string();
    let stream_content = if call.name == "write_file" {
        arg(&args, "content")
    } else {
        arg(&args, "new_text")
    }
    .unwrap_or_default()
    .to_string();
    let result = result.map(|result| {
        let inner = if result.is_error {
            let not_found = result.content.contains("not found")
                || result.content.contains("No such file")
                || result.content.contains("os error 2");
            if not_found {
                agent::edit_result::Result::FileNotFound(agent::EditFileNotFound {
                    path: path.clone(),
                })
            } else {
                agent::edit_result::Result::Error(agent::EditError {
                    path: path.clone(),
                    error: result.content.clone(),
                    model_visible_error: Some(result.content.clone()),
                })
            }
        } else {
            let after = std::fs::read_to_string(root.join(&path))
                .unwrap_or_else(|_| result.content.clone());
            agent::edit_result::Result::Success(agent::EditSuccess {
                path: path.clone(),
                lines_added: None,
                lines_removed: None,
                diff_string: None,
                before_full_file_content: None,
                after_full_file_content: after,
                message: Some(result.content.clone()),
            })
        };
        agent::EditResult {
            result: Some(inner),
        }
    });
    agent::tool_call::Tool::EditToolCall(agent::EditToolCall {
        args: Some(agent::EditArgs {
            path,
            stream_content: Some(stream_content),
        }),
        result,
    })
}

fn ls_tool_call(
    call: &ToolCall,
    result: Option<&ToolResult>,
    root: &Path,
) -> agent::tool_call::Tool {
    let args = parse_args(call);
    let path = arg(&args, "path").unwrap_or(".").to_string();
    let path = if path.trim().is_empty() {
        ".".to_string()
    } else {
        path
    };
    let abs_path = root.join(&path).display().to_string();
    let result = result.map(|result| {
        let inner = if result.is_error {
            agent::ls_result::Result::Error(agent::LsError {
                path: abs_path.clone(),
                error: result.content.clone(),
            })
        } else {
            let mut dirs = Vec::new();
            let mut files = Vec::new();
            for line in result.content.lines() {
                let Some((kind, name)) = line.split_once('\t') else {
                    continue;
                };
                match kind {
                    "dir" => dirs.push(agent::LsDirectoryTreeNode {
                        abs_path: root.join(&path).join(name).display().to_string(),
                        children_dirs: Vec::new(),
                        children_files: Vec::new(),
                        children_were_processed: false,
                        full_subtree_extension_counts: Default::default(),
                        num_files: 0,
                    }),
                    "file" => files.push(agent::ls_directory_tree_node::File {
                        name: name.to_string(),
                    }),
                    _ => {}
                }
            }
            let num_files = files.len() as i32;
            dirs.sort_by(|a, b| a.abs_path.cmp(&b.abs_path));
            files.sort_by(|a, b| a.name.cmp(&b.name));
            agent::ls_result::Result::Success(agent::LsSuccess {
                directory_tree_root: Some(agent::LsDirectoryTreeNode {
                    abs_path,
                    children_dirs: dirs,
                    children_files: files,
                    children_were_processed: true,
                    full_subtree_extension_counts: Default::default(),
                    num_files,
                }),
            })
        };
        agent::LsResult {
            result: Some(inner),
        }
    });
    agent::tool_call::Tool::LsToolCall(agent::LsToolCall {
        args: Some(agent::LsArgs {
            path,
            ignore: Vec::new(),
            tool_call_id: call.id.clone(),
            timeout_ms: None,
        }),
        result,
    })
}

fn grep_tool_call(
    call: &ToolCall,
    result: Option<&ToolResult>,
    root: &Path,
) -> agent::tool_call::Tool {
    let args = parse_args(call);
    let pattern = arg(&args, "pattern").unwrap_or_default().to_string();
    let path = arg(&args, "path")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(".")
        .to_string();
    let glob = arg(&args, "glob").map(str::to_string);
    let result = result.map(|result| {
        let inner = if result.is_error {
            agent::grep_result::Result::Error(agent::GrepError {
                error: result.content.clone(),
            })
        } else {
            let mut grouped: BTreeMap<String, Vec<agent::GrepContentMatch>> = BTreeMap::new();
            let mut total = 0i32;
            if result.content != "No matches." {
                for line in result.content.lines() {
                    let Some((file, rest)) = line.split_once(':') else {
                        continue;
                    };
                    let Some((line_no, content)) = rest.split_once(':') else {
                        continue;
                    };
                    let Ok(line_number) = line_no.parse::<i32>() else {
                        continue;
                    };
                    grouped
                        .entry(file.to_string())
                        .or_default()
                        .push(agent::GrepContentMatch {
                            line_number,
                            content: content.trim_start().to_string(),
                            content_truncated: false,
                            is_context_line: false,
                        });
                    total += 1;
                }
            }
            let total_lines = total;
            let workspace_results = grouped
                .into_iter()
                .map(|(file, matches)| {
                    (
                        file,
                        agent::GrepUnionResult {
                            result: Some(agent::grep_union_result::Result::Content(
                                agent::GrepContentResult {
                                    matches: vec![agent::GrepFileMatch {
                                        file: String::new(),
                                        matches,
                                    }],
                                    total_lines,
                                    total_matched_lines: total,
                                    client_truncated: false,
                                    ripgrep_truncated: false,
                                    head_limit_applied: None,
                                    offset_applied: None,
                                },
                            )),
                        },
                    )
                })
                .collect();
            agent::grep_result::Result::Success(agent::GrepSuccess {
                pattern: pattern.clone(),
                path: root.join(&path).display().to_string(),
                output_mode: "content".into(),
                workspace_results,
            })
        };
        agent::GrepResult {
            result: Some(inner),
        }
    });
    agent::tool_call::Tool::GrepToolCall(agent::GrepToolCall {
        args: Some(agent::GrepArgs {
            pattern,
            path: Some(root.join(&path).display().to_string()),
            glob,
            output_mode: Some("content".into()),
            tool_call_id: call.id.clone(),
            ..Default::default()
        }),
        result,
    })
}

/// 为一次工具调用生成 `ToolCall` 内容（已完成时带 result）。
fn render_tool_call(call: &ToolCall, result: Option<&ToolResult>, root: &Path) -> agent::ToolCall {
    let tool = match call.name.as_str() {
        "read_file" => read_tool_call(call, result),
        "write_file" | "edit_file" => edit_tool_call(call, result, root),
        "list_dir" => ls_tool_call(call, result, root),
        "grep" => grep_tool_call(call, result, root),
        other => agent::tool_call::Tool::EditToolCall(agent::EditToolCall {
            args: Some(agent::EditArgs {
                path: other.to_string(),
                stream_content: Some(call.arguments.clone()),
            }),
            result: None,
        }),
    };
    let timestamp = now_ms();
    agent::ToolCall {
        tool: Some(tool),
        tool_call_id: Some(call.id.clone()),
        started_at_ms: Some(timestamp),
        completed_at_ms: result.map(|_| timestamp),
    }
}

pub fn tool_started(call: &ToolCall, root: &Path) -> agent::AgentServerMessage {
    agent::AgentServerMessage {
        message: Some(agent::agent_server_message::Message::InteractionUpdate(
            agent::InteractionUpdate {
                message: Some(agent::interaction_update::Message::ToolCallStarted(
                    agent::ToolCallStartedUpdate {
                        call_id: call.id.clone(),
                        tool_call: Some(render_tool_call(call, None, root)),
                        model_call_id: String::new(),
                    },
                )),
            },
        )),
    }
}

pub fn tool_completed(
    call: &ToolCall,
    result: &ToolResult,
    root: &Path,
) -> agent::AgentServerMessage {
    agent::AgentServerMessage {
        message: Some(agent::agent_server_message::Message::InteractionUpdate(
            agent::InteractionUpdate {
                message: Some(agent::interaction_update::Message::ToolCallCompleted(
                    agent::ToolCallCompletedUpdate {
                        call_id: call.id.clone(),
                        tool_call: Some(render_tool_call(call, Some(result), root)),
                        model_call_id: String::new(),
                    },
                )),
            },
        )),
    }
}

fn render_mcp_tool_call(
    call: &ToolCall,
    definition: &McpToolDefinition,
    result: Option<(&str, bool)>,
) -> agent::ToolCall {
    let arguments: Value = serde_json::from_str(&call.arguments)
        .unwrap_or_else(|_| Value::Object(Default::default()));
    let result = result.map(|(text, is_error)| agent::McpToolResult {
        result: Some(if is_error {
            agent::mcp_tool_result::Result::Error(agent::McpToolError {
                error: text.to_string(),
                read_tool_def_reminder: String::new(),
            })
        } else {
            agent::mcp_tool_result::Result::Success(agent::McpSuccess {
                content: vec![agent::McpToolResultContentItem {
                    content: Some(agent::mcp_tool_result_content_item::Content::Text(
                        agent::McpTextContent {
                            text: text.to_string(),
                        },
                    )),
                }],
                is_error: false,
                structured_content: None,
            })
        }),
    });
    let timestamp = now_ms();
    let completed_at_ms = result.as_ref().map(|_| timestamp);
    agent::ToolCall {
        tool: Some(agent::tool_call::Tool::McpToolCall(agent::McpToolCall {
            args: Some(agent::McpArgs {
                name: definition.name.clone(),
                args: agent::mcp_args_from_json(&arguments).fields,
                tool_call_id: call.id.clone(),
                provider_identifier: definition.provider_identifier.clone(),
                tool_name: definition.tool_name.clone(),
                smart_mode_approval_only: false,
                skip_approval: false,
                server_identifier: definition.provider_identifier.clone(),
            }),
            result,
            description: None,
        })),
        tool_call_id: Some(call.id.clone()),
        started_at_ms: Some(timestamp),
        completed_at_ms,
    }
}

pub fn mcp_tool_started(
    call: &ToolCall,
    definition: &McpToolDefinition,
) -> agent::AgentServerMessage {
    agent::AgentServerMessage {
        message: Some(agent::agent_server_message::Message::InteractionUpdate(
            agent::InteractionUpdate {
                message: Some(agent::interaction_update::Message::ToolCallStarted(
                    agent::ToolCallStartedUpdate {
                        call_id: call.id.clone(),
                        tool_call: Some(render_mcp_tool_call(call, definition, None)),
                        model_call_id: String::new(),
                    },
                )),
            },
        )),
    }
}

pub fn mcp_tool_completed(
    call: &ToolCall,
    definition: &McpToolDefinition,
    text: &str,
    is_error: bool,
) -> agent::AgentServerMessage {
    agent::AgentServerMessage {
        message: Some(agent::agent_server_message::Message::InteractionUpdate(
            agent::InteractionUpdate {
                message: Some(agent::interaction_update::Message::ToolCallCompleted(
                    agent::ToolCallCompletedUpdate {
                        call_id: call.id.clone(),
                        tool_call: Some(render_mcp_tool_call(
                            call,
                            definition,
                            Some((text, is_error)),
                        )),
                        model_call_id: String::new(),
                    },
                )),
            },
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor_gateway::proto::agent::agent_server_message::Message as ServerMessage;
    use crate::cursor_gateway::proto::agent::interaction_update::Message as Update;

    fn call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            name: name.into(),
            arguments: arguments.to_string(),
        }
    }

    fn update(message: agent::AgentServerMessage) -> Update {
        match message.message {
            Some(ServerMessage::InteractionUpdate(update)) => update.message.unwrap(),
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[test]
    fn read_started_and_completed_render_native_cursor_frames() {
        let root = std::env::temp_dir();
        let started = update(tool_started(
            &call("read_file", serde_json::json!({"path": "a.txt", "start_line": 2, "end_line": 4})),
            &root,
        ));
        let Update::ToolCallStarted(started) = started else {
            panic!("expect tool call started");
        };
        assert_eq!(started.call_id, "call-1");
        let tool_call = started.tool_call.unwrap();
        assert_eq!(tool_call.tool_call_id.as_deref(), Some("call-1"));
        assert!(tool_call.completed_at_ms.is_none());
        let Some(agent::tool_call::Tool::ReadToolCall(read)) = tool_call.tool else {
            panic!("expect read tool call");
        };
        let args = read.args.unwrap();
        assert_eq!(args.path, "a.txt");
        assert_eq!(args.offset, Some(1));
        assert_eq!(args.limit, Some(3));
        assert!(read.result.is_none());

        let result = ToolResult {
            call_id: "call-1".into(),
            name: "read_file".into(),
            content: "2\tbeta\n3\tgamma".into(),
            is_error: false,
        };
        let completed = update(tool_completed(
            &call("read_file", serde_json::json!({"path": "a.txt"})),
            &result,
            &root,
        ));
        let Update::ToolCallCompleted(completed) = completed else {
            panic!("expect tool call completed");
        };
        let tool_call = completed.tool_call.unwrap();
        assert!(tool_call.completed_at_ms.is_some());
        let Some(agent::tool_call::Tool::ReadToolCall(read)) = tool_call.tool else {
            panic!("expect read tool call");
        };
        let Some(agent::read_tool_result::Result::Success(success)) = read.result.unwrap().result
        else {
            panic!("expect read success");
        };
        assert_eq!(success.total_lines, 2);
        assert!(success.content.contains("beta"));
    }

    #[test]
    fn edit_ls_and_grep_results_render_structured_payloads() {
        let dir = std::env::temp_dir().join(format!("cc-tool-frames-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();

        let edit_result = ToolResult {
            call_id: "call-1".into(),
            name: "write_file".into(),
            content: "Wrote 6 bytes to a.txt".into(),
            is_error: false,
        };
        let frame = update(tool_completed(
            &call("write_file", serde_json::json!({"path": "a.txt", "content": "x"})),
            &edit_result,
            &dir,
        ));
        let Update::ToolCallCompleted(done) = frame else {
            panic!("expect completed");
        };
        let Some(agent::tool_call::Tool::EditToolCall(edit)) =
            done.tool_call.unwrap().tool
        else {
            panic!("expect edit tool call");
        };
        assert_eq!(edit.args.as_ref().unwrap().stream_content.as_deref(), Some("x"));
        let Some(agent::edit_result::Result::Success(success)) = edit.result.unwrap().result
        else {
            panic!("expect edit success");
        };
        assert_eq!(success.after_full_file_content, "hello\n");

        let ls_result = ToolResult {
            call_id: "call-1".into(),
            name: "list_dir".into(),
            content: "dir\tsrc\nfile\ta.txt".into(),
            is_error: false,
        };
        let frame = update(tool_completed(
            &call("list_dir", serde_json::json!({})),
            &ls_result,
            &dir,
        ));
        let Update::ToolCallCompleted(done) = frame else {
            panic!("expect completed");
        };
        let Some(agent::tool_call::Tool::LsToolCall(ls)) = done.tool_call.unwrap().tool else {
            panic!("expect ls tool call");
        };
        let Some(agent::ls_result::Result::Success(success)) = ls.result.unwrap().result else {
            panic!("expect ls success");
        };
        let tree = success.directory_tree_root.unwrap();
        assert_eq!(tree.children_dirs.len(), 1);
        assert_eq!(tree.children_files.len(), 1);

        let grep_result = ToolResult {
            call_id: "call-1".into(),
            name: "grep".into(),
            content: "a.txt:2: hello world".into(),
            is_error: false,
        };
        let frame = update(tool_completed(
            &call("grep", serde_json::json!({"pattern": "hello"})),
            &grep_result,
            &dir,
        ));
        let Update::ToolCallCompleted(done) = frame else {
            panic!("expect completed");
        };
        let Some(agent::tool_call::Tool::GrepToolCall(grep)) = done.tool_call.unwrap().tool else {
            panic!("expect grep tool call");
        };
        let Some(agent::grep_result::Result::Success(success)) = grep.result.unwrap().result else {
            panic!("expect grep success");
        };
        assert_eq!(success.workspace_results.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}