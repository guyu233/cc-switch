//! P3b 功能路由策略：TAB / Commit / Molten / checkpoint / 长会话的显式路由分类，
//! 不把所有 Cursor 请求都转换成 Agent 对话。此处实现纯策略与状态机，供 server 与
//! 配置/UI 复用；正文一律不落盘。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::features;

/// 顶层路由决定：显式列出 AlwaysLocal / TAB / Commit / 官方透传 / BYOK，禁止隐式换供应商。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RouteDecision {
    /// 固定本地路由（MCP / checkpoint / 工具等本地处理的 RPC）。
    AlwaysLocal,
    /// TAB 补全：官方直连 / 公共中继 / 自定义服务。
    Tab { mode: TabMode },
    /// Commit Message：绑定独立 provider/model，失效时报错不静默替换。
    Commit { provider_id: String, model_id: String },
    /// 未知、Auto 或官方模型：回 Cursor 官方上游并标记 cursor_official。
    OfficialPassthrough,
    /// 本地 BYOK 供应商模型。
    ByokModel { provider_id: String, model_id: String },
}

/// TAB 三种模式（Q7）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TabMode {
    Official,
    PublicPool { nodes: Vec<String>, sticky: Option<String> },
    Custom { url: String },
}

/// Commit 设置（Q8）：独立模型 + prompt 语言；失效时报结构化错误。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitConfig {
    pub provider_id: String,
    pub model_id: String,
    pub prompt_language: String,
}

/// 公共 TAB 中继的节点选择：白名单 + 超时 + sticky 成功节点；不保存正文。
#[derive(Debug, Clone)]
pub struct TabRelay {
    pub allowlist: Vec<String>,
    pub timeout_ms: u64,
    pub sticky: Option<String>,
    node_cursor: usize,
}

impl TabRelay {
    pub fn new(allowlist: Vec<String>, timeout_ms: u64) -> Self {
        Self { allowlist, timeout_ms, sticky: None, node_cursor: 0 }
    }

    /// 按 sticky 优先、轮转次之选择下一个节点；全部不在白名单时拒绝（不静默回退官方）。
    pub fn next_node(&mut self, nodes: &[String]) -> Result<String, String> {
        let allowed: Vec<&String> = nodes
            .iter()
            .filter(|node| self.allowlist.iter().any(|ok| ok == *node))
            .collect();
        if allowed.is_empty() {
            return Err("tab_no_allowlisted_node".into());
        }
        if let Some(sticky) = self.sticky.as_ref() {
            if allowed.iter().any(|node| *node == sticky) {
                return Ok(sticky.clone());
            }
        }
        let chosen = allowed[self.node_cursor % allowed.len()].clone();
        self.node_cursor = self.node_cursor.wrapping_add(1);
        Ok(chosen)
    }

    /// 成功节点置为 sticky；失败则清掉 sticky 以便切到下一个节点。
    pub fn mark_result(&mut self, node: &str, success: bool) {
        if success {
            self.sticky = Some(node.to_string());
        } else if self.sticky.as_deref() == Some(node) {
            self.sticky = None;
        }
    }
}

/// Molten relay 白名单：只允许明确的 Cursor RPC，其余拒绝；不悄悄直连远端。
pub const MOLTEN_RPC_ALLOWLIST: &[&str] = &[
    "/agent.v1.AgentService/RunSSE",
    "/aiserver.v1.BidiService/BidiAppend",
    "/aiserver.v1.BidiService/BidiStream",
    "/aiserver.v1.CheckpointService/",
    "/aiserver.v1.McpService/",
];

#[derive(Debug, Clone)]
pub struct MoltenRelay {
    pub max_concurrency: usize,
    pub timeout_ms: u64,
    pub backoff_base_ms: u64,
    pub max_backoff_ms: u64,
    in_flight: Arc<AtomicUsize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoltenError {
    NotAllowlisted,
    ConcurrencyLimit,
    Timeout,
    Cancelled,
    PatchMismatch,
}

impl MoltenRelay {
    pub fn new(max_concurrency: usize, timeout_ms: u64) -> Self {
        Self {
            max_concurrency,
            timeout_ms,
            backoff_base_ms: 200,
            max_backoff_ms: 5_000,
            in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn allow(path: &str) -> bool {
        let path = path.split('?').next().unwrap_or(path);
        MOLTEN_RPC_ALLOWLIST.iter().any(|prefix| {
            if prefix.ends_with('/') {
                path.starts_with(prefix)
            } else {
                path == *prefix || path.ends_with(prefix)
            }
        })
    }

    /// 进入一次 relay 调用；不在白名单或超过并发上限时返回结构化错误（不回退直连）。
    pub fn acquire(&self, path: &str) -> Result<MoltenGuard, MoltenError> {
        if !Self::allow(path) {
            return Err(MoltenError::NotAllowlisted);
        }
        if self.in_flight.fetch_add(1, Ordering::SeqCst) >= self.max_concurrency {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            return Err(MoltenError::ConcurrencyLimit);
        }
        Ok(MoltenGuard {
            in_flight: Arc::clone(&self.in_flight),
        })
    }

    /// 重连退避：指数增长并封顶。
    pub fn backoff_ms(&self, attempt: u32) -> u64 {
        let shift = attempt.min(16);
        self.backoff_base_ms
            .saturating_mul(1u64 << shift)
            .min(self.max_backoff_ms)
    }

    /// SSH/WSL 远端 Agent Host 的版本补丁校验：不匹配则拒绝进入 relay。
    pub fn verify_patch(local: &str, remote: &str, expected: &str) -> Result<(), MoltenError> {
        if local == expected && remote == expected {
            Ok(())
        } else {
            Err(MoltenError::PatchMismatch)
        }
    }
}

/// RAII guard：释放并发名额。
pub struct MoltenGuard {
    in_flight: Arc<AtomicUsize>,
}

impl Drop for MoltenGuard {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 根据路径与模型选择决定路由；未知/Auto/官方模型一律 `OfficialPassthrough`。
pub fn decide_route(
    path: &str,
    requested_model: Option<&str>,
    tab: &TabMode,
    commit: Option<&CommitConfig>,
    resolve_model: impl Fn(&str) -> Option<(String, String)>,
) -> RouteDecision {
    match features::classify_feature(path) {
        "tab" => RouteDecision::Tab { mode: tab.clone() },
        "commit" => match commit {
            Some(cfg) => RouteDecision::Commit {
                provider_id: cfg.provider_id.clone(),
                model_id: cfg.model_id.clone(),
            },
            None => RouteDecision::OfficialPassthrough,
        },
        "checkpoint" | "mcp" => RouteDecision::AlwaysLocal,
        "molten" if MoltenRelay::allow(path) => RouteDecision::AlwaysLocal,
        _ => match requested_model.filter(|id| !id.eq_ignore_ascii_case("auto")) {
            Some(id) => match resolve_model(id) {
                Some((provider_id, model_id)) => {
                    RouteDecision::ByokModel { provider_id, model_id }
                }
                None => RouteDecision::OfficialPassthrough,
            },
            None => RouteDecision::OfficialPassthrough,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_modes_and_sticky_node() {
        let nodes = vec!["https://a".into(), "https://b".into(), "https://evil".into()];
        let mut relay = TabRelay::new(vec!["https://a".into(), "https://b".into()], 3000);
        let first = relay.next_node(&nodes).unwrap();
        assert_ne!(first, "https://evil");
        relay.mark_result(&first, true);
        assert_eq!(relay.next_node(&nodes).unwrap(), first);
        relay.mark_result(&first, false);
        assert_ne!(relay.next_node(&nodes).unwrap(), first);
        let mut empty = TabRelay::new(vec!["https://c".into()], 3000);
        assert_eq!(empty.next_node(&nodes).unwrap_err(), "tab_no_allowlisted_node");
    }

    #[test]
    fn molten_allowlist_concurrency_backoff_and_patch() {
        assert!(MoltenRelay::allow("/agent.v1.AgentService/RunSSE"));
        assert!(MoltenRelay::allow("/aiserver.v1.McpService/ListTools"));
        assert!(!MoltenRelay::allow("/auth/stripe_profile"));
        let relay = MoltenRelay::new(2, 1000);
        {
            let _a = relay.acquire("/agent.v1.AgentService/RunSSE").unwrap();
            let _b = relay.acquire("/aiserver.v1.BidiService/BidiAppend").unwrap();
            assert_eq!(
                relay.acquire("/agent.v1.AgentService/RunSSE").err(),
                Some(MoltenError::ConcurrencyLimit)
            );
        }
        assert_eq!(relay.backoff_ms(0), 200);
        assert_eq!(relay.backoff_ms(10), 5000);
        assert_eq!(
            MoltenRelay::verify_patch("1", "2", "1"),
            Err(MoltenError::PatchMismatch)
        );
        assert!(MoltenRelay::verify_patch("1", "1", "1").is_ok());
    }

    #[test]
    fn explicit_route_table_never_switches_vendor_implicitly() {
        let tab = TabMode::Official;
        let commit = CommitConfig {
            provider_id: "p-commit".into(),
            model_id: "m-commit".into(),
            prompt_language: "zh-CN".into(),
        };
        let resolve = |id: &str| (id == "sonnet").then(|| ("p1".into(), "sonnet".into()));
        assert_eq!(
            decide_route("/aiserver.v1.CppService/GetCompletion", Some("sonnet"), &tab, Some(&commit), resolve),
            RouteDecision::Tab { mode: TabMode::Official }
        );
        assert_eq!(
            decide_route("/aiserver.v1.CommitService/GenerateCommitMessage", Some("sonnet"), &tab, Some(&commit), resolve),
            RouteDecision::Commit { provider_id: "p-commit".into(), model_id: "m-commit".into() }
        );
        assert_eq!(
            decide_route("/aiserver.v1.CommitService/GenerateCommitMessage", Some("sonnet"), &tab, None, resolve),
            RouteDecision::OfficialPassthrough
        );
        assert_eq!(
            decide_route("/aiserver.v1.CheckpointService/List", Some("sonnet"), &tab, Some(&commit), resolve),
            RouteDecision::AlwaysLocal
        );
        assert_eq!(
            decide_route("/aiserver.v1.BidiService/BidiAppend", Some("auto"), &tab, Some(&commit), resolve),
            RouteDecision::OfficialPassthrough
        );
        assert_eq!(
            decide_route("/aiserver.v1.BidiService/BidiAppend", Some("unknown-model"), &tab, Some(&commit), resolve),
            RouteDecision::OfficialPassthrough
        );
        assert_eq!(
            decide_route("/aiserver.v1.BidiService/BidiAppend", Some("sonnet"), &tab, Some(&commit), resolve),
            RouteDecision::ByokModel { provider_id: "p1".into(), model_id: "sonnet".into() }
        );
    }
}