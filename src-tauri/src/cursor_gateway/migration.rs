//! 旧 Cursor 原型数据迁移：只读扫描 → 差异预览 → 用户确认 → 写入 → 校验。
//!
//! 规则（来自开工方案）：
//! - 旧当前供应商的原有模型是**唯一默认勾选集合**；其他家只保留配置，不参与有效目录。
//! - 指针缺失/失效时不猜第一家，全部模型先不勾选，等用户确认。
//! - 迁移前写回滚点（保存在应用托管数据目录，权限收紧，不进日志/诊断/普通备份）。
//! - 绝不因为迁移自动启用接管；多次迁移结果一致（已迁移的行不再动）。
//! - 原型独立配置 `cursor-gateway/config.json` 有而数据库没有的供应商只报告，不静默导入。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::catalog::{
    self, AliasConflict, CatalogRow, SETTINGS_SCHEMA_VERSION, StoredProviderSettings,
};
use super::config::load_legacy_registry;
use super::settings::{self, SettingsFiles, TakeoverStatus};
use crate::app_config::AppType;
use crate::database::Database;
use crate::error::AppError;
use crate::provider::Provider;

const ROLLBACK_RELATIVE_PATH: &str = "cursor-gateway/migration-rollback.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MigrationChange {
    pub provider_id: String,
    pub provider_name: String,
    pub model_count: usize,
    /// 迁移后默认勾选的模型别名。
    pub selected_models: Vec<String>,
    /// 保留但不勾选的模型别名。
    pub unselected_models: Vec<String>,
    pub protocol: String,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationPreview {
    pub needed: bool,
    pub legacy_providers: Vec<MigrationChange>,
    pub current_provider_id: Option<String>,
    pub current_provider_valid: bool,
    pub alias_conflicts: Vec<AliasConflict>,
    /// 只存在于旧原型独立注册表、数据库里没有的供应商（只报告，不导入）。
    pub legacy_projection_orphans: Vec<String>,
    /// 迁移绝不自动启用接管；这里只读报告当前状态。
    pub takeover_enabled: bool,
    pub rollback_point_exists: bool,
    pub can_apply: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationResult {
    pub migrated_providers: usize,
    pub revision: String,
    pub rollback_point_created: bool,
    pub selected_models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RollbackRow {
    id: String,
    provider_name: String,
    settings_config: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RollbackPoint {
    created_at: String,
    rows: Vec<RollbackRow>,
}

fn rollback_path(data_dir: &Path) -> PathBuf {
    data_dir.join(ROLLBACK_RELATIVE_PATH)
}

/// 读出当前所有 Cursor 供应商行（结构可解析的）。
fn cursor_rows(db: &Database) -> Result<Vec<Provider>, AppError> {
    let providers = db.get_all_providers(&AppType::Cursor)?;
    Ok(providers.into_values().collect())
}

fn parse_row(row: &Provider) -> Result<StoredProviderSettings, AppError> {
    catalog::parse_settings(&row.settings_config)
}

/// 旧当前指针：本地设置优先，其次数据库 is_current。
pub fn current_provider_id(db: &Database, data_dir: &Path) -> Option<String> {
    let local = crate::settings::get_current_provider(&AppType::Cursor);
    if local.is_some() {
        return local;
    }
    let db_current = db.get_current_provider(&AppType::Cursor).ok().flatten();
    if db_current.is_some() {
        return db_current;
    }
    // 再退一步：旧原型独立注册表里记录的那一家（只读推断）。
    load_legacy_registry(data_dir)
        .and_then(|registry| registry.providers.first().map(|provider| provider.id.clone()))
}

/// 构造「迁移完成后」的供应商设置（用于预览与写入，保证二者一致）。
fn migrated_settings(
    source: &StoredProviderSettings,
    provider_id: &str,
    current: Option<&str>,
    entry_ids: Option<&[String]>,
) -> StoredProviderSettings {
    let selected = current == Some(provider_id);
    let mut models = source.models.clone();
    for (index, model) in models.iter_mut().enumerate() {
        model.entry_id = entry_ids
            .and_then(|ids| ids.get(index).cloned())
            .unwrap_or_else(|| {
                if model.entry_id.is_empty() || model.entry_id.starts_with("legacy:") {
                    Uuid::new_v4().to_string()
                } else {
                    model.entry_id.clone()
                }
            });
        model.enabled = selected;
        model.order = index as i64;
        if model.display_name.trim().is_empty() {
            model.display_name = model.id.clone();
        }
        if model.availability.trim().is_empty() {
            model.availability = "available".to_string();
        }
    }
    StoredProviderSettings {
        schema_version: SETTINGS_SCHEMA_VERSION,
        base_url: source.base_url.trim().to_string(),
        api_key: source.api_key.trim().to_string(),
        full_url: source.full_url,
        protocol: source.protocol,
        enabled: true,
        preset: source.preset.clone(),
        discovered_at: source.discovered_at.clone(),
        last_sync_status: source.last_sync_status.clone(),
        last_sync_error: source.last_sync_error.clone(),
        revision: source.revision.saturating_add(1),
        expected_revision: None,
        models,
        extra: source.extra.clone(),
    }
}

/// 只读扫描 + 差异预览（不修改任何文件）。
pub fn preview(db: &Database, data_dir: &Path) -> Result<MigrationPreview, AppError> {
    let rows = cursor_rows(db)?;
    let current = current_provider_id(db, data_dir);
    let current_valid = current
        .as_ref()
        .is_some_and(|id| rows.iter().any(|row| row.id == *id));
    let mut legacy_providers = Vec::new();
    let mut simulated_rows: Vec<CatalogRow> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    for row in &rows {
        let parsed = match parse_row(row) {
            Ok(parsed) => parsed,
            Err(error) => {
                notes.push(format!("{}: 设置无法解析，已跳过（{error}）", row.id));
                continue;
            }
        };
        let legacy = catalog::is_legacy_settings(&row.settings_config);
        if legacy {
            let migrated = migrated_settings(&parsed, &row.id, current.as_deref(), None);
            let selected: Vec<String> = migrated
                .models
                .iter()
                .filter(|m| m.enabled)
                .map(|m| m.id.clone())
                .collect();
            let unselected: Vec<String> = migrated
                .models
                .iter()
                .filter(|m| !m.enabled)
                .map(|m| m.id.clone())
                .collect();
            let note = if current.as_deref() == Some(row.id.as_str()) {
                format!(
                    "旧当前供应商：{} 个模型作为唯一默认勾选集合",
                    selected.len()
                )
            } else if current_valid {
                "非当前供应商：保留配置，模型默认不勾选，用户明确选入后才参与".to_string()
            } else {
                "旧当前指针缺失或失效：不猜第一家，全部模型默认不勾选，请确认后再选".to_string()
            };
            legacy_providers.push(MigrationChange {
                provider_id: row.id.clone(),
                provider_name: row.name.clone(),
                model_count: parsed.models.len(),
                selected_models: selected,
                unselected_models: unselected,
                protocol: parsed.protocol.as_str().to_string(),
                note,
            });
            simulated_rows.push(CatalogRow {
                id: row.id.clone(),
                name: row.name.clone(),
                settings: migrated,
            });
        } else {
            simulated_rows.push(CatalogRow {
                id: row.id.clone(),
                name: row.name.clone(),
                settings: parsed,
            });
        }
    }

    if !current.is_some() && !rows.is_empty() {
        notes.push("旧当前指针缺失：不根据排序选第一家，迁移后所有模型先不勾选。".into());
    }

    // 跨供应商别名冲突按「全部已配置模型」计算（不只看已勾选），提前告诉用户
    // 哪些同名别名会被消歧；真正生效目录仍只由已勾选模型组成。
    let conflict_rows: Vec<CatalogRow> = simulated_rows
        .iter()
        .map(|row| {
            let mut settings = row.settings.clone();
            settings.enabled = true;
            for model in &mut settings.models {
                model.enabled = true;
            }
            CatalogRow {
                id: row.id.clone(),
                name: row.name.clone(),
                settings,
            }
        })
        .collect();
    let alias_conflicts = catalog::build_catalog(&conflict_rows).alias_conflicts;

    let known_ids: BTreeSet<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    let legacy_projection_orphans: Vec<String> = load_legacy_registry(data_dir)
        .map(|registry| {
            registry
                .providers
                .into_iter()
                .filter(|provider| !known_ids.contains(provider.id.as_str()))
                .map(|provider| format!("{} ({})", provider.name, provider.id))
                .collect()
        })
        .unwrap_or_default();

    let takeover_enabled = SettingsFiles::from_data_dir(data_dir)
        .ok()
        .and_then(|files| settings::inspect(&files).ok())
        .is_some_and(|state| state.status == TakeoverStatus::Applied);

    if !legacy_projection_orphans.is_empty() {
        notes.push(format!(
            "旧原型独立注册表里有 {} 家数据库中没有的供应商，只报告不导入；需要用 Cursor 入口重新添加。",
            legacy_projection_orphans.len()
        ));
    }

    let needed = !legacy_providers.is_empty();
    Ok(MigrationPreview {
        needed,
        legacy_providers,
        current_provider_id: current,
        current_provider_valid: current_valid,
        alias_conflicts,
        legacy_projection_orphans,
        takeover_enabled,
        rollback_point_exists: rollback_path(data_dir).exists(),
        can_apply: needed,
        notes,
    })
}

fn write_private(path: &Path, data: &[u8]) -> Result<(), AppError> {
    let parent = path
        .parent()
        .ok_or_else(|| AppError::Config("rollback path has no parent".into()))?;
    fs::create_dir_all(parent).map_err(|error| AppError::io(parent, error))?;
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| AppError::io(parent, error))?;
    temp.write_all(data)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|error| AppError::io(path, error))?;
    temp.persist(path)
        .map_err(|error| AppError::io(path, error.error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// 应用迁移：需要用户明确确认；先写回滚点，再写版本化结构，最后重建目录并校验。
pub fn apply(db: &Database, data_dir: &Path, confirm: bool) -> Result<MigrationResult, AppError> {
    if !confirm {
        return Err(AppError::Config(
            "迁移需要用户确认：请先查看预览差异，再确认写入".into(),
        ));
    }
    let preview = preview(db, data_dir)?;
    if !preview.needed {
        // 幂等：重复调用不改变任何数据。
        crate::services::provider::cursor_direct::rebuild_catalog_to(db, data_dir)?;
        let catalog = super::config::ConfigStore::from_data_dir(data_dir).load()?;
        return Ok(MigrationResult {
            migrated_providers: 0,
            revision: catalog.revision,
            rollback_point_created: false,
            selected_models: Vec::new(),
        });
    }

    let rows = cursor_rows(db)?;
    let legacy: Vec<&Provider> = rows
        .iter()
        .filter(|row| catalog::is_legacy_settings(&row.settings_config))
        .collect();

    // 回滚点：保存迁移前的原始 settingsConfig（含密钥，收紧权限，不进日志）。
    if !rollback_path(data_dir).exists() {
        let point = RollbackPoint {
            created_at: Utc::now().to_rfc3339(),
            rows: legacy
                .iter()
                .map(|row| RollbackRow {
                    id: row.id.clone(),
                    provider_name: row.name.clone(),
                    settings_config: row.settings_config.clone(),
                })
                .collect(),
        };
        let bytes = serde_json::to_vec_pretty(&point)
            .map_err(|error| AppError::Config(format!("serialize rollback point: {error}")))?;
        write_private(&rollback_path(data_dir), &bytes)?;
    }

    let mut migrated_count = 0;
    let mut selected_models = Vec::new();
    let mut written: BTreeMap<String, Provider> = BTreeMap::new();
    for row in legacy {
        let parsed = match parse_row(row) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };
        let migrated = migrated_settings(&parsed, &row.id, preview.current_provider_id.as_deref(), None);
        catalog::validate_settings(&migrated)?;
        for model in &migrated.models {
            if model.enabled {
                selected_models.push(model.id.clone());
            }
        }
        let mut updated = row.clone();
        updated.settings_config = catalog::settings_value(&migrated);
        db.save_provider(&AppType::Cursor, &updated)?;
        written.insert(updated.id.clone(), updated);
        migrated_count += 1;
    }

    // 读取并校验：版本化结构必须能完整读回，失败则自动回滚。
    for (id, expected) in &written {
        let read_back = db.get_provider_by_id(id, &AppType::Cursor)?;
        let ok = read_back.is_some_and(|row| {
            !catalog::is_legacy_settings(&row.settings_config)
                && row.settings_config == expected.settings_config
        });
        if !ok {
            let restored = rollback(db, data_dir);
            return Err(AppError::Config(format!(
                "迁移校验失败（{id}），已尝试回滚（{}）",
                if restored.is_ok() { "成功" } else { "失败，请使用回滚点手动恢复" }
            )));
        }
    }

    crate::services::provider::cursor_direct::rebuild_catalog_to(db, data_dir)?;
    let catalog = super::config::ConfigStore::from_data_dir(data_dir).load()?;
    Ok(MigrationResult {
        migrated_providers: migrated_count,
        revision: catalog.revision,
        rollback_point_created: true,
        selected_models,
    })
}

/// 回滚到迁移前结构：恢复旧 settingsConfig，重建目录，删除回滚点；不自动回到启用状态。
pub fn rollback(db: &Database, data_dir: &Path) -> Result<usize, AppError> {
    let path = rollback_path(data_dir);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(AppError::Config("没有可用的迁移回滚点".into()))
        }
        Err(error) => return Err(AppError::io(&path, error)),
    };
    let point: RollbackPoint = serde_json::from_str(&text)
        .map_err(|error| AppError::Config(format!("parse rollback point: {error}")))?;
    let mut restored = 0;
    for saved in point.rows {
        let Some(mut row) = db.get_provider_by_id(&saved.id, &AppType::Cursor)? else {
            continue;
        };
        row.settings_config = saved.settings_config;
        db.save_provider(&AppType::Cursor, &row)?;
        restored += 1;
    }
    let _ = fs::remove_file(&path);
    crate::services::provider::cursor_direct::rebuild_catalog_to(db, data_dir)?;
    Ok(restored)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor_gateway::config::{ConfigStore, LegacyModel, LegacyProvider, LegacyRegistry, LEGACY_REGISTRY_RELATIVE_PATH};
    use serde_json::json;

    fn legacy_provider(id: &str, name: &str, models: &[(&str, &str)]) -> Provider {
        Provider {
            id: id.into(),
            name: name.into(),
            settings_config: json!({
                "baseUrl": "https://api.example.com/v1",
                "apiKey": format!("sk-{id}"),
                "models": models
                    .iter()
                    .map(|(alias, upstream)| json!({ "id": alias, "displayName": alias, "upstreamModel": upstream }))
                    .collect::<Vec<_>>(),
            }),
            website_url: None,
            category: None,
            created_at: None,
            sort_index: None,
            notes: None,
            meta: None,
            icon: None,
            icon_color: None,
            in_failover_queue: false,
        }
    }

    fn seed(dir: &std::path::Path) -> Database {
        let db = Database::memory().unwrap();
        db.save_provider(&AppType::Cursor, &legacy_provider("a", "Alpha", &[("shared", "a-shared"), ("only-a", "a-only")]))
            .unwrap();
        db.save_provider(&AppType::Cursor, &legacy_provider("b", "Beta", &[("shared", "b-shared")]))
            .unwrap();
        // 旧原型独立注册表记录当前那家（a）；同时故意多写一家数据库里没有的孤儿供应商。
        let registry = LegacyRegistry {
            providers: vec![
                LegacyProvider {
                    id: "a".into(),
                    name: "Alpha".into(),
                    base_url: "https://api.example.com/v1".into(),
                    api_key: String::new(),
                    models: vec![LegacyModel { id: "shared".into(), display_name: "shared".into(), upstream_model: String::new() }],
                },
                LegacyProvider {
                    id: "ghost".into(),
                    name: "Ghost".into(),
                    base_url: "https://ghost.example.com/v1".into(),
                    api_key: String::new(),
                    models: vec![],
                },
            ],
        };
        let legacy_path = dir.join(LEGACY_REGISTRY_RELATIVE_PATH);
        std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
        std::fs::write(&legacy_path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
        db
    }

    #[test]
    fn preview_reports_legacy_rows_conflicts_and_orphans_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let db = seed(dir.path());
        let preview = preview(&db, dir.path()).unwrap();
        assert!(preview.needed && preview.can_apply);
        assert_eq!(preview.current_provider_id.as_deref(), Some("a"));
        assert!(preview.current_provider_valid);
        assert!(!preview.takeover_enabled);
        let a = preview
            .legacy_providers
            .iter()
            .find(|change| change.provider_id == "a")
            .unwrap();
        assert_eq!(a.selected_models, vec!["shared".to_string(), "only-a".to_string()]);
        assert!(a.unselected_models.is_empty());
        assert_eq!(a.protocol, "openai_chat");
        let b = preview
            .legacy_providers
            .iter()
            .find(|change| change.provider_id == "b")
            .unwrap();
        assert!(b.selected_models.is_empty());
        assert_eq!(b.unselected_models, vec!["shared".to_string()]);
        assert_eq!(preview.alias_conflicts.len(), 1);
        assert_eq!(preview.alias_conflicts[0].resolved[0].client_model_id, "shared (Alpha)");
        assert_eq!(preview.legacy_projection_orphans, vec!["Ghost (ghost)".to_string()]);
        // 只读：没有生成回滚点，也没有改数据库行。
        assert!(!preview.rollback_point_exists);
        let rows = db.get_all_providers(&AppType::Cursor).unwrap();
        assert!(catalog::is_legacy_settings(&rows["a"].settings_config));
    }

    #[test]
    fn apply_requires_confirmation_and_is_idempotent_with_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let db = seed(dir.path());
        assert!(apply(&db, dir.path(), false).is_err());

        let result = apply(&db, dir.path(), true).unwrap();
        assert_eq!(result.migrated_providers, 2);
        assert!(result.rollback_point_created);
        assert_eq!(result.selected_models, vec!["shared".to_string(), "only-a".to_string()]);
        assert!(!result.revision.is_empty());

        let rows = db.get_all_providers(&AppType::Cursor).unwrap();
        let a = catalog::parse_settings(&rows["a"].settings_config).unwrap();
        assert_eq!(a.schema_version, 2);
        assert!(a.models.iter().all(|model| model.enabled));
        assert!(a.models.iter().all(|model| !model.entry_id.is_empty() && !model.entry_id.starts_with("legacy:")));
        let b = catalog::parse_settings(&rows["b"].settings_config).unwrap();
        assert!(b.models.iter().all(|model| !model.enabled));
        assert_eq!(b.revision, 1);

        // 目录快照不含 API Key；同名模型得到带来源的别名。
        let catalog_text = std::fs::read_to_string(ConfigStore::from_data_dir(dir.path()).path()).unwrap();
        assert!(!catalog_text.contains("sk-a"));
        assert!(!catalog_text.contains("sk-b"));
        let catalog = ConfigStore::from_data_dir(dir.path()).load().unwrap();
        // 迁移后只有旧当前供应商（Alpha）的模型生效；Beta 的模型保留但未勾选。
        assert!(catalog.find_model("shared").is_some());
        assert_eq!(catalog.find_model("shared").unwrap().0.id, "a");
        assert!(catalog.find_model("only-a").is_some());
        assert!(catalog.find_model("shared (Beta)").is_none());

        // 重复迁移不改变任何东西。
        let again = apply(&db, dir.path(), true).unwrap();
        assert_eq!(again.migrated_providers, 0);
        assert!(!again.rollback_point_created);
        assert_eq!(again.revision, result.revision);

        // 用户明确选入 Beta 的同名模型后，两家同时可见且来源明确（不猜归属、不覆盖）。
        let mut b_row = db.get_provider_by_id("b", &AppType::Cursor).unwrap().unwrap();
        let mut b_settings = catalog::parse_settings(&b_row.settings_config).unwrap();
        b_settings.models[0].enabled = true;
        b_row.settings_config = catalog::settings_value(&b_settings);
        db.save_provider(&AppType::Cursor, &b_row).unwrap();
        crate::services::provider::cursor_direct::rebuild_catalog_to(&db, dir.path()).unwrap();
        let catalog = ConfigStore::from_data_dir(dir.path()).load().unwrap();
        assert_eq!(catalog.find_model("shared (Alpha)").unwrap().0.id, "a");
        assert_eq!(catalog.find_model("shared (Beta)").unwrap().0.id, "b");

        // 回滚回到迁移前结构（v1 行），并重建目录。
        let restored = rollback(&db, dir.path()).unwrap();
        assert_eq!(restored, 2);
        let rows = db.get_all_providers(&AppType::Cursor).unwrap();
        assert!(catalog::is_legacy_settings(&rows["a"].settings_config));
        assert_eq!(rows["a"].settings_config["models"][0]["id"], json!("shared"));
    }

    #[test]
    fn missing_current_pointer_selects_nothing_instead_of_guessing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::memory().unwrap();
        db.save_provider(&AppType::Cursor, &legacy_provider("a", "Alpha", &[("m1", "u1")]))
            .unwrap();
        db.save_provider(&AppType::Cursor, &legacy_provider("b", "Beta", &[("m2", "u2")]))
            .unwrap();
        let preview = preview(&db, dir.path()).unwrap();
        assert!(preview.needed);
        assert!(preview.current_provider_id.is_none());
        assert!(!preview.current_provider_valid);
        assert!(preview
            .legacy_providers
            .iter()
            .all(|change| change.selected_models.is_empty()));
        assert!(!preview.notes.is_empty());
        let result = apply(&db, dir.path(), true).unwrap();
        assert!(result.selected_models.is_empty());
        let catalog = ConfigStore::from_data_dir(dir.path()).load().unwrap();
        assert!(catalog.models().is_empty());
    }
}
