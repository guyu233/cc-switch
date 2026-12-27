//! P3b 运行时接入：TAB / Commit / checkpoint / MCP / Molten 进入实际请求路径，
//! 由 `policy` 的路由决策驱动；不落盘任何正文，日志复用统一 `proxy_request_logs`。

use std::path::Path;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use prost::Message;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::adapters::ChatMessage;
use super::features;
use super::policy::{CommitConfig, MoltenRelay, TabMode, TabRelay};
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
        _ => forward_response(state, request).await,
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
        TabMode::Custom { url } => relay_tab(state, request, vec![url.clone()], 5_000, window).await,
        TabMode::PublicPool { nodes, sticky } => {
            let mut nodes = nodes.clone();
            if let Some(sticky) = sticky {
                if let Some(pos) = nodes.iter().position(|n| n == sticky) {
                    nodes.rotate_left(pos);
                }
            }
            relay_tab(state, request, nodes, 3_000, window).await
        }
    }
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
    timeout_ms: u64,
    window: String,
) -> Response {
    let started = Instant::now();
    let path = request.uri().path().to_string();
    if nodes.is_empty() {
        return (StatusCode::BAD_GATEWAY, "tab_no_configured_node").into_response();
    }
    let mut relay = TabRelay::new(nodes.clone(), timeout_ms);
    let first = match relay.next_node(&nodes) {
        Ok(node) => node,
        Err(code) => return (StatusCode::BAD_GATEWAY, code).into_response(),
    };
    // 同一轮按 sticky 首选开始，失败后依次尝试其余已配置节点；不静默回退官方直连。
    let mut order = vec![first.clone()];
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
                    relay.mark_result(node, false);
                    last_error = Some(format!("HTTP {}", status.as_u16()));
                    continue;
                }
                relay.mark_result(node, !tab_failover_status(status.as_u16()));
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
                relay.mark_result(node, false);
                last_error = Some(error.without_url().to_string());
            }
        }
    }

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
    let agent::agent_server_message::Message::InteractionUpdate(update) = message.message?;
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

/// Molten relay：仅白名单 RPC；本机无远端配置时透传，有远端地址时转发；
/// 并发上限与超时由 MoltenRelay 约束，失败给结构化错误，不悄悄直连。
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
    let target = format!(
        "{}{}{}",
        remote.trim_end_matches('/'),
        path,
        query.map(|q| format!("?{q}")).unwrap_or_default()
    );
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, 64 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let mut builder = state
        .http
        .post(&target)
        .timeout(Duration::from_millis(settings.timeout_ms))
        .body(bytes);
    for name in [header::CONTENT_TYPE, header::ACCEPT] {
        if let Some(value) = parts.headers.get(&name) {
            builder = builder.header(name, value);
        }
    }
    match builder.send().await {
        Ok(upstream) => {
            let status = upstream.status();
            let content_type = upstream.headers().get(header::CONTENT_TYPE).cloned();
            let data = upstream.bytes().await.unwrap_or_default();
            log_call(
                state,
                LogMeta {
                    request_source: "byok",
                    provider_id: "cursor-molten",
                    feature: "molten",
                    window_type: "remote_agent_host",
                },
                &path,
                status.as_u16(),
                started.elapsed(),
            );
            let mut response = Response::new(Body::from(data));
            *response.status_mut() =
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK);
            if let Some(ct) = content_type {
                let ct = HeaderValue::from_bytes(ct.as_bytes()).ok();
                if let Some(ct) = ct {
                    response.headers_mut().insert(header::CONTENT_TYPE, ct);
                }
            }
            response
        }
        Err(error) => {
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
            (
                StatusCode::BAD_GATEWAY,
                format!("molten_relay_failed: {}", error.without_url()),
            )
                .into_response()
        }
    }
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
}