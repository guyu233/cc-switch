//! P3b 运行时接入：TAB / Commit / checkpoint / MCP / Molten 进入实际请求路径，
//! 由 `policy` 的路由决策驱动；不落盘任何正文，日志复用统一 `proxy_request_logs`。

use std::path::Path;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use prost::Message;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::adapters::ChatMessage;
use super::features;
use super::molten::{self, ConnectFrameDecoder};
use super::policy::{
    CommitConfig, MoltenRelay, TabMode, TabRelay, TabState, PUBLIC_TAB_SERVICE_URLS,
};
use super::proto::{self, aiserver, agent};
use super::server::{forward_response, proto_response, AppState};

fn default_tab() -> TabMode {
    TabMode::Official
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoltenSettings {
    /// 远端 Agent Host 的 relay 基地址；None 表示本机直接透传。
    pub remote_url: Option<String>,
    pub max_concurrency: usize,
    pub timeout_ms: u64,
}

impl Default for MoltenSettings {
    fn default() -> Self {
        Self {
            remote_url: None,
            max_concurrency: 4,
            timeout_ms: 30_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureSettings {
    #[serde(default = "default_tab")]
    pub tab: TabMode,
    #[serde(default)]
    pub commit: Option<CommitConfig>,
    #[serde(default)]
    pub molten: MoltenSettings,
    /// 自动更新开关：只保留用户现值，本地路由不自动关闭（P4）。
    #[serde(default)]
    pub auto_update: Option<bool>,
}

impl Default for FeatureSettings {
    fn default() -> Self {
        Self {
            tab: TabMode::Official,
            commit: None,
            molten: MoltenSettings::default(),
            auto_update: None,
        }
    }
}

impl FeatureSettings {
    fn path(data_dir: &Path) -> std::path::PathBuf {
        data_dir.join("cursor-gateway").join("features.json")
    }

    /// 读取功能设置；缺失或损坏时回退默认（不阻止启动）。
    pub fn load(data_dir: &Path) -> Self {
        std::fs::read_to_string(Self::path(data_dir))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        let path = Self::path(data_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Copy)]
pub struct LogMeta<'a> {
    pub request_source: &'a str,
    pub provider_id: &'a str,
    pub feature: &'a str,
    pub window_type: &'a str,
}

fn window_from_request(request: &Request<Body>) -> String {
    let ua = request
        .headers()
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    features::classify_window(request.uri().path(), ua).to_string()
}

fn log_call(state: &AppState, meta: LogMeta<'_>, path: &str, status: u16, elapsed: Duration) {
    if let Some(db) = state.db.as_ref() {
        let client_protocol = "unknown";
        crate::cursor_gateway::usage::record_feature_call(
            db,
            path,
            meta.request_source,
            meta.provider_id,
            meta.feature,
            meta.window_type,
            client_protocol,
            status,
            elapsed.as_millis() as u64,
        );
    }
}

/// fallback 分发：显式区分 TAB / Commit / Molten / 官方透传；
/// checkpoint/MCP 暂未实现 Cursor 原生状态机，按官方透传并记录分类，
/// 不再返回伪造的空 proto 成功响应。
pub async fn dispatch(state: &AppState, request: Request<Body>) -> Response {
    let started = Instant::now();
    let path = request.uri().path().to_string();
    let feature = features::classify_feature(&path);
    let window = window_from_request(&request);
    match feature {
        "tab" => handle_tab(state, request, window).await,
        "commit" => handle_commit(state, request, window).await,
        "molten" if MoltenRelay::allow(&path) => handle_molten(state, request, window).await,
        "checkpoint" | "mcp" if !path.to_ascii_lowercase().contains("molten") => {
            let response = forward_response(state, request).await;
            log_call(
                state,
                LogMeta {
                    request_source: "cursor_official",
                    provider_id: "cursor-official",
                    feature,
                    window_type: &window,
                },
                &path,
                response.status().as_u16(),
                started.elapsed(),
            );
            response
        }
        _ => {
            if state.account_enabled() {
                return super::server::account_intercept(state, request).await;
            }
            forward_response(state, request).await
        }
    }
}

/// TAB：官方直连 / 公共中继 / 自定义服务；正文不落盘。
async fn handle_tab(state: &AppState, request: Request<Body>, window: String) -> Response {
    let started = Instant::now();
    let path = request.uri().path().to_string();
    let settings = FeatureSettings::load(&state.data_dir);
    match &settings.tab {
        TabMode::Official => {
            let window_clone = window.clone();
            let response = forward_response(state, request).await;
            log_call(
                state,
                LogMeta {
                    request_source: "cursor_official",
                    provider_id: "cursor-official",
                    feature: "tab",
                    window_type: &window_clone,
                },
                &path,
                response.status().as_u16(),
                started.elapsed(),
            );
            response
        }
        TabMode::Custom { url } => {
            relay_tab(state, request, vec![url.clone()], None, 5_000, window).await
        }
        TabMode::PublicPool { nodes, .. } => {
            let pool_nodes = if nodes.is_empty() {
                PUBLIC_TAB_SERVICE_URLS
                    .iter()
                    .map(|node| node.to_string())
                    .collect()
            } else {
                nodes.clone()
            };
            let relay = TabRelay::public_pool(pool_nodes, 3_000);
            if relay.allowlist.is_empty() {
                let _ = request;
                return (StatusCode::BAD_GATEWAY, "tab_no_allowlisted_node").into_response();
            }
            let allowlist = relay.allowlist.clone();
            let ordered = TabState::load(&state.data_dir).order_nodes(&allowlist);
            relay_tab(state, request, ordered, Some(allowlist), 3_000, window).await
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabProbeResult {
    pub url: String,
    pub ok: bool,
    pub status: Option<u16>,
    pub latency_ms: u64,
    pub error: Option<String>,
}

/// 主动探测 TAB 公共节点健康状态，并写回冷却/sticky 状态文件（不落请求正文）。
pub async fn probe_tab_nodes(
    http: &reqwest::Client,
    data_dir: &Path,
    nodes: &[String],
) -> Vec<TabProbeResult> {
    let mut results = Vec::new();
    let mut state = TabState::load(data_dir);
    for node in nodes {
        let started = Instant::now();
        let url = format!("{}/health", node.trim_end_matches('/'));
        let attempt = http
            .get(&url)
            .timeout(Duration::from_secs(3))
            .send()
            .await;
        let latency_ms = started.elapsed().as_millis() as u64;
        let result = match attempt {
            Ok(response) => {
                let status = response.status().as_u16();
                let ok = status < 500 || status == 404;
                TabProbeResult {
                    url: node.clone(),
                    ok,
                    status: Some(status),
                    latency_ms,
                    error: (!ok).then(|| format!("HTTP {status}")),
                }
            }
            Err(error) => TabProbeResult {
                url: node.clone(),
                ok: false,
                status: None,
                latency_ms,
                error: Some(error.without_url().to_string()),
            },
        };
        state.mark_probe(node, result.ok, Some(latency_ms));
        results.push(result);
    }
    let _ = state.save(data_dir);
    results
}

/// 接管期间每 5 分钟主动探测一次公共 TAB 节点；只在 PublicPool 模式下生效。
pub fn spawn_tab_health_probe(state: std::sync::Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(300)).await;
            let settings = FeatureSettings::load(&state.data_dir);
            if let TabMode::PublicPool { nodes, .. } = settings.tab {
                let nodes: Vec<String> = if nodes.is_empty() {
                    PUBLIC_TAB_SERVICE_URLS
                        .iter()
                        .map(|node| node.to_string())
                        .collect()
                } else {
                    nodes
                        .into_iter()
                        .filter(|node| PUBLIC_TAB_SERVICE_URLS.contains(&node.as_str()))
                        .collect()
                };
                if nodes.is_empty() {
                    continue;
                }
                let _ = probe_tab_nodes(&state.http, &state.data_dir, &nodes).await;
            }
        }
    });
}

fn tab_failover_status(status: u16) -> bool {
    status >= 500 || matches!(status, 401 | 403 | 404 | 429)
}

fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn tab_request_headers(headers: &HeaderMap) -> HeaderMap {
    let mut cleaned = headers.clone();
    for name in [
        "host",
        "content-length",
        "x-server-upstream-url",
        "connect-accept-encoding",
    ] {
        cleaned.remove(name);
    }
    let hop_names: Vec<_> = headers
        .keys()
        .filter(|name| is_hop_by_hop(name.as_str()))
        .cloned()
        .collect();
    for name in hop_names {
        cleaned.remove(&name);
    }
    cleaned
}

fn tab_stream_response(upstream: reqwest::Response) -> Response {
    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::OK);
    let headers = upstream.headers().clone();
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    for (name, value) in headers.iter() {
        if is_hop_by_hop(name.as_str()) || name.as_str().eq_ignore_ascii_case("content-length") {
            continue;
        }
        if let Ok(name) = axum::http::HeaderName::from_bytes(name.as_str().as_bytes()) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    response
}

async fn relay_tab(
    state: &AppState,
    request: Request<Body>,
    nodes: Vec<String>,
    allowlist: Option<Vec<String>>,
    timeout_ms: u64,
    window: String,
) -> Response {
    let started = Instant::now();
    let path = request.uri().path().to_string();
    if nodes.is_empty() {
        return (StatusCode::BAD_GATEWAY, "tab_no_configured_node").into_response();
    }
    let allowed_nodes: Vec<String> = match allowlist {
        Some(allowlist) => nodes
            .into_iter()
            .filter(|node| allowlist.iter().any(|ok| ok == node))
            .collect(),
        None => nodes,
    };
    if allowed_nodes.is_empty() {
        return (StatusCode::BAD_GATEWAY, "tab_no_allowlisted_node").into_response();
    }
    let mut tab_state = TabState::load(&state.data_dir);
    let nodes = tab_state.order_nodes(&allowed_nodes);
    let first = nodes[0].clone();
    // 同一轮按健康顺序开始，失败后依次尝试其余节点；不静默回退官方直连。
    let mut order = vec![first];
    for node in &nodes {
        if !order.contains(node) {
            order.push(node.clone());
        }
    }
    let (parts, body) = request.into_parts();
    let method: Method = parts.method;
    let headers = tab_request_headers(&parts.headers);
    let bytes = match axum::body::to_bytes(body, 64 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let query_path = path_with_query(&parts.uri);
    let mut last_error: Option<String> = None;

    for (index, node) in order.iter().enumerate() {
        let is_last = index + 1 == order.len();
        let url = format!("{}{}", node.trim_end_matches('/'), query_path);
        let attempt_started = Instant::now();
        let attempt = state
            .http
            .request(method.clone(), &url)
            .timeout(Duration::from_millis(timeout_ms))
            .headers(headers.clone())
            .body(bytes.clone())
            .send()
            .await;
        match attempt {
            Ok(upstream) => {
                let status = upstream.status();
                if tab_failover_status(status.as_u16()) && !is_last {
                    tab_state.mark_failure(node);
                    last_error = Some(format!("HTTP {}", status.as_u16()));
                    continue;
                }
                if !tab_failover_status(status.as_u16()) {
                    tab_state.mark_success(node, attempt_started.elapsed().as_millis() as u64);
                } else {
                    tab_state.mark_failure(node);
                }
                let _ = tab_state.save(&state.data_dir);
                log_call(
                    state,
                    LogMeta {
                        request_source: "byok",
                        provider_id: "cursor-tab",
                        feature: "tab",
                        window_type: &window,
                    },
                    &path,
                    status.as_u16(),
                    started.elapsed(),
                );
                return tab_stream_response(upstream);
            }
            Err(error) => {
                tab_state.mark_failure(node);
                last_error = Some(error.without_url().to_string());
            }
        }
    }
    let _ = tab_state.save(&state.data_dir);

    log_call(
        state,
        LogMeta {
            request_source: "byok",
            provider_id: "cursor-tab",
            feature: "tab",
            window_type: &window,
        },
        &path,
        502,
        started.elapsed(),
    );
    (
        StatusCode::BAD_GATEWAY,
        format!(
            "tab_relay_failed: {}",
            last_error.unwrap_or_else(|| "no nodes attempted".into())
        ),
    )
        .into_response()
}

fn path_with_query(uri: &axum::http::Uri) -> String {
    match uri.query() {
        Some(q) => format!("{}?{}", uri.path(), q),
        None => uri.path().to_string(),
    }
}

fn truncate_chars(text: &str, limit: usize) -> &str {
    match text.char_indices().nth(limit) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

fn clean_commit_message(raw: &str) -> String {
    let mut text = raw.trim();
    if text.starts_with("```") {
        if let Some(newline) = text.find('\n') {
            text = &text[newline + 1..];
        }
        if let Some(end) = text.rfind("```") {
            text = &text[..end];
        }
    }
    text.trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim()
        .to_string()
}

/// 从 `drive_local_run` 的 Connect 帧里取出文本增量；忽略思考/结束等其它帧。
fn decode_text_delta_frame(frame: &[u8]) -> Option<String> {
    if frame.len() < 5 || frame[0] != 0 {
        return None;
    }
    let length = u32::from_be_bytes([frame[1], frame[2], frame[3], frame[4]]) as usize;
    if length != frame.len() - 5 {
        return None;
    }
    let message = agent::AgentServerMessage::decode(&frame[5..]).ok()?;
    let agent::agent_server_message::Message::InteractionUpdate(update) = message.message?
    else {
        return None;
    };
    match update.message? {
        agent::interaction_update::Message::TextDelta(delta) => Some(delta.text),
        _ => None,
    }
}

fn build_commit_messages(
    request: &aiserver::WriteGitCommitMessageRequest,
    language: &str,
) -> Vec<ChatMessage> {
    const DIFF_TOTAL_LIMIT: usize = 40_000;
    const DIFF_SINGLE_LIMIT: usize = 16_000;
    const PREVIOUS_COMMIT_LIMIT: usize = 12;

    let mut user = String::new();
    let previous = request
        .previous_commit_messages
        .iter()
        .rev()
        .take(PREVIOUS_COMMIT_LIMIT)
        .rev()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    if !previous.is_empty() {
        user.push_str("Recent commit messages:\n");
        for line in previous {
            user.push_str("- ");
            user.push_str(line.trim());
            user.push('\n');
        }
        user.push('\n');
    }
    user.push_str("Staged diffs:\n");
    let mut used = 0usize;
    for diff in &request.diffs {
        if used >= DIFF_TOTAL_LIMIT {
            break;
        }
        let remaining = DIFF_TOTAL_LIMIT - used;
        let chunk = truncate_chars(diff, DIFF_SINGLE_LIMIT.min(remaining));
        user.push_str(chunk);
        user.push_str("\n\n");
        used += chunk.len();
    }
    vec![
        ChatMessage::text(
            "system",
            format!(
                "You are a git commit message generator. Write only a concise commit message in {language}. Do not wrap it in quotes or code fences."
            ),
        ),
        ChatMessage::text("user", user),
    ]
}

/// Commit：把 `WriteGitCommitMessage` 的原生 protobuf 请求编译为独立模型调用，
/// 返回 `WriteGitCommitMessageResponse` protobuf（不再把原始请求体当文本或返回 JSON）。
async fn handle_commit(state: &AppState, request: Request<Body>, window: String) -> Response {
    let started = Instant::now();
    let path = request.uri().path().to_string();
    let connect_timeout_ms = request
        .headers()
        .get("connect-timeout-ms")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let settings = FeatureSettings::load(&state.data_dir);
    let Some(commit) = settings.commit.as_ref() else {
        let response = forward_response(state, request).await;
        log_call(
            state,
            LogMeta {
                request_source: "cursor_official",
                provider_id: "cursor-official",
                feature: "commit",
                window_type: &window,
            },
            &path,
            response.status().as_u16(),
            started.elapsed(),
        );
        return response;
    };
    let config = match state.config.load() {
        Ok(c) => c,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let found = config
        .models()
        .into_iter()
        .find(|(provider, model)| {
            provider.id == commit.provider_id && model.id == commit.model_id
        })
        .map(|(provider, model)| (provider.clone(), model.clone()));
    let Some((provider, model)) = found else {
        log_call(
            state,
            LogMeta {
                request_source: "byok",
                provider_id: &commit.provider_id,
                feature: "commit",
                window_type: &window,
            },
            &path,
            409,
            started.elapsed(),
        );
        return (
            StatusCode::CONFLICT,
            format!(
                "commit_model_unavailable: provider={} model={}",
                commit.provider_id, commit.model_id
            ),
        )
            .into_response();
    };
    let Some(api_key) = state.resolve_api_key(&provider.id) else {
        return (
            StatusCode::CONFLICT,
            "commit_model_missing_credentials: 请在 CCS 中补全该供应商 API Key",
        )
            .into_response();
    };
    let body = match axum::body::to_bytes(request.into_body(), 4 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let rpc_request = match proto::decode_unary::<aiserver::WriteGitCommitMessageRequest>(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return (StatusCode::BAD_REQUEST, format!("commit_bad_request: {error}"))
                .into_response()
        }
    };
    if rpc_request.diffs.is_empty() {
        return (StatusCode::BAD_REQUEST, "commit_diffs_required").into_response();
    }
    let messages = build_commit_messages(&rpc_request, &commit.prompt_language);
    let (tx, mut rx) = mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(64);
    // 必须并发排空：主流程 await 期间不会读 rx，否则帧数超过通道容量时发送端会阻塞。
    let collector = tokio::spawn(async move {
        let mut text = String::new();
        while let Some(item) = rx.recv().await {
            let Ok(frame) = item else { continue };
            if let Some(delta) = decode_text_delta_frame(&frame) {
                text.push_str(&delta);
                if text.len() > 40_000 {
                    break;
                }
            }
        }
        text
    });
    let _ = connect_timeout_ms;
    let report = super::run::drive_local_run(
        &state.http,
        &provider,
        &model,
        &api_key,
        &messages,
        &[],
        &[],
        None,
        None,
        None,
        tx,
    )
    .await;
    let raw = collector.await.unwrap_or_default();
    let commit_message = clean_commit_message(&raw);
    let run_status = report.status_code();
    let status = if run_status != 200 {
        run_status
    } else if commit_message.is_empty() {
        502
    } else {
        200
    };
    log_call(
        state,
        LogMeta {
            request_source: "byok",
            provider_id: &provider.id,
            feature: "commit",
            window_type: &window,
        },
        &path,
        status,
        started.elapsed(),
    );
    if status != 200 {
        let detail = report
            .error
            .as_ref()
            .map(|error| error.message.clone())
            .unwrap_or_else(|| "commit generation returned no message".into());
        return (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            format!("commit_generation_failed: {detail}"),
        )
            .into_response();
    }
    proto_response(
        aiserver::WriteGitCommitMessageResponse { commit_message }.encode_to_vec(),
    )
}

fn molten_forward_headers(source: &HeaderMap) -> HeaderMap {
    const ALLOWED_EXACT: [&str; 4] = [
        "content-type",
        "accept",
        "connect-protocol-version",
        "connect-timeout-ms",
    ];
    let mut out = HeaderMap::new();
    for (name, value) in source.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        let allowed = ALLOWED_EXACT.contains(&lower.as_str())
            || lower.starts_with("x-cursor-")
            || lower == "x-request-id";
        // 不透传 authorization/cookie/host 等敏感头；远端 Agent Host 使用自己的握手凭据。
        if allowed {
            out.append(name.clone(), value.clone());
        }
    }
    out
}

struct MoltenStreamLog {
    db: Option<crate::database::Database>,
    path: String,
    started: Instant,
    status: Arc<AtomicU16>,
}

impl Drop for MoltenStreamLog {
    fn drop(&mut self) {
        if let Some(db) = self.db.as_ref() {
            crate::cursor_gateway::usage::record_feature_call(
                db,
                &self.path,
                "byok",
                "cursor-molten",
                "molten",
                "remote_agent_host",
                "unknown",
                self.status.load(Ordering::Relaxed),
                self.started.elapsed().as_millis() as u64,
            );
        }
    }
}

/// Molten relay：仅白名单 RPC；本机无远端配置时透传，有远端地址时按 Connect 帧级转发。
/// 适配说明：CCS 不修改 Molten 本地引擎包，直接在网关侧解析/校验 Connect 帧并流式转发，
/// 支持请求 ID 关联（RunSSE/BidiStream owner，BidiAppend follower）、取消级联、并发上限、
/// 响应头超时与重连退避；失败给结构化错误，不悄悄直连。
async fn handle_molten(state: &AppState, request: Request<Body>, window: String) -> Response {
    let started = Instant::now();
    let path = request.uri().path().to_string();
    let query = request.uri().query().map(|q| q.to_string());
    let settings = FeatureSettings::load(&state.data_dir).molten;
    let relay = MoltenRelay::new(settings.max_concurrency.max(1), settings.timeout_ms.max(1_000));
    let _guard = match relay.acquire(&path) {
        Ok(guard) => guard,
        Err(err) => {
            return (StatusCode::TOO_MANY_REQUESTS, format!("molten_rejected: {err:?}"))
                .into_response();
        }
    };
    let Some(remote) = settings.remote_url.as_deref().filter(|u| !u.trim().is_empty()) else {
        let response = forward_response(state, request).await;
        log_call(
            state,
            LogMeta {
                request_source: "cursor_official",
                provider_id: "cursor-official",
                feature: "molten",
                window_type: &window,
            },
            &path,
            response.status().as_u16(),
            started.elapsed(),
        );
        return response;
    };
    let forward_headers = molten_forward_headers(request.headers());
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_connect_request = content_type.contains("application/connect+proto");
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, 64 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    // 请求侧 Connect 帧校验：拒绝压缩帧/保留位/截断帧，避免把非法流带到远端。
    let mut first_data_payload: Option<Vec<u8>> = None;
    if is_connect_request && !bytes.is_empty() {
        let mut decoder = ConnectFrameDecoder::new();
        let frames = match decoder.push(&bytes).and_then(|frames| {
            decoder.finish()?;
            Ok(frames)
        }) {
            Ok(frames) => frames,
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    format!("molten_bad_frame: {err:?}"),
                )
                    .into_response();
            }
        };
        first_data_payload = frames
            .into_iter()
            .find(|frame| !frame.is_end_stream())
            .map(|frame| frame.payload);
    }
    if first_data_payload.is_none() && !is_connect_request && !bytes.is_empty() {
        first_data_payload = Some(bytes.to_vec());
    }
    let request_id = first_data_payload
        .as_deref()
        .and_then(|payload| molten::extract_request_id(&path, payload))
        .or_else(|| {
            parts
                .headers
                .get("x-request-id")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        });
    let call_guard = if molten::is_streaming_rpc(&path) {
        state.molten_calls.register_owner(request_id)
    } else {
        match state.molten_calls.register_follower(request_id) {
            Ok(guard) => guard,
            Err(_) => {
                log_call(
                    state,
                    LogMeta {
                        request_source: "byok",
                        provider_id: "cursor-molten",
                        feature: "molten",
                        window_type: "remote_agent_host",
                    },
                    &path,
                    499,
                    started.elapsed(),
                );
                return (StatusCode::from_u16(499).unwrap(), "molten_canceled")
                    .into_response();
            }
        }
    };
    if call_guard.is_cancelled() {
        return (StatusCode::from_u16(499).unwrap(), "molten_canceled").into_response();
    }
    let target = format!(
        "{}{}{}",
        remote.trim_end_matches('/'),
        path,
        query.map(|q| format!("?{q}")).unwrap_or_default()
    );
    let max_attempts = 3u32;
    let mut last_error = String::from("unknown");
    let mut upstream_opt = None;
    for attempt in 0..max_attempts {
        let attempt_result = tokio::time::timeout(
            Duration::from_millis(relay.timeout_ms),
            state
                .http
                .post(&target)
                .headers(forward_headers.clone())
                .body(bytes.to_vec())
                .send(),
        )
        .await;
        match attempt_result {
            Ok(Ok(upstream)) => {
                let status = upstream.status();
                let retryable = status.as_u16() == 429 || status.is_server_error();
                if retryable && attempt + 1 < max_attempts {
                    last_error = format!("HTTP {}", status.as_u16());
                    tokio::time::sleep(Duration::from_millis(relay.backoff_ms(attempt))).await;
                    continue;
                }
                upstream_opt = Some(upstream);
                break;
            }
            Ok(Err(error)) => {
                last_error = error.without_url().to_string();
            }
            Err(_) => {
                last_error = format!("response head timeout after {}ms", relay.timeout_ms);
            }
        }
        if attempt + 1 < max_attempts {
            if call_guard.is_cancelled() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(relay.backoff_ms(attempt))).await;
        }
    }
    let Some(upstream) = upstream_opt else {
        log_call(
            state,
            LogMeta {
                request_source: "byok",
                provider_id: "cursor-molten",
                feature: "molten",
                window_type: "remote_agent_host",
            },
            &path,
            502,
            started.elapsed(),
        );
        return (
            StatusCode::BAD_GATEWAY,
            format!("molten_relay_failed: {last_error}"),
        )
            .into_response();
    };
    let status = upstream.status();
    let response_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_connect_response = response_type.contains("application/connect+proto");
    if is_connect_response && status.is_success() {
        let mut upstream_stream = upstream.bytes_stream();
        let mut cancel_rx = call_guard.cancel_rx.clone();
        let mut decoder = ConnectFrameDecoder::new();
        let log_status = Arc::new(AtomicU16::new(status.as_u16()));
        let stream_log = MoltenStreamLog {
            db: state.db.clone(),
            path: path.clone(),
            started,
            status: Arc::clone(&log_status),
        };
        let body_stream = async_stream::stream! {
            // 持有 guard 与日志守卫：响应流被客户端断开时触发取消级联并记录最终状态。
            let _guard = call_guard;
            let _log_guard = stream_log;
            let mut frame_error: Option<String> = None;
            if *cancel_rx.borrow() {
                log_status.store(499, Ordering::Relaxed);
                return;
            }
            loop {
                let next = tokio::select! {
                    changed = cancel_rx.changed() => {
                        let cancelled = changed.is_err() || *cancel_rx.borrow();
                        if cancelled {
                            log_status.store(499, Ordering::Relaxed);
                            break;
                        }
                        continue;
                    }
                    chunk = upstream_stream.next() => chunk,
                };
                match next {
                    Some(Ok(chunk)) => match decoder.push(&chunk) {
                        Ok(frames) => {
                            let mut forward = Vec::with_capacity(chunk.len());
                            for frame in frames {
                                if frame.is_end_stream() {
                                    if let Some(error) = molten::end_stream_error(&frame.payload) {
                                        frame_error = Some(error);
                                    }
                                }
                                forward.extend_from_slice(&molten::encode_frame(
                                    frame.flags,
                                    &frame.payload,
                                ));
                            }
                            if !forward.is_empty() {
                                yield Ok::<Bytes, std::io::Error>(Bytes::from(forward));
                            }
                        }
                        Err(err) => {
                            frame_error = Some(format!("bad_frame:{err:?}"));
                            break;
                        }
                    },
                    Some(Err(err)) => {
                        frame_error = Some(err.without_url().to_string());
                        break;
                    }
                    None => {
                        if let Err(err) = decoder.finish() {
                            frame_error = Some(format!("truncated:{err:?}"));
                        }
                        break;
                    }
                }
            }
            if let Some(error) = frame_error {
                let _ = error;
                log_status.store(502, Ordering::Relaxed);
            }
        };
        let mut response = Response::new(Body::from_stream(body_stream));
        *response.status_mut() = status;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/connect+proto"),
        );
        return response;
    }
    // 一元响应/错误响应：限时读完，保留原始 content-type 与状态码。
    let data = match tokio::time::timeout(
        Duration::from_millis(relay.timeout_ms),
        upstream.bytes(),
    )
    .await
    {
        Ok(Ok(data)) => data,
        Ok(Err(error)) => {
            log_call(
                state,
                LogMeta {
                    request_source: "byok",
                    provider_id: "cursor-molten",
                    feature: "molten",
                    window_type: "remote_agent_host",
                },
                &path,
                502,
                started.elapsed(),
            );
            return (
                StatusCode::BAD_GATEWAY,
                format!("molten_relay_failed: {}", error.without_url()),
            )
                .into_response();
        }
        Err(_) => {
            log_call(
                state,
                LogMeta {
                    request_source: "byok",
                    provider_id: "cursor-molten",
                    feature: "molten",
                    window_type: "remote_agent_host",
                },
                &path,
                502,
                started.elapsed(),
            );
            return (StatusCode::BAD_GATEWAY, "molten_relay_failed: body timeout")
                .into_response();
        }
    };
    let mut error_status = None;
    if response_type.contains("application/connect+proto") {
        let mut decoder = ConnectFrameDecoder::new();
        match decoder.push(&data).and_then(|frames| {
            decoder.finish()?;
            Ok(frames)
        }) {
            Ok(frames) => {
                for frame in frames {
                    if frame.is_end_stream() {
                        if let Some(error) = molten::end_stream_error(&frame.payload) {
                            error_status = Some(error);
                        }
                    }
                }
            }
            Err(err) => {
                log_call(
                    state,
                    LogMeta {
                        request_source: "byok",
                        provider_id: "cursor-molten",
                        feature: "molten",
                        window_type: "remote_agent_host",
                    },
                    &path,
                    400,
                    started.elapsed(),
                );
                return (StatusCode::BAD_GATEWAY, format!("molten_bad_frame: {err:?}"))
                    .into_response();
            }
        }
    }
    let log_status = if error_status.is_some() { 502 } else { status.as_u16() };
    log_call(
        state,
        LogMeta {
            request_source: "byok",
            provider_id: "cursor-molten",
            feature: "molten",
            window_type: "remote_agent_host",
        },
        &path,
        log_status,
        started.elapsed(),
    );
    let mut response = Response::new(Body::from(data));
    *response.status_mut() = status;
    if let Ok(ct) = HeaderValue::from_str(&response_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, ct);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_settings_round_trip_and_fallback() {
        let dir = std::env::temp_dir().join(format!("cc-switch-feature-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = FeatureSettings::default();
        settings.commit = Some(CommitConfig {
            provider_id: "p".into(),
            model_id: "m".into(),
            prompt_language: "zh-CN".into(),
        });
        settings.tab = TabMode::Custom {
            url: "https://tab.example".into(),
        };
        settings.save(&dir).unwrap();
        let loaded = FeatureSettings::load(&dir);
        assert_eq!(loaded.tab, settings.tab);
        assert_eq!(loaded.commit, settings.commit);
        std::fs::write(FeatureSettings::path(&dir), "{broken").unwrap();
        assert_eq!(FeatureSettings::load(&dir).tab, TabMode::Official);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_request_decodes_connect_unary_and_builds_prompt() {
        let request = aiserver::WriteGitCommitMessageRequest {
            diffs: vec!["diff --git a/a.rs b/a.rs\n+hello".into()],
            previous_commit_messages: vec!["feat: previous".into()],
        };
        let framed = proto::encode_message(&request);
        let decoded = proto::decode_unary::<aiserver::WriteGitCommitMessageRequest>(&framed)
            .expect("decode commit request");
        assert_eq!(decoded.diffs, request.diffs);
        let messages = build_commit_messages(&decoded, "zh-CN");
        assert_eq!(messages.len(), 2);
        assert!(messages[0].text_content().contains("zh-CN"));
        let user = messages[1].text_content();
        assert!(user.contains("feat: previous"));
        assert!(user.contains("+hello"));
    }

    #[test]
    fn commit_response_frame_and_generated_text_are_cleaned() {
        let raw = "  ```\nfeat: add cursor commit\n``` \n";
        assert_eq!(clean_commit_message(raw), "feat: add cursor commit");
        let frame = proto::encode_message(&agent::text_delta("feat: x"));
        assert_eq!(decode_text_delta_frame(&frame).as_deref(), Some("feat: x"));
        let thinking = proto::encode_message(&agent::thinking_delta("hidden"));
        assert_eq!(decode_text_delta_frame(&thinking), None);
        let response = aiserver::WriteGitCommitMessageResponse {
            commit_message: "feat: x".into(),
        };
        let decoded =
            aiserver::WriteGitCommitMessageResponse::decode(response.encode_to_vec().as_slice())
                .unwrap();
        assert_eq!(decoded.commit_message, "feat: x");
    }

    #[test]
    fn tab_failover_status_and_headers() {
        assert!(tab_failover_status(503));
        assert!(tab_failover_status(429));
        assert!(!tab_failover_status(200));
        assert!(!tab_failover_status(400));
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("api2.cursor.sh"));
        headers.insert("x-server-upstream-url", HeaderValue::from_static("https://x"));
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer secret"));
        headers.insert("connection", HeaderValue::from_static("keep-alive"));
        let cleaned = tab_request_headers(&headers);
        assert!(cleaned.get(header::HOST).is_none());
        assert!(cleaned.get("x-server-upstream-url").is_none());
        assert!(cleaned.get("connection").is_none());
        assert!(cleaned.get(header::AUTHORIZATION).is_some());
    }

    fn test_proto_string(field: u32, value: &str) -> Vec<u8> {
        let mut out = vec![((field << 3) | 2) as u8, value.len() as u8];
        out.extend_from_slice(value.as_bytes());
        out
    }

    fn molten_test_state(dir: &std::path::Path, remote: String) -> AppState {
        let mut settings = FeatureSettings::default();
        settings.molten = MoltenSettings {
            remote_url: Some(remote),
            max_concurrency: 4,
            timeout_ms: 5_000,
        };
        settings.save(dir).unwrap();
        AppState::new(crate::cursor_gateway::config::ConfigStore::new(
            dir.join("cursor-gateway").join("catalog.json"),
        ))
        .unwrap()
    }

    #[tokio::test]
    async fn molten_relay_streams_connect_frames_across_chunks() {
        use axum::routing::post;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/agent.v1.AgentService/RunSSE",
            post(|| async {
                let mut joined = molten::encode_frame(0, b"event-1");
                joined.extend_from_slice(&molten::encode_frame(2, br#"{"error":null}"#));
                let body = Body::from_stream(async_stream::stream! {
                    yield Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&joined[..3]));
                    yield Ok(Bytes::from(joined[3..].to_vec()));
                });
                ([(header::CONTENT_TYPE, "application/connect+proto")], body)
            }),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let dir = std::env::temp_dir().join(format!("cc-switch-molten-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = molten_test_state(&dir, format!("http://{addr}"));
        let payload = test_proto_string(1, "req-stream-1");
        let request = Request::builder()
            .method("POST")
            .uri("/agent.v1.AgentService/RunSSE")
            .header(header::CONTENT_TYPE, "application/connect+proto")
            .body(Body::from(molten::encode_frame(0, &payload)))
            .unwrap();
        let response = handle_molten(&state, request, "remote_agent_host".into()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/connect+proto")
        );
        let body = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let mut decoder = ConnectFrameDecoder::new();
        let frames = decoder.push(&body).unwrap();
        decoder.finish().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].payload, b"event-1");
        assert!(frames[1].is_end_stream());
        assert_eq!(frames[1].payload, br#"{"error":null}"#);
        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn molten_relay_rejects_bad_frames_and_canceled_followers() {
        let dir = std::env::temp_dir().join(format!("cc-switch-molten-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = molten_test_state(&dir, "http://127.0.0.1:9".into());
        let bad = Request::builder()
            .method("POST")
            .uri("/agent.v1.AgentService/RunSSE")
            .header(header::CONTENT_TYPE, "application/connect+proto")
            .body(Body::from(vec![0x01u8, 0, 0, 0, 1, 0]))
            .unwrap();
        let response = handle_molten(&state, bad, "remote_agent_host".into()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("molten_bad_frame"));

        // 已经取消的 request_id：后续 BidiAppend follower 直接被拒绝，不再请求远端。
        let owner = state.molten_calls.register_owner(Some("req-cancel".into()));
        drop(owner);
        let mut bidi = vec![((2 << 3) | 2) as u8];
        let inner = test_proto_string(1, "req-cancel");
        bidi.push(inner.len() as u8);
        bidi.extend_from_slice(&inner);
        let append = Request::builder()
            .method("POST")
            .uri("/aiserver.v1.BidiService/BidiAppend")
            .header(header::CONTENT_TYPE, "application/connect+proto")
            .body(Body::from(molten::encode_frame(0, &bidi)))
            .unwrap();
        let response = handle_molten(&state, append, "remote_agent_host".into()).await;
        assert_eq!(response.status().as_u16(), 499);
        let _ = std::fs::remove_dir_all(&dir);
    }
}