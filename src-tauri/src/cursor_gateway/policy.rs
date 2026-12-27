//! P3b 功能路由策略：TAB / Commit / Molten / checkpoint / 长会话的显式路由分类，
//! 不把所有 Cursor 请求都转换成 Agent 对话。此处实现纯策略与状态机，供 server 与
//! 配置/UI 复用；正文一律不落盘。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::features;

/// 公共 TAB 中继白名单（与 CRBYOK 内置节点一致）；不在名单里的地址不会进入公共池。
pub const PUBLIC_TAB_SERVICE_URLS: [&str; 3] = [
    "https://tab.caped-bulky-8o.workers.dev",
    "https://tab.1i.ccwu.cc",
    "https://cr-tab.cznova.com",
];

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabNodeHealth {
    pub failures: u32,
    pub last_latency_ms: Option<u64>,
    pub checked_at_ms: u64,
    pub cooldown_until_ms: u64,
}

impl TabNodeHealth {
    pub fn is_cooling(&self, now: u64) -> bool {
        self.cooldown_until_ms > now
    }
}

/// TAB 节点健康与 sticky 状态（落盘在 `cursor-gateway/tab-state.json`，不含请求正文）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabState {
    #[serde(default)]
    pub sticky: Option<String>,
    #[serde(default)]
    pub nodes: BTreeMap<String, TabNodeHealth>,
}

impl TabState {
    fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("cursor-gateway").join("tab-state.json")
    }

    pub fn load(data_dir: &Path) -> Self {
        std::fs::read_to_string(Self::path(data_dir))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        let path = Self::path(data_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let temp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        std::fs::write(&temp, text).map_err(|error| error.to_string())?;
        std::fs::rename(&temp, &path).map_err(|error| error.to_string())
    }

    pub fn mark_success(&mut self, node: &str, latency_ms: u64) {
        self.sticky = Some(node.to_string());
        self.nodes.insert(
            node.to_string(),
            TabNodeHealth {
                failures: 0,
                last_latency_ms: Some(latency_ms),
                checked_at_ms: now_ms(),
                cooldown_until_ms: 0,
            },
        );
    }

    pub fn mark_failure(&mut self, node: &str) {
        if self.sticky.as_deref() == Some(node) {
            self.sticky = None;
        }
        let entry = self.nodes.entry(node.to_string()).or_default();
        entry.failures = entry.failures.saturating_add(1);
        entry.checked_at_ms = now_ms();
        let cooldown = 1_000u64.saturating_mul(1u64 << (entry.failures - 1).min(6)).min(60_000);
        entry.cooldown_until_ms = now_ms().saturating_add(cooldown);
    }

    pub fn mark_probe(&mut self, node: &str, reachable: bool, latency_ms: Option<u64>) {
        if reachable {
            let sticky = self.sticky.clone();
            self.mark_success(node, latency_ms.unwrap_or(0));
            self.sticky = sticky;
        } else {
            self.mark_failure(node);
        }
    }

    /// 选择顺序：sticky > 健康节点 > 冷却中的节点；冷却节点仍保留为最后兜底。
    pub fn order_nodes(&self, nodes: &[String]) -> Vec<String> {
        let now = now_ms();
        let mut ordered: Vec<&String> = nodes.iter().collect();
        ordered.sort_by_key(|node| {
            let health = self.nodes.get(*node);
            let sticky_rank = if self.sticky.as_deref() == Some(node.as_str()) {
                0
            } else {
                1
            };
            let cooling_rank = if health.is_some_and(|item| item.is_cooling(now)) {
                2
            } else {
                0
            };
            let failures = health.map(|item| item.failures).unwrap_or(0);
            (sticky_rank, cooling_rank, failures)
        });
        ordered.into_iter().cloned().collect()
    }

    pub fn is_cooling(&self, node: &str) -> bool {
        self.nodes
            .get(node)
            .is_some_and(|health| health.is_cooling(now_ms()))
    }
}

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

    /// 公共池只接受内置白名单节点（与用户勾选集合取交集）。
    pub fn public_pool(nodes: Vec<String>, timeout_ms: u64) -> Self {
        let allowed = PUBLIC_TAB_SERVICE_URLS
            .iter()
            .map(|value| value.to_string())
            .filter(|url| nodes.is_empty() || nodes.iter().any(|node| node == url))
            .collect();
        Self::new(allowed, timeout_ms)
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
    fn tab_state_orders_sticky_then_healthy_then_cooling_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("cc-switch-tab-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = "https://a.example".to_string();
        let b = "https://b.example".to_string();
        let c = "https://c.example".to_string();
        let mut state = TabState::default();
        state.sticky = Some(b.clone());
        state.nodes.insert(
            a.clone(),
            TabNodeHealth {
                failures: 0,
                last_latency_ms: Some(100),
                checked_at_ms: 0,
                cooldown_until_ms: 0,
            },
        );
        state.nodes.insert(
            b.clone(),
            TabNodeHealth {
                failures: 2,
                last_latency_ms: Some(200),
                checked_at_ms: 0,
                cooldown_until_ms: 0,
            },
        );
        state.nodes.insert(
            c.clone(),
            TabNodeHealth {
                failures: 3,
                last_latency_ms: None,
                checked_at_ms: 0,
                cooldown_until_ms: now_ms() + 60_000,
            },
        );
        let ordered = state.order_nodes(&[a.clone(), b.clone(), c.clone()]);
        assert_eq!(ordered, vec![b.clone(), a.clone(), c.clone()]);
        state.save(&dir).unwrap();
        let loaded = TabState::load(&dir);
        assert_eq!(loaded.sticky.as_deref(), Some(b.as_str()));
        assert!(loaded.is_cooling(&c));
        assert!(!loaded.is_cooling(&a));
        state.mark_success(&a, 42);
        assert_eq!(state.sticky.as_deref(), Some(a.as_str()));
        assert_eq!(state.nodes[&a].failures, 0);
        state.mark_failure(&a);
        assert_eq!(state.sticky, None);
        assert_eq!(state.nodes[&a].failures, 1);
        assert!(state.is_cooling(&a));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn public_tab_pool_only_accepts_builtin_allowlist() {
        let relay = TabRelay::public_pool(Vec::new(), 3_000);
        assert_eq!(relay.allowlist.len(), PUBLIC_TAB_SERVICE_URLS.len());
        let relay = TabRelay::public_pool(
            vec![
                PUBLIC_TAB_SERVICE_URLS[0].to_string(),
                "https://evil.example".to_string(),
            ],
            3_000,
        );
        assert_eq!(relay.allowlist, vec![PUBLIC_TAB_SERVICE_URLS[0].to_string()]);
        let relay = TabRelay::public_pool(vec!["https://evil.example".to_string()], 3_000);
        assert!(relay.allowlist.is_empty());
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