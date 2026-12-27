//! Cursor 供应商设置（`providers.settingsConfig` 的版本化结构）与有效目录计算。
//!
//! 数据分四层：供应商连接 → 已发现模型（独立缓存）→ 已配置模型 → 已选模型。
//! - 供应商独立添加：只读写 Cursor 自己的供应商行，不读取/导入其他应用的记录或凭据。
//! - 模型用稳定记录 ID（`entryId`）标识，显示名与客户端别名（`id`）可改，取消勾选只把
//!   `enabled` 置 false，不删除记录。
//! - 同一份数据支持跨供应商同名：有效目录里自动消歧（追加供应商名，仍重名再附短标识），
//!   旧别名冲突不猜归属、不按列表顺序取第一条。
//! - 凭据只留在数据库行里；目录快照与内存凭据表分开，日志/诊断不带 Key。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::config::{
    ExcludedEntry, GatewayConfig, ModelCapabilities, ModelConfig, Protocol, ProviderConfig,
    SNAPSHOT_SCHEMA_VERSION,
};
use crate::error::AppError;

pub const SETTINGS_SCHEMA_VERSION: u32 = 2;
pub const DISCOVERY_CACHE_RELATIVE_PATH: &str = "cursor-gateway/discovery-cache.json";

fn default_true() -> bool {
    true
}

fn default_sync_status() -> String {
    "never".to_string()
}

/// 数据库 `providers.settingsConfig` 的 Cursor 版本化结构（schemaVersion = 2）。
///
/// 旧原型（无 `schemaVersion`）也能读入：按 OpenAI Chat 协议、全部模型默认选中的
/// 语义解释，仅用于只读扫描与迁移预览。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredProviderSettings {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub base_url: String,
    /// 凭据：只存于数据库行，绝不进入目录快照、诊断或日志。
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub full_url: bool,
    #[serde(default)]
    pub protocol: Protocol,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub preset: String,
    #[serde(default)]
    pub discovered_at: Option<String>,
    #[serde(default = "default_sync_status")]
    pub last_sync_status: String,
    #[serde(default)]
    pub last_sync_error: Option<String>,
    /// 乐观并发修订号：每次保存 +1；弹窗/列表/批量编辑都带 expectedRevision 校验。
    #[serde(default)]
    pub revision: u64,
    /// 前端提交的期望修订号，不落库。
    #[serde(default, skip_serializing)]
    pub expected_revision: Option<u64>,
    #[serde(default)]
    pub models: Vec<ModelConfig>,
    /// 未知字段原样保留。
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for StoredProviderSettings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            base_url: String::new(),
            api_key: String::new(),
            full_url: false,
            protocol: Protocol::default(),
            enabled: true,
            preset: String::new(),
            discovered_at: None,
            last_sync_status: default_sync_status(),
            last_sync_error: None,
            revision: 0,
            expected_revision: None,
            models: Vec::new(),
            extra: Map::new(),
        }
    }
}

/// 判断一行 `settingsConfig` 是否旧原型结构（无 `schemaVersion` 或 < 2）。
pub fn is_legacy_settings(settings: &Value) -> bool {
    settings
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        < u64::from(SETTINGS_SCHEMA_VERSION)
}

/// 旧原型里模型的确定性占位 entryId（只在迁移前预览里使用，迁移会换发 UUID）。
fn legacy_entry_id(alias: &str) -> String {
    format!("legacy:{alias}")
}

/// 解析一行供应商设置（兼容 v1 旧原型）。
pub fn parse_settings(settings: &Value) -> Result<StoredProviderSettings, AppError> {
    if !settings.is_object() {
        return Err(AppError::localized(
            "provider.cursor.settings.not_object",
            "Cursor 供应商配置必须是 JSON 对象",
            "Cursor provider configuration must be a JSON object",
        ));
    }
    let mut parsed: StoredProviderSettings = serde_json::from_value(settings.clone()).map_err(|error| {
        AppError::localized(
            "provider.cursor.settings.invalid",
            format!("Cursor 供应商配置无法解析：{error}"),
            format!("Cursor provider configuration could not be parsed: {error}"),
        )
    })?;
    parsed.schema_version = SETTINGS_SCHEMA_VERSION;
    parsed.base_url = parsed.base_url.trim().to_string();
    parsed.api_key = parsed.api_key.trim().to_string();
    parsed.preset = parsed.preset.trim().to_string();
    parsed.expected_revision = None;
    for model in &mut parsed.models {
        model.id = model.id.trim().to_string();
        model.upstream_model = model.upstream_model.trim().to_string();
        if model.display_name.trim().is_empty() {
            model.display_name = model.id.clone();
        }
        if model.entry_id.trim().is_empty() {
            model.entry_id = legacy_entry_id(&model.id);
        }
        if model.availability.trim().is_empty() {
            model.availability = "available".to_string();
        }
    }
    Ok(parsed)
}

/// 把 Cursor 设置写回 `settingsConfig` 形状（落库）。
pub fn settings_value(settings: &StoredProviderSettings) -> Value {
    let mut value = serde_json::to_value(settings).unwrap_or_else(|_| Value::Object(Map::new()));
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "schemaVersion".into(),
            Value::from(SETTINGS_SCHEMA_VERSION),
        );
    }
    value
}

pub fn is_http_url(value: &str) -> bool {
    let value = value.trim();
    value.starts_with("https://") || value.starts_with("http://")
}

/// 保存前的结构校验：允许空模型草稿，不允许结构性错误。
/// 「至少一款可用模型」只在启用接管时检查（见 `takeover::enable`）。
pub fn validate_settings(settings: &StoredProviderSettings) -> Result<(), AppError> {
    if !settings.base_url.trim().is_empty() && !is_http_url(&settings.base_url) {
        return Err(AppError::localized(
            "provider.cursor.base_url.invalid",
            "Cursor 供应商的接口地址（baseUrl）必须以 http:// 或 https:// 开头",
            "Cursor provider baseUrl must start with http:// or https://",
        ));
    }
    let mut seen_entries = std::collections::BTreeSet::new();
    let mut seen_aliases = std::collections::BTreeSet::new();
    for model in &settings.models {
        let alias = model.id.trim();
        let upstream = model.upstream_model.trim();
        if alias.is_empty() && upstream.is_empty() && model.display_name.trim().is_empty() {
            // 表单里的空行草稿：忽略。
            continue;
        }
        if alias.is_empty() || upstream.is_empty() {
            return Err(AppError::localized(
                "provider.cursor.models.incomplete",
                "每个模型都需要填写模型别名（id）和上游模型名",
                "Every model needs both a client alias (id) and an upstream model name",
            ));
        }
        if !seen_entries.insert(model.entry_id.clone()) {
            return Err(AppError::Config(format!(
                "duplicate model entry id: {}",
                model.entry_id
            )));
        }
        if !seen_aliases.insert(alias.to_string()) {
            return Err(AppError::localized(
                "provider.cursor.models.duplicate",
                format!("同一供应商内模型别名重复：{alias}"),
                format!("Duplicate model alias within the provider: {alias}"),
            ));
        }
    }
    Ok(())
}

/// 为新条目补齐稳定 entryId，并去掉未填写的空行。
pub fn finalize_models(settings: &mut StoredProviderSettings) {
    settings.models.retain(|model| {
        !(model.id.trim().is_empty()
            && model.upstream_model.trim().is_empty()
            && model.display_name.trim().is_empty())
    });
    for model in &mut settings.models {
        if model.entry_id.trim().is_empty() {
            model.entry_id = Uuid::new_v4().to_string();
        }
        if model.display_name.trim().is_empty() {
            model.display_name = model.id.clone();
        }
    }
}

// ---- 凭据表（内存，按 providerId 取用；不写入目录快照） ----

static CREDENTIALS: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();

fn credentials_cell() -> &'static RwLock<HashMap<String, String>> {
    CREDENTIALS.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn replace_credentials(map: HashMap<String, String>) {
    let cell = credentials_cell();
    let mut guard = cell
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = map;
}

pub fn credential_for(provider_id: &str) -> Option<String> {
    let cell = credentials_cell();
    let guard = cell.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.get(provider_id).cloned()
}

/// 凭据指纹（不存 Key 本身）：用于判断模型发现缓存是否因换地址/换 Key 而过期。
pub fn credential_fingerprint(base_url: &str, api_key: &str) -> String {
    let digest = Sha256::digest(format!("{}\n{}", base_url.trim(), api_key.trim()).as_bytes());
    digest.iter().take(8).map(|byte| format!("{byte:02x}")).collect()
}

// ---- 有效目录计算 ----

#[derive(Debug, Clone)]
pub struct CatalogRow {
    pub id: String,
    pub name: String,
    pub settings: StoredProviderSettings,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAlias {
    pub provider_id: String,
    pub entry_id: String,
    pub client_model_id: String,
}

/// 跨供应商同名冲突及其消歧结果（预览里按条列出，不覆盖已有记录）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AliasConflict {
    pub alias: String,
    pub sources: Vec<String>,
    pub resolved: Vec<ResolvedAlias>,
}

#[derive(Debug, Clone)]
pub struct CatalogResolution {
    pub catalog: GatewayConfig,
    /// providerId → API Key（仅受支持/配置完整的供应商）。
    pub credentials: HashMap<String, String>,
    pub alias_conflicts: Vec<AliasConflict>,
}

struct Candidate {
    row_index: usize,
    model_index: usize,
    position: usize,
    alias: String,
}

fn short_tag(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest.iter().take(3).map(|byte| format!("{byte:02x}")).collect()
}

/// 从所有 Cursor 供应商行计算有效目录快照（不再依赖「当前供应商」单家投影）。
pub fn build_catalog(rows: &[CatalogRow]) -> CatalogResolution {
    let mut excluded: Vec<ExcludedEntry> = Vec::new();
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut credentials: HashMap<String, String> = HashMap::new();

    for (row_index, row) in rows.iter().enumerate() {
        let settings = &row.settings;
        let provider_reason = if !settings.enabled {
            Some("provider_disabled")
        } else if settings.base_url.trim().is_empty() {
            Some("missing_base_url")
        } else if !is_http_url(&settings.base_url) {
            Some("invalid_base_url")
        } else if settings.api_key.trim().is_empty() {
            Some("missing_credentials")
        } else if settings.models.is_empty() {
            Some("no_models")
        } else {
            None
        };
        if let Some(reason) = provider_reason {
            excluded.push(ExcludedEntry {
                provider_id: row.id.clone(),
                provider_name: row.name.clone(),
                model_id: None,
                reason: reason.to_string(),
            });
            continue;
        }
        credentials.insert(row.id.clone(), settings.api_key.trim().to_string());
        for (model_index, model) in settings.models.iter().enumerate() {
            let model_reason = if !model.enabled {
                Some("model_disabled")
            } else if model.id.trim().is_empty() {
                Some("missing_alias")
            } else if model.upstream_model.trim().is_empty() {
                Some("missing_upstream_model")
            } else {
                None
            };
            match model_reason {
                Some(reason) => excluded.push(ExcludedEntry {
                    provider_id: row.id.clone(),
                    provider_name: row.name.clone(),
                    model_id: Some(model.id.clone()),
                    reason: reason.to_string(),
                }),
                None => candidates.push(Candidate {
                    row_index,
                    model_index,
                    position: candidates.len(),
                    alias: model.id.trim().to_string(),
                }),
            }
        }
    }

    // 按别名分组，跨供应商同名时消歧。
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        groups
            .entry(candidate.alias.clone())
            .or_default()
            .push(index);
    }
    let mut resolved_ids: Vec<String> = vec![String::new(); candidates.len()];
    let mut used: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut alias_conflicts: Vec<AliasConflict> = Vec::new();

    for (alias, members) in &groups {
        if members.len() == 1 {
            let index = members[0];
            resolved_ids[index] = alias.clone();
            used.insert(alias.clone());
        }
    }
    for (alias, members) in &groups {
        if members.len() < 2 {
            continue;
        }
        let mut conflict = AliasConflict {
            alias: alias.clone(),
            sources: Vec::new(),
            resolved: Vec::new(),
        };
        let mut provisional: Vec<(usize, String)> = Vec::new();
        for &index in members {
            let candidate = &candidates[index];
            let row = &rows[candidate.row_index];
            let provider_label = if row.name.trim().is_empty() {
                row.id.clone()
            } else {
                row.name.trim().to_string()
            };
            conflict.sources.push(row.id.clone());
            let entry_id = rows[candidate.row_index].settings.models[candidate.model_index]
                .entry_id
                .clone();
            let base = format!("{alias} ({provider_label})");
            provisional.push((index, base));
            let _ = entry_id;
        }
        // 供应商名也相同的再附短标识（entryId/providerId 的摘要），保证唯一。
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for (_, base) in &provisional {
            *counts.entry(base.clone()).or_default() += 1;
        }
        for (index, base) in provisional {
            let candidate = &candidates[index];
            let row = &rows[candidate.row_index];
            let model = &row.settings.models[candidate.model_index];
            let mut name = if counts.get(&base).copied().unwrap_or(0) > 1 {
                format!("{base}~{}", short_tag(&format!("{}:{}", row.id, model.entry_id)))
            } else {
                base.clone()
            };
            let mut suffix = 2;
            while !used.insert(name.clone()) {
                name = format!("{base}-{suffix}");
                suffix += 1;
            }
            resolved_ids[index] = name.clone();
            conflict.resolved.push(ResolvedAlias {
                provider_id: row.id.clone(),
                entry_id: model.entry_id.clone(),
                client_model_id: name,
            });
        }
        alias_conflicts.push(conflict);
    }

    // 组装有效目录：只包含有至少一个有效模型的供应商。
    let mut provider_models: HashMap<usize, Vec<(i64, usize, ModelConfig)>> = HashMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let row = &rows[candidate.row_index];
        let source = row.settings.models[candidate.model_index].clone();
        let mut model = source;
        model.id = resolved_ids[index].clone();
        model.enabled = true;
        provider_models
            .entry(candidate.row_index)
            .or_default()
            .push((model.order, candidate.position, model));
    }

    let mut providers: Vec<ProviderConfig> = Vec::new();
    for (row_index, row) in rows.iter().enumerate() {
        let Some(mut entries) = provider_models.remove(&row_index) else {
            continue;
        };
        entries.sort_by_key(|(order, position, _)| (*order, *position));
        let settings = &row.settings;
        providers.push(ProviderConfig {
            id: row.id.clone(),
            name: row.name.clone(),
            protocol: settings.protocol,
            base_url: settings.base_url.trim().to_string(),
            full_url: settings.full_url,
            enabled: true,
            preset: settings.preset.clone(),
            models: entries.into_iter().map(|(_, _, model)| model).collect(),
        });
    }

    let revision = catalog_revision(&providers, &excluded);
    let catalog = GatewayConfig {
        schema_version: SNAPSHOT_SCHEMA_VERSION,
        revision,
        generated_at: Utc::now().to_rfc3339(),
        providers,
        excluded,
    };
    CatalogResolution {
        catalog,
        credentials,
        alias_conflicts,
    }
}

/// 目录修订号：只看内容（供应商、模型与排除项），同一份配置反复计算得到同一结果。
pub fn catalog_revision(providers: &[ProviderConfig], excluded: &[ExcludedEntry]) -> String {
    let value = serde_json::json!({ "providers": providers, "excluded": excluded });
    let bytes = serde_json::to_vec(&value).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    digest.iter().take(8).map(|byte| format!("{byte:02x}")).collect()
}

// ---- 模型发现缓存（独立文件，不参与是否生效的判定） ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredModel {
    pub id: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDiscovery {
    pub base_url: String,
    pub credential_fingerprint: String,
    pub fetched_at: String,
    #[serde(default)]
    pub last_success_at: Option<String>,
    #[serde(default)]
    pub models: Vec<DiscoveredModel>,
    #[serde(default)]
    pub error: Option<String>,
    /// 换地址或凭据后旧结果标为待验证（读取时计算，不落盘）。
    #[serde(default)]
    pub stale: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryCache {
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderDiscovery>,
}

#[derive(Debug, Clone)]
pub struct DiscoveryCacheStore {
    path: PathBuf,
}

impl DiscoveryCacheStore {
    pub fn from_data_dir(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(DISCOVERY_CACHE_RELATIVE_PATH),
        }
    }

    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn load(&self) -> DiscoveryCache {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<DiscoveryCache>(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, cache: &DiscoveryCache) -> Result<(), AppError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| AppError::io(parent, error))?;
        }
        let bytes = serde_json::to_vec_pretty(cache)
            .map_err(|error| AppError::Config(format!("serialize discovery cache: {error}")))?;
        std::fs::write(&self.path, bytes).map_err(|error| AppError::io(&self.path, error))
    }

    /// 读取某供应商的发现缓存，并按当前地址/凭据标出 `stale`。
    pub fn view_for(&self, provider_id: &str, base_url: &str, api_key: &str) -> Option<ProviderDiscovery> {
        let cache = self.load();
        let mut entry = cache.providers.get(provider_id)?.clone();
        entry.stale = entry.base_url != base_url.trim()
            || entry.credential_fingerprint != credential_fingerprint(base_url, api_key);
        Some(entry)
    }

    pub fn record_success(
        &self,
        provider_id: &str,
        base_url: &str,
        api_key: &str,
        models: Vec<DiscoveredModel>,
    ) -> Result<ProviderDiscovery, AppError> {
        let mut cache = self.load();
        let now = Utc::now().to_rfc3339();
        let entry = ProviderDiscovery {
            base_url: base_url.trim().to_string(),
            credential_fingerprint: credential_fingerprint(base_url, api_key),
            fetched_at: now.clone(),
            last_success_at: Some(now),
            models,
            error: None,
            stale: false,
        };
        cache.providers.insert(provider_id.to_string(), entry.clone());
        self.save(&cache)?;
        Ok(entry)
    }

    /// 刷新失败保留上次结果，只记录错误与时间。
    pub fn record_error(
        &self,
        provider_id: &str,
        base_url: &str,
        api_key: &str,
        error: &str,
    ) -> Result<ProviderDiscovery, AppError> {
        let mut cache = self.load();
        let now = Utc::now().to_rfc3339();
        let previous = cache.providers.get(provider_id).cloned();
        let keep_models = previous.as_ref().is_some_and(|entry| {
            entry.base_url == base_url.trim()
                && entry.credential_fingerprint == credential_fingerprint(base_url, api_key)
        });
        let entry = ProviderDiscovery {
            base_url: base_url.trim().to_string(),
            credential_fingerprint: credential_fingerprint(base_url, api_key),
            fetched_at: previous
                .as_ref()
                .filter(|_| keep_models)
                .map(|p| p.fetched_at.clone())
                .unwrap_or_else(|| now.clone()),
            last_success_at: previous
                .as_ref()
                .filter(|_| keep_models)
                .and_then(|p| p.last_success_at.clone()),
            models: if keep_models {
                previous.map(|p| p.models).unwrap_or_default()
            } else {
                Vec::new()
            },
            error: Some(error.to_string()),
            stale: false,
        };
        cache.providers.insert(provider_id.to_string(), entry.clone());
        self.save(&cache)?;
        Ok(entry)
    }
}

/// 模型发现请求的地址（按协议各走各的官方接口，不根据模型名猜）。
pub fn models_url(protocol: Protocol, base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    match protocol {
        Protocol::OpenAiChat | Protocol::OpenAiResponses => {
            let stripped = base
                .strip_suffix("/chat/completions")
                .or_else(|| base.strip_suffix("/responses"))
                .unwrap_or(base);
            if stripped.ends_with("/models") {
                stripped.to_string()
            } else {
                format!("{stripped}/models")
            }
        }
        Protocol::AnthropicMessages => {
            if base.ends_with("/models") {
                base.to_string()
            } else if base.ends_with("/v1") {
                format!("{base}/models")
            } else {
                format!("{base}/v1/models")
            }
        }
        Protocol::GeminiNative => {
            if base.ends_with("/models") {
                base.to_string()
            } else if base.ends_with("/v1beta") || base.ends_with("/v1") {
                format!("{base}/models")
            } else {
                format!("{base}/v1beta/models")
            }
        }
    }
}

/// 拉取供应商的模型候选（只读，不改人工配置）。
pub async fn fetch_discovered_models(
    http: &reqwest::Client,
    protocol: Protocol,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<DiscoveredModel>, AppError> {
    let url = models_url(protocol, base_url);
    let mut request = http.get(&url).header(reqwest::header::ACCEPT, "application/json");
    request = match protocol {
        Protocol::OpenAiChat | Protocol::OpenAiResponses => {
            request.bearer_auth(api_key.trim())
        }
        Protocol::AnthropicMessages => request
            .header("x-api-key", api_key.trim())
            .header("anthropic-version", "2023-06-01"),
        Protocol::GeminiNative => request.header("x-goog-api-key", api_key.trim()),
    };
    let response = request
        .send()
        .await
        .map_err(|error| AppError::Config(format!("model discovery request failed: {error}")))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AppError::Config(format!(
            "model discovery returned HTTP {status}: {}",
            body.chars().take(200).collect::<String>()
        )));
    }
    let value: Value = serde_json::from_str(&body).map_err(|error| {
        AppError::Config(format!("model discovery response is not JSON: {error}"))
    })?;
    let mut models = match protocol {
        Protocol::GeminiNative => value
            .get("models")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let name = item.get("name").and_then(Value::as_str)?;
                        let id = name.strip_prefix("models/").unwrap_or(name).to_string();
                        Some(DiscoveredModel {
                            id,
                            display_name: item
                                .get("displayName")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
        _ => {
            let items = value
                .get("data")
                .and_then(Value::as_array)
                .or_else(|| value.get("models").and_then(Value::as_array))
                .cloned()
                .unwrap_or_default();
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(Value::as_str)?.to_string();
                    let display_name = item
                        .get("display_name")
                        .or_else(|| item.get("displayName"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    Some(DiscoveredModel { id, display_name })
                })
                .collect()
        }
    };
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}

/// 预置模板：只填默认值，不根据模型名猜协议。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolPreset {
    pub key: String,
    pub protocol: Protocol,
    pub base_url: String,
    pub full_url: bool,
}

pub fn protocol_presets() -> Vec<ProtocolPreset> {
    vec![
        ProtocolPreset {
            key: "openai".into(),
            protocol: Protocol::OpenAiChat,
            base_url: "https://api.openai.com/v1".into(),
            full_url: false,
        },
        ProtocolPreset {
            key: "openai-responses".into(),
            protocol: Protocol::OpenAiResponses,
            base_url: "https://api.openai.com/v1".into(),
            full_url: false,
        },
        ProtocolPreset {
            key: "anthropic".into(),
            protocol: Protocol::AnthropicMessages,
            base_url: "https://api.anthropic.com".into(),
            full_url: false,
        },
        ProtocolPreset {
            key: "gemini".into(),
            protocol: Protocol::GeminiNative,
            base_url: "https://generativelanguage.googleapis.com".into(),
            full_url: false,
        },
        ProtocolPreset {
            key: "deepseek".into(),
            protocol: Protocol::OpenAiChat,
            base_url: "https://api.deepseek.com/v1".into(),
            full_url: false,
        },
        ProtocolPreset {
            key: "openrouter".into(),
            protocol: Protocol::OpenAiChat,
            base_url: "https://openrouter.ai/api/v1".into(),
            full_url: false,
        },
    ]
}

// ---- 给管理界面用的目录视图（不包含任何密钥） ----

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModelView {
    pub provider_id: String,
    pub provider_name: String,
    pub entry_id: String,
    /// 用户配置的别名（客户端可见名；有效时与 `client_model_id` 一致）。
    pub id: String,
    /// 有效目录里消歧后的客户端可见别名；未生效时为 None。
    pub client_model_id: Option<String>,
    pub display_name: String,
    pub upstream_model: String,
    pub enabled: bool,
    pub order: i64,
    pub notes: String,
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub reasoning_effort: Option<String>,
    pub capabilities: ModelCapabilities,
    pub discovered: bool,
    pub availability: String,
    /// 是否进入有效目录（供应商启用 ∩ 模型勾选 ∩ 配置完整 ∩ 协议受支持）。
    pub effective: bool,
    pub excluded_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogProviderView {
    pub id: String,
    pub name: String,
    pub protocol: Protocol,
    pub base_url: String,
    pub full_url: bool,
    pub enabled: bool,
    pub preset: String,
    pub revision: u64,
    /// 只报告「有没有 Key」，绝不把 Key 传给前端列表。
    pub has_api_key: bool,
    pub last_sync_status: String,
    pub last_sync_error: Option<String>,
    pub models: Vec<CatalogModelView>,
    pub effective_model_count: usize,
    pub excluded_reason: Option<String>,
    pub discovery: Option<ProviderDiscovery>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogView {
    /// 有效目录快照修订号（由内容计算，同一份配置稳定）。
    pub revision: String,
    pub providers: Vec<CatalogProviderView>,
    pub selected_count: usize,
    pub alias_conflicts: Vec<AliasConflict>,
    pub excluded: Vec<ExcludedEntry>,
    pub migration_needed: bool,
    pub legacy_http2_managed: bool,
    pub presets: Vec<ProtocolPreset>,
}

/// 组装管理界面视图：所有已配置供应商（包括停用的）、每个模型的生效状态与排除原因。
pub fn build_catalog_view(
    rows: &[CatalogRow],
    discovery: &DiscoveryCacheStore,
    migration_needed: bool,
    legacy_http2_managed: bool,
) -> CatalogView {
    let resolution = build_catalog(rows);
    let mut effective_names: HashMap<(String, String), String> = HashMap::new();
    for provider in &resolution.catalog.providers {
        for model in &provider.models {
            effective_names.insert(
                (provider.id.clone(), model.entry_id.clone()),
                model.id.clone(),
            );
        }
    }
    let provider_excluded: HashMap<&str, &str> = resolution
        .catalog
        .excluded
        .iter()
        .filter(|entry| entry.model_id.is_none())
        .map(|entry| (entry.provider_id.as_str(), entry.reason.as_str()))
        .collect();
    let model_excluded: HashMap<(&str, &str), &str> = resolution
        .catalog
        .excluded
        .iter()
        .filter_map(|entry| {
            entry
                .model_id
                .as_deref()
                .map(|model_id| ((entry.provider_id.as_str(), model_id), entry.reason.as_str()))
        })
        .collect();

    let mut providers = Vec::new();
    for row in rows {
        let settings = &row.settings;
        let provider_reason = provider_excluded
            .get(row.id.as_str())
            .map(|reason| reason.to_string());
        let mut models = Vec::new();
        let mut effective_model_count = 0;
        for model in &settings.models {
            let client_model_id = effective_names
                .get(&(row.id.clone(), model.entry_id.clone()))
                .cloned();
            let effective = client_model_id.is_some();
            if effective {
                effective_model_count += 1;
            }
            let excluded_reason = if effective {
                None
            } else if let Some(reason) = provider_reason.clone() {
                Some(reason)
            } else {
                model_excluded
                    .get(&(row.id.as_str(), model.id.as_str()))
                    .map(|reason| reason.to_string())
                    .or_else(|| Some("excluded".to_string()))
            };
            models.push(CatalogModelView {
                provider_id: row.id.clone(),
                provider_name: row.name.clone(),
                entry_id: model.entry_id.clone(),
                id: model.id.clone(),
                client_model_id,
                display_name: model.display().to_string(),
                upstream_model: model.upstream_model.clone(),
                enabled: model.enabled,
                order: model.order,
                notes: model.notes.clone(),
                context_window: model.context_window,
                max_output_tokens: model.max_output_tokens,
                reasoning_effort: model.reasoning_effort.clone(),
                capabilities: model.capabilities.clone(),
                discovered: model.discovered,
                availability: model.availability.clone(),
                effective,
                excluded_reason,
            });
        }
        models.sort_by_key(|model| (model.order, model.id.clone()));
        providers.push(CatalogProviderView {
            id: row.id.clone(),
            name: row.name.clone(),
            protocol: settings.protocol,
            base_url: settings.base_url.clone(),
            full_url: settings.full_url,
            enabled: settings.enabled,
            preset: settings.preset.clone(),
            revision: settings.revision,
            has_api_key: !settings.api_key.trim().is_empty(),
            last_sync_status: settings.last_sync_status.clone(),
            last_sync_error: settings.last_sync_error.clone(),
            models,
            effective_model_count,
            excluded_reason: provider_reason,
            discovery: discovery.view_for(
                &row.id,
                &settings.base_url,
                &settings.api_key,
            ),
        });
    }
    CatalogView {
        revision: resolution.catalog.revision.clone(),
        providers,
        selected_count: resolution.catalog.models().len(),
        alias_conflicts: resolution.alias_conflicts,
        excluded: resolution.catalog.excluded.clone(),
        migration_needed,
        legacy_http2_managed,
        presets: protocol_presets(),
    }
}

/// 供测试/脏数据容错：构造一个最小模型条目。
pub fn new_model_entry(alias: &str, upstream: &str) -> ModelConfig {
    ModelConfig {
        entry_id: Uuid::new_v4().to_string(),
        id: alias.to_string(),
        display_name: alias.to_string(),
        upstream_model: upstream.to_string(),
        enabled: true,
        order: 0,
        notes: String::new(),
        context_window: None,
        max_output_tokens: None,
        reasoning_effort: None,
        capabilities: ModelCapabilities::default(),
        discovered: false,
        availability: "available".into(),
        extra: Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(id: &str, name: &str, models: &[(&str, &str, bool)]) -> CatalogRow {
        CatalogRow {
            id: id.into(),
            name: name.into(),
            settings: StoredProviderSettings {
                schema_version: SETTINGS_SCHEMA_VERSION,
                base_url: "https://api.example.com/v1".into(),
                api_key: format!("sk-{id}"),
                protocol: Protocol::OpenAiChat,
                enabled: true,
                revision: 1,
                models: models
                    .iter()
                    .enumerate()
                    .map(|(index, (alias, upstream, enabled))| {
                        let mut model = new_model_entry(alias, upstream);
                        model.entry_id = format!("{id}-{index}");
                        model.enabled = *enabled;
                        model
                    })
                    .collect(),
                ..StoredProviderSettings::default()
            },
        }
    }

    #[test]
    fn legacy_settings_parse_as_openai_chat_with_selected_models() {
        let legacy = json!({
            "baseUrl": "https://api.example.com/v1",
            "apiKey": "sk-test",
            "models": [
                { "id": "ccswitch-a", "displayName": "Model A", "upstreamModel": "a-real" },
                { "id": "ccswitch-b", "upstreamModel": "b-real" }
            ]
        });
        assert!(is_legacy_settings(&legacy));
        let parsed = parse_settings(&legacy).unwrap();
        assert_eq!(parsed.schema_version, 2);
        assert_eq!(parsed.protocol, Protocol::OpenAiChat);
        assert!(parsed.enabled);
        assert_eq!(parsed.models.len(), 2);
        assert!(parsed.models[0].enabled);
        assert_eq!(parsed.models[0].entry_id, "legacy:ccswitch-a");
        assert_eq!(parsed.models[1].display_name, "ccswitch-b");
        // 落库形状带 schemaVersion。
        let value = settings_value(&parsed);
        assert_eq!(value["schemaVersion"], json!(2));
        assert!(!is_legacy_settings(&value));
    }

    #[test]
    fn validate_allows_draft_but_rejects_incomplete_rows() {
        let mut draft = StoredProviderSettings::default();
        assert!(validate_settings(&draft).is_ok());
        draft.base_url = "ftp://example.com".into();
        assert!(validate_settings(&draft).is_err());

        let mut settings = parse_settings(&json!({
            "schemaVersion": 2,
            "baseUrl": "https://api.example.com/v1",
            "apiKey": "sk-test",
            "models": [
                { "id": "same", "entryId": "e1", "upstreamModel": "a" },
                { "id": "same", "entryId": "e2", "upstreamModel": "b" }
            ]
        }))
        .unwrap();
        assert!(validate_settings(&settings).is_err());
        settings.models[1].id = "other".into();
        assert!(validate_settings(&settings).is_ok());
        settings.models[1].upstream_model = "  ".into();
        assert!(validate_settings(&settings).is_err());
        settings.models[1].id = String::new();
        settings.models[1].display_name = String::new();
        // 完全空白的行按草稿忽略。
        assert!(validate_settings(&settings).is_ok());
    }

    #[test]
    fn duplicate_alias_across_providers_is_disambiguated_with_source() {
        let rows = vec![
            row("a", "Alpha", &[("shared", "alpha-shared", true), ("only-a", "alpha-only", true)]),
            row("b", "Beta", &[("shared", "beta-shared", true)]),
        ];
        let resolution = build_catalog(&rows);
        assert_eq!(resolution.alias_conflicts.len(), 1);
        let conflict = &resolution.alias_conflicts[0];
        assert_eq!(conflict.alias, "shared");
        assert_eq!(conflict.sources, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(conflict.resolved[0].client_model_id, "shared (Alpha)");
        assert_eq!(conflict.resolved[1].client_model_id, "shared (Beta)");

        let catalog = resolution.catalog;
        assert_eq!(catalog.providers.len(), 2);
        let names: Vec<&str> = catalog.models().into_iter().map(|(_, m)| m.id.as_str()).collect();
        assert!(names.contains(&"shared (Alpha)"));
        assert!(names.contains(&"shared (Beta)"));
        assert!(names.contains(&"only-a"));
        // 来源随模型保留；修改 A 的显示名不影响 B 的条目。
        let (provider, model) = catalog.find_model("shared (Beta)").unwrap();
        assert_eq!(provider.id, "b");
        assert_eq!(model.upstream_model, "beta-shared");
        assert_eq!(resolution.credentials.get("a").map(String::as_str), Some("sk-a"));
    }

    #[test]
    fn same_provider_name_still_disambiguates_with_short_tag() {
        let rows = vec![
            row("a", "Same", &[("shared", "alpha-shared", true)]),
            row("b", "Same", &[("shared", "beta-shared", true)]),
        ];
        let resolution = build_catalog(&rows);
        let conflict = &resolution.alias_conflicts[0];
        let first = &conflict.resolved[0].client_model_id;
        let second = &conflict.resolved[1].client_model_id;
        assert_ne!(first, second);
        assert!(first.starts_with("shared (Same)~"));
        assert!(second.starts_with("shared (Same)~"));
    }

    #[test]
    fn disabled_provider_and_model_are_excluded_with_reasons() {
        let mut a = row("a", "Alpha", &[("m1", "u1", true), ("m2", "u2", false)]);
        a.settings.models[1].order = 1;
        let mut b = row("b", "Beta", &[("m3", "u3", true)]);
        b.settings.enabled = false;
        let mut c = row("c", "Gamma", &[("m4", "u4", true)]);
        c.settings.api_key.clear();
        let resolution = build_catalog(&[a, b, c]);
        let catalog = &resolution.catalog;
        assert_eq!(catalog.models().len(), 1);
        assert_eq!(catalog.models()[0].1.id, "m1");
        assert!(catalog.find_model("m3").is_none());
        assert!(catalog.find_model("m4").is_none());
        let reasons: BTreeMap<_, _> = catalog
            .excluded
            .iter()
            .map(|entry| ((entry.provider_id.clone(), entry.model_id.clone()), entry.reason.clone()))
            .collect();
        assert_eq!(reasons[&("a".into(), Some("m2".into()))], "model_disabled");
        assert_eq!(reasons[&("b".into(), None)], "provider_disabled");
        assert_eq!(reasons[&("c".into(), None)], "missing_credentials");
        // 被排除的供应商不进入凭据表。
        assert!(!resolution.credentials.contains_key("b"));
    }

    #[test]
    fn revision_is_stable_for_same_content_and_changes_with_content() {
        let rows = vec![row("a", "Alpha", &[("m1", "u1", true)])];
        let first = build_catalog(&rows).catalog;
        let second = build_catalog(&rows).catalog;
        assert_eq!(first.revision, second.revision);
        let mut changed = rows.clone();
        changed[0].settings.models[0].display_name = "Renamed".into();
        // 显示名改了模型条目本身变了，修订号会变；仅时间戳变化不会。
        let third = build_catalog(&changed).catalog;
        assert_ne!(first.revision, third.revision);
    }

    #[test]
    fn discovery_cache_marks_stale_after_url_or_key_change_and_keeps_last_models() {
        let dir = tempfile::tempdir().unwrap();
        let store = DiscoveryCacheStore::new(dir.path().join("discovery.json"));
        store
            .record_success(
                "p1",
                "https://api.example.com/v1",
                "sk-one",
                vec![DiscoveredModel {
                    id: "model-a".into(),
                    display_name: None,
                }],
            )
            .unwrap();
        let fresh = store
            .view_for("p1", "https://api.example.com/v1", "sk-one")
            .unwrap();
        assert!(!fresh.stale);
        assert_eq!(fresh.models.len(), 1);

        // 换 Key → 旧结果标为待验证，但候选仍保留。
        let stale = store
            .view_for("p1", "https://api.example.com/v1", "sk-two")
            .unwrap();
        assert!(stale.stale);
        assert_eq!(stale.models.len(), 1);

        // 刷新失败保留上次结果并记录错误。
        let errored = store
            .record_error("p1", "https://api.example.com/v1", "sk-one", "timeout")
            .unwrap();
        assert_eq!(errored.error.as_deref(), Some("timeout"));
        assert_eq!(errored.models.len(), 1);
        assert!(errored.last_success_at.is_some());
    }

    #[test]
    fn models_url_handles_all_four_protocols() {
        assert_eq!(
            models_url(Protocol::OpenAiChat, "https://api.example.com/v1/"),
            "https://api.example.com/v1/models"
        );
        assert_eq!(
            models_url(Protocol::OpenAiChat, "https://api.example.com/v1/chat/completions"),
            "https://api.example.com/v1/models"
        );
        assert_eq!(
            models_url(Protocol::OpenAiResponses, "https://api.example.com/v1"),
            "https://api.example.com/v1/models"
        );
        assert_eq!(
            models_url(Protocol::AnthropicMessages, "https://api.anthropic.com"),
            "https://api.anthropic.com/v1/models"
        );
        assert_eq!(
            models_url(Protocol::AnthropicMessages, "https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/models"
        );
        assert_eq!(
            models_url(Protocol::GeminiNative, "https://generativelanguage.googleapis.com"),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
    }
}