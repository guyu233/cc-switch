//! Cursor 真实客户端请求的用量落库：复用 CC Switch 的 `proxy_request_logs`
//! （以及由它归档的 `usage_daily_rollups`），不另建统计系统。
//!
//! - `app_type = "cursor"`，与 Grok CLI（`grokbuild`）分开；`provider_id` 是 Cursor
//!   供应商行的 ID（同名模型不会串到另一家）。
//! - `request_model` 存客户端别名（稳定模型 ID），`model` 存真实上游型号，
//!   `pricing_model` 存计价依据（未配置价格时不写计价基准，cost 为空，明确表示
//!   「未配置价格」而不是「免费」）。
//! - 测试请求不写入本表（只进诊断记录），不污染生产用量与日汇总。

use rust_decimal::Decimal;

use super::run::RunReport;
use super::server::LocalRun;
use crate::database::Database;
use crate::proxy::usage::calculator::CostCalculator;
use crate::proxy::usage::logger::{CursorLogMeta, RequestLog, UsageLogger};
use crate::proxy::usage::parser::TokenUsage;

pub const CURSOR_APP_TYPE: &str = "cursor";

/// 把一次真实客户端请求写入统一请求日志（失败只告警，不影响已经结束的回复）。
pub fn record_client_request(
    db: &Database,
    run: &LocalRun,
    report: &RunReport,
    request_id: &str,
) {
    let outcome = report.outcome.as_ref();
    let total_input = outcome.and_then(|o| o.input_tokens).unwrap_or(0).max(0) as u32;
    let output = outcome.and_then(|o| o.output_tokens).unwrap_or(0).max(0) as u32;
    let cache_read = outcome.and_then(|o| o.cache_read_tokens).unwrap_or(0).max(0) as u32;
    let cache_creation = outcome
        .and_then(|o| o.cache_creation_tokens)
        .unwrap_or(0)
        .max(0) as u32;
    // 统一按「fresh input」写入（cursor 不在 cache-inclusive 应用名单里）。
    let fresh_input = total_input
        .saturating_sub(cache_read)
        .saturating_sub(cache_creation);
    let usage = TokenUsage {
        input_tokens: fresh_input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_creation,
        cache_creation_1h_tokens: 0,
        model: Some(run.model.upstream_model.clone()),
        message_id: None,
    };
    let status_code = report.status_code();
    let success = (200..300).contains(&status_code);

    let logger = UsageLogger::new(db).with_reasoning_effort(run.model.reasoning_effort.as_deref());
    let pricing = logger
        .get_model_pricing(&run.model.upstream_model)
        .ok()
        .flatten();
    let cost = if success {
        CostCalculator::try_calculate_for_app(
            CURSOR_APP_TYPE,
            &usage,
            pricing.as_ref(),
            Decimal::ONE,
        )
    } else {
        None
    };
    let pricing_model = if pricing.is_some() {
        run.model.upstream_model.clone()
    } else {
        String::new()
    };
    let error_message = report
        .error
        .as_ref()
        .map(|error| format!("{}: {}", error.kind, error.message));
    let log = RequestLog {
        request_id: format!("cursor:{request_id}"),
        provider_id: run.provider.id.clone(),
        app_type: CURSOR_APP_TYPE.to_string(),
        model: run.model.upstream_model.clone(),
        request_model: run.model.id.clone(),
        pricing_model,
        usage,
        cost,
        latency_ms: report.duration_ms,
        first_token_ms: report.first_token_ms,
        status_code,
        error_message,
        session_id: run.conversation_id.clone(),
        provider_type: Some(format!(
            "cursor_gateway:{}",
            run.provider.protocol.as_str()
        )),
        is_streaming: true,
        cost_multiplier: "1.0".to_string(),
        pricing_tier: None,
        cursor_meta: Some(CursorLogMeta {
            request_source: "byok".to_string(),
            feature: run.feature.clone(),
            window_type: run.window_type.clone(),
            upstream_protocol: outcome.and_then(|o| o.upstream_protocol.clone()),
            client_protocol: Some(run.client_protocol.clone()),
            error_kind: report.error.as_ref().map(|error| error.kind.to_string()),
            is_test: false,
        }),
    };
    if let Err(error) = logger.log_request(&log) {
        log::warn!("[CursorGateway] 写入 Cursor 请求日志失败: {error}");
    }
}

/// 官方透传请求（未知/Auto/官方模型或未托管会话）同样写入统一请求日志，
/// 明确标记 `cursor_official`，不计价、不记 token（真实用量仍归 Cursor 官方账单），
/// 避免出现「隐式换供应商」或官方请求在用量页里消失。
pub fn record_official_passthrough(
    db: &Database,
    request_id: &str,
    client_protocol: &str,
    feature: &str,
    window_type: &str,
    status_code: u16,
    duration_ms: u64,
) {
    record_feature_call(
        db,
        request_id,
        "cursor_official",
        "cursor-official",
        feature,
        window_type,
        client_protocol,
        status_code,
        duration_ms,
    );
}

/// 功能路由（TAB/Commit/checkpoint/MCP/Molten）的统一日志写入：不记 token、不计费，
/// 来源明确为 `byok` 或 `cursor_official`，正文不落盘。
#[allow(clippy::too_many_arguments)]
pub fn record_feature_call(
    db: &Database,
    request_id: &str,
    request_source: &str,
    provider_id: &str,
    feature: &str,
    window_type: &str,
    client_protocol: &str,
    status_code: u16,
    duration_ms: u64,
) {
    let logger = UsageLogger::new(db);
    let usage = TokenUsage {
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        cache_creation_1h_tokens: 0,
        model: None,
        message_id: None,
    };
    let success = (200..300).contains(&status_code);
    let log = RequestLog {
        request_id: format!("cursor:{request_id}"),
        provider_id: provider_id.to_string(),
        app_type: CURSOR_APP_TYPE.to_string(),
        model: String::new(),
        request_model: String::new(),
        pricing_model: String::new(),
        usage,
        cost: None,
        latency_ms: duration_ms,
        first_token_ms: None,
        status_code,
        error_message: if success {
            None
        } else {
            Some(format!("{request_source} status {status_code}"))
        },
        session_id: None,
        provider_type: Some(request_source.to_string()),
        is_streaming: !matches!(feature, "checkpoint" | "mcp"),
        cost_multiplier: "1.0".to_string(),
        pricing_tier: None,
        cursor_meta: Some(CursorLogMeta {
            request_source: request_source.to_string(),
            feature: feature.to_string(),
            window_type: window_type.to_string(),
            upstream_protocol: None,
            client_protocol: Some(client_protocol.to_string()),
            error_kind: if success {
                None
            } else {
                Some("upstream_error".to_string())
            },
            is_test: false,
        }),
    };
    if let Err(error) = logger.log_request(&log) {
        log::warn!("[CursorGateway] 写入功能路由日志失败: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor_gateway::adapters::UsageOutcome;
    use crate::cursor_gateway::config::{ModelCapabilities, ModelConfig, ProviderConfig, Protocol};
    use crate::services::usage_stats::LogFilters;
    use serde_json::Map;

    fn test_run() -> LocalRun {
        let model = ModelConfig {
            entry_id: "entry-1".into(),
            id: "alias-1".into(),
            display_name: "Alias One".into(),
            upstream_model: "upstream-1".into(),
            enabled: true,
            order: 0,
            notes: String::new(),
            context_window: None,
            max_output_tokens: None,
            reasoning_effort: Some("high".into()),
            capabilities: ModelCapabilities::default(),
            discovered: false,
            availability: "available".into(),
            extra: Map::new(),
        };
        LocalRun {
            provider: ProviderConfig {
                id: "prov-a".into(),
                name: "Alpha".into(),
                protocol: Protocol::OpenAiChat,
                base_url: "https://api.alpha.test/v1".into(),
                full_url: false,
                enabled: true,
                preset: "custom".into(),
                models: vec![model.clone()],
            },
            model,
            messages: Vec::new(),
            tools: Vec::new(),
            mcp_tools: Vec::new(),
            workspace_root: None,
            api_key: "sk-test".into(),
            client_protocol: "h2".into(),
            conversation_id: Some("conv-1".into()),
            checkpoint_state: None,
            feature: "agent".into(),
            window_type: "ide".into(),
        }
    }

    #[test]
    fn real_client_request_is_logged_under_cursor_app_type() {
        let db = Database::memory().unwrap();
        let run = test_run();
        let report = RunReport {
            outcome: Some(UsageOutcome {
                input_tokens: Some(12),
                output_tokens: Some(5),
                reasoning_tokens: Some(2),
                cache_read_tokens: Some(4),
                cache_creation_tokens: Some(0),
                finish_reason: Some("stop".into()),
                upstream_protocol: Some("http/2".into()),
                http_status: Some(200),
            }),
            error: None,
            duration_ms: 321,
            first_token_ms: Some(45),
            cancelled: false,
            final_text: String::new(),
        };
        record_client_request(&db, &run, &report, "req-1");

        let logs = db
            .get_request_logs(
                &LogFilters {
                    app_type: Some(CURSOR_APP_TYPE.into()),
                    ..Default::default()
                },
                0,
                20,
            )
            .unwrap();
        assert_eq!(logs.total, 1);
        let log = &logs.data[0];
        assert_eq!(log.request_id, "cursor:req-1");
        assert_eq!(log.app_type, "cursor");
        assert_eq!(log.provider_id, "prov-a");
        // 客户端别名与真实上游型号分开记录，同名模型不会串到别家。
        assert_eq!(log.request_model.as_deref(), Some("alias-1"));
        assert_eq!(log.model, "upstream-1");
        // 统一按 fresh input（12 - 4）写入，缓存单独记账。
        assert_eq!(log.input_tokens, 8);
        assert_eq!(log.output_tokens, 5);
        assert_eq!(log.cache_read_tokens, 4);
        assert_eq!(log.status_code, 200);
        assert_eq!(log.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(log.data_source.as_deref(), Some("proxy"));
        // 未配置价格：不写计价基准、成本为 0，而不是伪造成免费模型。
        assert_eq!(log.pricing_model.as_deref().unwrap_or(""), "");
        assert_eq!(log.total_cost_usd, "0");
        assert!(log.is_streaming);

        // 全部日志仍然只有这一条，且可按 cursor 单独筛出。
        let all = db.get_request_logs(&LogFilters::default(), 0, 20).unwrap();
        assert_eq!(all.total, 1);
        let (src, feature, window, test_flag): (String, String, String, i64) = {
            let conn = db.conn.lock().unwrap();
            conn.query_row(
                "SELECT request_source, feature, window_type, is_test FROM proxy_request_logs WHERE request_id = 'cursor:req-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
        };
        assert_eq!(src, "byok");
        assert_eq!(feature, "agent");
        assert_eq!(window, "ide");
        assert_eq!(test_flag, 0);
    }

    #[test]
    fn official_passthrough_is_logged_as_cursor_official_without_tokens() {
        let db = Database::memory().unwrap();
        record_official_passthrough(&db, "req-off", "h2", "tab", "agents_window", 200, 15);
        let logs = db
            .get_request_logs(
                &LogFilters {
                    app_type: Some(CURSOR_APP_TYPE.into()),
                    ..Default::default()
                },
                0,
                20,
            )
            .unwrap();
        assert_eq!(logs.total, 1);
        let log = &logs.data[0];
        assert_eq!(log.provider_id, "cursor-official");
        let (src, feature, window): (String, String, String) = {
            let conn = db.conn.lock().unwrap();
            conn.query_row(
                "SELECT request_source, feature, window_type FROM proxy_request_logs WHERE request_id = 'cursor:req-off'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
        };
        assert_eq!(src, "cursor_official");
        assert_eq!(feature, "tab");
        assert_eq!(window, "agents_window");
        assert_eq!(log.input_tokens, 0);
        assert_eq!(log.output_tokens, 0);
        assert_eq!(log.total_cost_usd, "0");
        assert_eq!(log.status_code, 200);
    }
}