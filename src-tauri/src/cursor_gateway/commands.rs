//! 提供给前端的 Tauri 命令：
//! - 接管状态 / CA 信任 / 启用停用 / 自检与诊断（P0）
//! - Cursor 供应商与模型目录（P1/P2）：独立于其他应用的供应商库，按修订号校验并发编辑
//! - 模型发现（只更新候选，不改人工配置）、模型测试（只进诊断，不写生产用量）
//! - 旧原型迁移预览 / 应用 / 回滚

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::State;

use super::account::{AccountState, RestoreReport};
use super::adapters::{self, AdapterRequest, ModelOptions};
use super::catalog::{
    self, CatalogModelView, CatalogRow, CatalogView, DiscoveryCacheStore, ProtocolPreset,
    ProviderDiscovery, StoredProviderSettings,
};
use super::config::{
    ModelCapabilities as ConfigCapabilities, ModelCapabilities, ModelConfig, Protocol,
};
use super::diagnostics::DiagnosticRecord;
use super::migration::{self, MigrationPreview, MigrationResult};
use super::takeover::{CursorGateway, GatewayStatus};
use crate::app_config::AppType;
use crate::database::Database;
use crate::error::AppError;
use crate::provider::Provider;

pub struct CursorGatewayState(pub Arc<CursorGateway>);

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn now_timestamp() -> i64 {
    chrono::Utc::now().timestamp()
}

// ---- 接管与诊断 ----

#[tauri::command]
pub async fn cursor_gateway_status(
    state: State<'_, CursorGatewayState>,
) -> Result<GatewayStatus, String> {
    state.0.status().await.map_err(err)
}

#[tauri::command]
pub fn cursor_gateway_native_byok_status(
    state: State<'_, CursorGatewayState>,
) -> Result<super::native_byok::NativeByokStatus, String> {
    state.0.native_byok_status().map_err(err)
}

#[tauri::command]
pub async fn cursor_gateway_native_byok_apply(
    state: State<'_, CursorGatewayState>,
    provider_id: Option<String>,
) -> Result<super::native_byok::NativeByokStatus, String> {
    state.0.native_byok_apply(provider_id).await.map_err(err)
}

#[tauri::command]
pub async fn cursor_gateway_native_byok_release(
    state: State<'_, CursorGatewayState>,
) -> Result<super::native_byok::NativeByokStatus, String> {
    state.0.native_byok_release().await.map_err(err)
}

#[tauri::command]
pub fn cursor_gateway_install_ca(
    state: State<'_, CursorGatewayState>,
) -> Result<(), String> {
    state.0.install_ca().map_err(err)
}

#[tauri::command]
pub async fn cursor_gateway_regenerate_ca(
    state: State<'_, CursorGatewayState>,
) -> Result<(), String> {
    state.0.regenerate_ca().await.map_err(err)
}

#[tauri::command]
pub fn cursor_gateway_remove_ca(state: State<'_, CursorGatewayState>) -> Result<(), String> {
    state.0.remove_ca().map_err(err)
}

#[tauri::command]
pub fn cursor_gateway_export_ca(state: State<'_, CursorGatewayState>) -> Result<String, String> {
    state.0.export_ca().map_err(err)
}

#[tauri::command]
pub async fn cursor_gateway_enable(
    state: State<'_, CursorGatewayState>,
) -> Result<GatewayStatus, String> {
    state.0.enable().await.map_err(err)
}

/// 正常恢复直连：有冲突时保留用户值、不停止本地服务，并返回冲突说明。
#[tauri::command]
pub async fn cursor_gateway_disable(
    state: State<'_, CursorGatewayState>,
) -> Result<GatewayStatus, String> {
    state.0.disable().await.map_err(err)
}

/// 用户明确确认「强制恢复直连」：受管键写回原值（覆盖期间对受管键的外部修改）后停服务。
#[tauri::command]
pub async fn cursor_gateway_disable_force(
    state: State<'_, CursorGatewayState>,
) -> Result<GatewayStatus, String> {
    state.0.disable_force().await.map_err(err)
}

/// 纯本机自检（不产生模型费用）。
#[tauri::command]
pub async fn cursor_gateway_self_check(
    state: State<'_, CursorGatewayState>,
) -> Result<DiagnosticRecord, String> {
    state.0.self_check().await.map_err(err)
}

#[tauri::command]
pub fn cursor_gateway_diagnostics(
    state: State<'_, CursorGatewayState>,
    limit: Option<usize>,
) -> Result<Vec<DiagnosticRecord>, String> {
    Ok(state.0.diagnostics_list(limit.unwrap_or(100)))
}

#[tauri::command]
pub fn cursor_gateway_clear_diagnostics(
    state: State<'_, CursorGatewayState>,
) -> Result<(), String> {
    state.0.clear_diagnostics().map_err(err)
}

/// 脱敏后的诊断报告摘要（可复制给用户反馈），不含密钥、对话与图片。
#[tauri::command]
pub async fn cursor_gateway_export_report(
    state: State<'_, CursorGatewayState>,
) -> Result<String, String> {
    state.0.export_report().await.map_err(err)
}

// ---- 目录视图与供应商管理 ----

#[tauri::command]
pub fn cursor_catalog_view(state: State<'_, CursorGatewayState>) -> Result<CatalogView, String> {
    state.0.catalog_view().map_err(err)
}

#[tauri::command]
pub fn cursor_catalog_protocol_presets() -> Vec<ProtocolPreset> {
    catalog::protocol_presets()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorProviderPayload {
    /// 编辑时传已有供应商 ID；新增时省略。
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub protocol: Option<Protocol>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub full_url: Option<bool>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub preset: Option<String>,
    /// 留空 / 省略 = 保持原密钥；非空 = 替换。清除须显式传 `clearApiKey: true`。
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: Option<bool>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

fn load_cursor_provider(db: &Database, provider_id: &str) -> Result<Provider, AppError> {
    db.get_provider_by_id(provider_id, &AppType::Cursor)?
        .ok_or_else(|| AppError::Config(format!("Cursor 供应商不存在：{provider_id}")))
}

fn check_revision(settings: &StoredProviderSettings, expected: Option<u64>) -> Result<(), AppError> {
    if let Some(expected) = expected {
        if expected != settings.revision {
            return Err(AppError::localized(
                "cursor.catalog.revision_conflict",
                "该供应商的模型目录已在其他窗口被修改，请重新加载后再保存",
                "This provider catalog was changed in another window; reload before saving",
            ));
        }
    }
    Ok(())
}

fn save_and_rebuild(
    gateway: &CursorGateway,
    db: &Database,
    provider: &Provider,
) -> Result<CatalogView, AppError> {
    db.save_provider(&AppType::Cursor, provider)?;
    crate::services::provider::cursor_direct::rebuild_catalog(db)?;
    gateway.catalog_view()
}

#[tauri::command]
pub fn cursor_catalog_save_provider(
    state: State<'_, CursorGatewayState>,
    payload: CursorProviderPayload,
) -> Result<CatalogView, String> {
    save_provider_impl(&state.0, payload).map_err(err)
}

fn save_provider_impl(
    gateway: &CursorGateway,
    payload: CursorProviderPayload,
) -> Result<CatalogView, AppError> {
    let db = gateway.db()?;
    let name = payload.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::localized(
            "providerForm.fillSupplierName",
            "请填写供应商名称",
            "Please enter a provider name",
        ));
    }
    let now = now_timestamp();
    let (mut provider, mut settings) = match payload.id.as_deref() {
        Some(id) => {
            let row = load_cursor_provider(db, id)?;
            let settings = catalog::parse_settings(&row.settings_config)?;
            (row, settings)
        }
        None => (
            Provider {
                id: format!(
                    "cursor-{}",
                    &uuid::Uuid::new_v4().simple().to_string()[..8]
                ),
                name: name.clone(),
                settings_config: Value::Null,
                website_url: None,
                category: None,
                created_at: Some(now),
                sort_index: None,
                notes: None,
                meta: None,
                icon: None,
                icon_color: None,
                in_failover_queue: false,
            },
            StoredProviderSettings::default(),
        ),
    };
    let existing_id = payload.id.is_some();
    if existing_id {
        check_revision(&settings, payload.expected_revision)?;
        settings.revision = settings.revision.saturating_add(1);
    } else {
        settings.revision = 1;
    }
    provider.name = name;
    if let Some(protocol) = payload.protocol {
        settings.protocol = protocol;
    }
    if let Some(base_url) = payload.base_url {
        settings.base_url = base_url.trim().to_string();
    }
    if let Some(full_url) = payload.full_url {
        settings.full_url = full_url;
    }
    if let Some(enabled) = payload.enabled {
        settings.enabled = enabled;
    }
    if let Some(preset) = payload.preset {
        settings.preset = preset.trim().to_string();
    }
    if payload.clear_api_key.unwrap_or(false) {
        settings.api_key.clear();
    } else if let Some(api_key) = payload.api_key {
        let trimmed = api_key.trim();
        // 编辑留空 = 保持原值；只有非空才替换。
        if !trimmed.is_empty() {
            settings.api_key = trimmed.to_string();
        }
    }
    settings.expected_revision = None;
    catalog::validate_settings(&settings)?;
    provider.settings_config = catalog::settings_value(&settings);
    save_and_rebuild(gateway, db, &provider)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorProviderEnabledPayload {
    pub provider_id: String,
    pub enabled: bool,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[tauri::command]
pub fn cursor_catalog_set_provider_enabled(
    state: State<'_, CursorGatewayState>,
    payload: CursorProviderEnabledPayload,
) -> Result<CatalogView, String> {
    mutate_provider(&state.0, &payload.provider_id, payload.expected_revision, |settings| {
        settings.enabled = payload.enabled;
        Ok(())
    })
    .map_err(err)
}

#[tauri::command]
pub fn cursor_catalog_delete_provider(
    state: State<'_, CursorGatewayState>,
    provider_id: String,
) -> Result<CatalogView, String> {
    delete_provider_impl(&state.0, &provider_id).map_err(err)
}

fn delete_provider_impl(gateway: &CursorGateway, provider_id: &str) -> Result<CatalogView, AppError> {
    let db = gateway.db()?;
    db.delete_provider(&AppType::Cursor, provider_id)?;
    crate::services::provider::cursor_direct::rebuild_catalog(db)?;
    gateway.catalog_view()
}

fn mutate_provider(
    gateway: &CursorGateway,
    provider_id: &str,
    expected_revision: Option<u64>,
    mutate: impl FnOnce(&mut StoredProviderSettings) -> Result<(), AppError>,
) -> Result<CatalogView, AppError> {
    let db = gateway.db()?;
    let mut provider = load_cursor_provider(db, provider_id)?;
    let mut settings = catalog::parse_settings(&provider.settings_config)?;
    check_revision(&settings, expected_revision)?;
    mutate(&mut settings)?;
    settings.revision = settings.revision.saturating_add(1);
    settings.expected_revision = None;
    catalog::validate_settings(&settings)?;
    provider.settings_config = catalog::settings_value(&settings);
    save_and_rebuild(gateway, db, &provider)
}

// ---- 模型条目（手动添加 / 高级设置 / 勾选 / 删除） ----

fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCapabilitiesPatch {
    #[serde(default, deserialize_with = "deserialize_some")]
    pub images: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub thinking: Option<Option<bool>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub tools: Option<Option<bool>>,
}

impl CursorCapabilitiesPatch {
    fn apply(&self, target: &mut ModelCapabilities) {
        if let Some(value) = self.images {
            target.images = value;
        }
        if let Some(value) = self.thinking {
            target.thinking = value;
        }
        if let Some(value) = self.tools {
            target.tools = value;
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorModelUpsert {
    pub provider_id: String,
    /// 编辑已有条目时传 entryId；新增时省略。
    #[serde(default)]
    pub entry_id: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub upstream_model: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub context_window: Option<Option<u64>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub max_output_tokens: Option<Option<u64>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub reasoning_effort: Option<Option<String>>,
    #[serde(default)]
    pub capabilities: Option<CursorCapabilitiesPatch>,
    #[serde(default)]
    pub discovered: Option<bool>,
}

fn apply_model_patch(model: &mut ModelConfig, patch: &CursorModelUpsert) {
    if let Some(alias) = &patch.id {
        model.id = alias.trim().to_string();
    }
    if let Some(display_name) = &patch.display_name {
        model.display_name = display_name.trim().to_string();
    }
    if let Some(upstream) = &patch.upstream_model {
        model.upstream_model = upstream.trim().to_string();
    }
    if let Some(enabled) = patch.enabled {
        model.enabled = enabled;
    }
    if let Some(notes) = &patch.notes {
        model.notes = notes.trim().to_string();
    }
    if let Some(context_window) = patch.context_window {
        model.context_window = context_window;
    }
    if let Some(max_output_tokens) = patch.max_output_tokens {
        model.max_output_tokens = max_output_tokens;
    }
    if let Some(reasoning_effort) = &patch.reasoning_effort {
        model.reasoning_effort = reasoning_effort
            .as_ref()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
    }
    if let Some(capabilities) = &patch.capabilities {
        capabilities.apply(&mut model.capabilities);
    }
    if let Some(discovered) = patch.discovered {
        model.discovered = discovered;
    }
    if model.display_name.trim().is_empty() {
        model.display_name = model.id.clone();
    }
}

#[tauri::command]
pub fn cursor_catalog_upsert_model(
    state: State<'_, CursorGatewayState>,
    payload: CursorModelUpsert,
) -> Result<CatalogView, String> {
    mutate_provider(&state.0, &payload.provider_id, payload.expected_revision, |settings| {
        match payload.entry_id.as_deref() {
            Some(entry_id) => {
                let model = settings
                    .models
                    .iter_mut()
                    .find(|model| model.entry_id == entry_id)
                    .ok_or_else(|| {
                        AppError::Config(format!("模型条目不存在：{entry_id}"))
                    })?;
                apply_model_patch(model, &payload);
            }
            None => {
                let alias = payload.id.as_deref().unwrap_or_default().trim().to_string();
                let upstream = payload
                    .upstream_model
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if alias.is_empty() || upstream.is_empty() {
                    return Err(AppError::localized(
                        "provider.cursor.models.incomplete",
                        "手动添加模型需要填写模型别名（id）和上游模型名",
                        "Adding a model manually needs both a client alias (id) and an upstream model name",
                    ));
                }
                let next_order = settings
                    .models
                    .iter()
                    .map(|model| model.order)
                    .max()
                    .map(|order| order + 1)
                    .unwrap_or(0);
                let mut model = catalog::new_model_entry(&alias, &upstream);
                model.order = next_order;
                apply_model_patch(&mut model, &payload);
                settings.models.push(model);
            }
        }
        Ok(())
    })
    .map_err(err)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorModelEnabledPayload {
    pub provider_id: String,
    /// `None` = 该供应商全部模型（批量选择）。
    #[serde(default)]
    pub entry_id: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[tauri::command]
pub fn cursor_catalog_set_model_enabled(
    state: State<'_, CursorGatewayState>,
    payload: CursorModelEnabledPayload,
) -> Result<CatalogView, String> {
    mutate_provider(&state.0, &payload.provider_id, payload.expected_revision, |settings| {
        match payload.entry_id.as_deref() {
            Some(entry_id) => {
                let model = settings
                    .models
                    .iter_mut()
                    .find(|model| model.entry_id == entry_id)
                    .ok_or_else(|| AppError::Config(format!("模型条目不存在：{entry_id}")))?;
                model.enabled = payload.enabled;
            }
            None => {
                for model in &mut settings.models {
                    model.enabled = payload.enabled;
                }
            }
        }
        Ok(())
    })
    .map_err(err)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorModelDeletePayload {
    pub provider_id: String,
    pub entry_id: String,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[tauri::command]
pub fn cursor_catalog_delete_model(
    state: State<'_, CursorGatewayState>,
    payload: CursorModelDeletePayload,
) -> Result<CatalogView, String> {
    mutate_provider(&state.0, &payload.provider_id, payload.expected_revision, |settings| {
        let before = settings.models.len();
        settings.models.retain(|model| model.entry_id != payload.entry_id);
        if settings.models.len() == before {
            return Err(AppError::Config(format!(
                "模型条目不存在：{}",
                payload.entry_id
            )));
        }
        Ok(())
    })
    .map_err(err)
}

// ---- 模型发现（只更新候选，不自动上架，不改人工配置） ----

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorDiscoverPayload {
    pub provider_id: String,
}

#[tauri::command]
pub async fn cursor_catalog_discover(
    state: State<'_, CursorGatewayState>,
    payload: CursorDiscoverPayload,
) -> Result<ProviderDiscovery, String> {
    let gateway = state.0.clone();
    let db = gateway.db().map_err(err)?.clone();
    let provider = load_cursor_provider(&db, &payload.provider_id).map_err(err)?;
    let settings = catalog::parse_settings(&provider.settings_config).map_err(err)?;
    if settings.base_url.trim().is_empty() {
        return Err("请先填写接口地址（baseUrl）".to_string());
    }
    if settings.api_key.trim().is_empty() {
        return Err("请先填写 API Key".to_string());
    }
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(err)?;
    let store = DiscoveryCacheStore::from_data_dir(gateway.data_dir());
    match catalog::fetch_discovered_models(
        &http,
        settings.protocol,
        &settings.base_url,
        &settings.api_key,
    )
    .await
    {
        Ok(models) => store
            .record_success(
                &payload.provider_id,
                &settings.base_url,
                &settings.api_key,
                models,
            )
            .map_err(err),
        Err(error) => {
            let message = error.to_string();
            let _ = store.record_error(
                &payload.provider_id,
                &settings.base_url,
                &settings.api_key,
                &message,
            );
            Err(message)
        }
    }
}

// ---- 模型测试（与真实请求区分：只写诊断记录，不写生产用量） ----

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorTestRequest {
    /// 有效目录里的客户端别名（推荐）。
    #[serde(default)]
    pub client_model_id: Option<String>,
    /// 或按供应商 + 条目定位（含未勾选的模型）。
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub entry_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorTestResult {
    pub ok: bool,
    /// `ok` | `error` | `cancelled`
    pub result: String,
    pub error_kind: Option<String>,
    pub message: Option<String>,
    pub http_status: Option<u16>,
    pub duration_ms: u64,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_creation_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub upstream_protocol: String,
    pub provider_id: String,
    pub provider_name: String,
    pub protocol: String,
    pub model_id: String,
    pub upstream_model: String,
    pub tested_at: String,
}

fn resolve_test_target(
    gateway: &CursorGateway,
    request: &CursorTestRequest,
) -> Result<(String, StoredProviderSettings, ModelConfig), AppError> {
    let db = gateway.db()?;
    let providers = db.get_all_providers(&AppType::Cursor)?;
    let mut rows = Vec::new();
    for provider in providers.values() {
        if let Ok(settings) = catalog::parse_settings(&provider.settings_config) {
            rows.push((
                provider.id.clone(),
                provider.name.clone(),
                settings,
            ));
        }
    }
    if let Some(client_model_id) = request.client_model_id.as_deref() {
        let catalog_rows: Vec<CatalogRow> = rows
            .iter()
            .map(|(id, name, settings)| CatalogRow {
                id: id.clone(),
                name: name.clone(),
                settings: settings.clone(),
            })
            .collect();
        let resolution = catalog::build_catalog(&catalog_rows);
        for provider in &resolution.catalog.providers {
            for model in &provider.models {
                if model.id == client_model_id {
                    let (_, name, settings) = rows
                        .iter()
                        .find(|(id, _, _)| id == &provider.id)
                        .map(|(id, name, settings)| (id.clone(), name.clone(), settings.clone()))
                        .ok_or_else(|| AppError::Config("供应商行不存在".into()))?;
                    let _ = name;
                    let raw_model = settings
                        .models
                        .iter()
                        .find(|entry| entry.entry_id == model.entry_id)
                        .cloned()
                        .unwrap_or_else(|| model.clone());
                    return Ok((provider.id.clone(), settings, raw_model));
                }
            }
        }
        return Err(AppError::Config(format!(
            "有效目录里没有模型 {client_model_id}（可能已停用或被排除）"
        )));
    }
    let provider_id = request
        .provider_id
        .as_deref()
        .ok_or_else(|| AppError::Config("缺少测试目标（clientModelId 或 providerId）".into()))?;
    let (_, _, settings) = rows
        .iter()
        .find(|(id, _, _)| id == provider_id)
        .cloned()
        .ok_or_else(|| AppError::Config(format!("Cursor 供应商不存在：{provider_id}")))?;
    let model = match request.entry_id.as_deref() {
        Some(entry_id) => settings
            .models
            .iter()
            .find(|model| model.entry_id == entry_id)
            .cloned()
            .ok_or_else(|| AppError::Config(format!("模型条目不存在：{entry_id}")))?,
        None => settings
            .models
            .iter()
            .find(|model| model.enabled)
            .or_else(|| settings.models.first())
            .cloned()
            .ok_or_else(|| AppError::Config("该供应商还没有配置任何模型".into()))?,
    };
    Ok((provider_id.to_string(), settings, model))
}

async fn run_test_for_target(
    gateway: &CursorGateway,
    provider_id: &str,
    provider_name: &str,
    settings: &StoredProviderSettings,
    model: &ModelConfig,
) -> Result<CursorTestResult, String> {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(err)?;
    let messages = adapters::test_messages();
    let options = ModelOptions::from_model(model);
    let adapter_request = AdapterRequest {
        protocol: settings.protocol,
        base_url: &settings.base_url,
        full_url: settings.full_url,
        api_key: &settings.api_key,
        upstream_model: &model.upstream_model,
        messages: &messages,
        options: &options,
        tools: &[],
    };
    let started = Instant::now();
    let outcome = adapters::test_request(&http, &adapter_request).await;
    let duration_ms = started.elapsed().as_millis() as u64;
    let (ok, result, error) = match &outcome {
        Ok(_) => (true, "ok".to_string(), None),
        Err(error) => (
            false,
            if error.kind == "cancelled" {
                "cancelled".to_string()
            } else {
                "error".to_string()
            },
            Some(error.clone()),
        ),
    };
    let usage = outcome.as_ref().ok();
    let mut record = DiagnosticRecord::new("model_test", &result);
    record.provider_id = Some(provider_id.to_string());
    record.provider_name = Some(provider_name.to_string());
    record.protocol = Some(settings.protocol.as_str().to_string());
    record.model_id = Some(model.id.clone());
    record.upstream_model = Some(model.upstream_model.clone());
    record.request_source = "byok_test".into();
    record.error_kind = error.as_ref().map(|error| error.kind.to_string());
    record.http_status = error
        .as_ref()
        .and_then(|error| error.status)
        .or_else(|| usage.and_then(|outcome| outcome.http_status));
    record.upstream_protocol = usage
        .and_then(|outcome| outcome.upstream_protocol.clone())
        .unwrap_or_else(|| "unknown".to_string());
    record.input_tokens = usage.and_then(|outcome| outcome.input_tokens);
    record.output_tokens = usage.and_then(|outcome| outcome.output_tokens);
    record.cache_read_tokens = usage.and_then(|outcome| outcome.cache_read_tokens);
    record.cache_creation_tokens = usage.and_then(|outcome| outcome.cache_creation_tokens);
    record.reasoning_tokens = usage.and_then(|outcome| outcome.reasoning_tokens);
    record.duration_ms = Some(duration_ms);
    record.detail = error.as_ref().map(|error| error.message.clone());
    record.network_preference = super::settings::SettingsFiles::from_data_dir(gateway.data_dir())
        .ok()
        .map(|files| super::diagnostics::network_preference(&files))
        .unwrap_or_else(|| "unknown".to_string());
    gateway.diagnostics().append(&record);

    Ok(CursorTestResult {
        ok,
        result,
        error_kind: error.as_ref().map(|error| error.kind.to_string()),
        message: error.as_ref().map(|error| error.message.clone()),
        http_status: record.http_status,
        duration_ms,
        input_tokens: record.input_tokens,
        output_tokens: record.output_tokens,
        cache_read_tokens: record.cache_read_tokens,
        cache_creation_tokens: record.cache_creation_tokens,
        reasoning_tokens: record.reasoning_tokens,
        upstream_protocol: record.upstream_protocol.clone(),
        provider_id: provider_id.to_string(),
        provider_name: provider_name.to_string(),
        protocol: settings.protocol.as_str().to_string(),
        model_id: model.id.clone(),
        upstream_model: model.upstream_model.clone(),
        tested_at: chrono::Utc::now().to_rfc3339(),
    })
}

#[tauri::command]
pub async fn cursor_catalog_test_model(
    state: State<'_, CursorGatewayState>,
    request: CursorTestRequest,
) -> Result<CursorTestResult, String> {
    let gateway = state.0.clone();
    let (provider_id, settings, model) = resolve_test_target(&gateway, &request).map_err(err)?;
    let db = gateway.db().map_err(err)?.clone();
    let provider_name = load_cursor_provider(&db, &provider_id)
        .map(|provider| provider.name)
        .unwrap_or_else(|_| provider_id.clone());
    run_test_for_target(&gateway, &provider_id, &provider_name, &settings, &model).await
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorBatchTestRequest {
    /// 为空时测试全部 Cursor 供应商；填写时只测试该供应商的模型。
    #[serde(default)]
    pub provider_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorBatchTestResult {
    pub results: Vec<CursorTestResult>,
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
}

/// 批量测试：指定供应商的全部启用模型，或全部 Cursor 供应商的启用模型。
#[tauri::command]
pub async fn cursor_catalog_batch_test(
    state: State<'_, CursorGatewayState>,
    request: Option<CursorBatchTestRequest>,
) -> Result<CursorBatchTestResult, String> {
    let gateway = state.0.clone();
    let request = request.unwrap_or_default();
    let db = gateway.db().map_err(err)?;
    let providers = db.get_all_providers(&AppType::Cursor).map_err(err)?;
    let mut rows: Vec<_> = providers
        .into_values()
        .filter(|provider| {
            request
                .provider_id
                .as_deref()
                .is_none_or(|id| id == provider.id)
        })
        .collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(provider_id) = request.provider_id.as_deref() {
        if !rows.iter().any(|provider| provider.id == provider_id) {
            return Err(format!("Cursor 供应商不存在：{provider_id}"));
        }
    }
    let mut results = Vec::new();
    for provider in rows {
        let Ok(settings) = catalog::parse_settings(&provider.settings_config) else {
            continue;
        };
        let models: Vec<ModelConfig> = settings
            .models
            .iter()
            .filter(|model| model.enabled)
            .cloned()
            .collect();
        for model in models {
            let result =
                run_test_for_target(&gateway, &provider.id, &provider.name, &settings, &model)
                    .await?;
            results.push(result);
        }
    }
    let passed = results.iter().filter(|result| result.ok).count();
    Ok(CursorBatchTestResult {
        total: results.len(),
        passed,
        failed: results.len().saturating_sub(passed),
        results,
    })
}

// ---- TAB 公共节点主动健康探测 ----

#[tauri::command]
pub async fn cursor_tab_probe(
    state: State<'_, CursorGatewayState>,
) -> Result<Vec<super::runtime::TabProbeResult>, String> {
    let data_dir = state.0.data_dir();
    let settings = super::runtime::FeatureSettings::load(data_dir);
    let nodes = match settings.tab {
        super::policy::TabMode::PublicPool { nodes, .. } => {
            if nodes.is_empty() {
                super::policy::PUBLIC_TAB_SERVICE_URLS
                    .iter()
                    .map(|node| node.to_string())
                    .collect::<Vec<_>>()
            } else {
                nodes
                    .into_iter()
                    .filter(|node| {
                        super::policy::PUBLIC_TAB_SERVICE_URLS.contains(&node.as_str())
                    })
                    .collect::<Vec<_>>()
            }
        }
        super::policy::TabMode::Custom { url } => vec![url],
        super::policy::TabMode::Official => Vec::new(),
    };
    if nodes.is_empty() {
        return Ok(Vec::new());
    }
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(err)?;
    Ok(super::runtime::probe_tab_nodes(&http, data_dir, &nodes).await)
}

// ---- 旧原型迁移 ----

#[tauri::command]
pub fn cursor_gateway_migration_preview(
    state: State<'_, CursorGatewayState>,
) -> Result<MigrationPreview, String> {
    let gateway = &state.0;
    migration::preview(gateway.db().map_err(err)?, gateway.data_dir()).map_err(err)
}

#[tauri::command]
pub fn cursor_gateway_migration_apply(
    state: State<'_, CursorGatewayState>,
    confirm: bool,
) -> Result<MigrationResult, String> {
    let gateway = &state.0;
    migration::apply(gateway.db().map_err(err)?, gateway.data_dir(), confirm).map_err(err)
}

#[tauri::command]
pub fn cursor_gateway_migration_rollback(
    state: State<'_, CursorGatewayState>,
) -> Result<usize, String> {
    let gateway = &state.0;
    migration::rollback(gateway.db().map_err(err)?, gateway.data_dir()).map_err(err)
}

// ---- Q11(B) 账号状态模拟（默认关闭，独立开关） ----

#[tauri::command]
pub fn cursor_gateway_account_status(
    state: State<'_, CursorGatewayState>,
) -> Result<AccountState, String> {
    state.0.account_status().map_err(err)
}

#[tauri::command]
pub async fn cursor_gateway_set_account_simulation(
    state: State<'_, CursorGatewayState>,
    enabled: bool,
) -> Result<AccountState, String> {
    let gateway = state.0.clone();
    gateway.set_account_simulation(enabled).await.map_err(err)
}

#[tauri::command]
pub fn cursor_gateway_feature_settings(
    state: State<'_, CursorGatewayState>,
) -> super::runtime::FeatureSettings {
    state.0.feature_settings()
}

#[tauri::command]
pub fn cursor_gateway_save_feature_settings(
    state: State<'_, CursorGatewayState>,
    settings: super::runtime::FeatureSettings,
) -> Result<super::runtime::FeatureSettings, String> {
    state.0.save_feature_settings(&settings).map_err(err)
}

#[tauri::command]
pub fn cursor_gateway_force_restore_account(
    state: State<'_, CursorGatewayState>,
) -> Result<RestoreReport, String> {
    let gateway = &state.0;
    gateway.force_restore_account().map_err(err)
}

/// 供前端把「模型视图」转成 JSON 时使用（避免类型漂移的编译期检查）。
#[allow(dead_code)]
fn _assert_model_view(_: &CatalogModelView) {}

#[allow(dead_code)]
fn _assert_capabilities(_: &ConfigCapabilities) {}