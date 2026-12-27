//! P3b Agent 状态：工具注册/调度、checkpoint 快照、长会话压缩与恢复。
//! 仅在内存中保存（进程退出即清空），不写入 CCS 数据库、日志或磁盘，
//! 满足「不默认保存 Cursor 对话、checkpoint、工具正文」的硬约束。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTurn {
    pub role: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    pub turn_index: usize,
    pub summary: String,
    pub turns: Vec<StoredTurn>,
    pub tool_rounds: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionState {
    pub conversation_id: String,
    pub turns: Vec<StoredTurn>,
    pub summary: String,
    pub tool_rounds: usize,
    pub checkpoints: Vec<Checkpoint>,
}

impl SessionState {
    /// 上下文压缩：保留最近 `keep_recent` 轮，较早内容折叠进摘要（有界长度）。
    pub fn compact(&mut self, keep_recent: usize) {
        if self.turns.len() <= keep_recent {
            return;
        }
        let cut = self.turns.len() - keep_recent;
        let folded: String = self.turns[..cut]
            .iter()
            .map(|t| format!("{}: {}", t.role, t.text))
            .collect::<Vec<_>>()
            .join("\n");
        let marker = format!("[compacted {} turns]\n{}", cut, folded);
        let merged = if self.summary.is_empty() {
            marker
        } else {
            format!("{}\n{}", self.summary, marker)
        };
        // 摘要同样有界，避免长会话无限增长。
        let max_chars = 8_000;
        self.summary = if merged.chars().count() > max_chars {
            merged.chars().skip(merged.chars().count() - max_chars).collect()
        } else {
            merged
        };
        self.turns.drain(0..cut);
    }

    pub fn save_checkpoint(&mut self, id: &str) {
        let checkpoint = Checkpoint {
            id: id.to_string(),
            turn_index: self.turns.len(),
            summary: self.summary.clone(),
            turns: self.turns.clone(),
            tool_rounds: self.tool_rounds,
        };
        self.checkpoints.push(checkpoint);
        if self.checkpoints.len() > 16 {
            self.checkpoints.remove(0);
        }
    }

    pub fn restore_checkpoint(&mut self, id: &str) -> bool {
        if let Some(cp) = self.checkpoints.iter().find(|c| c.id == id).cloned() {
            self.turns = cp.turns;
            self.summary = cp.summary;
            self.tool_rounds = cp.tool_rounds;
            true
        } else {
            false
        }
    }
}

/// 有界内存会话仓库；最多保留 64 个会话，按最近使用淘汰。
pub struct SessionStore {
    sessions: Mutex<HashMap<String, SessionState>>,
    max_sessions: usize,
}

impl Default for SessionStore {
    fn default() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            max_sessions: 64,
        }
    }
}

impl SessionStore {
    pub fn new(max_sessions: usize) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            max_sessions: max_sessions.max(1),
        }
    }

    pub fn with_session<T>(&self, conversation_id: &str, f: impl FnOnce(&mut SessionState) -> T) -> T {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.contains_key(conversation_id) && guard.len() >= self.max_sessions {
            if let Some(oldest) = guard.keys().next().cloned() {
                guard.remove(&oldest);
            }
        }
        let state = guard
            .entry(conversation_id.to_string())
            .or_insert_with(|| SessionState {
                conversation_id: conversation_id.to_string(),
                ..Default::default()
            });
        f(state)
    }

    pub fn record_turn(&self, conversation_id: &str, role: &str, text: &str) {
        self.with_session(conversation_id, |state| {
            state.turns.push(StoredTurn {
                role: role.to_string(),
                text: text.to_string(),
            });
            if state.turns.len() > 200 {
                state.compact(50);
            }
        });
    }

    pub fn len(&self) -> usize {
        self.sessions.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 工具权限级别；未知/越权工具返回结构化失败而不是静默执行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPermission {
    ReadOnly,
    WorkspaceWrite,
    Interactive,
}

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub permission: ToolPermission,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    UnknownTool(String),
    PermissionDenied(String),
    Timeout(String),
    Cancelled(String),
    ExecutionFailed(String),
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToolError::UnknownTool(n) => write!(f, "unknown_tool:{n}"),
            ToolError::PermissionDenied(n) => write!(f, "permission_denied:{n}"),
            ToolError::Timeout(n) => write!(f, "timeout:{n}"),
            ToolError::Cancelled(n) => write!(f, "cancelled:{n}"),
            ToolError::ExecutionFailed(m) => write!(f, "execution_failed:{m}"),
        }
    }
}

/// 工具注册表：本地工具 + MCP 动态工具统一登记，权限由调用方传入的允许集合裁定。
#[derive(Default)]
pub struct ToolRegistry {
    tools: HashMap<String, ToolSpec>,
}

impl ToolRegistry {
    pub fn register_builtin(&mut self) {
        for (name, permission) in [
            ("read_file", ToolPermission::ReadOnly),
            ("edit_file", ToolPermission::WorkspaceWrite),
            ("run_terminal", ToolPermission::WorkspaceWrite),
            ("ask_user", ToolPermission::Interactive),
        ] {
            self.register(name, permission);
        }
    }

    pub fn register(&mut self, name: &str, permission: ToolPermission) {
        self.tools.insert(
            name.to_string(),
            ToolSpec {
                name: name.to_string(),
                permission,
            },
        );
    }

    pub fn register_mcp_tools(&mut self, server: &str, tools: &[String]) {
        for tool in tools {
            self.register(&format!("mcp__{server}__{tool}"), ToolPermission::WorkspaceWrite);
        }
    }

    pub fn list(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.tools.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    /// 调度一次工具调用：检查注册、权限、超时/取消与失败，统一返回结构化错误。
    pub async fn dispatch(
        &self,
        name: &str,
        allowed: &[ToolPermission],
        timeout_ms: u64,
        cancelled: bool,
        execute: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) -> Result<String, ToolError> {
        let Some(spec) = self.tools.get(name) else {
            return Err(ToolError::UnknownTool(name.to_string()));
        };
        if !allowed.contains(&spec.permission) {
            return Err(ToolError::PermissionDenied(name.to_string()));
        }
        if cancelled {
            return Err(ToolError::Cancelled(name.to_string()));
        }
        let timeout = Duration::from_millis(timeout_ms.max(1));
        let handle = tokio::task::spawn_blocking(execute);
        match tokio::time::timeout(timeout, handle).await {
            Ok(Ok(Ok(text))) => Ok(text),
            Ok(Ok(Err(message))) => Err(ToolError::ExecutionFailed(message)),
            Ok(Err(join)) => Err(ToolError::ExecutionFailed(join.to_string())),
            Err(_) => Err(ToolError::Timeout(name.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_session_compaction_and_checkpoint_restore() {
        let store = SessionStore::new(2);
        for i in 0..8 {
            store.record_turn("conv-1", "user", &format!("hello {i}"));
            store.record_turn("conv-1", "assistant", &format!("reply {i}"));
        }
        store.with_session("conv-1", |state| {
            assert!(state.turns.len() <= 200);
            state.save_checkpoint("cp-1");
            let before = state.turns.len();
            state.compact(4);
            assert_eq!(state.turns.len(), 4);
            assert!(state.summary.contains("compacted"));
            state.turns.push(StoredTurn {
                role: "user".into(),
                text: "after checkpoint".into(),
            });
            assert!(state.restore_checkpoint("cp-1"));
            assert_eq!(state.turns.len(), before);
            assert!(!state.restore_checkpoint("missing"));
        });
        // 有界会话数：最多保留 2 个，旧会话被淘汰。
        store.record_turn("conv-2", "user", "x");
        store.record_turn("conv-3", "user", "y");
        assert!(store.len() <= 2);
    }

    #[tokio::test]
    async fn tool_registry_dispatch_and_structured_errors() {
        let mut registry = ToolRegistry::default();
        registry.register_builtin();
        registry.register_mcp_tools("fs", &["list_dir".into()]);
        assert!(registry.list().contains(&"mcp__fs__list_dir"));
        let ok = registry
            .dispatch(
                "read_file",
                &[ToolPermission::ReadOnly],
                500,
                false,
                || Ok("content".into()),
            )
            .await;
        assert_eq!(ok, Ok("content".to_string()));
        assert_eq!(
            registry
                .dispatch("nope", &[ToolPermission::ReadOnly], 500, false, || Ok(String::new()))
                .await,
            Err(ToolError::UnknownTool("nope".into()))
        );
        assert_eq!(
            registry
                .dispatch(
                    "edit_file",
                    &[ToolPermission::ReadOnly],
                    500,
                    false,
                    || Ok(String::new())
                )
                .await,
            Err(ToolError::PermissionDenied("edit_file".into()))
        );
        assert_eq!(
            registry
                .dispatch(
                    "read_file",
                    &[ToolPermission::ReadOnly],
                    500,
                    true,
                    || Ok(String::new())
                )
                .await,
            Err(ToolError::Cancelled("read_file".into()))
        );
        assert_eq!(
            registry
                .dispatch(
                    "read_file",
                    &[ToolPermission::ReadOnly],
                    500,
                    false,
                    || Err("boom".into())
                )
                .await,
            Err(ToolError::ExecutionFailed("boom".into()))
        );
    }
}