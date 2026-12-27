//! P3b 运行时接入：TAB / Commit / checkpoint / MCP / Molten 进入实际请求路径，
//! 由 `policy` 的路由决策驱动；不落盘任何正文，日志复用统一 `proxy_request_logs`。

use std::path::Path;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::adapters::ChatMessage;
use super::features;
use super::policy::{CommitConfig, MoltenRelay, TabMode, TabRelay};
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

/// fallback 分发：显式区分 TAB / Commit / checkpoint / MCP / Molten / 官方透传，
/// 不把所有请求都当 Agent 对话。
pub async fn dispatch(state: &AppState, request: Request<Body>) -> Response {
    let path = request.uri().path().to_string();
    let feature = features::classify_feature(&path);
    let window = window_from_request(&request);
    match feature {
        "tab" => handle_tab(state, request, window).await,
        "commit" => handle_commit(state, request, window).await,
        "checkpoint" | "mcp" if !path.to_ascii_lowercase().contains("molten") => {
            handle_local(state, request, feature, window).await
        }
        "molten" if MoltenRelay::allow(&path) => handle_molten(state, request, window).await,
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
    let node = match relay.next_node(&nodes) {
        Ok(node) => node,
        Err(code) => return (StatusCode::BAD_GATEWAY, code).into_response(),
    };
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, 64 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let url = format!("{}{}", node.trim_end_matches('/'), path_with_query(&parts.uri));
    let mut builder = state
        .http
        .post(&url)
        .timeout(Duration::from_millis(timeout_ms))
        .body(bytes);
    if let Some(content_type) = parts.headers.get(header::CONTENT_TYPE) {
        builder = builder.header(header::CONTENT_TYPE, content_type);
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
                    provider_id: "cursor-tab",
                    feature: "tab",
                    window_type: &window,
                },
                &path,
                status.as_u16(),
                started.elapsed(),
            );
            let mut response = Response::new(Body::from(data));
            *response.status_mut() =
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK);
            if let Some(ct) = content_type {
                response.headers_mut().insert(header::CONTENT_TYPE, ct);
            }
            response
        }
        Err(error) => {
            // 结构化失败原因，不静默回退官方直连。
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
                format!("tab_relay_failed: {}", error.without_url()),
            )
                .into_response()
        }
    }
}

fn path_with_query(uri: &axum::http::Uri) -> String {
    match uri.query() {
        Some(q) => format!("{}?{}", uri.path(), q),
        None => uri.path().to_string(),
    }
}

fn printable_body_summary(bytes: &[u8], limit: usize) -> String {
    let text: String = bytes
        .iter()
        .map(|b| if (0x20..0x7f).contains(b) || *b == b'\n' { *b as char } else { ' ' })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(limit).collect()
}

/// Commit：独立 model/provider + prompt 语言；失效时报结构化错误，不静默替换。
async fn handle_commit(state: &AppState, request: Request<Body>, window: String) -> Response {
    let started = Instant::now();
    let path = request.uri().path().to_string();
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
    let summary = printable_body_summary(&body, 12_000);
    let messages = vec![
        ChatMessage::text(
            "system",
            format!(
                "You are a git commit message generator. Write the commit message in {}.",
                commit.prompt_language
            ),
        ),
        ChatMessage::text("user", format!("Generate a concise commit message for: {summary}")),
    ];
    let (tx, mut rx) = mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(64);
    let report = super::run::drive_local_run(
        &state.http,
        &provider,
        &model,
        &api_key,
        &messages,
        tx,
    )
    .await;
    let mut collected = String::new();
    while let Ok(item) = rx.try_recv() {
        if let Ok(chunk) = item {
            collected.push_str(&String::from_utf8_lossy(&chunk));
            if collected.len() > 20_000 {
                break;
            }
        }
    }
    let status = report.status_code();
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
    let payload = serde_json::json!({
        "status": status,
        "provider_id": provider.id,
        "model_id": model.id,
        "prompt_language": commit.prompt_language,
        "upstream_protocol": report.outcome.as_ref().and_then(|o| o.upstream_protocol.clone()),
        "commit_message": collected,
    });
    (StatusCode::OK, axum::Json(payload)).into_response()
}

/// checkpoint / MCP：固定本地处理（AlwaysLocal），返回空 proto 应答，不落盘正文。
async fn handle_local(
    state: &AppState,
    request: Request<Body>,
    feature: &str,
    window: String,
) -> Response {
    let started = Instant::now();
    let path = request.uri().path().to_string();
    let response = proto_response(Vec::new());
    log_call(
        state,
        LogMeta {
            request_source: "byok",
            provider_id: "cursor-local",
            feature,
            window_type: &window,
        },
        &path,
        200,
        started.elapsed(),
    );
    response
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
}