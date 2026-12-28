//! 接管层诊断记录（脱敏 JSONL）。
//!
//! 每条记录描述一次自检、测试请求、真实客户端请求、接管/还原或迁移：
//! 平台、Cursor 版本（可得时）、窗口类型、账号状态（未知就写 unknown）、供应商、
//! 模型、用户网络偏好、实际协商协议、请求来源、结果与时间。
//!
//! **绝不写入**：API Key、Authorization 头、完整对话正文、图片内容。`detail`
//! 只保留经过 [`redact_detail`] 处理的短文本（截断 + 抹掉疑似凭据）。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::settings::{self, SettingsFiles};
use crate::error::AppError;

const DIAGNOSTICS_RELATIVE_PATH: &str = "cursor-gateway/diagnostics.jsonl";
/// 日志最多保留的行数；超过后丢弃最旧的记录。
const MAX_RECORDS: usize = 500;
const MAX_DETAIL_CHARS: usize = 400;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticRecord {
    pub id: String,
    /// RFC 3339 时间戳（UTC）。
    pub timestamp: String,
    /// `self_check` | `model_test` | `client_request` | `takeover` | `restore` | `migration`
    pub kind: String,
    pub platform: String,
    #[serde(default)]
    pub cursor_version: Option<String>,
    /// `ide` | `agents_window` | `unknown`
    #[serde(default = "default_unknown")]
    pub window_kind: String,
    /// `free` | `paid` | `unknown`（只按官方可见信息填，不猜）
    #[serde(default = "default_unknown")]
    pub account_state: String,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub provider_name: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
    /// 客户端可见的稳定模型别名。
    #[serde(default)]
    pub model_id: Option<String>,
    /// 发给上游的真实型号。
    #[serde(default)]
    pub upstream_model: Option<String>,
    /// `http2_default` | `http1_1` | `unknown`（用户偏好，不代表实际协议）
    #[serde(default = "default_unknown")]
    pub network_preference: String,
    /// 上游请求实际协商到的协议；不能当作客户端协议的证据。
    #[serde(default = "default_unknown")]
    pub upstream_protocol: String,
    /// 客户端 ↔ 本地网关实际观察到的协议；不可观测时为 `unknown`。
    #[serde(default = "default_unknown")]
    pub client_protocol: String,
    /// `byok` | `cursor_official` | `byok_test` | `self_check`
    #[serde(default = "default_unknown")]
    pub request_source: String,
    /// `ok` | `error` | `cancelled` | `skipped` | `unknown`
    pub result: String,
    #[serde(default)]
    pub error_kind: Option<String>,
    #[serde(default)]
    pub http_status: Option<u16>,
    #[serde(default)]
    pub input_tokens: Option<i64>,
    #[serde(default)]
    pub output_tokens: Option<i64>,
    #[serde(default)]
    pub cache_read_tokens: Option<i64>,
    #[serde(default)]
    pub cache_creation_tokens: Option<i64>,
    #[serde(default)]
    pub reasoning_tokens: Option<i64>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub detail: Option<String>,
}

fn default_unknown() -> String {
    "unknown".to_string()
}

impl DiagnosticRecord {
    pub fn new(kind: &str, result: &str) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            timestamp: Utc::now().to_rfc3339(),
            kind: kind.to_string(),
            platform: std::env::consts::OS.to_string(),
            cursor_version: None,
            window_kind: "unknown".to_string(),
            account_state: "unknown".to_string(),
            provider_id: None,
            provider_name: None,
            protocol: None,
            model_id: None,
            upstream_model: None,
            network_preference: "unknown".to_string(),
            upstream_protocol: "unknown".to_string(),
            client_protocol: "unknown".to_string(),
            request_source: "unknown".to_string(),
            result: result.to_string(),
            error_kind: None,
            http_status: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: None,
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl AsRef<str>) -> Self {
        self.detail = Some(redact_detail(detail.as_ref()));
        self
    }
}

/// 只保留脱敏后的短文本：抹掉疑似密钥 / Bearer 令牌，再截断。
pub fn redact_detail(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_DETAIL_CHARS));
    for (index, token) in text.split_whitespace().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        if looks_secret(token) {
            out.push_str("[redacted]");
        } else {
            out.push_str(token);
        }
    }
    if out.chars().count() > MAX_DETAIL_CHARS {
        let truncated: String = out.chars().take(MAX_DETAIL_CHARS).collect();
        return format!("{truncated}…");
    }
    out
}

fn looks_secret(token: &str) -> bool {
    let trimmed = token.trim_matches(|c: char| c == '"' || c == ',' || c == ';' || c == '\'');
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("bearer")
        || lower.starts_with("sk-")
        || lower.starts_with("sk_")
        || lower.starts_with("aiza")
        || lower.starts_with("xai-")
        || lower.starts_with("gsk_")
        || lower.contains("api_key=")
        || lower.contains("apikey=")
        || lower.contains("key=")
        || lower.contains("authorization:")
        || lower.contains("x-api-key")
    {
        return true;
    }
    // 长的不含常见标点的 hex/base64 串视作疑似凭据。
    trimmed.len() >= 32
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

/// JSONL 诊断日志存储。
#[derive(Debug, Clone)]
pub struct DiagnosticLog {
    path: PathBuf,
}

impl DiagnosticLog {
    pub fn from_data_dir(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(DIAGNOSTICS_RELATIVE_PATH),
        }
    }

    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 追加一条记录。写失败只记日志，不阻断主流程。
    pub fn append(&self, record: &DiagnosticRecord) {
        if let Err(error) = self.try_append(record) {
            log::warn!("[CursorGateway] 写入诊断记录失败: {error}");
        }
    }

    pub fn try_append(&self, record: &DiagnosticRecord) -> Result<(), AppError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|error| AppError::io(parent, error))?;
        }
        let line = serde_json::to_string(record)
            .map_err(|error| AppError::Config(format!("serialize diagnostic record: {error}")))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|error| AppError::io(&self.path, error))?;
        writeln!(file, "{line}").map_err(|error| AppError::io(&self.path, error))?;
        drop(file);
        self.trim_if_needed();
        Ok(())
    }

    fn trim_if_needed(&self) {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return;
        };
        let count = text.lines().count();
        if count <= MAX_RECORDS {
            return;
        }
        let keep_from = count - MAX_RECORDS;
        let kept: Vec<&str> = text.lines().skip(keep_from).collect();
        let body = format!("{}\n", kept.join("\n"));
        if let Err(error) = fs::write(&self.path, body) {
            log::warn!("[CursorGateway] 裁剪诊断日志失败: {error}");
        }
    }

    /// 最近的记录（按时间正序返回，最多 `limit` 条）。
    pub fn list(&self, limit: usize) -> Vec<DiagnosticRecord> {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        let mut records: Vec<DiagnosticRecord> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str::<DiagnosticRecord>(line).ok())
            .collect();
        if records.len() > limit {
            records = records.split_off(records.len() - limit);
        }
        records
    }

    pub fn clear(&self) -> Result<(), AppError> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(AppError::io(&self.path, error)),
        }
    }
}

/// 进程内脱敏计数：只记次数，不记 token、请求体或 payload。
#[derive(Debug, Default)]
pub struct GatewayCounters {
    account_intercept_hits: AtomicU64,
    account_local_token_hits: AtomicU64,
    account_free_cache_hits: AtomicU64,
    account_stripe_free_hits: AtomicU64,
    account_fallback_hits: AtomicU64,
    agent_v1_run_requests: AtomicU64,
    agent_v1_run_ws_upgrades: AtomicU64,
    ws_404_responses: AtomicU64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayCountersSnapshot {
    pub account_intercept_hits: u64,
    pub account_local_token_hits: u64,
    pub account_free_cache_hits: u64,
    pub account_stripe_free_hits: u64,
    pub account_fallback_hits: u64,
    pub agent_v1_run_requests: u64,
    pub agent_v1_run_ws_upgrades: u64,
    pub ws_404_responses: u64,
}

impl GatewayCounters {
    pub fn new() -> Self {
        Self::default()
    }

    /// 命中一次账号响应层本地 Ultra 响应；`mode` 只存计数维度，不存凭据。
    pub fn record_account_hit(&self, mode: &str) {
        self.account_intercept_hits.fetch_add(1, Ordering::Relaxed);
        match mode {
            "local_token" => {
                self.account_local_token_hits.fetch_add(1, Ordering::Relaxed);
            }
            "free_cache" => {
                self.account_free_cache_hits.fetch_add(1, Ordering::Relaxed);
            }
            "stripe_free" => {
                self.account_stripe_free_hits.fetch_add(1, Ordering::Relaxed);
            }
            "stripe_fallback" => {
                self.account_fallback_hits.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    pub fn record_agent_v1_run(&self) {
        self.agent_v1_run_requests.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_agent_v1_run_upgrade(&self) {
        self.agent_v1_run_ws_upgrades.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_ws_404(&self) {
        self.ws_404_responses.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> GatewayCountersSnapshot {
        GatewayCountersSnapshot {
            account_intercept_hits: self.account_intercept_hits.load(Ordering::Relaxed),
            account_local_token_hits: self.account_local_token_hits.load(Ordering::Relaxed),
            account_free_cache_hits: self.account_free_cache_hits.load(Ordering::Relaxed),
            account_stripe_free_hits: self.account_stripe_free_hits.load(Ordering::Relaxed),
            account_fallback_hits: self.account_fallback_hits.load(Ordering::Relaxed),
            agent_v1_run_requests: self.agent_v1_run_requests.load(Ordering::Relaxed),
            agent_v1_run_ws_upgrades: self.agent_v1_run_ws_upgrades.load(Ordering::Relaxed),
            ws_404_responses: self.ws_404_responses.load(Ordering::Relaxed),
        }
    }
}

/// 从设置文件读取用户的网络兼容偏好（只读偏好，不代表实际协议）。
pub fn network_preference(files: &SettingsFiles) -> String {
    let text = match fs::read_to_string(&files.settings) {
        Ok(text) => text,
        Err(_) => return "unknown".to_string(),
    };
    let Ok(doc) = crate::jsonc_document::JsoncDocument::parse(&text) else {
        return "unknown".to_string();
    };
    match doc.value().get(settings::LEGACY_HTTP2_KEY).and_then(|v| v.as_bool()) {
        Some(true) => "http1_1".to_string(),
        Some(false) | None => "http2_default".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_detail_removes_secrets_and_truncates() {
        let line = "provider failed: Authorization: Bearer sk-abc123 key=supersecret";
        let redacted = redact_detail(line);
        assert!(!redacted.contains("sk-abc123"));
        assert!(redacted.contains("[redacted]"));

        let long = "x".repeat(1000);
        assert!(redact_detail(&long).chars().count() <= MAX_DETAIL_CHARS + 1);
    }

    #[test]
    fn log_round_trips_and_keeps_last_records() {
        let dir = tempfile::tempdir().unwrap();
        let log = DiagnosticLog::new(dir.path().join("diag.jsonl"));
        for index in 0..3 {
            let mut record = DiagnosticRecord::new("self_check", "ok");
            record.detail = Some(format!("run {index}"));
            log.try_append(&record).unwrap();
        }
        let records = log.list(2);
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].detail.as_deref(), Some("run 2"));
        assert_eq!(records[0].platform, std::env::consts::OS);
        log.clear().unwrap();
        assert!(log.list(10).is_empty());
    }
}