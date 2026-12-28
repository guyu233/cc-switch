//! Cursor / Grok Build Desktop 原生 BYOK 同步。
//!
//! 新版桌面端（安装目录带 `grok-build` 标识）自己提供了 BYOK 管道：启动时读取
//! `~/.grok/build-desktop/byok.json` 里的 `openAIKey` / `openAIBaseUrl`，
//! 把模型从 `<Cursor 用户目录>/molten/run-modes.json` 的 `userAddedModels` 加入选择器，
//! 并在请求的 RPC 凭据字段里把 Key 与地址带给官方后端。
//!
//! 这里不做网络劫持，只负责把 CCS 的 Cursor 供应商写进桌面端的官方配置文件：
//! 1. `byok.json`：Key、Base URL、`useOpenAIKey = true`（桌面端之后可能自行封装成 `sealed`）；
//! 2. `molten/run-modes.json`：`userAddedModels`；
//! 3. `molten/prefs.json`：`modelToggles[model] = true`；
//! 4. 删除 `molten/model-catalog.json` 让桌面端下次启动重新拉目录。
//!
//! 安全约束：
//! - 只写用户没有设置过 Key 的空桌面端；用户自己的 Key / 其他供应商开关一律不动。
//! - 状态文件只记录 Key 的 SHA-256 和本次添加/打开过的模型，不保存明文 Key。
//! - 写入前备份桌面端已封装的 `byok.json`；收回时只清自己写的那一格。
//! - 仅在桌面端启动过（`secretsImported = true` 且没有 `seedPending`）时才写。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::catalog;
use super::config::Protocol;
use crate::app_config::AppType;
use crate::database::Database;
use crate::error::AppError;
use crate::provider::Provider;

const STATE_VERSION: u32 = 1;
static WRITE_LOCK: Mutex<()> = Mutex::new(());

const ENV_BYOK_DIR: &str = "CC_SWITCH_CURSOR_NATIVE_BYOK_DIR";
const ENV_MOLTEN_DIR: &str = "CC_SWITCH_CURSOR_NATIVE_MOLTEN_DIR";

#[derive(Debug, Clone)]
pub struct NativeByokPaths {
    pub byok: PathBuf,
    pub run_modes: PathBuf,
    pub prefs: PathBuf,
    pub model_catalog: PathBuf,
    pub state: PathBuf,
    pub backup: PathBuf,
}

impl NativeByokPaths {
    pub fn live(data_dir: &Path) -> Result<Self, AppError> {
        let home = home_dir()?;
        let byok_dir = std::env::var_os(ENV_BYOK_DIR)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".grok").join("build-desktop"));
        let molten_dir = std::env::var_os(ENV_MOLTEN_DIR)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| cursor_user_data_dir(&home).join("molten"));
        let gateway_dir = data_dir.join("cursor-gateway");
        Ok(Self {
            byok: byok_dir.join("byok.json"),
            run_modes: molten_dir.join("run-modes.json"),
            prefs: molten_dir.join("prefs.json"),
            model_catalog: molten_dir.join("model-catalog.json"),
            state: gateway_dir.join("native-byok-state.json"),
            backup: gateway_dir.join("native-byok-backup.json"),
        })
    }

    #[cfg(test)]
    fn in_temp(root: &Path) -> Self {
        let byok_dir = root.join("grok-build-desktop");
        let molten_dir = root.join("cursor").join("molten");
        let gateway_dir = root.join("cc-switch").join("cursor-gateway");
        std::fs::create_dir_all(&byok_dir).unwrap();
        std::fs::create_dir_all(&molten_dir).unwrap();
        std::fs::create_dir_all(&gateway_dir).unwrap();
        Self {
            byok: byok_dir.join("byok.json"),
            run_modes: molten_dir.join("run-modes.json"),
            prefs: molten_dir.join("prefs.json"),
            model_catalog: molten_dir.join("model-catalog.json"),
            state: gateway_dir.join("native-byok-state.json"),
            backup: gateway_dir.join("native-byok-backup.json"),
        }
    }
}

fn home_dir() -> Result<PathBuf, AppError> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| AppError::Config("无法确定用户主目录".into()))
}

fn cursor_user_data_dir(home: &Path) -> PathBuf {
    if cfg!(windows) {
        return std::env::var_os("APPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Cursor");
    }
    if cfg!(target_os = "macos") {
        return home
            .join("Library")
            .join("Application Support")
            .join("Cursor");
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("Cursor")
}

#[derive(Debug, Clone)]
pub struct NativeByokTarget {
    pub provider_id: String,
    pub provider_name: String,
    pub api_key: String,
    pub base_url: String,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeByokCandidate {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub models: Vec<String>,
    pub eligible: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeByokStatus {
    /// 桌面端 `byok.json` 是否已可写入（首次打开过桌面端）。
    pub initialized: bool,
    pub sealed: bool,
    /// 桌面端已有用户自己的 Key / 其他供应商开关；我们不碰它。
    pub own_keys: bool,
    /// 上一次原生 BYOK 写入的记录是否还存在。
    pub has_state: bool,
    /// 当前 `byok.json` 确实仍指向我们写入的 Key 和地址。
    pub applied: bool,
    pub target_provider_id: Option<String>,
    pub target_provider_name: Option<String>,
    pub target_models: Vec<String>,
    pub current_provider_id: Option<String>,
    pub byok_exists: bool,
    pub molten_exists: bool,
    pub providers: Vec<NativeByokCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeByokState {
    version: u32,
    key_sha256: String,
    base_url: String,
    provider_id: String,
    provider_name: String,
    /// 由我们加入 `userAddedModels` 的模型；收回时只移除这些。
    #[serde(default)]
    models: Vec<String>,
    /// 由我们修改过的 `modelToggles` 原值（`None` 表示原本没有这一项）。
    #[serde(default)]
    toggles_before: BTreeMap<String, Option<bool>>,
}

impl NativeByokState {
    fn owns_key(&self, key: &str) -> bool {
        self.key_sha256 == sha256_hex(key)
    }
}

enum ByokFile {
    Plain(Map<String, Value>),
    Sealed(String),
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn not_initialized() -> AppError {
    AppError::localized(
        "cursor.native_byok.not_initialized",
        "桌面端还没有初始化原生 BYOK：请先打开一次 Cursor / Grok Build 再试",
        "The desktop app has not initialized native BYOK yet. Open Cursor / Grok Build once, then retry",
    )
}

fn own_keys() -> AppError {
    AppError::localized(
        "cursor.native_byok.own_keys",
        "桌面端里已有你自己设置的 API Key 或其他供应商开关，未做改动。请先在桌面端清空它们再使用原生 BYOK",
        "The desktop app already has your own API key or another provider enabled, so nothing was changed. Clear them in the desktop app before using native BYOK",
    )
}

fn unsupported(reason: &str) -> AppError {
    let (zh, en) = reason_text(reason);
    AppError::localized(
        "cursor.native_byok.unsupported",
        format!("该供应商不支持原生 BYOK：{zh}"),
        format!("This provider can't use native BYOK: {en}"),
    )
}

pub fn reason_text(reason: &str) -> (&'static str, &'static str) {
    match reason {
        "provider_disabled" => ("供应商已禁用", "provider is disabled"),
        "full_url" => (
            "填写的是完整请求地址，桌面端只接受 Base URL",
            "full request URLs aren't supported; use a base URL",
        ),
        "missing_base_url" => ("缺少 Base URL", "Base URL is missing"),
        "invalid_base_url" => (
            "Base URL 必须以 http:// 或 https:// 开头",
            "Base URL must start with http:// or https://",
        ),
        "loopback_url" => (
            "本机地址无法被 Grok Build 服务器访问",
            "a loopback address can't be reached by Grok Build's servers",
        ),
        "missing_api_key" => ("缺少 API Key", "API key is missing"),
        "protocol_unsupported" => (
            "桌面端原生 BYOK 只支持 OpenAI Chat / Responses 协议",
            "native BYOK only supports OpenAI Chat / Responses",
        ),
        "no_models" => (
            "没有已启用的模型",
            "there are no enabled models",
        ),
        "no_compatible_models" => (
            "模型名以 claude- / gemini- 开头，桌面端不会把它们发到 OpenAI BYOK 地址",
            "models starting with claude- or gemini- won't use the OpenAI BYOK endpoint",
        ),
        "settings_invalid" => ("供应商配置无法解析", "provider settings could not be parsed"),
        _ => ("不支持的配置", "unsupported configuration"),
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, AppError> {
    match std::fs::read(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::io(path, error)),
    }
}

fn parse_object(path: &Path, raw: &[u8]) -> Result<Map<String, Value>, AppError> {
    let text = std::str::from_utf8(raw)
        .map_err(|error| AppError::Config(format!("{} 不是 UTF-8: {error}", path.display())))?;
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(AppError::Config(format!("{} 不是 JSON 对象", path.display()))),
        Err(error) => Err(AppError::Config(format!(
            "解析 {} 失败: {error}",
            path.display()
        ))),
    }
}

fn to_bytes(value: &impl Serialize) -> Result<Vec<u8>, AppError> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| AppError::Config(format!("序列化原生 BYOK 配置失败: {error}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn read_byok(paths: &NativeByokPaths) -> Result<Option<ByokFile>, AppError> {
    let Some(raw) = read_optional(&paths.byok)? else {
        return Ok(None);
    };
    let map = parse_object(&paths.byok, &raw)?;
    if map.get("sealed").is_some_and(Value::is_string) {
        let text = String::from_utf8(raw)
            .map_err(|error| AppError::Config(format!("{} 不是 UTF-8: {error}", paths.byok.display())))?;
        Ok(Some(ByokFile::Sealed(text)))
    } else {
        Ok(Some(ByokFile::Plain(map)))
    }
}

fn read_state(paths: &NativeByokPaths) -> Result<Option<NativeByokState>, AppError> {
    let Some(raw) = read_optional(&paths.state)? else {
        return Ok(None);
    };
    match serde_json::from_slice(&raw) {
        Ok(state) => Ok(Some(state)),
        Err(error) => {
            log::warn!("{} 读不出来，忽略: {error}", paths.state.display());
            Ok(None)
        }
    }
}

fn text<'a>(map: &'a Map<String, Value>, key: &str) -> &'a str {
    map.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn flag(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn holds_our_key(map: &Map<String, Value>, state: Option<&NativeByokState>) -> bool {
    let key = text(map, "openAIKey");
    !key.is_empty() && state.is_some_and(|state| state.owns_key(key))
}

fn has_own_settings(map: &Map<String, Value>, state: Option<&NativeByokState>) -> bool {
    let other_keys = [
        "claudeKey",
        "googleKey",
        "azureApiKey",
        "bedrockAccessKey",
        "bedrockSecretKey",
    ]
    .iter()
    .any(|key| !text(map, key).is_empty());
    let other_flags = ["useClaudeKey", "useGoogleKey", "useAzure", "useBedrock"]
        .iter()
        .any(|key| flag(map, key));
    let own_openai = !holds_our_key(map, state)
        && (!text(map, "openAIKey").is_empty()
            || !text(map, "openAIBaseUrl").is_empty()
            || flag(map, "useOpenAIKey"));
    other_keys || other_flags || own_openai
}

fn is_excluded_native_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.starts_with("claude-") || lower.starts_with("gemini-")
}

fn evaluate_provider(provider: &Provider) -> (NativeByokCandidate, Option<NativeByokTarget>) {
    let settings = match catalog::parse_settings(&provider.settings_config) {
        Ok(settings) => settings,
        Err(_) => {
            return (
                NativeByokCandidate {
                    id: provider.id.clone(),
                    name: provider.name.clone(),
                    protocol: String::new(),
                    base_url: String::new(),
                    models: Vec::new(),
                    eligible: false,
                    reason: Some("settings_invalid".into()),
                },
                None,
            );
        }
    };
    let base_url = settings.base_url.trim().to_string();
    let api_key = settings.api_key.trim().to_string();
    let enabled_models: Vec<String> = settings
        .models
        .iter()
        .filter(|model| model.enabled && !model.upstream_model.trim().is_empty())
        .map(|model| model.upstream_model.trim().to_string())
        .collect();
    let mut models = Vec::new();
    let mut seen = BTreeSet::new();
    for model in &enabled_models {
        if !is_excluded_native_model(model) && seen.insert(model.clone()) {
            models.push(model.clone());
        }
    }

    let reason = if !settings.enabled {
        Some("provider_disabled")
    } else if settings.full_url {
        Some("full_url")
    } else if base_url.is_empty() {
        Some("missing_base_url")
    } else if !catalog::is_http_url(&base_url) {
        Some("invalid_base_url")
    } else if crate::proxy::http_client::is_loopback_url(&base_url) {
        Some("loopback_url")
    } else if !matches!(
        settings.protocol,
        Protocol::OpenAiChat | Protocol::OpenAiResponses
    ) {
        Some("protocol_unsupported")
    } else if api_key.is_empty() {
        Some("missing_api_key")
    } else if enabled_models.is_empty() {
        Some("no_models")
    } else if models.is_empty() {
        Some("no_compatible_models")
    } else {
        None
    };

    let candidate = NativeByokCandidate {
        id: provider.id.clone(),
        name: provider.name.clone(),
        protocol: settings.protocol.as_str().to_string(),
        base_url: base_url.clone(),
        models: models.clone(),
        eligible: reason.is_none(),
        reason: reason.map(str::to_string),
    };
    let target = if reason.is_none() {
        Some(NativeByokTarget {
            provider_id: provider.id.clone(),
            provider_name: provider.name.clone(),
            api_key,
            base_url,
            models,
        })
    } else {
        None
    };
    (candidate, target)
}

fn collect_providers(db: &Database) -> Result<Vec<Provider>, AppError> {
    let providers = db.get_all_providers(&AppType::Cursor)?;
    let mut list: Vec<Provider> = providers.into_values().collect();
    list.sort_by(|a, b| {
        a.sort_index
            .unwrap_or(usize::MAX)
            .cmp(&b.sort_index.unwrap_or(usize::MAX))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(list)
}

pub fn status(db: &Database, paths: &NativeByokPaths) -> NativeByokStatus {
    let state = read_state(paths).ok().flatten();
    let byok = read_byok(paths);
    let byok_exists = paths.byok.exists();
    let molten_exists = paths.run_modes.exists();
    let (initialized, sealed, own_keys, applied) = match &byok {
        Ok(Some(ByokFile::Sealed(_))) => {
            let owned = state.is_some();
            (true, true, !owned, owned)
        }
        Ok(Some(ByokFile::Plain(map))) => {
            let initialized = flag(map, "secretsImported") && !flag(map, "seedPending");
            let owned = holds_our_key(map, state.as_ref())
                && state
                    .as_ref()
                    .is_some_and(|state| text(map, "openAIBaseUrl") == state.base_url && flag(map, "useOpenAIKey"));
            let own = has_own_settings(map, state.as_ref());
            (initialized, false, own, owned)
        }
        _ => (false, false, false, false),
    };
    let current_provider_id = db.get_current_provider(&AppType::Cursor).ok().flatten();
    let mut candidates = Vec::new();
    if let Ok(providers) = collect_providers(db) {
        for provider in providers {
            candidates.push(evaluate_provider(&provider).0);
        }
    }
    let (target_provider_id, target_provider_name, target_models) = match &state {
        Some(state) => (
            Some(state.provider_id.clone()),
            Some(state.provider_name.clone()),
            state.models.clone(),
        ),
        None => (None, None, Vec::new()),
    };
    NativeByokStatus {
        initialized,
        sealed,
        own_keys,
        has_state: state.is_some(),
        applied,
        target_provider_id,
        target_provider_name,
        target_models,
        current_provider_id,
        byok_exists,
        molten_exists,
        providers: candidates,
    }
}

pub fn resolve_target(
    db: &Database,
    provider_id: Option<&str>,
) -> Result<NativeByokTarget, AppError> {
    let providers = collect_providers(db)?;
    let evaluated: Vec<(NativeByokCandidate, Option<NativeByokTarget>)> =
        providers.iter().map(evaluate_provider).collect();
    let chosen = if let Some(id) = provider_id.map(str::trim).filter(|id| !id.is_empty()) {
        let (candidate, target) = evaluated
            .iter()
            .find(|(candidate, _)| candidate.id == id)
            .ok_or_else(|| {
                AppError::localized(
                    "cursor.native_byok.provider_missing",
                    "找不到要同步到桌面端的 Cursor 供应商",
                    "The Cursor provider to sync to the desktop app was not found",
                )
            })?;
        if let Some(target) = target {
            target.clone()
        } else {
            return Err(unsupported(candidate.reason.as_deref().unwrap_or("")));
        }
    } else {
        let current = db
            .get_current_provider(&AppType::Cursor)
            .ok()
            .flatten();
        let current_eligible = current.as_deref().and_then(|id| {
            evaluated
                .iter()
                .find(|(candidate, _)| candidate.id == id && candidate.eligible)
                .and_then(|(_, target)| target.clone())
        });
        if let Some(target) = current_eligible {
            target
        } else {
            let eligible: Vec<&NativeByokTarget> = evaluated
                .iter()
                .filter_map(|(_, target)| target.as_ref())
                .collect();
            match eligible.len() {
                0 => {
                    return Err(AppError::localized(
                        "cursor.native_byok.no_provider",
                        "没有可同步到桌面端的 OpenAI 兼容 Cursor 供应商",
                        "No OpenAI-compatible Cursor provider is available for native BYOK",
                    ));
                }
                1 => eligible[0].clone(),
                _ => {
                    return Err(AppError::localized(
                        "cursor.native_byok.choose_provider",
                        "有多个可同步的供应商，请先选择要同步到桌面端的供应商",
                        "Several providers can be synced; choose one before applying native BYOK",
                    ));
                }
            }
        }
    };
    Ok(chosen)
}

fn models_in_run_modes(root: &Map<String, Value>) -> Vec<String> {
    root.get("userAddedModels")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn update_run_modes(
    raw: Option<Vec<u8>>,
    path: &Path,
    old_models: &[String],
    target_models: &[String],
) -> Result<(Option<Vec<u8>>, Vec<String>), AppError> {
    let raw = raw.ok_or_else(not_initialized)?;
    let original = parse_object(path, &raw)?;
    let mut root = original.clone();
    let old_set: BTreeSet<&str> = old_models.iter().map(String::as_str).collect();
    let target_set: BTreeSet<&str> = target_models.iter().map(String::as_str).collect();

    let mut models = root
        .get("userAddedModels")
        .map(|value| {
            value
                .as_array()
                .ok_or_else(|| {
                    AppError::Config(format!("{} 的 userAddedModels 不是数组", path.display()))
                })
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
        })
        .transpose()?
        .unwrap_or_default();

    // 上一轮由我们添加、这次不再需要的模型先移除；已经存在且不是我们加的模型不碰。
    let before_removed = models.clone();
    models.retain(|model| !(old_set.contains(model.as_str()) && !target_set.contains(model.as_str())));

    let mut newly_added = Vec::new();
    for model in target_models {
        if !models.iter().any(|existing| existing == model) {
            models.push(model.clone());
            newly_added.push(model.clone());
        }
    }
    let mut next_state_models: Vec<String> = old_models
        .iter()
        .filter(|model| target_set.contains(model.as_str()) && models.iter().any(|m| m == *model))
        .cloned()
        .collect();
    for model in newly_added {
        if !next_state_models.contains(&model) {
            next_state_models.push(model);
        }
    }

    let mut changed = models != before_removed;
    if changed {
        root.insert(
            "userAddedModels".into(),
            Value::Array(models.into_iter().map(Value::String).collect()),
        );
        // 仍排队的旧库导入会覆盖整个列表；避免把刚加的模型冲掉。
        if let Some(Value::Array(pending)) = root.get_mut("importPending") {
            let before = pending.len();
            pending.retain(|item| item.as_str() != Some("userAddedModels"));
            if pending.len() != before {
                changed = true;
            }
        }
    } else if original != root {
        changed = true;
    }
    let bytes = if changed {
        Some(to_bytes(&root)?)
    } else {
        None
    };
    Ok((bytes, next_state_models))
}

fn update_prefs(
    raw: Option<Vec<u8>>,
    path: &Path,
    old_models: &[String],
    target_models: &[String],
    previous_toggles: &BTreeMap<String, Option<bool>>,
) -> Result<(Option<Vec<u8>>, BTreeMap<String, Option<bool>>, Vec<String>), AppError> {
    let Some(raw) = raw else {
        return Ok((None, previous_toggles.clone(), Vec::new()));
    };
    let original = parse_object(path, &raw)?;
    let mut root = original.clone();
    let toggles = root
        .entry("modelToggles")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| AppError::Config(format!("{} 的 modelToggles 不是对象", path.display())))?;
    let target_set: BTreeSet<&str> = target_models.iter().map(String::as_str).collect();
    let old_set: BTreeSet<&str> = old_models.iter().map(String::as_str).collect();
    let mut toggles_before = previous_toggles.clone();
    let mut changed = false;
    let mut restored_models = Vec::new();

    // 先还原上一轮添加、这次不再同步的模型的开关原值。
    for (model, original_value) in previous_toggles.clone() {
        if old_set.contains(model.as_str()) && !target_set.contains(model.as_str()) {
            match original_value {
                Some(value) => {
                    if toggles.get(&model) != Some(&json!(value)) {
                        toggles.insert(model.clone(), json!(value));
                        changed = true;
                    }
                }
                None => {
                    if toggles.remove(&model).is_some() {
                        changed = true;
                    }
                }
            }
            toggles_before.remove(&model);
            restored_models.push(model);
        }
    }

    for model in target_models {
        let current = toggles.get(model).and_then(Value::as_bool);
        if current != Some(true) {
            let original_value = current.or_else(|| toggles_before.get(model).copied().flatten());
            toggles_before.entry(model.clone()).or_insert(original_value);
            toggles.insert(model.clone(), json!(true));
            changed = true;
        }
    }

    let bytes = if changed { Some(to_bytes(&root)?) } else { None };
    Ok((bytes, toggles_before, restored_models))
}

pub fn apply(target: &NativeByokTarget, paths: &NativeByokPaths) -> Result<bool, AppError> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let state = read_state(paths)?;
    let file = read_byok(paths)?.ok_or_else(not_initialized)?;
    let same_target = state.as_ref().is_some_and(|state| {
        state.owns_key(&target.api_key) && state.base_url == target.base_url
    });

    let mut byok_bytes: Option<Vec<u8>> = None;
    let mut sealed_backup: Option<Vec<u8>> = None;
    match &file {
        ByokFile::Sealed(raw) => {
            if state.is_none() {
                return Err(own_keys());
            }
            if !same_target {
                sealed_backup = Some(raw.as_bytes().to_vec());
                let mut map = Map::new();
                map.insert("openAIKey".into(), json!(target.api_key));
                map.insert("openAIBaseUrl".into(), json!(target.base_url));
                map.insert("useOpenAIKey".into(), json!(true));
                map.insert("secretsImported".into(), json!(true));
                byok_bytes = Some(to_bytes(&map)?);
            }
        }
        ByokFile::Plain(map) => {
            if has_own_settings(map, state.as_ref()) {
                return Err(own_keys());
            }
            if flag(map, "seedPending") || !flag(map, "secretsImported") {
                return Err(not_initialized());
            }
            let unchanged = same_target
                && holds_our_key(map, state.as_ref())
                && flag(map, "useOpenAIKey")
                && text(map, "openAIBaseUrl") == target.base_url;
            if !unchanged {
                let mut map = map.clone();
                map.insert("openAIKey".into(), json!(target.api_key));
                map.insert("openAIBaseUrl".into(), json!(target.base_url));
                map.insert("useOpenAIKey".into(), json!(true));
                map.insert("secretsImported".into(), json!(true));
                byok_bytes = Some(to_bytes(&map)?);
            }
        }
    }

    let old_models: Vec<String> = state
        .as_ref()
        .map(|state| state.models.clone())
        .unwrap_or_default();
    let previous_toggles = state
        .as_ref()
        .map(|state| state.toggles_before.clone())
        .unwrap_or_default();
    let (run_modes_bytes, next_models) =
        update_run_modes(read_optional(&paths.run_modes)?, &paths.run_modes, &old_models, &target.models)?;
    let (prefs_bytes, toggles_before, restored_models) = update_prefs(
        read_optional(&paths.prefs)?,
        &paths.prefs,
        &old_models,
        &target.models,
        &previous_toggles,
    )?;

    let next_state = NativeByokState {
        version: STATE_VERSION,
        key_sha256: sha256_hex(&target.api_key),
        base_url: target.base_url.clone(),
        provider_id: target.provider_id.clone(),
        provider_name: target.provider_name.clone(),
        models: next_models,
        toggles_before,
    };
    let state_changed = match &state {
        None => true,
        Some(previous) => {
            previous.version != next_state.version
                || previous.key_sha256 != next_state.key_sha256
                || previous.base_url != next_state.base_url
                || previous.provider_id != next_state.provider_id
                || previous.provider_name != next_state.provider_name
                || previous.models != next_state.models
                || previous.toggles_before != next_state.toggles_before
        }
    };
    let state_bytes = if state_changed {
        Some(to_bytes(&next_state)?)
    } else {
        None
    };

    let changed = byok_bytes.is_some()
        || run_modes_bytes.is_some()
        || prefs_bytes.is_some()
        || state_bytes.is_some()
        || !restored_models.is_empty();
    if !changed {
        return Ok(false);
    }

    // 记录写前内容，任何一步失败都尽量还原，不留下半写状态。
    let originals = [
        (paths.byok.clone(), read_optional(&paths.byok)?),
        (paths.run_modes.clone(), read_optional(&paths.run_modes)?),
        (paths.prefs.clone(), read_optional(&paths.prefs)?),
        (paths.state.clone(), read_optional(&paths.state)?),
    ];
    let rollback = |originals: &[(PathBuf, Option<Vec<u8>>)]| {
        for (path, original) in originals {
            match original {
                Some(bytes) => {
                    let _ = crate::config::atomic_write_private(path, bytes);
                }
                None => {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    };
    if let Some(bytes) = &sealed_backup {
        if let Some(parent) = paths.backup.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        crate::config::atomic_write_private(&paths.backup, bytes)?;
    }
    let write_result = (|| -> Result<(), AppError> {
        if let Some(bytes) = &byok_bytes {
            crate::config::atomic_write_private(&paths.byok, bytes)?;
        }
        if let Some(bytes) = &run_modes_bytes {
            crate::config::atomic_write_private(&paths.run_modes, bytes)?;
        }
        if let Some(bytes) = &prefs_bytes {
            crate::config::atomic_write_private(&paths.prefs, bytes)?;
        }
        if let Some(bytes) = &state_bytes {
            if let Some(parent) = paths.state.parent() {
                std::fs::create_dir_all(parent).map_err(|error| AppError::io(parent, error))?;
            }
            crate::config::atomic_write_private(&paths.state, bytes)?;
        }
        Ok(())
    })();
    if let Err(error) = write_result {
        rollback(&originals);
        return Err(error);
    }
    if let Err(error) = std::fs::remove_file(&paths.model_catalog) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn!("清理 {} 失败: {error}", paths.model_catalog.display());
        }
    }
    Ok(true)
}

pub fn release(paths: &NativeByokPaths) -> Result<bool, AppError> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(state) = read_state(paths)? else {
        return Ok(false);
    };
    let mut changed = false;

    let byok_file = read_byok(paths)?;
    let mut byok_bytes: Option<Vec<u8>> = None;
    let mut sealed_backup: Option<Vec<u8>> = None;
    match byok_file {
        Some(ByokFile::Sealed(raw)) => {
            sealed_backup = Some(raw.as_bytes().to_vec());
            let mut map = Map::new();
            map.insert("openAIKey".into(), json!(""));
            map.insert("openAIBaseUrl".into(), Value::Null);
            map.insert("useOpenAIKey".into(), json!(false));
            map.insert("secretsImported".into(), json!(true));
            byok_bytes = Some(to_bytes(&map)?);
        }
        Some(ByokFile::Plain(map)) if holds_our_key(&map, Some(&state)) => {
            let mut map = map.clone();
            map.insert("openAIKey".into(), json!(""));
            map.insert("openAIBaseUrl".into(), Value::Null);
            map.insert("useOpenAIKey".into(), json!(false));
            map.insert("secretsImported".into(), json!(true));
            byok_bytes = Some(to_bytes(&map)?);
        }
        _ => {}
    }

    let run_modes_bytes = match read_optional(&paths.run_modes)? {
        Some(raw) => {
            let mut root = parse_object(&paths.run_modes, &raw)?;
            let original = root.clone();
            if let Some(Value::Array(models)) = root.get_mut("userAddedModels") {
                let own: BTreeSet<&str> = state.models.iter().map(String::as_str).collect();
                models.retain(|item| item.as_str().is_none_or(|model| !own.contains(model)));
            }
            if original != root {
                Some(to_bytes(&root)?)
            } else {
                None
            }
        }
        None => None,
    };

    let prefs_bytes = match read_optional(&paths.prefs)? {
        Some(raw) => {
            let mut root = parse_object(&paths.prefs, &raw)?;
            let original = root.clone();
            if let Some(Value::Object(toggles)) = root.get_mut("modelToggles") {
                for (model, original_value) in &state.toggles_before {
                    match original_value {
                        Some(value) => {
                            toggles.insert(model.clone(), json!(value));
                        }
                        None => {
                            toggles.remove(model);
                        }
                    }
                }
            }
            if original != root {
                Some(to_bytes(&root)?)
            } else {
                None
            }
        }
        None => None,
    };

    changed = changed || byok_bytes.is_some() || run_modes_bytes.is_some() || prefs_bytes.is_some();
    if let Some(bytes) = &sealed_backup {
        if let Some(parent) = paths.backup.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        crate::config::atomic_write_private(&paths.backup, bytes)?;
    }
    if let Some(bytes) = &byok_bytes {
        crate::config::atomic_write_private(&paths.byok, bytes)?;
        changed = true;
    }
    if let Some(bytes) = &run_modes_bytes {
        crate::config::atomic_write_private(&paths.run_modes, bytes)?;
        changed = true;
    }
    if let Some(bytes) = &prefs_bytes {
        crate::config::atomic_write_private(&paths.prefs, bytes)?;
        changed = true;
    }
    if let Err(error) = std::fs::remove_file(&paths.state) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(AppError::io(&paths.state, error));
        }
    }
    if changed {
        if let Err(error) = std::fs::remove_file(&paths.model_catalog) {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!("清理 {} 失败: {error}", paths.model_catalog.display());
            }
        }
    }
    // 收回后即便没有文件需要改动，也把状态删掉。
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Provider;

    const EMPTY_BYOK: &str = r#"{"openAIKey":"","claudeKey":"","googleKey":"","useOpenAIKey":false,"openAIBaseUrl":null,"useAzure":false,"useBedrock":false,"secretsImported":true,"futureField":7}"#;

    fn setup(byok: Option<&str>) -> (tempfile::TempDir, NativeByokPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = NativeByokPaths::in_temp(dir.path());
        if let Some(byok) = byok {
            std::fs::write(&paths.byok, byok).unwrap();
        }
        std::fs::write(
            &paths.run_modes,
            r#"{"userAddedModels":["mine"],"glassSeen":{"userAddedModels":["mine"]},"importPending":["userAddedModels","other"],"mode":"agent"}"#,
        )
        .unwrap();
        std::fs::write(
            &paths.prefs,
            r#"{"modelToggles":{"mine":false,"existing":true},"theme":"dark"}"#,
        )
        .unwrap();
        std::fs::write(&paths.model_catalog, "{}").unwrap();
        (dir, paths)
    }

    fn target() -> NativeByokTarget {
        NativeByokTarget {
            provider_id: "provider-1".into(),
            provider_name: "Relay".into(),
            api_key: "sk-relay".into(),
            base_url: "https://relay.test/v1".into(),
            models: vec!["deepseek-v4.1-flash".into(), "existing".into()],
        }
    }

    fn provider(protocol: Protocol, base_url: &str, api_key: &str, models: &[&str]) -> Provider {
        let models = models
            .iter()
            .map(|model| {
                json!({
                    "entryId": format!("entry-{model}"),
                    "id": model,
                    "displayName": model,
                    "upstreamModel": model,
                    "enabled": true
                })
            })
            .collect::<Vec<_>>();
        Provider::with_id(
            "p1".into(),
            "Relay".into(),
            json!({
                "schemaVersion": 2,
                "baseUrl": base_url,
                "apiKey": api_key,
                "fullUrl": false,
                "protocol": protocol,
                "enabled": true,
                "models": models
            }),
            None,
        )
    }

    #[test]
    fn writes_key_models_and_keeps_other_fields() {
        let (_dir, paths) = setup(Some(EMPTY_BYOK));
        assert!(apply(&target(), &paths).unwrap());

        let byok = parse_object(&paths.byok, &std::fs::read(&paths.byok).unwrap()).unwrap();
        assert_eq!(byok["openAIKey"], "sk-relay");
        assert_eq!(byok["openAIBaseUrl"], "https://relay.test/v1");
        assert_eq!(byok["useOpenAIKey"], true);
        assert_eq!(byok["futureField"], 7);
        let run_modes = parse_object(&paths.run_modes, &std::fs::read(&paths.run_modes).unwrap()).unwrap();
        assert_eq!(
            run_modes["userAddedModels"],
            json!(["mine", "deepseek-v4.1-flash", "existing"])
        );
        assert_eq!(run_modes["glassSeen"]["userAddedModels"], json!(["mine"]));
        assert_eq!(run_modes["importPending"], json!(["other"]));
        let prefs = parse_object(&paths.prefs, &std::fs::read(&paths.prefs).unwrap()).unwrap();
        assert_eq!(prefs["modelToggles"]["deepseek-v4.1-flash"], true);
        assert_eq!(prefs["modelToggles"]["mine"], false);
        assert!(!paths.model_catalog.exists());
        let state_raw = std::fs::read_to_string(&paths.state).unwrap();
        assert!(!state_raw.contains("sk-relay"));
        assert!(state_raw.contains(&sha256_hex("sk-relay")));

        let status = status_for_paths(&paths);
        assert!(status.initialized);
        assert!(status.has_state);
        assert!(status.applied);
        assert_eq!(status.target_provider_id.as_deref(), Some("provider-1"));

        // 再写一次同一目标：不应产生改动。
        assert!(!apply(&target(), &paths).unwrap());
    }

    fn status_for_paths(paths: &NativeByokPaths) -> NativeByokStatus {
        let state = read_state(paths).ok().flatten();
        let byok = read_byok(paths).ok().flatten();
        let applied = match byok {
            Some(ByokFile::Sealed(_)) => state.is_some(),
            Some(ByokFile::Plain(map)) => {
                holds_our_key(&map, state.as_ref())
                    && state.as_ref().is_some_and(|state| {
                        text(&map, "openAIBaseUrl") == state.base_url && flag(&map, "useOpenAIKey")
                    })
            }
            None => false,
        };
        NativeByokStatus {
            initialized: true,
            sealed: false,
            own_keys: false,
            has_state: state.is_some(),
            applied,
            target_provider_id: state.as_ref().map(|state| state.provider_id.clone()),
            target_provider_name: state.as_ref().map(|state| state.provider_name.clone()),
            target_models: state.as_ref().map(|state| state.models.clone()).unwrap_or_default(),
            current_provider_id: None,
            byok_exists: paths.byok.exists(),
            molten_exists: paths.run_modes.exists(),
            providers: Vec::new(),
        }
    }

    #[test]
    fn leaves_user_keys_and_flags_untouched() {
        let own = [
            r#"{"sealed":"b64"}"#,
            r#"{"openAIKey":"sk-mine","useOpenAIKey":false,"secretsImported":true}"#,
            r#"{"openAIKey":"","claudeKey":"sk-ant-mine","secretsImported":true}"#,
            r#"{"openAIKey":"","googleKey":"g-mine","secretsImported":true}"#,
            r#"{"openAIKey":"","azureApiKey":"az","useAzure":true,"secretsImported":true}"#,
            r#"{"openAIKey":"","useBedrock":true,"secretsImported":true}"#,
            r#"{"openAIKey":"","openAIBaseUrl":"https://mine.test","secretsImported":true}"#,
        ];
        for byok in own {
            let (_dir, paths) = setup(Some(byok));
            let run_modes = std::fs::read(&paths.run_modes).unwrap();
            let error = apply(&target(), &paths).unwrap_err();
            assert!(error.to_string().contains("cursor.native_byok.own_keys") || error.to_string().contains("API Key"), "{error}");
            assert_eq!(std::fs::read_to_string(&paths.byok).unwrap(), byok);
            assert_eq!(std::fs::read(&paths.run_modes).unwrap(), run_modes);
            assert!(!paths.state.exists());
        }
    }

    #[test]
    fn refuses_before_first_launch() {
        for byok in [
            None,
            Some(r#"{"openAIKey":"","secretsImported":false}"#),
            Some(r#"{"openAIKey":"","secretsImported":true,"seedPending":true}"#),
        ] {
            let (_dir, paths) = setup(byok);
            assert!(apply(&target(), &paths).is_err());
            if let Some(byok) = byok {
                assert_eq!(std::fs::read_to_string(&paths.byok).unwrap(), byok);
            }
        }
    }

    #[test]
    fn release_clears_only_what_we_wrote_and_restores_models() {
        let (_dir, paths) = setup(Some(EMPTY_BYOK));
        apply(&target(), &paths).unwrap();
        let state = read_state(&paths).unwrap().unwrap();
        // existing 原本就在 userAddedModels 里，不是我们加的，收回时应该保留。
        assert_eq!(state.models, vec!["deepseek-v4.1-flash"]);

        assert!(release(&paths).unwrap());
        let byok = parse_object(&paths.byok, &std::fs::read(&paths.byok).unwrap()).unwrap();
        assert_eq!(byok["openAIKey"], "");
        assert_eq!(byok["openAIBaseUrl"], Value::Null);
        assert_eq!(byok["useOpenAIKey"], false);
        let run_modes = parse_object(&paths.run_modes, &std::fs::read(&paths.run_modes).unwrap()).unwrap();
        assert_eq!(run_modes["userAddedModels"], json!(["mine", "existing"]));
        let prefs = parse_object(&paths.prefs, &std::fs::read(&paths.prefs).unwrap()).unwrap();
        assert!(prefs["modelToggles"].get("deepseek-v4.1-flash").is_none());
        assert_eq!(prefs["modelToggles"]["existing"], true);
        assert_eq!(prefs["modelToggles"]["mine"], false);
        assert!(!paths.state.exists());
    }

    #[test]
    fn release_keeps_a_key_the_user_replaced() {
        let (_dir, paths) = setup(Some(EMPTY_BYOK));
        apply(&target(), &paths).unwrap();
        let mut byok = parse_object(&paths.byok, &std::fs::read(&paths.byok).unwrap()).unwrap();
        byok.insert("openAIKey".into(), json!("sk-mine"));
        std::fs::write(&paths.byok, to_bytes(&byok).unwrap()).unwrap();
        assert!(release(&paths).unwrap());
        let after = parse_object(&paths.byok, &std::fs::read(&paths.byok).unwrap()).unwrap();
        assert_eq!(after["openAIKey"], "sk-mine");
        assert!(!paths.state.exists());
    }

    #[test]
    fn sealed_file_is_backed_up_before_rewrite_and_idempotent_for_same_target() {
        let (_dir, paths) = setup(Some(EMPTY_BYOK));
        apply(&target(), &paths).unwrap();
        std::fs::write(&paths.byok, r#"{"sealed":"first"}"#).unwrap();
        assert!(!apply(&target(), &paths).unwrap());
        assert_eq!(
            parse_object(&paths.byok, &std::fs::read(&paths.byok).unwrap()).unwrap()["sealed"],
            "first"
        );

        let mut other = target();
        other.api_key = "sk-other".into();
        other.models = vec!["model-b".into()];
        assert!(apply(&other, &paths).unwrap());
        assert_eq!(
            parse_object(&paths.backup, &std::fs::read(&paths.backup).unwrap()).unwrap()["sealed"],
            "first"
        );
        let byok = parse_object(&paths.byok, &std::fs::read(&paths.byok).unwrap()).unwrap();
        assert_eq!(byok["openAIKey"], "sk-other");
        assert_eq!(
            parse_object(&paths.run_modes, &std::fs::read(&paths.run_modes).unwrap()).unwrap()["userAddedModels"],
            json!(["mine", "existing", "model-b"])
        );
        let prefs = parse_object(&paths.prefs, &std::fs::read(&paths.prefs).unwrap()).unwrap();
        assert!(prefs["modelToggles"].get("deepseek-v4.1-flash").is_none());
        assert_eq!(prefs["modelToggles"]["model-b"], true);
    }

    #[test]
    fn switching_target_replaces_our_models_and_keeps_user_models() {
        let (_dir, paths) = setup(Some(EMPTY_BYOK));
        apply(&target(), &paths).unwrap();
        let mut other = target();
        other.provider_id = "provider-2".into();
        other.provider_name = "Other".into();
        other.models = vec!["model-b".into()];
        assert!(apply(&other, &paths).unwrap());
        let run_modes = parse_object(&paths.run_modes, &std::fs::read(&paths.run_modes).unwrap()).unwrap();
        assert_eq!(run_modes["userAddedModels"], json!(["mine", "existing", "model-b"]));
        let state = read_state(&paths).unwrap().unwrap();
        assert_eq!(state.models, vec!["model-b"]);
        assert_eq!(state.provider_id, "provider-2");
        assert!(release(&paths).unwrap());
        let run_modes = parse_object(&paths.run_modes, &std::fs::read(&paths.run_modes).unwrap()).unwrap();
        assert_eq!(run_modes["userAddedModels"], json!(["mine", "existing"]));
    }

    #[test]
    fn provider_evaluation_filters_unsupported_providers_and_models() {
        let ok = provider(
            Protocol::OpenAiResponses,
            "https://relay.test",
            "sk-x",
            &["deepseek-v4.1-flash", "claude-sonnet-5", "gemini-3.5-pro"],
        );
        let (candidate, target) = evaluate_provider(&ok);
        assert!(candidate.eligible);
        assert_eq!(candidate.models, vec!["deepseek-v4.1-flash"]);
        assert_eq!(target.unwrap().models, vec!["deepseek-v4.1-flash"]);

        for (protocol, base, key, models, reason) in [
            (Protocol::AnthropicMessages, "https://relay.test", "sk-x", vec!["deepseek"], "protocol_unsupported"),
            (Protocol::OpenAiChat, "http://127.0.0.1:8080", "sk-x", vec!["deepseek"], "loopback_url"),
            (Protocol::OpenAiChat, "https://relay.test", "", vec!["deepseek"], "missing_api_key"),
            (Protocol::OpenAiChat, "https://relay.test", "sk-x", vec!["claude-sonnet-5", "gemini-3.5-pro"], "no_compatible_models"),
            (Protocol::OpenAiChat, "https://relay.test", "sk-x", vec![], "no_models"),
        ] {
            let (candidate, target) = evaluate_provider(&provider(protocol, base, key, &models));
            assert!(!candidate.eligible);
            assert_eq!(candidate.reason.as_deref(), Some(reason));
            assert!(target.is_none());
        }
    }
}