//! Cursor 目录快照（`cursor-gateway/catalog.json`）：**不含 API Key**。
//!
//! 供应商的唯一真源仍是 CC Switch `providers` 表里的 Cursor 行（`settingsConfig`，
//! 版本化结构见 `catalog.rs`）。本文件只是从数据库行计算出的**有效目录快照**：
//! 供应商已启用 ∩ 模型已启用 ∩ 配置完整 ∩ 协议受支持 的模型，连同被排除项与原因。
//! 网关每个请求都重新读它；凭据按 `providerId` 从内存凭据表（`catalog::credential_for`）
//! 现取，不落进快照。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::AppError;

pub const SNAPSHOT_SCHEMA_VERSION: u32 = 2;
pub const CATALOG_RELATIVE_PATH: &str = "cursor-gateway/catalog.json";

fn default_true() -> bool {
    true
}

fn default_schema() -> u32 {
    SNAPSHOT_SCHEMA_VERSION
}

/// 四类上游协议。连接层显式选择，不根据模型名猜。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Protocol {
    #[default]
    #[serde(rename = "openai_chat")]
    OpenAiChat,
    #[serde(rename = "openai_responses")]
    OpenAiResponses,
    #[serde(rename = "anthropic_messages")]
    AnthropicMessages,
    #[serde(rename = "gemini_native")]
    GeminiNative,
}

impl Protocol {
    pub const ALL: [Protocol; 4] = [
        Protocol::OpenAiChat,
        Protocol::OpenAiResponses,
        Protocol::AnthropicMessages,
        Protocol::GeminiNative,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::OpenAiChat => "openai_chat",
            Protocol::OpenAiResponses => "openai_responses",
            Protocol::AnthropicMessages => "anthropic_messages",
            Protocol::GeminiNative => "gemini_native",
        }
    }

    pub fn parse(value: &str) -> Option<Protocol> {
        match value.trim().to_ascii_lowercase().as_str() {
            "openai_chat" | "openai-chat" | "openai_chat_completions" | "chat_completions" => {
                Some(Protocol::OpenAiChat)
            }
            "openai_responses" | "openai-responses" | "responses" => {
                Some(Protocol::OpenAiResponses)
            }
            "anthropic_messages" | "anthropic-messages" | "anthropic" | "messages" => {
                Some(Protocol::AnthropicMessages)
            }
            "gemini_native" | "gemini-native" | "gemini" => Some(Protocol::GeminiNative),
            _ => None,
        }
    }
}

/// 模型能力声明：未解析的能力保持 `None`（未知），不用默认值伪装成支持。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    #[serde(default)]
    pub images: Option<bool>,
    #[serde(default)]
    pub thinking: Option<bool>,
    #[serde(default)]
    pub tools: Option<bool>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

/// 模型条目（配置层与快照层共用；`id` 在快照里是消歧后的客户端可见别名）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelConfig {
    /// 稳定记录 ID；不随显示名/别名变化，取消勾选、隐藏都不删除。
    #[serde(default)]
    pub entry_id: String,
    /// Cursor 客户端可见的稳定别名（快照里可能因跨供应商同名而追加来源后缀）。
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    /// 发给供应商的真实模型名。
    #[serde(default)]
    pub upstream_model: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub order: i64,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub capabilities: ModelCapabilities,
    /// 来自模型发现（刷新候选）还是手动添加。
    #[serde(default)]
    pub discovered: bool,
    /// `available` | `pending_validation` | `missing`
    #[serde(default = "default_available")]
    pub availability: String,
    /// 未知字段原样保留，读写不丢。
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

fn default_available() -> String {
    "available".to_string()
}

impl ModelConfig {
    pub fn display(&self) -> &str {
        let display = self.display_name.trim();
        if display.is_empty() {
            &self.id
        } else {
            display
        }
    }
}

/// 有效目录里的一个供应商连接（不含凭据）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub protocol: Protocol,
    pub base_url: String,
    /// `true` 时 baseUrl 就是完整接口地址（不再拼接路径）。
    #[serde(default)]
    pub full_url: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub preset: String,
    #[serde(default)]
    pub models: Vec<ModelConfig>,
}

/// 被排除的供应商/模型与原因（预览与诊断共用）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcludedEntry {
    pub provider_id: String,
    pub provider_name: String,
    #[serde(default)]
    pub model_id: Option<String>,
    /// `provider_disabled` | `model_disabled` | `missing_base_url` | `invalid_base_url`
    /// | `missing_credentials` | `no_models` | `missing_upstream_model` | `missing_alias`
    /// | `invalid_settings` | `provider_missing`
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayConfig {
    #[serde(default = "default_schema")]
    pub schema_version: u32,
    /// 快照内容摘要（sha256 前 16 位）；同一份配置重复计算得到同一修订号。
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub generated_at: String,
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub excluded: Vec<ExcludedEntry>,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            revision: String::new(),
            generated_at: String::new(),
            providers: Vec::new(),
            excluded: Vec::new(),
        }
    }
}

impl GatewayConfig {
    /// 有效目录里的模型（目录快照里只放已启用且已选的；这里再过滤一遍防御旧文件）。
    pub fn models(&self) -> Vec<(&ProviderConfig, &ModelConfig)> {
        self.providers
            .iter()
            .filter(|provider| provider.enabled)
            .flat_map(|provider| {
                provider
                    .models
                    .iter()
                    .filter(|model| model.enabled)
                    .map(move |model| (provider, model))
            })
            .collect()
    }

    pub fn find_model(&self, model_id: &str) -> Option<(&ProviderConfig, &ModelConfig)> {
        self.models()
            .into_iter()
            .find(|(_, model)| model.id == model_id)
    }
}

/// 无密钥目录快照的存储。旧原型的 `config.json` 不再写入，也不再作为权威来源。
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn from_data_dir(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(CATALOG_RELATIVE_PATH),
        }
    }

    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<GatewayConfig, AppError> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(GatewayConfig::default())
            }
            Err(error) => return Err(AppError::io(&self.path, error)),
        };
        serde_json::from_str(&text)
            .map_err(|error| AppError::Config(format!("parse cursor gateway catalog: {error}")))
    }

    /// 整份替换目录快照（由 `cursor_direct::rebuild_catalog` 在事务外原子写入）。
    pub fn save(&self, config: &GatewayConfig) -> Result<(), AppError> {
        let bytes = serde_json::to_vec_pretty(config).map_err(|error| {
            AppError::Config(format!("serialize cursor gateway catalog: {error}"))
        })?;
        atomic_write(&self.path, &bytes)
    }
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<(), AppError> {
    let parent = path
        .parent()
        .ok_or_else(|| AppError::Config("cursor gateway catalog has no parent".into()))?;
    fs::create_dir_all(parent).map_err(|error| AppError::io(parent, error))?;
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| AppError::io(parent, error))?;
    temp.write_all(data)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|error| AppError::io(path, error))?;
    temp.persist(path)
        .map_err(|error| AppError::io(path, error.error))?;
    Ok(())
}

/// 旧原型注册表 `cursor-gateway/config.json`（只读；迁移扫描时读取，不再写入）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyRegistry {
    #[serde(default)]
    pub providers: Vec<LegacyProvider>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyProvider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub models: Vec<LegacyModel>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyModel {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub upstream_model: String,
}

pub const LEGACY_REGISTRY_RELATIVE_PATH: &str = "cursor-gateway/config.json";

/// 只读加载旧原型注册表；不存在或损坏时返回 `None`。
pub fn load_legacy_registry(data_dir: &Path) -> Option<LegacyRegistry> {
    let path = data_dir.join(LEGACY_REGISTRY_RELATIVE_PATH);
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_round_trips_wire_names() {
        for protocol in Protocol::ALL {
            let json = serde_json::to_string(&protocol).unwrap();
            assert_eq!(json, format!("\"{}\"", protocol.as_str()));
            assert_eq!(Protocol::parse(protocol.as_str()), Some(protocol));
        }
        assert_eq!(Protocol::parse("unknown"), None);
    }

    #[test]
    fn catalog_store_round_trips_without_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path().join("catalog.json"));
        assert!(store.load().unwrap().providers.is_empty());

        let config = GatewayConfig {
            revision: "rev-1".into(),
            providers: vec![ProviderConfig {
                id: "p1".into(),
                name: "A".into(),
                protocol: Protocol::AnthropicMessages,
                base_url: "https://api.example.com".into(),
                full_url: false,
                enabled: true,
                preset: "custom".into(),
                models: vec![ModelConfig {
                    entry_id: "e1".into(),
                    id: "ccswitch-a".into(),
                    display_name: "Model A".into(),
                    upstream_model: "real-a".into(),
                    enabled: true,
                    order: 0,
                    notes: String::new(),
                    context_window: Some(128_000),
                    max_output_tokens: None,
                    reasoning_effort: Some("medium".into()),
                    capabilities: ModelCapabilities::default(),
                    discovered: false,
                    availability: "available".into(),
                    extra: Map::new(),
                }],
            }],
            excluded: vec![ExcludedEntry {
                provider_id: "p2".into(),
                provider_name: "B".into(),
                model_id: None,
                reason: "provider_disabled".into(),
            }],
            ..GatewayConfig::default()
        };
        store.save(&config).unwrap();
        let text = fs::read_to_string(store.path()).unwrap();
        assert!(!text.contains("apiKey"));
        let loaded = ConfigStore::new(store.path().to_path_buf()).load().unwrap();
        assert_eq!(loaded, config);
        assert_eq!(loaded.find_model("ccswitch-a").unwrap().0.id, "p1");
        assert!(loaded.find_model("missing").is_none());
    }
}