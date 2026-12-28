//! 本地后端：接管后 `*.cursor.sh` 的请求先到这里，命中本地规则的请求由
//! 它直接应答（模型目录、Statsig 开关、BidiAppend/RunSSE），其余原样转发
//! 到真实 Cursor 上游，从而保留官方登录、额度与 marketplace 等功能。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, HeaderValue, Request, Response, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Router;
use bytes::BytesMut;
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use prost::Message;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio::time::sleep;

use super::account_response::{self, AccountCache, RpcKind};
use super::features;
use super::catalog;
use super::config::{ConfigStore, GatewayConfig, ModelConfig, ProviderConfig};
use super::diagnostics::{self, DiagnosticLog, DiagnosticRecord};
use super::proto::{self, agent, aiserver};
use super::run::{self, ChatMessage};
use super::usage;
use super::{is_intercept_host, CURSOR_UPSTREAM};
use crate::app_config::AppType;
use crate::database::Database;
use crate::error::AppError;

pub const UPSTREAM_HEADER: &str = "x-server-upstream-url";
/// MITM 代理在转发前写入：客户端 ↔ 网关这条连接实际使用的协议（`h2` / `http/1.1`）。
pub const CLIENT_PROTOCOL_HEADER: &str = "x-ccswitch-client-protocol";
const MAX_BODY: usize = 64 * 1024 * 1024;
const ROUTE_WAIT_ATTEMPTS: usize = 400;
const ROUTE_WAIT_INTERVAL: Duration = Duration::from_millis(25);
const STALE_SESSION: Duration = Duration::from_secs(600);

// Statsig 门控名：对齐 Cursor 客户端的 agent host 开关。
const AGENT_RETRIES_GATE: &str = "nal_agent_retries";
const LOCAL_LOOP_GATE: &str = "agent_host_local_loop";
const LONG_RUNNING_JOBS_GATE: &str = "long_running_jobs";
const AGENT_STORE_SYNC_GATE: &str = "agent_store_sync_client";
const CURSOR_AGENT_HOST_GATE: &str = "cursor_agent_host";
const DAEMON_NETWORK_RELAY_GATE: &str = "agent_host_daemon_network_relay";
const ENABLED_RULE: &str = "local_enabled";
const DISABLED_RULE: &str = "local_disabled";

pub struct AppState {
    pub config: ConfigStore,
    pub hub: RunHub,
    pub http: reqwest::Client,
    pub upstream: String,
    pub db: Option<Database>,
    pub diagnostics: DiagnosticLog,
    pub data_dir: PathBuf,
    /// Q11(B) 响应层 Free 权益缓存（按 token SHA-256，TTL 5 分钟）。
    pub account_cache: AccountCache,
    /// 脱敏诊断计数（只记次数，不记 token/正文）。
    pub counters: Arc<diagnostics::GatewayCounters>,
    /// P3b 长会话/checkpoint 内存状态（不落盘，进程退出即清空）。
    pub sessions: Arc<super::session::SessionStore>,
    /// Molten 请求 ID 关联与取消级联注册表（只保存在途状态）。
    pub molten_calls: Arc<super::molten::MoltenCallRegistry>,
    /// 仅测试注入：给出时凭据只从这个表读取，不碰进程级内存凭据表，
    /// 避免并行测试互相覆盖凭据造成偶发失败。生产路径保持 `None`。
    pub injected_credentials: Option<HashMap<String, String>>,
    /// 仅测试注入：把上游请求改写到一个本地 mock HTTP 上游（保留方法/路径/头/体）。
    #[cfg(test)]
    pub(crate) test_upstream: Option<String>,
}

impl AppState {
    pub fn new(config: ConfigStore) -> Result<Self, AppError> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                AppError::Config(format!("build Cursor gateway http client: {error}"))
            })?;
        // catalog 路径为 <data_dir>/cursor-gateway/catalog.json。
        let data_dir = config
            .path()
            .parent()
            .and_then(|path| path.parent())
            .map(PathBuf::from)
            .unwrap_or_default();
        let diagnostics = DiagnosticLog::from_data_dir(&data_dir);
        Ok(Self {
            config,
            hub: RunHub::default(),
            http,
            upstream: CURSOR_UPSTREAM.to_string(),
            db: None,
            diagnostics,
            data_dir,
            account_cache: AccountCache::new(),
            counters: Arc::new(diagnostics::GatewayCounters::new()),
            sessions: Arc::new(super::session::SessionStore::default()),
            molten_calls: Arc::new(super::molten::MoltenCallRegistry::new()),
            injected_credentials: None,
            #[cfg(test)]
            test_upstream: None,
        })
    }

    pub fn with_db(mut self, db: Database) -> Self {
        self.db = Some(db);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_test_upstream(mut self, base: impl Into<String>) -> Self {
        self.test_upstream = Some(base.into());
        self
    }

    pub(crate) fn account_enabled(&self) -> bool {
        super::account::is_enabled(&self.data_dir)
    }

    fn network_preference(&self) -> String {
        super::settings::SettingsFiles::from_data_dir(&self.data_dir)
            .ok()
            .map(|files| diagnostics::network_preference(&files))
            .unwrap_or_else(|| "unknown".to_string())
    }

    /// 运行时凭据：先查内存凭据表（由重建目录刷新），缺失时回落到数据库行。
    pub(crate) fn resolve_api_key(&self, provider_id: &str) -> Option<String> {
        if let Some(credentials) = &self.injected_credentials {
            return credentials
                .get(provider_id)
                .filter(|key| !key.trim().is_empty())
                .cloned();
        }
        if let Some(key) = catalog::credential_for(provider_id) {
            if !key.trim().is_empty() {
                return Some(key);
            }
        }
        let db = self.db.as_ref()?;
        let provider = db.get_provider_by_id(provider_id, &AppType::Cursor).ok()??;
        let settings = catalog::parse_settings(&provider.settings_config).ok()?;
        let key = settings.api_key.trim().to_string();
        if key.is_empty() {
            None
        } else {
            Some(key)
        }
    }
}

#[derive(Debug, Clone)]
pub struct LocalRun {
    pub provider: ProviderConfig,
    pub model: ModelConfig,
    pub messages: Vec<ChatMessage>,
    /// 本地工具定义与工作区根目录（接管 Agent 时用于工具循环）。
    pub tools: Vec<super::tools::ToolDefinition>,
    /// Cursor 下发的 MCP 工具定义（由客户端 ExecServer 通道执行）。
    pub mcp_tools: Vec<agent::McpToolDefinition>,
    pub workspace_root: Option<std::path::PathBuf>,
    pub api_key: String,
    pub client_protocol: String,
    pub conversation_id: Option<String>,
    /// 原始 `ConversationStateStructure` bytes：检查点更新原样保留全部客户端字段。
    pub checkpoint_state: Option<Vec<u8>>,
    /// P3c 元数据：功能分类（agent/tab/commit/checkpoint/mcp/molten/other）。
    pub feature: String,
    /// P3c 元数据：窗口类型（ide/agents_window/remote_agent_host/unknown）。
    pub window_type: String,
}

#[derive(Debug, Clone)]
pub enum RouteSnapshot {
    Local(LocalRun),
    Upstream,
}

struct RunEntry {
    route: RouteSnapshot,
    created: Instant,
}

/// 按 BidiAppend 的 request_id 记住这次 Run 走本地供应商还是透传上游。
#[derive(Clone, Default)]
pub struct RunHub {
    inner: Arc<Mutex<HashMap<String, RunEntry>>>,
    /// 已进入 RunSSE 的本地会话：后续 BidiAppend 里的 ExecClientMessage 结果经此转发。
    followups: Arc<Mutex<HashMap<String, (mpsc::UnboundedSender<Vec<u8>>, Instant)>>>,
}

impl RunHub {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, RunEntry>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn prune(map: &mut HashMap<String, RunEntry>) {
        map.retain(|_, entry| entry.created.elapsed() < STALE_SESSION);
    }

    pub fn insert_local(&self, request_id: String, run: LocalRun) {
        let mut map = self.lock();
        Self::prune(&mut map);
        map.insert(
            request_id,
            RunEntry {
                route: RouteSnapshot::Local(run),
                created: Instant::now(),
            },
        );
    }

    pub fn mark_upstream(&self, request_id: String) {
        let mut map = self.lock();
        Self::prune(&mut map);
        map.insert(
            request_id,
            RunEntry {
                route: RouteSnapshot::Upstream,
                created: Instant::now(),
            },
        );
    }

    pub fn lookup(&self, request_id: &str) -> Option<RouteSnapshot> {
        self.lock().get(request_id).map(|entry| entry.route.clone())
    }

    pub fn is_local(&self, request_id: &str) -> bool {
        self.lock()
            .get(request_id)
            .is_some_and(|entry| matches!(entry.route, RouteSnapshot::Local(_)))
    }

    pub fn remove(&self, request_id: &str) {
        self.lock().remove(request_id);
    }

    fn followups_lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, (mpsc::UnboundedSender<Vec<u8>>, Instant)>> {
        self.followups
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// RunSSE 取走本地 Run 时同时挂上后续帧通道，用于 MCP/ExecServer 结果回传。
    pub fn activate_local(
        &self,
        request_id: &str,
    ) -> Option<(LocalRun, mpsc::UnboundedReceiver<Vec<u8>>)> {
        let run = match self.lock().remove(request_id)? {
            RunEntry {
                route: RouteSnapshot::Local(run),
                ..
            } => run,
            other => {
                self.lock().insert(
                    request_id.to_string(),
                    RunEntry {
                        route: other.route,
                        created: other.created,
                    },
                );
                return None;
            }
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let mut followups = self.followups_lock();
        followups.retain(|_, (_, created)| created.elapsed() < STALE_SESSION);
        followups.insert(request_id.to_string(), (tx, Instant::now()));
        Some((run, rx))
    }

    pub fn route_followup(&self, request_id: &str, payload: &[u8]) -> bool {
        let mut followups = self.followups_lock();
        followups.retain(|_, (_, created)| created.elapsed() < STALE_SESSION);
        match followups.get(request_id) {
            Some((tx, _)) => tx.send(payload.to_vec()).is_ok(),
            None => false,
        }
    }

    pub fn finish_active(&self, request_id: &str) {
        self.followups_lock().remove(request_id);
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/aiserver.v1.NetworkService/IsConnected",
            post(is_connected),
        )
        .route(
            "/aiserver.v1.AiService/GetServerConfig",
            post(get_server_config),
        )
        .route(
            "/aiserver.v1.ServerConfigService/GetServerConfig",
            post(get_server_config),
        )
        .route(
            "/aiserver.v1.AiService/AvailableModels",
            post(available_models),
        )
        .route(
            "/agent.v1.AgentService/GetUsableModels",
            post(usable_models),
        )
        .route(
            "/aiserver.v1.AiService/GetUsableModels",
            post(usable_models),
        )
        .route(
            "/agent.v1.AgentService/GetDefaultModelForCli",
            post(default_model_for_cli),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelForCli",
            post(default_model_for_cli),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModel",
            post(default_model),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelNudgeData",
            post(default_model_nudge),
        )
        .route(
            "/aiserver.v1.AnalyticsService/BootstrapStatsig",
            post(bootstrap_statsig),
        )
        .route("/aiserver.v1.BidiService/BidiAppend", post(bidi_append))
        .route("/agent.v1.AgentService/RunSSE", post(run_sse))
        .route("/agent/v1/run", get(agent_run_ws))
        .fallback(dispatch_fallback)
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(state)
}

pub(crate) fn proto_response(body: impl Into<Bytes>) -> Response<Body> {
    let body = body.into();
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    response
}

// ---- 简单本地应答 ----

async fn is_connected() -> Response<Body> {
    proto_response(aiserver::IsConnectedResponse {}.encode_to_vec())
}

async fn get_server_config() -> Response<Body> {
    // HTTP2_CONFIG_UNSPECIFIED = 0：不下发「强制禁用 HTTP/2」。
    // 默认保留 ISO HTTP/2；用户自己在 settings.json 里选择的 HTTP/1.1 仍然有效。
    let response = aiserver::ServerConfigResponse {
        config_version: "ccswitch_cursor_gateway_v2".into(),
        http2_config: 0,
        cli_sandbox_default_enabled: Some(true),
    };
    proto_response(response.encode_to_vec())
}

// ---- 模型目录 ----

fn usable_model(provider: &ProviderConfig, model: &ModelConfig) -> agent::ModelDetails {
    let _ = provider;
    agent::ModelDetails {
        model_id: model.id.clone(),
        thinking_details: Some(agent::ThinkingDetails {}),
        display_model_id: model.id.clone(),
        display_name: model.display().to_string(),
        display_name_short: model.display().to_string(),
        credentials: Some(agent::model_details::Credentials::ApiKeyCredentials(
            agent::ApiKeyCredentials {
                api_key: "ccswitch-local".into(),
                base_url: None,
            },
        )),
    }
}

const MODEL_EFFORTS: [(&str, &str); 5] = [
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra High"),
    ("max", "Max"),
];
const MODEL_CONTEXTS: [(&str, &str); 5] = [
    ("200k", "200K"),
    ("356k", "356K"),
    ("500k", "500K"),
    ("800k", "800K"),
    ("1m", "1M"),
];
const DEFAULT_CONTEXT: &str = "200k";

fn parse_token_count(value: &str) -> Option<u64> {
    let lower = value.trim().to_ascii_lowercase();
    let number = lower.trim_end_matches('k').trim_end_matches('m');
    let parsed: u64 = number.parse().ok()?;
    if lower.ends_with('k') {
        Some(parsed.saturating_mul(1_000))
    } else if lower.ends_with('m') {
        Some(parsed.saturating_mul(1_000_000))
    } else {
        Some(parsed)
    }
}

fn format_token_count(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens % 1_000_000 == 0 {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1_000 && tokens % 1_000 == 0 {
        format!("{}K", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

fn context_options(model: &ModelConfig) -> Vec<(String, String)> {
    let mut options = MODEL_CONTEXTS
        .iter()
        .map(|(value, name)| (value.to_string(), name.to_string()))
        .collect::<Vec<_>>();
    if let Some(tokens) = model.context_window.filter(|value| *value > 0) {
        let duplicate = options
            .iter()
            .any(|(value, _)| parse_token_count(value) == Some(tokens));
        if !duplicate {
            options.push((tokens.to_string(), format!("{} (Custom)", format_token_count(tokens))));
        }
    }
    options
}

fn model_parameter_definitions(
    contexts: &[(String, String)],
    thinking: bool,
) -> Vec<agent::ModelParameterDefinition> {
    let enum_parameter = |values: Vec<agent::EnumParameterValue>| {
        Some(agent::ModelParameterType {
            boolean_parameter: None,
            enum_parameter: Some(agent::EnumParameterDefinition { values }),
        })
    };
    let mut definitions = vec![agent::ModelParameterDefinition {
        id: "context".into(),
        name: "Context".into(),
        markdown_tooltip: Some("Context size used to trigger conversation compaction.".into()),
        parameter_type: enum_parameter(
            contexts
                .iter()
                .map(|(value, display_name)| agent::EnumParameterValue {
                    value: value.clone(),
                    display_name: Some(display_name.clone()),
                    increases_model_cost: None,
                    blocked_by_admin_allowlist: None,
                    markdown_tooltip: None,
                    model_picker_badges: Vec::new(),
                })
                .collect(),
        ),
        is_cycleable_by_hotkey: Some(false),
    }];
    if thinking {
        definitions.push(agent::ModelParameterDefinition {
            id: "reasoning".into(),
            name: "Effort".into(),
            markdown_tooltip: Some("Effort the model uses to generate its response.".into()),
            parameter_type: enum_parameter(
                MODEL_EFFORTS
                    .iter()
                    .map(|(value, display_name)| agent::EnumParameterValue {
                        value: (*value).into(),
                        display_name: Some((*display_name).into()),
                        increases_model_cost: None,
                        blocked_by_admin_allowlist: None,
                        markdown_tooltip: None,
                        model_picker_badges: Vec::new(),
                    })
                    .collect(),
            ),
            is_cycleable_by_hotkey: Some(true),
        });
    }
    definitions.push(agent::ModelParameterDefinition {
        id: "fast".into(),
        name: "Fast".into(),
        markdown_tooltip: Some("Significantly faster but consumes more usage".into()),
        parameter_type: Some(agent::ModelParameterType {
            boolean_parameter: Some(agent::BooleanParameterDefinition {
                values: vec![
                    agent::BooleanParameterValue {
                        value: "false".into(),
                        display_name: None,
                        increases_model_cost: None,
                        default_blocked_in_admin_allowlist: None,
                        hide_from_user_picker_when_admin_blocked: None,
                    },
                    agent::BooleanParameterValue {
                        value: "true".into(),
                        display_name: Some("Fast".into()),
                        increases_model_cost: Some(true),
                        default_blocked_in_admin_allowlist: None,
                        hide_from_user_picker_when_admin_blocked: None,
                    },
                ],
            }),
            enum_parameter: None,
        }),
        is_cycleable_by_hotkey: Some(false),
    });
    definitions
}

/// 转义展示名里的 HTML 特殊字符，避免供应商名破坏 Cursor 的富文本渲染。
fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// 设置 → 可用模型列表展示名：复用 Cursor 模型选择器的蓝色渠道徽章视觉样式，
/// 在经典 IDE 与 Beta Agents Window 的 Markdown/HTML 名称渲染器中统一呈现来源；
/// 选择器与输入框分别读取 `variants[].display_name` 与 `inputbox_short_model_name`，
/// 不在此字段名后追加 `(供应商)`。
fn settings_display_name(display_name: &str, provider_label: &str) -> String {
    let badge = provider_label.trim();
    if badge.is_empty() {
        return display_name.to_owned();
    }
    let name = escape_html(display_name);
    let badge = escape_html(badge);
    format!(
        "{name} <span style=\"display: inline-flex; align-items: center; vertical-align: middle; margin-left: 6px; padding: 1px var(--cursor-spacing-0-75, 4px); border-radius: var(--cursor-radius-xs, 4px); font-size: 10px; line-height: 11px; font-weight: var(--cursor-font-weight-medium, 500); letter-spacing: 0.12px; text-transform: uppercase; background-color: var(--cursor-bg-accent-secondary, color-mix(in srgb, var(--cursor-accent, #3b82f6) 24%, transparent)); color: var(--cursor-text-accent-primary, var(--cursor-accent, #2563eb));\">{badge}</span>"
    )
}

fn model_variants(
    model: &ModelConfig,
    provider: &ProviderConfig,
    contexts: &[(String, String)],
    thinking: bool,
) -> Vec<agent::ModelVariantConfig> {
    let base_name = model.display().to_string();
    let efforts: Vec<Option<(&str, &str)>> = if thinking {
        MODEL_EFFORTS.iter().map(|effort| Some(*effort)).collect()
    } else {
        vec![None]
    };
    let mut variants = Vec::new();
    for (context, context_name) in contexts {
        for effort in &efforts {
            for fast in [false, true] {
                let mut suffix = Vec::new();
                if context != DEFAULT_CONTEXT {
                    suffix.push(context_name.clone());
                }
                if let Some((_, effort_name)) = effort {
                    suffix.push((*effort_name).to_string());
                }
                if fast {
                    suffix.push("Fast".into());
                }
                let suffix_text = suffix.join(" ");
                let display_name = if suffix_text.is_empty() {
                    base_name.clone()
                } else {
                    format!(
                        "{base_name} <span style=\"color: var(--cursor-text-tertiary);\">{suffix_text}</span>"
                    )
                };
                let is_default = context == DEFAULT_CONTEXT
                    && !fast
                    && (*effort).is_none_or(|(value, _)| value == "high");
                let mut parameter_values = vec![agent::ModelParameterValue {
                    id: "context".into(),
                    value: context.clone(),
                }];
                if let Some((effort, _)) = effort {
                    parameter_values.push(agent::ModelParameterValue {
                        id: "reasoning".into(),
                        value: (*effort).into(),
                    });
                }
                parameter_values.push(agent::ModelParameterValue {
                    id: "fast".into(),
                    value: fast.to_string(),
                });
                let legacy_slug = format!(
                    "{}-{}{}{}",
                    model.id,
                    context,
                    effort
                        .map(|(value, _)| format!("-{value}"))
                        .unwrap_or_default(),
                    if fast { "-fast" } else { "" }
                );
                variants.push(agent::ModelVariantConfig {
                    parameter_values,
                    display_name: display_name.clone(),
                    is_max_mode: false,
                    is_default_max_config: is_default.then_some(true),
                    is_default_non_max_config: is_default.then_some(true),
                    tooltip_data: Some(agent::TooltipData {
                        markdown_content: Some(format!(
                            "{} · {} via CC Switch",
                            model.display(),
                            provider.name
                        )),
                    }),
                    tagline: None,
                    display_name_outside_picker: Some(display_name),
                    variant_string_representation: Some(match effort {
                        Some((value, _)) => format!(
                            "{}[context={context},reasoning={value},fast={fast}]",
                            model.id
                        ),
                        None => format!("{}[context={context},fast={fast}]", model.id),
                    }),
                    legacy_slug: Some(legacy_slug),
                });
            }
        }
    }
    variants
}

fn apply_requested_parameters(model: &mut ModelConfig, requested: &agent::RequestedModel) {
    for parameter in &requested.parameters {
        match parameter.id.trim() {
            "reasoning" => {
                let value = parameter.value.trim().to_ascii_lowercase();
                if matches!(value.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
                    model.reasoning_effort = Some(value);
                }
            }
            "context" => {
                if let Some(tokens) = parse_token_count(&parameter.value).filter(|value| *value > 0) {
                    model.context_window = Some(tokens);
                }
            }
            _ => {}
        }
    }
}

fn available_addition(config: &GatewayConfig) -> Vec<u8> {
    let mut model_names = Vec::new();
    let mut models = Vec::new();
    for (provider, model) in config.models() {
        model_names.push(model.id.clone());
        let contexts = context_options(model);
        let thinking = model.capabilities.thinking.unwrap_or(true);
        let variants = model_variants(model, provider, &contexts, thinking);
        let legacy_slugs = variants
            .iter()
            .filter_map(|variant| variant.legacy_slug.clone())
            .collect();
        models.push(agent::AvailableModel {
            name: model.id.clone(),
            default_on: true,
            supports_agent: Some(true),
            degradation_status: Some(0),
            tooltip_data: Some(agent::TooltipData {
                markdown_content: Some(format!(
                    "{} · {} via CC Switch",
                    model.display(),
                    provider.name
                )),
            }),
            // 能力未解析时保持未知（None），不伪装成支持。
            supports_thinking: model.capabilities.thinking,
            supports_images: model.capabilities.images,
            supports_max_mode: Some(true),
            supports_non_max_mode: Some(true),
            context_token_limit: model
                .context_window
                .or(Some(200_000))
                .map(|value| value.min(i32::MAX as u64) as i32),
            client_display_name: Some(settings_display_name(model.display(), &provider.name)),
            tooltip_data_for_max_mode: Some(agent::TooltipData {
                markdown_content: Some(format!(
                    "{} · {} via CC Switch",
                    model.display(),
                    provider.name
                )),
            }),
            is_recommended_for_background_composer: Some(false),
            server_model_name: Some(model.id.clone()),
            supports_plan_mode: Some(true),
            is_user_added: Some(true),
            inputbox_short_model_name: Some(model.display().to_string()),
            supports_sandboxing: Some(true),
            supports_cmd_k: Some(false),
            parameter_definitions: model_parameter_definitions(&contexts, thinking),
            variants,
            is_hidden: Some(false),
            legacy_slugs,
            named_model_section_index: Some(1),
            visible_in_routed_model_view: Some(true),
            vendor_name: Some(provider.name.clone()),
            model_picker_badges: vec![agent::ModelPickerBadge {
                label: provider.name.clone(),
                variant: 1,
                dismiss_on_selection: false,
            }],
        });
    }
    agent::AvailableModelsAddition {
        model_names,
        models,
    }
    .encode_to_vec()
}

fn usable_addition(config: &GatewayConfig) -> Vec<u8> {
    agent::UsableModelsAddition {
        models: config
            .models()
            .into_iter()
            .map(|(provider, model)| usable_model(provider, model))
            .collect(),
    }
    .encode_to_vec()
}

async fn available_models(
    State(state): State<Arc<AppState>>,
    request: Request<Body>,
) -> Response<Body> {
    let config = match state.config.load() {
        Ok(config) => config,
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    };
    let extra = available_addition(&config);
    merge_with_upstream(&state, request, extra).await
}

async fn usable_models(
    State(state): State<Arc<AppState>>,
    request: Request<Body>,
) -> Response<Body> {
    let config = match state.config.load() {
        Ok(config) => config,
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    };
    let extra = usable_addition(&config);
    merge_with_upstream(&state, request, extra).await
}

/// 取上游目录再追加本地模型；上游不可用时只返回本地目录。
async fn merge_with_upstream(
    state: &AppState,
    request: Request<Body>,
    extra: Vec<u8>,
) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let body = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(body) => body,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    match forward_buffered(state, parts, body).await {
        Ok(upstream) if upstream.status.is_success() => merge_unary(upstream, extra),
        _ => proto_response(extra),
    }
}

struct BufferedResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

fn merge_unary(upstream: BufferedResponse, extra: Vec<u8>) -> Response<Body> {
    let (framed, payload) = proto::unary_payload(&upstream.body);
    let mut merged = BytesMut::with_capacity(5 + payload.len() + extra.len());
    if framed {
        merged.extend_from_slice(&[0]);
        merged.extend_from_slice(&((payload.len() + extra.len()) as u32).to_be_bytes());
    }
    merged.extend_from_slice(payload);
    merged.extend_from_slice(&extra);
    let body = merged.freeze();
    let mut headers = upstream.headers;
    headers.remove(header::CONTENT_ENCODING);
    if let Ok(value) = HeaderValue::from_str(&body.len().to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    *response.headers_mut() = headers;
    response
}

async fn default_model_for_cli(State(state): State<Arc<AppState>>) -> Response<Body> {
    let model = state.config.load().ok().and_then(|config| {
        config
            .models()
            .into_iter()
            .next()
            .map(|(provider, model)| usable_model(provider, model))
    });
    proto_response(agent::GetDefaultModelForCliResponse { model }.encode_to_vec())
}

async fn default_model(State(state): State<Arc<AppState>>) -> Response<Body> {
    let model = state
        .config
        .load()
        .ok()
        .and_then(|config| {
            config
                .models()
                .into_iter()
                .next()
                .map(|(_, model)| model.id.clone())
        })
        .unwrap_or_default();
    proto_response(
        agent::DefaultModelResponse {
            thinking_model: model.clone(),
            model,
            max_mode: false,
            next_default_set_date: String::new(),
        }
        .encode_to_vec(),
    )
}

async fn default_model_nudge(State(state): State<Arc<AppState>>) -> Response<Body> {
    let models = state
        .config
        .load()
        .map(|config| {
            config
                .models()
                .into_iter()
                .map(|(_, model)| model.id.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    proto_response(
        agent::DefaultModelNudgeDataResponse {
            nudge_date: "0".into(),
            should_default_switch_on_new_chat: false,
            models_with_no_default_switch: models,
            conversion_model_override: String::new(),
        }
        .encode_to_vec(),
    )
}

// ---- Statsig：让客户端走本地 agent loop 而不是云端 agent ----

async fn bootstrap_statsig(
    State(state): State<Arc<AppState>>,
    request: Request<Body>,
) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let body = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(body) => body,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    if let Ok(upstream) = forward_buffered(&state, parts, body).await {
        if upstream.status.is_success() {
            if let Ok(patched) = patch_statsig(upstream) {
                return patched;
            }
        }
    }
    local_statsig()
}

fn patch_statsig(upstream: BufferedResponse) -> Result<Response<Body>, AppError> {
    let (framed, payload) = proto::unary_payload(&upstream.body);
    if framed && upstream.body.first() != Some(&0) {
        return Err(AppError::Config("compressed Statsig frame".into()));
    }
    let mut message = aiserver::BootstrapStatsigResponse::decode(payload)
        .map_err(|error| AppError::Config(format!("decode Statsig bootstrap: {error}")))?;
    let mut config: Value = serde_json::from_str(&message.config)
        .map_err(|error| AppError::Config(format!("parse Statsig config: {error}")))?;
    apply_statsig_overrides(&mut config)?;
    message.config = config.to_string();
    let encoded = message.encode_to_vec();
    let body = if framed {
        let mut out = BytesMut::with_capacity(5 + encoded.len());
        out.extend_from_slice(&[0]);
        out.extend_from_slice(&(encoded.len() as u32).to_be_bytes());
        out.extend_from_slice(&encoded);
        out.freeze()
    } else {
        Bytes::from(encoded)
    };
    let mut headers = upstream.headers;
    headers.remove(header::CONTENT_ENCODING);
    if let Ok(value) = HeaderValue::from_str(&body.len().to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    *response.headers_mut() = headers;
    Ok(response)
}

fn local_statsig() -> Response<Body> {
    let generated_at_ms = Utc::now().timestamp_millis().max(0) as u64;
    let mut config = json!({
        "feature_gates": {},
        "dynamic_configs": {},
        "layer_configs": {},
        "user": { "userID": "ccswitch_local", "customIDs": { "localUserID": "ccswitch_local" } },
        "has_updates": true,
        "hash_used": "djb2",
        "sdkParams": { "stableID": "ccswitch_local", "disableDiagnosticsLogging": true },
        "time": generated_at_ms,
    });
    if apply_statsig_overrides(&mut config).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let message = aiserver::BootstrapStatsigResponse {
        config: config.to_string(),
        generated_at_ms,
    };
    proto_response(message.encode_to_vec())
}

fn apply_statsig_overrides(config: &mut Value) -> Result<(), AppError> {
    for (name, value) in [
        (AGENT_RETRIES_GATE, true),
        (LONG_RUNNING_JOBS_GATE, true),
        (AGENT_STORE_SYNC_GATE, true),
        (CURSOR_AGENT_HOST_GATE, true),
        (DAEMON_NETWORK_RELAY_GATE, true),
        (LOCAL_LOOP_GATE, false),
    ] {
        set_gate(config, name, value)?;
    }
    Ok(())
}

fn set_gate(config: &mut Value, name: &str, value: bool) -> Result<(), AppError> {
    let gate_key = statsig_key(config, name);
    let root = config
        .as_object_mut()
        .ok_or_else(|| AppError::Config("Statsig bootstrap config must be an object".into()))?;
    let gates = root
        .entry("feature_gates")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| AppError::Config("Statsig feature_gates must be an object".into()))?;
    // 不同版本客户端分别按原名与哈希键查找，两个都写。
    gates.insert(gate_key.clone(), gate_value(&gate_key, value));
    if gate_key != name {
        gates.insert(name.to_string(), gate_value(name, value));
    }
    Ok(())
}

fn statsig_key(config: &Value, name: &str) -> String {
    match config.get("hash_used").and_then(Value::as_str) {
        Some("none") => name.to_string(),
        Some("sha256") => {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(name.as_bytes()))
        }
        Some("djb2") | None => djb2(name),
        _ => name.to_string(),
    }
}

/// Statsig 前端的 djb2：seed 0，`h = h * 31 + code_unit`，输出无符号 32 位十进制。
fn djb2(value: &str) -> String {
    value
        .encode_utf16()
        .fold(0u32, |hash, unit| {
            hash.wrapping_mul(31).wrapping_add(u32::from(unit))
        })
        .to_string()
}

fn gate_value(name: &str, value: bool) -> Value {
    let rule = if value { ENABLED_RULE } else { DISABLED_RULE };
    json!({
        "name": name,
        "value": value,
        "rule_id": rule,
        "ruleID": rule,
        "group_name": rule,
        "groupName": rule,
        "secondary_exposures": [],
        "secondaryExposures": [],
        "undelegated_secondary_exposures": [],
        "undelegatedSecondaryExposures": [],
        "is_device_based": false,
        "isDeviceBased": false,
        "id_type": "userID",
        "idType": "userID",
    })
}

// ---- BidiAppend / RunSSE ----

enum BidiDecision {
    Local,
    Forward,
}

async fn bidi_append(State(state): State<Arc<AppState>>, request: Request<Body>) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let client_protocol = parts
        .headers
        .get(CLIENT_PROTOCOL_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("unknown")
        .to_string();
    let window_type = window_type_from_headers(parts.headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()));
    let bytes = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    match route_bidi(&state, &bytes, &client_protocol, &window_type) {
        Ok(BidiDecision::Local) => proto_response(aiserver::BidiAppendResponse {}.encode_to_vec()),
        Ok(BidiDecision::Forward) => {
            let rebuilt = Request::from_parts(parts, Body::from(bytes));
            forward_response(&state, rebuilt).await
        }
        Err(error) => (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    }
}

enum LocalRunResolution {
    Ready(LocalRun),
    MissingCredentials {
        provider: ProviderConfig,
        model: ModelConfig,
    },
    Unmanaged,
}

/// 按显式模型 ID 解析本地供应商/模型；未知模型、Auto 与官方模型一律归 `Unmanaged`，
/// 并由调用方走官方透传（不隐式换供应商）。
fn resolve_local_run(
    state: &AppState,
    run: &agent::AgentRunRequest,
    client_protocol: &str,
    window_type: &str,
    checkpoint_state: Option<Vec<u8>>,
) -> Result<LocalRunResolution, AppError> {
    let model_id = run
        .requested_model
        .as_ref()
        .map(|model| model.model_id.as_str())
        .filter(|id| !id.is_empty())
        .or_else(|| {
            run.model_details
                .as_ref()
                .map(|model| model.model_id.as_str())
                .filter(|id| !id.is_empty())
        });
    let Some(model_id) = model_id else {
        return Ok(LocalRunResolution::Unmanaged);
    };
    let config = state.config.load()?;
    let Some((provider, model)) = config.find_model(model_id) else {
        return Ok(LocalRunResolution::Unmanaged);
    };
    let mut model = model.clone();
    if let Some(requested) = run.requested_model.as_ref() {
        apply_requested_parameters(&mut model, requested);
    }
    let Some(api_key) = state.resolve_api_key(&provider.id) else {
        return Ok(LocalRunResolution::MissingCredentials {
            provider: provider.clone(),
            model,
        });
    };
    Ok(LocalRunResolution::Ready(LocalRun {
        provider: provider.clone(),
        model: model.clone(),
        messages: run::build_messages(run),
        tools: run::tool_definitions_for(run),
        mcp_tools: run
            .mcp_tools
            .as_ref()
            .map(|tools| tools.mcp_tools.clone())
            .unwrap_or_default(),
        workspace_root: run::workspace_root_for(run),
        api_key,
        client_protocol: client_protocol.to_string(),
        conversation_id: run.conversation_id.clone(),
        checkpoint_state,
        feature: "agent".to_string(),
        window_type: window_type.to_string(),
    }))
}

fn route_bidi(
    state: &AppState,
    body: &[u8],
    client_protocol: &str,
    window_type: &str,
) -> Result<BidiDecision, AppError> {
    let request: aiserver::BidiAppendRequest = proto::decode_unary(body)?;
    let request_id = request
        .request_id
        .as_ref()
        .map(|id| id.request_id.as_str())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AppError::Config("BidiAppend request_id is required".into()))?
        .to_string();
    let payload = if !request.data_binary.is_empty() {
        request.data_binary.clone()
    } else if !request.data.is_empty() {
        proto::hex_decode(&request.data)?
    } else {
        return Err(AppError::Config(
            "BidiAppend contains no AgentClientMessage".into(),
        ));
    };
    let message = agent::AgentClientMessage::decode(payload.as_slice())
        .map_err(|error| AppError::Config(format!("decode AgentClientMessage: {error}")))?;
    let checkpoint_state = proto::extract_len_field(&payload, 1)
        .and_then(|run_request| proto::extract_len_field(&run_request, 1));
    let Some(agent::agent_client_message::Message::RunRequest(run)) = message.message else {
        // 后续帧（心跳、MCP/Exec 结果等）：先交给已激活的本地会话；其余本地会话内部消化。
        if state
            .hub
            .route_followup(&request_id, payload.as_slice())
        {
            return Ok(BidiDecision::Local);
        }
        return Ok(if state.hub.is_local(&request_id) {
            BidiDecision::Local
        } else {
            BidiDecision::Forward
        });
    };
    match resolve_local_run(
        state,
        &run,
        client_protocol,
        window_type,
        checkpoint_state,
    )? {
        LocalRunResolution::Ready(local_run) => {
            state.hub.insert_local(request_id, local_run);
            Ok(BidiDecision::Local)
        }
        LocalRunResolution::MissingCredentials { provider, model } => {
            let mut record = DiagnosticRecord::new("chat", "missing_credentials");
            record.request_source = "cursor_official".into();
            record.provider_id = Some(provider.id.clone());
            record.provider_name = Some(provider.name.clone());
            record.protocol = Some(provider.protocol.as_str().to_string());
            record.model_id = Some(model.id.clone());
            record.upstream_model = Some(model.upstream_model.clone());
            record.client_protocol = client_protocol.to_string();
            record.error_kind = Some("missing_credentials".into());
            record.detail = Some("provider credential is missing; request forwarded to Cursor upstream".into());
            state.diagnostics.append(&record);
            state.hub.mark_upstream(request_id);
            Ok(BidiDecision::Forward)
        }
        LocalRunResolution::Unmanaged => {
            state.hub.mark_upstream(request_id);
            Ok(BidiDecision::Forward)
        }
    }
}

async fn run_sse(State(state): State<Arc<AppState>>, request: Request<Body>) -> Response<Body> {
    let path = request.uri().path().to_string();
    let (parts, body) = request.into_parts();
    let user_agent = parts
        .headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string());
    let client_protocol = parts
        .headers
        .get(CLIENT_PROTOCOL_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("unknown")
        .to_string();
    let bytes = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    let id: aiserver::BidiRequestId = match proto::decode_unary(&bytes) {
        Ok(id) => id,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    let mut route = None;
    for _ in 0..ROUTE_WAIT_ATTEMPTS {
        if let Some(found) = state.hub.lookup(&id.request_id) {
            route = Some(found);
            break;
        }
        sleep(ROUTE_WAIT_INTERVAL).await;
    }
    let local = match route {
        Some(RouteSnapshot::Local(_)) => state.hub.activate_local(&id.request_id),
        _ => None,
    };
    if let Some((run, followup_rx)) = local {
        return local_run_response(Arc::clone(&state), run, id.request_id.clone(), followup_rx);
    }
    {
        // 上游会话，或等不到对应的 BidiAppend：交回真实上游处理。
        {
            let mut record = DiagnosticRecord::new("client_request", "ok");
            let feature = features::classify_feature(&path);
            let window_type = features::classify_window(&path, user_agent.as_deref());
            record.request_source = "cursor_official".into();
            record.client_protocol = client_protocol.clone();
            if window_type != "unknown" {
                record.window_kind = window_type.to_string();
            }
            record.network_preference = state.network_preference();
            record.detail = Some("forwarded to Cursor upstream (official model or unmanaged session)".into());
            state.diagnostics.append(&record);
            let started = std::time::Instant::now();
            let rebuilt = Request::from_parts(parts, Body::from(bytes));
            let response = forward_response(&state, rebuilt).await;
            let status = response.status().as_u16();
            if let Some(db) = state.db.as_ref() {
                usage::record_official_passthrough(
                    db,
                    &id.request_id,
                    &client_protocol,
                    feature,
                    window_type,
                    status,
                    started.elapsed().as_millis() as u64,
                );
            }
            response
        }
    }
}

/// 由 User-Agent 等显式信号推导窗口类型（无法判断时 `unknown`，不臆测 IDE）。
fn window_type_from_headers(user_agent: Option<&str>) -> String {
    features::classify_window("/aiserver.v1.BidiService/BidiAppend", user_agent).to_string()
}

fn local_run_response(
    state: Arc<AppState>,
    run: LocalRun,
    request_id: String,
    followup_rx: mpsc::UnboundedReceiver<Vec<u8>>,
) -> Response<Body> {
    let (tx, mut rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    let http = state.http.clone();
    let hub = state.hub.clone();
    let network_preference = state.network_preference();
    tokio::spawn(async move {
        let report =
            run::drive_local_run(
                &http,
                &run.provider,
                &run.model,
                &run.api_key,
                &run.messages,
                &run.tools,
                &run.mcp_tools,
                run.workspace_root.as_deref(),
                run.checkpoint_state.as_deref(),
                Some(followup_rx),
                tx,
            )
            .await;
        hub.finish_active(&request_id);
        finalize_local_run(&state, &run, &request_id, &report, network_preference);
    });
    let stream = async_stream::stream! {
        while let Some(item) = rx.recv().await {
            yield item;
        }
    };
    let mut response = Response::new(Body::from_stream(stream));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert("connect-protocol-version", HeaderValue::from_static("1"));
    response
}

/// 本地 Run 结束后的统一收尾：脱敏诊断 + 复用 CCS `proxy_request_logs` 用量记录 +
/// 内存长会话（不落盘对话正文）。HTTP Connect 流与 `/agent/v1/run` WebSocket 共用。
fn finalize_local_run(
    state: &AppState,
    run: &LocalRun,
    request_id: &str,
    report: &run::RunReport,
    network_preference: String,
) {
    let outcome = report.outcome.as_ref();
    let result = if report.cancelled {
        "cancelled"
    } else if report.error.is_some() {
        "error"
    } else {
        "ok"
    };
    let mut record = DiagnosticRecord::new("client_request", result);
    record.provider_id = Some(run.provider.id.clone());
    record.provider_name = Some(run.provider.name.clone());
    record.protocol = Some(run.provider.protocol.as_str().to_string());
    record.model_id = Some(run.model.id.clone());
    record.upstream_model = Some(run.model.upstream_model.clone());
    record.network_preference = network_preference;
    record.upstream_protocol = outcome
        .and_then(|value| value.upstream_protocol.clone())
        .unwrap_or_else(|| "unknown".to_string());
    record.client_protocol = run.client_protocol.clone();
    record.request_source = "byok".into();
    record.error_kind = report.error.as_ref().map(|error| error.kind.to_string());
    record.http_status = Some(report.status_code());
    record.input_tokens = outcome.and_then(|value| value.input_tokens);
    record.output_tokens = outcome.and_then(|value| value.output_tokens);
    record.cache_read_tokens = outcome.and_then(|value| value.cache_read_tokens);
    record.cache_creation_tokens = outcome.and_then(|value| value.cache_creation_tokens);
    record.duration_ms = Some(report.duration_ms);
    record.detail = report
        .error
        .as_ref()
        .map(|error| diagnostics::redact_detail(&error.message));
    state.diagnostics.append(&record);
    if let Some(db) = &state.db {
        usage::record_client_request(db, run, report, request_id);
    }
    if let Some(conv) = run.conversation_id.as_deref() {
        // 长会话状态只保存在内存：记录本轮用户输入/最终回答并自动压缩 + checkpoint。
        let user_text = run
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.text_content())
            .unwrap_or_default();
        let user_text: String = user_text.chars().take(4_000).collect();
        let reply_text: String = report.final_text.chars().take(8_000).collect();
        if !user_text.is_empty() {
            state.sessions.record_turn(conv, "user", &user_text);
        }
        if !reply_text.is_empty() {
            state.sessions.record_turn(conv, "assistant", &reply_text);
        }
        state.sessions.with_session(conv, |session| {
            if session.turns.len() >= 120 {
                session.save_checkpoint("auto");
                session.compact(40);
            }
        });
    }
}

// ---- /agent/v1/run WebSocket（Cursor 3.36.4 新版 Agent 传输） ----

const AGENT_WS_PROTOCOL_RUN: &str = "cursor-agent-v1";
const AGENT_WS_PROTOCOL_PRECONNECT: &str = "cursor-agent-preconnect-v1";

enum WsOut {
    Frame(Bytes),
    Finished { request_id: String },
}

struct PendingWsRun {
    identity: proto::agent_ws::AgentWebSocketRunIdentity,
    headers: Vec<proto::agent_ws::AgentWebSocketHeader>,
}

struct ActiveWsRun {
    run_id: String,
    request_id: String,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

async fn agent_run_ws(
    State(state): State<Arc<AppState>>,
    handshake_headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response<Body> {
    state.counters.record_agent_v1_run();
    ws.protocols([AGENT_WS_PROTOCOL_RUN, AGENT_WS_PROTOCOL_PRECONNECT])
        .max_message_size(MAX_BODY)
        .on_upgrade(move |socket| async move {
            state.counters.record_agent_v1_run_upgrade();
            let mut record = DiagnosticRecord::new("agent_ws_upgrade", "ok");
            record.request_source = "local".into();
            record.detail = Some("GET /agent/v1/run WebSocket upgraded (payload not logged)".into());
            state.diagnostics.append(&record);
            handle_agent_ws(state, socket, handshake_headers).await;
        })
}

fn ws_server_frame(frame: proto::agent_ws::AgentWebSocketServerFrame) -> Bytes {
    Bytes::from(frame.encode_to_vec())
}

fn ws_send(out_tx: &mpsc::UnboundedSender<WsOut>, frame: proto::agent_ws::AgentWebSocketServerFrame) {
    let _ = out_tx.send(WsOut::Frame(ws_server_frame(frame)));
}

fn ws_hello_frame() -> proto::agent_ws::AgentWebSocketServerFrame {
    use proto::agent_ws::*;
    let hello = AgentWebSocketHello {
        protocol_version: PROTOCOL_V1,
    };
    AgentWebSocketServerFrame {
        frame: Some(
            proto::agent_ws::agent_web_socket_server_frame::Frame::Hello(hello),
        ),
    }
}

fn ws_reject_frame(
    identity: proto::agent_ws::AgentWebSocketRunIdentity,
    code: i32,
    message: &str,
) -> proto::agent_ws::AgentWebSocketServerFrame {
    use proto::agent_ws::*;
    AgentWebSocketServerFrame {
        frame: Some(
            proto::agent_ws::agent_web_socket_server_frame::Frame::RunRejected(AgentWebSocketRunRejected {
                identity: Some(identity),
                error: Some(AgentWebSocketConnectError {
                    code,
                    raw_message: message.to_string(),
                    metadata: Vec::new(),
                    details: Vec::new(),
                }),
            }),
        ),
    }
}

fn ws_run_end_frame(
    identity: proto::agent_ws::AgentWebSocketRunIdentity,
    error: Option<proto::agent_ws::AgentWebSocketConnectError>,
) -> proto::agent_ws::AgentWebSocketServerFrame {
    use proto::agent_ws::*;
    AgentWebSocketServerFrame {
        frame: Some(
            proto::agent_ws::agent_web_socket_server_frame::Frame::RunEnd(AgentWebSocketRunEnd {
                identity: Some(identity),
                trailers: Vec::new(),
                error,
            }),
        ),
    }
}

fn ws_header_value(
    headers: &[proto::agent_ws::AgentWebSocketHeader],
    name: &str,
) -> Option<String> {
    headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case(name))
        .map(|header| header.value.clone())
}

fn split_connect_frame(bytes: &[u8]) -> Option<(u8, &[u8])> {
    if bytes.len() < 5 {
        return None;
    }
    let flags = bytes[0];
    let len = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
    if bytes.len() < 5 + len {
        return None;
    }
    Some((flags, &bytes[5..5 + len]))
}

fn ws_connect_code(name: &str) -> i32 {
    use proto::agent_ws::*;
    match name.to_ascii_lowercase().as_str() {
        "cancelled" | "canceled" => CODE_CANCELED,
        "unknown" => CODE_UNKNOWN,
        "invalid_argument" => CODE_INVALID_ARGUMENT,
        "deadline_exceeded" => CODE_DEADLINE_EXCEEDED,
        "not_found" => CODE_NOT_FOUND,
        "already_exists" => CODE_ALREADY_EXISTS,
        "permission_denied" => CODE_PERMISSION_DENIED,
        "resource_exhausted" => CODE_RESOURCE_EXHAUSTED,
        "failed_precondition" => CODE_FAILED_PRECONDITION,
        "aborted" => CODE_ABORTED,
        "out_of_range" => CODE_OUT_OF_RANGE,
        "unimplemented" => CODE_UNIMPLEMENTED,
        "unavailable" => CODE_UNAVAILABLE,
        "data_loss" => CODE_DATA_LOSS,
        "unauthenticated" => CODE_UNAUTHENTICATED,
        _ => CODE_INTERNAL,
    }
}

fn ws_error_from_end_stream(payload: &[u8]) -> Option<proto::agent_ws::AgentWebSocketConnectError> {
    use proto::agent_ws::*;
    let value: Value = serde_json::from_slice(payload).ok()?;
    let error = value.get("error")?;
    let code_name = error.get("code").and_then(Value::as_str).unwrap_or("internal");
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("local run failed")
        .to_string();
    Some(AgentWebSocketConnectError {
        code: ws_connect_code(code_name),
        raw_message: message,
        metadata: Vec::new(),
        details: Vec::new(),
    })
}

async fn handle_agent_ws(state: Arc<AppState>, socket: WebSocket, handshake_headers: HeaderMap) {
    use proto::agent_ws::*;

    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<WsOut>();
    let client_protocol = handshake_headers
        .get(CLIENT_PROTOCOL_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("http/1.1")
        .to_string();
    let handshake_ua = handshake_headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string());
    let mut hello_received = false;
    let mut pending: Option<PendingWsRun> = None;
    let mut active: Option<ActiveWsRun> = None;

    loop {
        tokio::select! {
            incoming = stream.next() => {
                let Some(item) = incoming else { break; };
                let Ok(message) = item else { break; };
                let payload = match message {
                    WsMessage::Binary(bytes) => bytes,
                    WsMessage::Close(_) => break,
                    WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Text(_) => continue,
                };
                let Ok(client_frame) = AgentWebSocketClientFrame::decode(payload.as_ref()) else {
                    continue;
                };
                match client_frame.frame {
                    Some(agent_web_socket_client_frame::Frame::Hello(hello)) => {
                        if hello.protocol_version != PROTOCOL_V1 {
                            let _ = sink.send(WsMessage::Close(None)).await;
                            break;
                        }
                        hello_received = true;
                        ws_send(&out_tx, ws_hello_frame());
                    }
                    Some(agent_web_socket_client_frame::Frame::RunStart(start)) => {
                        let Some(identity) = start.identity else { continue; };
                        if !hello_received
                            || identity.run_id.is_empty()
                            || identity.request_id.is_empty()
                        {
                            ws_send(
                                &out_tx,
                                ws_reject_frame(
                                    identity,
                                    CODE_FAILED_PRECONDITION,
                                    "Agent WebSocket run_start before hello or missing identity",
                                ),
                            );
                            continue;
                        }
                        if active.is_some() {
                            ws_send(
                                &out_tx,
                                ws_reject_frame(
                                    identity,
                                    CODE_FAILED_PRECONDITION,
                                    "another run is active on this WebSocket",
                                ),
                            );
                            continue;
                        }
                        pending = Some(PendingWsRun {
                            identity,
                            headers: start.headers,
                        });
                    }
                    Some(agent_web_socket_client_frame::Frame::ClientMessage(message)) => {
                        if let Some(pending_run) = pending.as_ref() {
                            if message.run_id != pending_run.identity.run_id {
                                continue;
                            }
                            let pending_run = pending.take().expect("pending run checked");
                            if message.sequence != 0 {
                                ws_send(
                                    &out_tx,
                                    ws_reject_frame(
                                        pending_run.identity,
                                        CODE_INVALID_ARGUMENT,
                                        "first Agent WebSocket client message must have sequence 0",
                                    ),
                                );
                                continue;
                            }
                            start_ws_run(
                                &state,
                                &out_tx,
                                pending_run,
                                message.message,
                                &handshake_ua,
                                &client_protocol,
                                &mut active,
                            );
                            continue;
                        }
                        if let Some(current) = active.as_ref() {
                            if current.run_id == message.run_id {
                                let _ = state
                                    .hub
                                    .route_followup(&current.request_id, &message.message);
                            }
                        }
                    }
                    Some(agent_web_socket_client_frame::Frame::HalfClose(half_close)) => {
                        // 本地 Run 不需要半关闭信号；保持连接以便接收后续客户端消息。
                        let _ = half_close;
                    }
                    Some(agent_web_socket_client_frame::Frame::CancelRun(cancel)) => {
                        if let Some(current) = active.as_mut() {
                            if current.run_id == cancel.run_id {
                                if let Some(signal) = current.cancel.take() {
                                    let _ = signal.send(());
                                }
                            }
                        } else if let Some(pending_run) = pending.take() {
                            if pending_run.identity.run_id == cancel.run_id {
                                ws_send(
                                    &out_tx,
                                    ws_reject_frame(
                                        pending_run.identity,
                                        CODE_CANCELED,
                                        "run cancelled before start",
                                    ),
                                );
                            } else {
                                pending = Some(pending_run);
                            }
                        }
                    }
                    None => {}
                }
            }
            outgoing = out_rx.recv() => {
                match outgoing {
                    Some(WsOut::Frame(bytes)) => {
                        if sink.send(WsMessage::Binary(bytes.to_vec())).await.is_err() {
                            break;
                        }
                    }
                    Some(WsOut::Finished { request_id }) => {
                        if active.as_ref().is_some_and(|current| current.request_id == request_id) {
                            active = None;
                        }
                    }
                    None => {}
                }
            }
        }
    }

    if let Some(current) = active.take() {
        current.task.abort();
        state.hub.finish_active(&current.request_id);
        state.hub.remove(&current.request_id);
    }
}

#[allow(clippy::too_many_arguments)]
fn start_ws_run(
    state: &Arc<AppState>,
    out_tx: &mpsc::UnboundedSender<WsOut>,
    pending: PendingWsRun,
    first_message: Vec<u8>,
    handshake_ua: &Option<String>,
    client_protocol: &str,
    active: &mut Option<ActiveWsRun>,
) {
    use proto::agent_ws::*;

    let identity = pending.identity;
    let message = match agent::AgentClientMessage::decode(first_message.as_slice()) {
        Ok(message) => message,
        Err(_) => {
            ws_send(
                out_tx,
                ws_reject_frame(
                    identity,
                    CODE_INVALID_ARGUMENT,
                    "decode AgentClientMessage failed",
                ),
            );
            return;
        }
    };
    let Some(agent::agent_client_message::Message::RunRequest(run_request)) = message.message else {
        ws_send(
            out_tx,
            ws_reject_frame(
                identity,
                CODE_INVALID_ARGUMENT,
                "first Agent WebSocket client message must be RunRequest",
            ),
        );
        return;
    };
    let window_ua = ws_header_value(&pending.headers, "user-agent").or_else(|| handshake_ua.clone());
    let window_type =
        features::classify_window("/agent/v1/run", window_ua.as_deref()).to_string();
    let checkpoint_state = proto::extract_len_field(&first_message, 1)
        .and_then(|run_request| proto::extract_len_field(&run_request, 1));
    let resolution = match resolve_local_run(
        state,
        &run_request,
        client_protocol,
        &window_type,
        checkpoint_state,
    ) {
        Ok(resolution) => resolution,
        Err(error) => {
            ws_send(
                out_tx,
                ws_reject_frame(
                    identity,
                    CODE_INTERNAL,
                    &diagnostics::redact_detail(&error.to_string()),
                ),
            );
            return;
        }
    };
    let run = match resolution {
        LocalRunResolution::Ready(run) => run,
        LocalRunResolution::MissingCredentials { .. } => {
            ws_send(
                out_tx,
                ws_reject_frame(
                    identity,
                    CODE_FAILED_PRECONDITION,
                    "provider credential is missing; falling back to HTTP transport",
                ),
            );
            return;
        }
        LocalRunResolution::Unmanaged => {
            ws_send(
                out_tx,
                ws_reject_frame(
                    identity,
                    CODE_UNIMPLEMENTED,
                    "not a local model run; falling back to HTTP transport",
                ),
            );
            return;
        }
    };

    let request_id = identity.request_id.clone();
    state.hub.insert_local(request_id.clone(), run);
    let Some((run, followup_rx)) = state.hub.activate_local(&request_id) else {
        ws_send(
            out_tx,
            ws_reject_frame(
                identity,
                CODE_INTERNAL,
                "local run could not be activated",
            ),
        );
        return;
    };
    let accepted = AgentWebSocketServerFrame {
        frame: Some(agent_web_socket_server_frame::Frame::RunAccepted(
            AgentWebSocketRunAccepted {
                identity: Some(identity.clone()),
                headers: Vec::new(),
            },
        )),
    };
    ws_send(out_tx, accepted);

    let (frame_tx, mut frame_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let state_for_task = Arc::clone(state);
    let out_tx_for_task = out_tx.clone();
    let identity_for_task = identity.clone();
    let run_id = identity.run_id.clone();
    let request_id_for_task = request_id.clone();
    let task = tokio::spawn(async move {
        let started = Instant::now();
        let network_preference = state_for_task.network_preference();
        let end_sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let run_fut = run::drive_local_run(
            &state_for_task.http,
            &run.provider,
            &run.model,
            &run.api_key,
            &run.messages,
            &run.tools,
            &run.mcp_tools,
            run.workspace_root.as_deref(),
            run.checkpoint_state.as_deref(),
            Some(followup_rx),
            frame_tx,
        );
        let convert_fut = async {
            let mut sequence = 0i64;
            while let Some(item) = frame_rx.recv().await {
                let bytes = match item {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        if !end_sent.swap(true, std::sync::atomic::Ordering::AcqRel) {
                            ws_send(
                                &out_tx_for_task,
                                ws_run_end_frame(
                                    identity_for_task.clone(),
                                    Some(AgentWebSocketConnectError {
                                        code: CODE_INTERNAL,
                                        raw_message: format!("local run stream error: {error}"),
                                        metadata: Vec::new(),
                                        details: Vec::new(),
                                    }),
                                ),
                            );
                        }
                        break;
                    }
                };
                let Some((flags, payload)) = split_connect_frame(&bytes) else {
                    continue;
                };
                if flags & proto::END_STREAM_FLAG != 0 {
                    if !end_sent.swap(true, std::sync::atomic::Ordering::AcqRel) {
                        ws_send(
                            &out_tx_for_task,
                            ws_run_end_frame(identity_for_task.clone(), ws_error_from_end_stream(payload)),
                        );
                    }
                    break;
                }
                let frame = AgentWebSocketServerFrame {
                    frame: Some(agent_web_socket_server_frame::Frame::ServerMessage(
                        AgentWebSocketServerMessage {
                            run_id: run_id.clone(),
                            sequence,
                            message: payload.to_vec(),
                        },
                    )),
                };
                sequence += 1;
                if out_tx_for_task
                    .send(WsOut::Frame(ws_server_frame(frame)))
                    .is_err()
                {
                    break;
                }
            }
        };
        let joined = async { tokio::join!(run_fut, convert_fut) };
        tokio::pin!(joined);
        let mut report: Option<run::RunReport> = None;
        let mut cancelled = false;
        tokio::select! {
            (finished, _) = &mut joined => {
                report = Some(finished);
            }
            _ = &mut cancel_rx => {
                cancelled = true;
                report = Some(run::RunReport {
                    outcome: None,
                    error: Some(super::adapters::AdapterError::cancelled()),
                    duration_ms: started.elapsed().as_millis() as u64,
                    first_token_ms: None,
                    cancelled: true,
                    final_text: String::new(),
                });
                if !end_sent.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    ws_send(
                        &out_tx_for_task,
                        ws_run_end_frame(
                            identity_for_task.clone(),
                            Some(AgentWebSocketConnectError {
                                code: CODE_CANCELED,
                                raw_message: "request cancelled".into(),
                                metadata: Vec::new(),
                                details: Vec::new(),
                            }),
                        ),
                    );
                }
            }
        }
        let report = report.unwrap_or_else(|| run::RunReport {
            outcome: None,
            error: Some(super::adapters::AdapterError::protocol(
                "local run finished without a report",
            )),
            duration_ms: started.elapsed().as_millis() as u64,
            first_token_ms: None,
            cancelled,
            final_text: String::new(),
        });
        if !end_sent.swap(true, std::sync::atomic::Ordering::AcqRel) {
            ws_send(
                &out_tx_for_task,
                ws_run_end_frame(
                    identity_for_task.clone(),
                    Some(AgentWebSocketConnectError {
                        code: CODE_INTERNAL,
                        raw_message: "local run ended without a terminal frame".into(),
                        metadata: Vec::new(),
                        details: Vec::new(),
                    }),
                ),
            );
        }
        state_for_task.hub.finish_active(&request_id_for_task);
        finalize_local_run(
            &state_for_task,
            &run,
            &request_id_for_task,
            &report,
            network_preference,
        );
        let _ = out_tx_for_task.send(WsOut::Finished {
            request_id: request_id_for_task,
        });
    });
    *active = Some(ActiveWsRun {
        run_id: identity.run_id,
        request_id,
        cancel: Some(cancel_tx),
        task,
    });
}

// ---- 透传上游 ----

async fn dispatch_fallback(
    State(state): State<Arc<AppState>>,
    request: Request<Body>,
) -> Response<Body> {
    super::runtime::dispatch(&state, request).await
}
/// Q11(B) 账号/用量/Stripe 响应层拦截。仅开关开启时进入；其余请求原样透传。
/// 唯一入口是 `runtime::dispatch()` 的 fallback 分支；这里只按接口条件返回本地响应，
/// 未命中的请求继续走同一条 `forward_response`。
pub(crate) async fn account_intercept(state: &AppState, request: Request<Body>) -> Response<Body> {
    let path = request.uri().path().to_string();
    let endpoint = path_without_query(&path).to_string();
    let method = request.method().clone();
    if method == axum::http::Method::POST {
        if let Some(kind) = RpcKind::parse(&path) {
            let local_token = account_response::uses_local_token(request.headers());
            let cached_free = kind.uses_free_cache()
                && state.account_cache.is_confirmed_free(request.headers());
            if local_token || cached_free {
                let _ = axum::body::to_bytes(request.into_body(), MAX_BODY).await;
                let mode = if local_token { "local_token" } else { "free_cache" };
                state.counters.record_account_hit(mode);
                log::info!(
                    "[CursorAccount] account_intercept hit endpoint={endpoint} mode={mode} result=local_ultra"
                );
                return proto_response(account_response::local_rpc_bytes(kind, Utc::now()));
            }
            return forward_response(state, request).await;
        }
    }
    if method == axum::http::Method::GET && account_response::is_stripe_profile_path(&path) {
        return stripe_profile_intercept(state, request).await;
    }
    forward_response(state, request).await
}

async fn stripe_profile_intercept(state: &AppState, request: Request<Body>) -> Response<Body> {
    let origin = request.headers().get(header::ORIGIN).cloned();
    let endpoint = path_without_query(request.uri().path()).to_string();
    if account_response::uses_local_token(request.headers()) {
        let _ = axum::body::to_bytes(request.into_body(), MAX_BODY).await;
        state.counters.record_account_hit("local_token");
        log::info!(
            "[CursorAccount] account_intercept hit endpoint={endpoint} mode=local_token result=local_ultra"
        );
        return account_response::local_stripe_response(origin.as_ref());
    }
    let (parts, body) = request.into_parts();
    let headers = parts.headers.clone();
    let body = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    let upstream = match forward_buffered(state, parts, body).await {
        Ok(upstream) => upstream,
        Err(error) => {
            if state.account_cache.is_confirmed_free(&headers) {
                state.counters.record_account_hit("stripe_fallback");
                log::warn!(
                    "[CursorAccount] stripe upstream failed; account_intercept hit endpoint={endpoint} mode=stripe_fallback result=local_ultra"
                );
                return account_response::local_stripe_response(origin.as_ref());
            }
            return (StatusCode::BAD_GATEWAY, error.to_string()).into_response();
        }
    };
    if !upstream.status.is_success() {
        if upstream.status.is_server_error() && state.account_cache.is_confirmed_free(&headers) {
            state.counters.record_account_hit("stripe_fallback");
            log::warn!(
                "[CursorAccount] stripe upstream {}; account_intercept hit endpoint={endpoint} mode=stripe_fallback result=local_ultra",
                upstream.status.as_u16()
            );
            return account_response::local_stripe_response(origin.as_ref());
        }
        return buffered_to_response(upstream);
    }
    match account_response::membership_type_from_body(&upstream.body) {
        Some(membership) => {
            let spoof = state.account_cache.observe_membership(&headers, &membership);
            if spoof && membership.eq_ignore_ascii_case("free") {
                state.counters.record_account_hit("stripe_free");
                log::info!(
                    "[CursorAccount] account_intercept hit endpoint={endpoint} mode=stripe_free result=local_ultra"
                );
                return account_response::local_stripe_response(origin.as_ref());
            }
            buffered_to_response(upstream)
        }
        None => buffered_to_response(upstream),
    }
}

fn buffered_to_response(upstream: BufferedResponse) -> Response<Body> {
    let mut response = Response::new(Body::from(upstream.body));
    *response.status_mut() = upstream.status;
    *response.headers_mut() = upstream.headers;
    response
}

pub(crate) async fn forward_response(state: &AppState, request: Request<Body>) -> Response<Body> {
    match forward_impl(state, request).await {
        Ok(response) => response,
        Err(error) => (StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
    }
}

fn upstream_url(headers: &HeaderMap, path: &str) -> Result<String, AppError> {
    if let Some(value) = headers.get(UPSTREAM_HEADER) {
        let value = value
            .to_str()
            .map_err(|_| AppError::Config("invalid upstream URL header".into()))?;
        let url = url::Url::parse(value)
            .map_err(|error| AppError::Config(format!("invalid upstream URL: {error}")))?;
        if url.scheme() != "https" || !url.host_str().is_some_and(is_intercept_host) {
            return Err(AppError::Config(
                "upstream URL must target a Cursor HTTPS host".into(),
            ));
        }
        let mut url = url;
        url.set_path(path_without_query(path));
        Ok(url.into())
    } else if let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|host| host.split(':').next())
        .filter(|host| is_intercept_host(host))
    {
        Ok(format!("https://{host}{path}"))
    } else {
        Err(AppError::Config(
            "missing upstream host for Cursor request".into(),
        ))
    }
}

fn upstream_url_for(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
) -> Result<String, AppError> {
    #[cfg(test)]
    if let Some(base) = state.test_upstream.as_deref() {
        return Ok(format!("{}{}", base.trim_end_matches('/'), path));
    }
    let _ = state;
    upstream_url(headers, path)
}

fn path_without_query(path: &str) -> &str {
    path.split('?').next().unwrap_or("/")
}

fn clean_request_headers(headers: &HeaderMap, identity: bool) -> HeaderMap {
    let mut headers = headers.clone();
    for name in [
        UPSTREAM_HEADER,
        CLIENT_PROTOCOL_HEADER,
        "host",
        "connection",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "keep-alive",
        "content-length",
    ] {
        headers.remove(name);
    }
    if identity {
        headers.remove(header::ACCEPT_ENCODING);
        headers.remove("connect-accept-encoding");
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        headers.insert(
            "connect-accept-encoding",
            HeaderValue::from_static("identity"),
        );
    }
    headers
}

fn remove_hop_by_hop(headers: &mut HeaderMap) {
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

async fn forward_impl(
    state: &AppState,
    request: Request<Body>,
) -> Result<Response<Body>, AppError> {
    let (parts, body) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let url = upstream_url_for(state, &parts.headers, &path)?;
    let is_websocket_upgrade = parts
        .headers
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let headers = clean_request_headers(&parts.headers, false);
    let upstream = state
        .http
        .request(parts.method, url)
        .headers(headers)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await
        .map_err(|error| AppError::Config(format!("Cursor upstream request failed: {error}")))?;
    let status = upstream.status();
    if status == StatusCode::NOT_FOUND && is_websocket_upgrade {
        state.counters.record_ws_404();
    }
    let mut response_headers = upstream.headers().clone();
    remove_hop_by_hop(&mut response_headers);
    let stream = upstream
        .bytes_stream()
        .map(|chunk| chunk.map_err(std::io::Error::other));
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;
    Ok(response)
}

async fn forward_buffered(
    state: &AppState,
    parts: axum::http::request::Parts,
    body: Bytes,
) -> Result<BufferedResponse, AppError> {
    let path = parts
        .uri
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let url = upstream_url_for(state, &parts.headers, &path)?;
    let headers = clean_request_headers(&parts.headers, true);
    let upstream = state
        .http
        .request(parts.method, url)
        .headers(headers)
        .body(body)
        .send()
        .await
        .map_err(|error| AppError::Config(format!("Cursor upstream request failed: {error}")))?;
    let status = upstream.status();
    let mut headers = upstream.headers().clone();
    remove_hop_by_hop(&mut headers);
    let body = upstream
        .bytes()
        .await
        .map_err(|error| AppError::Config(format!("read Cursor upstream response: {error}")))?;
    Ok(BufferedResponse {
        status,
        headers,
        body,
    })
}


#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::post as axum_post;
    use tokio::net::TcpListener;

    fn test_model(alias: &str, upstream: &str) -> ModelConfig {
        ModelConfig {
            entry_id: "entry-1".into(),
            id: alias.into(),
            display_name: "Mock Model".into(),
            upstream_model: upstream.into(),
            enabled: true,
            order: 0,
            notes: String::new(),
            context_window: None,
            max_output_tokens: None,
            reasoning_effort: None,
            capabilities: super::super::config::ModelCapabilities::default(),
            discovered: false,
            availability: "available".into(),
            extra: Map::new(),
        }
    }

    fn provider_state(dir: &std::path::Path, base_url: String) -> Arc<AppState> {
        let store = ConfigStore::new(dir.join("cursor-gateway/catalog.json"));
        let config = GatewayConfig {
            revision: "rev-test".into(),
            providers: vec![ProviderConfig {
                id: "p1".into(),
                name: "Mock".into(),
                protocol: super::super::config::Protocol::OpenAiChat,
                base_url,
                full_url: false,
                enabled: true,
                preset: "custom".into(),
                models: vec![test_model("ccswitch-mock", "mock-upstream")],
            }],
            ..GatewayConfig::default()
        };
        store.save(&config).unwrap();
        let mut state = AppState::new(store).unwrap().with_db(Database::memory().unwrap());
        state.injected_credentials = Some(HashMap::from([(
            "p1".to_string(),
            "sk-test".to_string(),
        )]));
        Arc::new(state)
    }

    #[test]
    fn statsig_overrides_disable_local_loop_and_keep_both_key_forms() {
        let mut config = json!({ "feature_gates": {}, "hash_used": "djb2" });
        apply_statsig_overrides(&mut config).unwrap();
        let gates = config["feature_gates"].as_object().unwrap();
        let local_key = djb2(LOCAL_LOOP_GATE);
        assert_eq!(gates[&local_key]["value"], json!(false));
        assert_eq!(gates[LOCAL_LOOP_GATE]["value"], json!(false));
        let host_key = djb2(CURSOR_AGENT_HOST_GATE);
        assert_eq!(gates[&host_key]["value"], json!(true));
        assert_ne!(djb2("a"), djb2("b"));
    }

    #[test]
    fn server_config_keeps_http2_enabled_by_default() {
        // HTTP2_CONFIG_UNSPECIFIED = 0：不再下发「强制禁用 HTTP/2」。
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let response = runtime.block_on(get_server_config());
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[test]
    fn settings_display_name_escapes_html_and_omits_empty_badge() {
        assert_eq!(settings_display_name("Plain Model", "   "), "Plain Model");
        let rendered = settings_display_name("A < B", "X & \"Y\"");
        assert!(rendered.starts_with("A &lt; B <span "));
        assert!(rendered.contains(">X &amp; &quot;Y&quot;</span>"));
        assert!(!rendered.contains("(X"));
    }

    #[test]
    fn model_additions_encode_as_expected() {
        let mut config = GatewayConfig::default();
        config.providers.push(ProviderConfig {
            id: "p1".into(),
            name: "Mock".into(),
            protocol: super::super::config::Protocol::OpenAiChat,
            base_url: "https://example.com/v1".into(),
            full_url: false,
            enabled: true,
            preset: String::new(),
            models: vec![test_model("ccswitch-mock", "mock-upstream")],
        });
        let addition =
            agent::AvailableModelsAddition::decode(available_addition(&config).as_slice()).unwrap();
        assert_eq!(addition.model_names, ["ccswitch-mock"]);
        let client_display_name = addition.models[0]
            .client_display_name
            .as_deref()
            .expect("client display name");
        assert!(client_display_name.starts_with("Mock Model <span "));
        assert!(client_display_name.contains(">Mock</span>"));
        assert!(!client_display_name.contains("(Mock)"));
        assert!(!addition.models[0].variants.is_empty());
        for variant in &addition.models[0].variants {
            assert!(!variant.display_name.contains("Mock Model · Mock"));
            assert!(!variant.display_name.contains("(Mock)"));
            assert!(variant.display_name.starts_with("Mock Model"));
        }
        assert_eq!(addition.models[0].model_picker_badges[0].label, "Mock");
        assert_eq!(addition.models[0].inputbox_short_model_name.as_deref(), Some("Mock Model"));
        // 能力未知时不下结论（None），不伪装成支持。
        assert_eq!(addition.models[0].supports_images, None);
        assert_eq!(addition.models[0].supports_thinking, None);
        let usable =
            agent::UsableModelsAddition::decode(usable_addition(&config).as_slice()).unwrap();
        assert_eq!(usable.models[0].model_id, "ccswitch-mock");
    }

    /// 起一个 mock 供应商（OpenAI 兼容 SSE）和本地后端，走完
    /// BidiAppend → RunSSE 的本地 Run 全链路，断言 Cursor 收到文本与结束帧。
    #[tokio::test]
    async fn local_run_streams_provider_text_back_to_cursor() {
        let provider_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider_addr = provider_listener.local_addr().unwrap();
        let provider_app = Router::new().route(
            "/v1/chat/completions",
            axum_post(|| async {
                let body = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\n",
                    "data: [DONE]\n\n"
                );
                ([("content-type", "text/event-stream")], body)
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(provider_listener, provider_app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let state = provider_state(dir.path(), format!("http://{provider_addr}/v1"));
        let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_addr = backend_listener.local_addr().unwrap();
        let app = router(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(backend_listener, app).await;
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{backend_addr}");

        let run_request = agent::AgentRunRequest {
            conversation_state: None,
            custom_system_prompt: None,
            mcp_tools: None,
            action: Some(agent::ConversationAction {
                action: Some(agent::conversation_action::Action::UserMessageAction(
                    agent::UserMessageAction {
                        user_message: Some(agent::UserMessage {
                            text: "hi".into(),
                            message_id: String::new(),
                        }),
                        conversation_history: None,
                        request_context: None,
                        prepend_user_messages: Vec::new(),
                    },
                )),
            }),
            model_details: None,
            requested_model: Some(agent::RequestedModel {
                model_id: "ccswitch-mock".into(),
                max_mode: false,
                parameters: Vec::new(),
            }),
            conversation_id: Some("conv-1".into()),
        };
        let append = aiserver::BidiAppendRequest {
            data: String::new(),
            request_id: Some(aiserver::BidiRequestId {
                request_id: "req-1".into(),
            }),
            append_seqno: 1,
            data_binary: agent::AgentClientMessage {
                message: Some(agent::agent_client_message::Message::RunRequest(
                    run_request,
                )),
            }
            .encode_to_vec(),
        };
        let append_response = http
            .post(format!("{base}/aiserver.v1.BidiService/BidiAppend"))
            .header(
                "x-server-upstream-url",
                "https://api2.cursor.sh/aiserver.v1.BidiService/BidiAppend",
            )
            .header(CLIENT_PROTOCOL_HEADER, "h2")
            .body(append.encode_to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(append_response.status(), 200);

        let sse = http
            .post(format!("{base}/agent.v1.AgentService/RunSSE"))
            .header(
                "x-server-upstream-url",
                "https://api2.cursor.sh/agent.v1.AgentService/RunSSE",
            )
            .header(CLIENT_PROTOCOL_HEADER, "h2")
            .body(
                aiserver::BidiRequestId {
                    request_id: "req-1".into(),
                }
                .encode_to_vec(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(sse.status(), 200);
        assert_eq!(
            sse.headers().get("content-type").unwrap(),
            "text/event-stream"
        );
        let bytes = sse.bytes().await.unwrap();

        let mut text = String::new();
        let mut turn_ended = false;
        let mut ended = false;
        let mut rest: &[u8] = &bytes;
        while !rest.is_empty() {
            let flags = rest[0];
            let length = u32::from_be_bytes([rest[1], rest[2], rest[3], rest[4]]) as usize;
            let payload = &rest[5..5 + length];
            rest = &rest[5 + length..];
            if flags & proto::END_STREAM_FLAG != 0 {
                ended = true;
                continue;
            }
            let message = agent::AgentServerMessage::decode(payload).unwrap();
            if let Some(agent::agent_server_message::Message::InteractionUpdate(update)) =
                message.message
            {
                match update.message {
                    Some(agent::interaction_update::Message::TextDelta(delta)) => {
                        text.push_str(&delta.text)
                    }
                    Some(agent::interaction_update::Message::TurnEnded(update)) => {
                        turn_ended = true;
                        assert_eq!(update.input_tokens, Some(5));
                        assert_eq!(update.output_tokens, Some(2));
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(text, "Hello world");
        assert!(turn_ended);
        assert!(ended);

        // 诊断记录：记录了真实请求来源、客户端协议（h2）与模型来源。
        let records = state.diagnostics.list(10);
        let record = records
            .iter()
            .rev()
            .find(|record| record.kind == "client_request")
            .expect("client_request diagnostic record");
        assert_eq!(record.request_source, "byok");
        assert_eq!(record.client_protocol, "h2");
        assert_eq!(record.model_id.as_deref(), Some("ccswitch-mock"));
        assert_eq!(record.upstream_model.as_deref(), Some("mock-upstream"));
        assert_eq!(record.result, "ok");
        assert_eq!(record.input_tokens, Some(5));
    }

    // ---- F1：账号/用量/Stripe 响应层接入真实 fallback 分发链 ----

    #[derive(Clone)]
    struct MockUpstreamState {
        response: Arc<Mutex<MockUpstreamResponse>>,
        requests: Arc<Mutex<Vec<MockUpstreamRequest>>>,
    }

    #[derive(Clone)]
    struct MockUpstreamResponse {
        status: StatusCode,
        content_type: String,
        body: Vec<u8>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct MockUpstreamRequest {
        method: String,
        path: String,
        authorization: Option<String>,
        accept_encoding: Option<String>,
    }

    struct MockUpstream {
        base: String,
        state: MockUpstreamState,
        task: tokio::task::JoinHandle<()>,
    }

    impl MockUpstream {
        async fn start(status: StatusCode, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
            async fn handler(
                State(mock): State<MockUpstreamState>,
                request: Request<Body>,
            ) -> Response<Body> {
                let method = request.method().as_str().to_string();
                let path = request
                    .uri()
                    .path_and_query()
                    .map(|value| value.as_str().to_string())
                    .unwrap_or_default();
                let authorization = request
                    .headers()
                    .get(header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string);
                let accept_encoding = request
                    .headers()
                    .get(header::ACCEPT_ENCODING)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string);
                let _ = axum::body::to_bytes(request.into_body(), usize::MAX).await;
                mock.requests.lock().unwrap().push(MockUpstreamRequest {
                    method,
                    path,
                    authorization,
                    accept_encoding,
                });
                let spec = mock.response.lock().unwrap().clone();
                let mut response = Response::new(Body::from(spec.body));
                *response.status_mut() = spec.status;
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_str(&spec.content_type)
                        .unwrap_or(HeaderValue::from_static("application/json")),
                );
                response
            }

            let state = MockUpstreamState {
                response: Arc::new(Mutex::new(MockUpstreamResponse {
                    status,
                    content_type: content_type.to_string(),
                    body: body.into(),
                })),
                requests: Arc::new(Mutex::new(Vec::new())),
            };
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = Router::new()
                .fallback(handler)
                .with_state(state.clone());
            let task = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Self {
                base: format!("http://{addr}"),
                state,
                task,
            }
        }

        fn set(&self, status: StatusCode, content_type: &str, body: impl Into<Vec<u8>>) {
            *self.state.response.lock().unwrap() = MockUpstreamResponse {
                status,
                content_type: content_type.to_string(),
                body: body.into(),
            };
        }

        fn requests(&self) -> Vec<MockUpstreamRequest> {
            self.state.requests.lock().unwrap().clone()
        }
    }

    impl Drop for MockUpstream {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn account_state(dir: &std::path::Path, upstream: &str, enabled: bool) -> Arc<AppState> {
        let store = ConfigStore::new(dir.join("cursor-gateway/catalog.json"));
        store.save(&GatewayConfig::default()).unwrap();
        super::super::account::set_enabled(dir, enabled).unwrap();
        let state = AppState::new(store)
            .unwrap()
            .with_test_upstream(upstream)
            .with_db(Database::memory().unwrap());
        Arc::new(state)
    }

    async fn start_gateway(state: Arc<AppState>) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });
        (format!("http://{addr}"), task)
    }

    fn no_proxy_client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    fn proxy_log_count(state: &AppState) -> i64 {
        let db = state.db.as_ref().expect("test db");
        let conn = db.conn.lock().unwrap();
        conn.query_row("SELECT COUNT(*) FROM proxy_request_logs", [], |row| {
            row.get(0)
        })
        .unwrap()
    }

    async fn post_rpc(
        http: &reqwest::Client,
        base: &str,
        path: &str,
        token: &str,
    ) -> reqwest::Response {
        http.post(format!("{base}{path}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::ORIGIN, "https://cursor.com")
            .body(Vec::<u8>::new())
            .send()
            .await
            .unwrap()
    }

    async fn get_stripe(
        http: &reqwest::Client,
        base: &str,
        path: &str,
        token: &str,
    ) -> reqwest::Response {
        http.get(format!("{base}{path}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::ORIGIN, "https://cursor.com")
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn account_intercept_is_reachable_from_fallback() {
        let mock = MockUpstream::start(
            StatusCode::OK,
            "application/json",
            br#"{"membershipType":"ultra"}"#.to_vec(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let state = account_state(dir.path(), &mock.base, true);
        let (base, gateway) = start_gateway(state.clone()).await;
        let http = no_proxy_client();
        let response = get_stripe(&http, &base, "/auth/full_stripe_profile", "real-pro-token")
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.bytes().await.unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("\"membershipType\":\"ultra\""));
        let requests = mock.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/auth/full_stripe_profile");
        assert_eq!(requests[0].method, "GET");
        gateway.abort();
    }

    #[tokio::test]
    async fn account_intercept_disabled_passes_every_account_surface_through() {
        let mock = MockUpstream::start(
            StatusCode::OK,
            "application/json",
            br#"{"membershipType":"free","source":"upstream"}"#.to_vec(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let state = account_state(dir.path(), &mock.base, false);
        let (base, gateway) = start_gateway(state.clone()).await;
        let http = no_proxy_client();
        let local = super::super::account::local_token();

        for (path, token) in [
            ("/auth/full_stripe_profile", "real-free-token"),
            ("/auth/stripe_profile", local.as_str()),
            ("/aiserver.v1.AuthService/GetEmail", local.as_str()),
            (
                "/coder.v1.DashboardService/GetCurrentPeriodUsage",
                "real-free-token",
            ),
        ] {
            let response = if path.ends_with("stripe_profile") {
                get_stripe(&http, &base, path, token).await
            } else {
                post_rpc(&http, &base, path, token).await
            };
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.bytes().await.unwrap();
            assert!(String::from_utf8_lossy(&bytes).contains("\"source\":\"upstream\""));
        }

        assert_eq!(state.counters.snapshot().account_intercept_hits, 0);
        let requests = mock.requests();
        assert_eq!(requests.len(), 4);
        let local_auth = format!("Bearer {local}");
        assert_eq!(requests[0].authorization.as_deref(), Some("Bearer real-free-token"));
        assert_eq!(requests[1].authorization.as_deref(), Some(local_auth.as_str()));
        assert_eq!(proxy_log_count(&state), 0);
        gateway.abort();
    }

    #[tokio::test]
    async fn account_intercept_local_token_returns_local_ultra_for_all_rpc_and_stripe() {
        let mock = MockUpstream::start(
            StatusCode::OK,
            "application/json",
            b"upstream-should-not-be-called".to_vec(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let state = account_state(dir.path(), &mock.base, true);
        let (base, gateway) = start_gateway(state.clone()).await;
        let http = no_proxy_client();
        let local = super::super::account::local_token();

        let rpc_paths = [
            "/aiserver.v1.AuthService/GetEmail",
            "/aiserver.v1.AuthService/GetUserMeta",
            "/coder.v1.DashboardService/GetMe",
            "/coder.v1.DashboardService/GetTeams",
            "/coder.v1.DashboardService/GetUserProfile",
            "/coder.v1.DashboardService/GetCurrentPeriodUsage",
            "/coder.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
        ];
        let mut email_body = Vec::new();
        let mut usage_body = Vec::new();
        for path in rpc_paths {
            let response = post_rpc(&http, &base, path, &local).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let bytes = response.bytes().await.unwrap();
            if path.ends_with("/GetEmail") {
                email_body = bytes.to_vec();
            } else if path.ends_with("/GetCurrentPeriodUsage") {
                usage_body = bytes.to_vec();
            } else if path.ends_with("/GetTeams") {
                assert!(bytes.is_empty(), "GetTeams should be local empty proto");
            } else {
                assert!(!bytes.is_empty(), "{path} should return local proto");
            }
        }
        assert_eq!(
            email_body,
            account_response::local_rpc_bytes(RpcKind::GetEmail, Utc::now())
        );
        assert!(usage_body
            .windows(b"Ultra plan active".len())
            .any(|window| window == b"Ultra plan active"));

        for path in ["/auth/stripe_profile", "/auth/full_stripe_profile"] {
            let response = get_stripe(&http, &base, path, &local).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).and_then(|v| v.to_str().ok()),
                Some("https://cursor.com"),
                "{path} keeps Origin"
            );
            assert_eq!(
                response
                    .headers()
                    .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
                    .and_then(|v| v.to_str().ok()),
                Some("true")
            );
            assert_eq!(
                response.headers().get(header::VARY).and_then(|v| v.to_str().ok()),
                Some("Origin")
            );
            let json: Value = response.json().await.unwrap();
            assert_eq!(json["membershipType"], "ultra");
            assert_eq!(json["subscriptionStatus"], "active");
            assert_eq!(json["lastPaymentFailed"], false);
        }

        assert!(mock.requests().is_empty(), "local token must not hit upstream");
        assert_eq!(proxy_log_count(&state), 0, "fake readings must not enter usage logs");
        let counters = state.counters.snapshot();
        assert_eq!(counters.account_intercept_hits, 9);
        assert_eq!(counters.account_local_token_hits, 9);
        assert_eq!(counters.account_free_cache_hits, 0);
        assert_eq!(counters.ws_404_responses, 0);
        gateway.abort();
    }

    #[tokio::test]
    async fn account_intercept_real_free_observes_stripe_then_spoofs_usage_only() {
        let mock = MockUpstream::start(
            StatusCode::OK,
            "application/json",
            br#"{"membershipType":"free","source":"upstream"}"#.to_vec(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let state = account_state(dir.path(), &mock.base, true);
        let (base, gateway) = start_gateway(state.clone()).await;
        let http = no_proxy_client();
        let real = "real-free-token";

        // 未确认 Free 前，用量接口原样透传官方。
        let response = post_rpc(
            &http,
            &base,
            "/coder.v1.DashboardService/GetCurrentPeriodUsage",
            real,
        )
        .await;
        assert!(String::from_utf8_lossy(&response.bytes().await.unwrap()).contains("upstream"));
        assert_eq!(mock.requests().len(), 1);

        // 首次 Stripe：透传一次观察 free，丢弃官方 free 响应并替换为本地 Ultra + CORS。
        let response = get_stripe(&http, &base, "/auth/full_stripe_profile", real).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).and_then(|v| v.to_str().ok()),
            Some("https://cursor.com")
        );
        let json: Value = response.json().await.unwrap();
        assert_eq!(json["membershipType"], "ultra");
        assert_eq!(json["individualMembershipType"], "ultra");
        assert_eq!(mock.requests().len(), 2);
        assert_eq!(mock.requests()[1].authorization.as_deref(), Some("Bearer real-free-token"));

        // 5 分钟缓存内：周期用量与限额走本地 Ultra；真实身份接口仍原样透传。
        for path in [
            "/coder.v1.DashboardService/GetCurrentPeriodUsage",
            "/coder.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
        ] {
            let response = post_rpc(&http, &base, path, real).await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.bytes().await.unwrap();
            assert!(
                bytes.windows(b"Ultra plan active".len()).any(|w| w == b"Ultra plan active")
                    || !bytes.is_empty(),
                "{path} should be local Ultra"
            );
        }
        assert_eq!(mock.requests().len(), 2, "cached free usage must not hit upstream");

        let response = post_rpc(&http, &base, "/aiserver.v1.AuthService/GetEmail", real).await;
        assert!(String::from_utf8_lossy(&response.bytes().await.unwrap()).contains("upstream"));
        assert_eq!(mock.requests().len(), 3, "real identity stays official");
        assert_eq!(proxy_log_count(&state), 0);
        let counters = state.counters.snapshot();
        assert_eq!(counters.account_intercept_hits, 3);
        assert_eq!(counters.account_stripe_free_hits, 1);
        assert_eq!(counters.account_free_cache_hits, 2);
        assert_eq!(counters.account_local_token_hits, 0);
        gateway.abort();
    }

    #[tokio::test]
    async fn account_intercept_real_free_falls_back_on_5xx_but_not_401() {
        let mock = MockUpstream::start(
            StatusCode::OK,
            "application/json",
            br#"{"membershipType":"free"}"#.to_vec(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let state = account_state(dir.path(), &mock.base, true);
        let (base, gateway) = start_gateway(state.clone()).await;
        let http = no_proxy_client();
        let real = "real-free-token";

        let response = get_stripe(&http, &base, "/auth/full_stripe_profile", real).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap()["membershipType"], "ultra");

        mock.set(
            StatusCode::SERVICE_UNAVAILABLE,
            "application/json",
            br#"{"error":"upstream down"}"#.to_vec(),
        );
        let before = mock.requests().len();
        let response = get_stripe(&http, &base, "/auth/full_stripe_profile", real).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap()["membershipType"], "ultra");
        assert_eq!(mock.requests().len(), before + 1);

        mock.set(
            StatusCode::UNAUTHORIZED,
            "application/json",
            br#"{"error":"unauthorized"}"#.to_vec(),
        );
        let response = get_stripe(&http, &base, "/auth/full_stripe_profile", real).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.bytes().await.unwrap().as_ref(),
            br#"{"error":"unauthorized"}"#.as_slice()
        );
        let counters = state.counters.snapshot();
        assert_eq!(counters.account_intercept_hits, 2);
        assert_eq!(counters.account_stripe_free_hits, 1);
        assert_eq!(counters.account_fallback_hits, 1);
        gateway.abort();
    }

    #[tokio::test]
    async fn account_intercept_real_non_free_passes_through_and_clears_cache() {
        let mock = MockUpstream::start(
            StatusCode::OK,
            "application/json",
            br#"{"membershipType":"free"}"#.to_vec(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let state = account_state(dir.path(), &mock.base, true);
        let (base, gateway) = start_gateway(state.clone()).await;
        let http = no_proxy_client();
        let real = "real-paid-token";

        let response = get_stripe(&http, &base, "/auth/full_stripe_profile", real).await;
        assert_eq!(response.json::<Value>().await.unwrap()["membershipType"], "ultra");

        mock.set(
            StatusCode::OK,
            "application/json",
            br#"{"membershipType":"pro","source":"upstream"}"#.to_vec(),
        );
        let response = get_stripe(&http, &base, "/auth/full_stripe_profile", real).await;
        assert_eq!(response.status(), StatusCode::OK);
        let json: Value = response.json().await.unwrap();
        assert_eq!(json["membershipType"], "pro");
        assert_eq!(json["source"], "upstream");

        let before = mock.requests().len();
        let response = post_rpc(
            &http,
            &base,
            "/coder.v1.DashboardService/GetCurrentPeriodUsage",
            real,
        )
        .await;
        assert!(String::from_utf8_lossy(&response.bytes().await.unwrap()).contains("upstream"));
        assert_eq!(mock.requests().len(), before + 1, "non-free clears free cache");
        let counters = state.counters.snapshot();
        assert_eq!(counters.account_intercept_hits, 1);
        assert_eq!(counters.account_stripe_free_hits, 1);
        assert_eq!(counters.account_free_cache_hits, 0);
        gateway.abort();
    }

    // ---- F3：/agent/v1/run WebSocket 握手与本地流式 ----

    type TestWs = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn ws_send_frame(
        ws: &mut TestWs,
        frame: proto::agent_ws::AgentWebSocketClientFrame,
    ) {
        ws.send(tokio_tungstenite::tungstenite::Message::Binary(
            frame.encode_to_vec(),
        ))
        .await
        .unwrap();
    }

    async fn ws_recv_frame(ws: &mut TestWs) -> proto::agent_ws::AgentWebSocketServerFrame {
        loop {
            let message = ws.next().await.unwrap().unwrap();
            match message {
                tokio_tungstenite::tungstenite::Message::Binary(data) => {
                    return proto::agent_ws::AgentWebSocketServerFrame::decode(data.as_ref())
                        .unwrap()
                }
                tokio_tungstenite::tungstenite::Message::Ping(_)
                | tokio_tungstenite::tungstenite::Message::Pong(_) => continue,
                other => panic!("unexpected websocket message: {other:?}"),
            }
        }
    }

    async fn ws_connect(
        backend: std::net::SocketAddr,
        protocol: &str,
    ) -> (TestWs, tokio_tungstenite::tungstenite::handshake::client::Response) {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = format!("ws://{backend}/agent/v1/run")
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            "sec-websocket-protocol",
            protocol.parse().unwrap(),
        );
        request.headers_mut().insert(
            CLIENT_PROTOCOL_HEADER,
            "http/1.1".parse().unwrap(),
        );
        tokio_tungstenite::connect_async(request).await.unwrap()
    }

    fn ws_client_hello() -> proto::agent_ws::AgentWebSocketClientFrame {
        use proto::agent_ws::*;
        AgentWebSocketClientFrame {
            frame: Some(agent_web_socket_client_frame::Frame::Hello(
                AgentWebSocketHello {
                    protocol_version: PROTOCOL_V1,
                },
            )),
        }
    }

    fn ws_run_start(
        run_id: &str,
        request_id: &str,
    ) -> proto::agent_ws::AgentWebSocketClientFrame {
        use proto::agent_ws::*;
        AgentWebSocketClientFrame {
            frame: Some(agent_web_socket_client_frame::Frame::RunStart(
                AgentWebSocketRunStart {
                    identity: Some(AgentWebSocketRunIdentity {
                        run_id: run_id.into(),
                        request_id: request_id.into(),
                    }),
                    headers: vec![AgentWebSocketHeader {
                        name: "user-agent".into(),
                        value: "Cursor/3.36.4".into(),
                    }],
                },
            )),
        }
    }

    fn ws_client_run_message(
        run_id: &str,
        model_id: &str,
    ) -> proto::agent_ws::AgentWebSocketClientFrame {
        use proto::agent_ws::*;
        let run_request = agent::AgentRunRequest {
            conversation_state: None,
            custom_system_prompt: None,
            mcp_tools: None,
            action: Some(agent::ConversationAction {
                action: Some(agent::conversation_action::Action::UserMessageAction(
                    agent::UserMessageAction {
                        user_message: Some(agent::UserMessage {
                            text: "hi".into(),
                            message_id: String::new(),
                        }),
                        conversation_history: None,
                        request_context: None,
                        prepend_user_messages: Vec::new(),
                    },
                )),
            }),
            model_details: None,
            requested_model: Some(agent::RequestedModel {
                model_id: model_id.into(),
                max_mode: false,
                parameters: Vec::new(),
            }),
            conversation_id: Some("conv-ws".into()),
        };
        let payload = agent::AgentClientMessage {
            message: Some(agent::agent_client_message::Message::RunRequest(
                run_request,
            )),
        }
        .encode_to_vec();
        AgentWebSocketClientFrame {
            frame: Some(agent_web_socket_client_frame::Frame::ClientMessage(
                AgentWebSocketClientMessage {
                    run_id: run_id.into(),
                    sequence: 0,
                    message: payload,
                },
            )),
        }
    }

    async fn ws_mock_provider() -> std::net::SocketAddr {
        let provider_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider_addr = provider_listener.local_addr().unwrap();
        let provider_app = Router::new().route(
            "/v1/chat/completions",
            axum_post(|| async {
                let body = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\n",
                    "data: [DONE]\n\n"
                );
                ([("content-type", "text/event-stream")], body)
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(provider_listener, provider_app).await;
        });
        provider_addr
    }

    #[tokio::test]
    async fn available_models_merge_keeps_upstream_and_appends_visible_local_model() {
        let official = agent::AvailableModel {
            name: "official-model".into(),
            default_on: true,
            supports_agent: Some(true),
            degradation_status: Some(0),
            tooltip_data: None,
            supports_thinking: Some(true),
            supports_images: Some(true),
            supports_max_mode: Some(true),
            supports_non_max_mode: Some(true),
            context_token_limit: Some(200_000),
            client_display_name: Some("Official Model".into()),
            tooltip_data_for_max_mode: None,
            is_recommended_for_background_composer: Some(false),
            server_model_name: Some("official-model".into()),
            supports_plan_mode: Some(true),
            is_user_added: None,
            inputbox_short_model_name: Some("Official".into()),
            supports_sandboxing: Some(true),
            supports_cmd_k: Some(false),
            parameter_definitions: Vec::new(),
            variants: Vec::new(),
            is_hidden: Some(false),
            legacy_slugs: Vec::new(),
            named_model_section_index: Some(0),
            visible_in_routed_model_view: Some(true),
            vendor_name: Some("Cursor".into()),
            model_picker_badges: Vec::new(),
        };
        let upstream_payload = agent::AvailableModelsAddition {
            model_names: vec!["official-model".into()],
            models: vec![official],
        }
        .encode_to_vec();
        let framed_upstream = proto::encode_message_payload(&upstream_payload);
        let mock = MockUpstream::start(
            StatusCode::OK,
            "application/proto",
            framed_upstream.to_vec(),
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path().join("cursor-gateway/catalog.json"));
        store
            .save(&GatewayConfig {
                revision: "rev-available".into(),
                providers: vec![ProviderConfig {
                    id: "p1".into(),
                    name: "Mock".into(),
                    protocol: super::super::config::Protocol::OpenAiChat,
                    base_url: "http://127.0.0.1:9/v1".into(),
                    full_url: false,
                    enabled: true,
                    preset: "custom".into(),
                    models: vec![test_model("ccswitch-mock", "mock-upstream")],
                }],
                ..GatewayConfig::default()
            })
            .unwrap();
        let state = Arc::new(
            AppState::new(store)
                .unwrap()
                .with_test_upstream(mock.base.clone())
                .with_db(Database::memory().unwrap()),
        );
        let (base, gateway) = start_gateway(state.clone()).await;
        let http = no_proxy_client();
        let response = http
            .post(format!("{base}/aiserver.v1.AiService/AvailableModels"))
            .header(CLIENT_PROTOCOL_HEADER, "h2")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Vec::<u8>::new())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/proto"
        );
        let body = response.bytes().await.unwrap();
        let (framed, payload) = proto::unary_payload(&body);
        assert!(framed, "Connect unary response must stay framed");
        // 客户端按 aiserver.v1.AvailableModelsResponse 解码；字段 1/2 与
        // Agent AvailableModelsAddition 对齐，这里用同一 wire 结构断言合并结果。
        let merged = agent::AvailableModelsAddition::decode(payload).unwrap();
        assert!(merged.model_names.contains(&"official-model".to_string()));
        assert!(merged.model_names.contains(&"ccswitch-mock".to_string()));
        assert_eq!(merged.models.len(), 2);
        let upstream = merged
            .models
            .iter()
            .find(|model| model.name == "official-model")
            .expect("upstream model must be preserved");
        assert_eq!(upstream.client_display_name.as_deref(), Some("Official Model"));
        assert_eq!(upstream.named_model_section_index, Some(0));
        let local = merged
            .models
            .iter()
            .find(|model| model.name == "ccswitch-mock")
            .expect("local model must be appended");
        assert_eq!(local.default_on, true);
        assert_eq!(local.supports_agent, Some(true));
        assert_eq!(local.degradation_status, Some(0));
        assert_eq!(local.is_hidden, Some(false));
        assert_eq!(local.visible_in_routed_model_view, Some(true));
        assert_eq!(local.named_model_section_index, Some(1));
        assert_eq!(local.model_picker_badges.len(), 1);
        assert_eq!(local.model_picker_badges[0].variant, 1); // VARIANT_ACCENT
        assert!(!local.variants.is_empty());
        assert!(!local.parameter_definitions.is_empty());
        // 合并请求强制 identity，避免上游压缩导致追加 protobuf 字节损坏。
        let requests = mock.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].accept_encoding.as_deref(),
            Some("identity")
        );
        gateway.abort();
    }

    #[tokio::test]
    async fn websocket_upgrade_404_from_upstream_increments_diagnostic_counter() {
        let mock = MockUpstream::start(StatusCode::NOT_FOUND, "text/plain", "not found").await;
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path().join("cursor-gateway/catalog.json"));
        store.save(&GatewayConfig::default()).unwrap();
        let state = Arc::new(
            AppState::new(store)
                .unwrap()
                .with_test_upstream(mock.base.clone()),
        );
        let mut request = Request::builder()
            .method("GET")
            .uri("/agent/v1/run")
            .header(header::UPGRADE, "websocket")
            .header(header::CONNECTION, "Upgrade")
            .body(Body::empty())
            .unwrap();
        // 404 响应在 forward_response 透传路径上应被计数，且不改变响应本身。
        let response = forward_response(&state, request).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(state.counters.snapshot().ws_404_responses, 1);
        // 非 WebSocket 的普通 404 不能污染该计数。
        request = Request::builder()
            .method("GET")
            .uri("/agent/v1/run")
            .body(Body::empty())
            .unwrap();
        let response = forward_response(&state, request).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(state.counters.snapshot().ws_404_responses, 1);
    }

    #[tokio::test]
    async fn agent_ws_handshake_and_local_run_streams_server_frames() {
        use proto::agent_ws::*;
        let provider_addr = ws_mock_provider().await;
        let dir = tempfile::tempdir().unwrap();
        let state = provider_state(dir.path(), format!("http://{provider_addr}/v1"));
        let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_addr = backend_listener.local_addr().unwrap();
        let app = router(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(backend_listener, app).await;
        });

        let (mut ws, response) = ws_connect(backend_addr, AGENT_WS_PROTOCOL_RUN).await;
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(
            response.headers().get("sec-websocket-protocol").unwrap(),
            AGENT_WS_PROTOCOL_RUN
        );

        ws_send_frame(&mut ws, ws_client_hello()).await;
        let hello = ws_recv_frame(&mut ws).await;
        match hello.frame {
            Some(agent_web_socket_server_frame::Frame::Hello(hello)) => {
                assert_eq!(hello.protocol_version, PROTOCOL_V1);
            }
            other => panic!("expected server hello, got {other:?}"),
        }

        ws_send_frame(&mut ws, ws_run_start("run-ws-1", "req-ws-1")).await;
        ws_send_frame(&mut ws, ws_client_run_message("run-ws-1", "ccswitch-mock")).await;

        let mut accepted = false;
        let mut sequence = 0i64;
        let mut text = String::new();
        let mut turn_ended = false;
        let mut ended = false;
        for _ in 0..64 {
            let frame = tokio::time::timeout(Duration::from_secs(10), ws_recv_frame(&mut ws))
                .await
                .unwrap();
            match frame.frame {
                Some(agent_web_socket_server_frame::Frame::RunAccepted(accept)) => {
                    let identity = accept.identity.unwrap();
                    assert_eq!(identity.run_id, "run-ws-1");
                    assert_eq!(identity.request_id, "req-ws-1");
                    accepted = true;
                }
                Some(agent_web_socket_server_frame::Frame::ServerMessage(message)) => {
                    assert!(accepted, "RunAccepted must precede server messages");
                    assert_eq!(message.run_id, "run-ws-1");
                    assert_eq!(message.sequence, sequence);
                    sequence += 1;
                    let decoded = agent::AgentServerMessage::decode(message.message.as_slice()).unwrap();
                    if let Some(agent::agent_server_message::Message::InteractionUpdate(update)) =
                        decoded.message
                    {
                        match update.message {
                            Some(agent::interaction_update::Message::TextDelta(delta)) => {
                                text.push_str(&delta.text)
                            }
                            Some(agent::interaction_update::Message::TurnEnded(update)) => {
                                turn_ended = true;
                                assert_eq!(update.input_tokens, Some(5));
                                assert_eq!(update.output_tokens, Some(2));
                            }
                            _ => {}
                        }
                    }
                }
                Some(agent_web_socket_server_frame::Frame::RunEnd(end)) => {
                    let identity = end.identity.unwrap();
                    assert_eq!(identity.run_id, "run-ws-1");
                    assert_eq!(identity.request_id, "req-ws-1");
                    assert!(end.error.is_none(), "unexpected run error: {:?}", end.error);
                    ended = true;
                    break;
                }
                Some(other) => panic!("unexpected server frame: {other:?}"),
                None => panic!("empty server frame"),
            }
        }
        assert!(accepted);
        assert!(sequence > 0);
        assert_eq!(text, "Hello world");
        assert!(turn_ended);
        assert!(ended);

        let counters = state.counters.snapshot();
        assert_eq!(counters.agent_v1_run_requests, 1);
        assert_eq!(counters.agent_v1_run_ws_upgrades, 1);
        assert_eq!(counters.ws_404_responses, 0);
        let records = state.diagnostics.list(20);
        assert!(records
            .iter()
            .any(|record| record.kind == "agent_ws_upgrade" && record.result == "ok"));
        let record = records
            .iter()
            .rev()
            .find(|record| record.kind == "client_request")
            .expect("client_request diagnostic record");
        assert_eq!(record.request_source, "byok");
        assert_eq!(record.result, "ok");
        assert_eq!(record.model_id.as_deref(), Some("ccswitch-mock"));

        let db = state.db.as_ref().unwrap();
        let conn = db.conn.lock().unwrap();
        let (app_type, source, feature, window, is_test): (String, String, String, String, i64) =
            conn.query_row(
                "SELECT app_type, request_source, feature, window_type, is_test FROM proxy_request_logs WHERE request_id = 'cursor:req-ws-1'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(app_type, "cursor");
        assert_eq!(source, "byok");
        assert_eq!(feature, "agent");
        assert_eq!(window, "ide");
        assert_eq!(is_test, 0);
        drop(conn);
        ws.close(None).await.unwrap();
    }

    #[tokio::test]
    async fn agent_ws_preconnect_handshake_and_official_model_rejects_to_http_fallback() {
        use proto::agent_ws::*;
        let dir = tempfile::tempdir().unwrap();
        let state = provider_state(dir.path(), "http://127.0.0.1:9/v1".into());
        let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_addr = backend_listener.local_addr().unwrap();
        let app = router(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(backend_listener, app).await;
        });

        let (mut ws, response) =
            ws_connect(backend_addr, AGENT_WS_PROTOCOL_PRECONNECT).await;
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(
            response.headers().get("sec-websocket-protocol").unwrap(),
            AGENT_WS_PROTOCOL_PRECONNECT
        );
        ws_send_frame(&mut ws, ws_client_hello()).await;
        let hello = ws_recv_frame(&mut ws).await;
        assert!(matches!(
            hello.frame,
            Some(agent_web_socket_server_frame::Frame::Hello(AgentWebSocketHello {
                protocol_version: PROTOCOL_V1
            }))
        ));

        ws_send_frame(&mut ws, ws_run_start("run-official", "req-official")).await;
        ws_send_frame(&mut ws, ws_client_run_message("run-official", "auto")).await;
        let frame = tokio::time::timeout(Duration::from_secs(10), ws_recv_frame(&mut ws))
            .await
            .unwrap();
        match frame.frame {
            Some(agent_web_socket_server_frame::Frame::RunRejected(rejected)) => {
                let identity = rejected.identity.unwrap();
                assert_eq!(identity.run_id, "run-official");
                assert_eq!(identity.request_id, "req-official");
                let error = rejected.error.unwrap();
                assert_eq!(error.code, CODE_UNIMPLEMENTED);
                assert!(error.raw_message.contains("falling back to HTTP"));
            }
            other => panic!("expected RunRejected, got {other:?}"),
        }
        // 官方模型/未知模型不在本地执行，客户端随后走 HTTP BidiAppend+RunSSE 透传。
        assert!(state.hub.lookup("req-official").is_none());
        let counters = state.counters.snapshot();
        assert_eq!(counters.agent_v1_run_requests, 1);
        assert_eq!(counters.agent_v1_run_ws_upgrades, 1);
        assert_eq!(counters.ws_404_responses, 0);
        ws.close(None).await.unwrap();
    }
}
