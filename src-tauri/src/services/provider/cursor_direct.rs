//! Cursor 供应商行与网关「无密钥目录快照」之间的桥。
//!
//! 唯一真源是 `providers` 表里的 Cursor 行（`settingsConfig` 为版本化结构，见
//! `cursor_gateway::catalog`）。任何一次新增 / 编辑 / 删除 / 启动同步都会调用
//! [`rebuild_catalog`]，把**所有**已配置的 Cursor 供应商重新计算成有效目录
//! （`cursor-gateway/catalog.json`，不含 API Key）并刷新内存凭据表。
//!
//! 不再存在「当前供应商单家投影」：新增第一家不会自动切换或改变生效状态，
//! 是否生效只由供应商开关 ∩ 模型勾选 ∩ 配置完整决定。

use serde_json::Value;

use crate::app_config::AppType;
use crate::cursor_gateway::catalog::{self, CatalogRow};
use crate::cursor_gateway::config::{ConfigStore, GatewayConfig};
use crate::database::Database;
use crate::error::AppError;
use crate::provider::Provider;

fn app() -> &'static AppType {
    &AppType::Cursor
}

/// 从数据库的所有 Cursor 供应商行重建有效目录快照与内存凭据表（写入应用的配置目录）。
///
/// 测试构建中只刷新内存凭据表、不写真实用户数据目录：否则跑
/// `cargo test --lib services::provider` 会把测试夹具写进 `~/.cc-switch/cursor-gateway/catalog.json`。
pub(crate) fn rebuild_catalog(db: &Database) -> Result<GatewayConfig, AppError> {
    #[cfg(test)]
    {
        resolve_catalog(db).map(|(catalog, credentials)| {
            catalog::replace_credentials(credentials);
            catalog
        })
    }
    #[cfg(not(test))]
    {
        rebuild_catalog_to(db, &crate::config::get_app_config_dir())
    }
}

/// 同 [`rebuild_catalog`]，但目录快照写到指定的数据目录（隔离环境 / 迁移 / 测试）。
pub(crate) fn rebuild_catalog_to(
    db: &Database,
    data_dir: &std::path::Path,
) -> Result<GatewayConfig, AppError> {
    let (resolution, credentials) = resolve_catalog(db)?;
    catalog::replace_credentials(credentials);
    ConfigStore::from_data_dir(data_dir).save(&resolution)?;
    Ok(resolution)
}

fn resolve_catalog(
    db: &Database,
) -> Result<(GatewayConfig, std::collections::HashMap<String, String>), AppError> {
    let providers = db.get_all_providers(app())?;
    let mut rows = Vec::with_capacity(providers.len());
    for provider in providers.values() {
        match catalog::parse_settings(&provider.settings_config) {
            Ok(settings) => rows.push(CatalogRow {
                id: provider.id.clone(),
                name: provider.name.clone(),
                settings,
            }),
            Err(error) => log::warn!(
                "[Cursor] 跳过无法解析的供应商行 {}: {error}",
                provider.id
            ),
        }
    }
    let resolution = catalog::build_catalog(&rows);
    Ok((resolution.catalog, resolution.credentials))
}

/// 新增供应商前：补齐稳定 entryId、写入首个修订号、校验结构（允许空模型草稿）。
pub(crate) fn prepare_new(provider: &mut Provider) -> Result<(), AppError> {
    let mut settings = catalog::parse_settings(&provider.settings_config)?;
    settings.expected_revision = None;
    settings.revision = 1;
    catalog::finalize_models(&mut settings);
    catalog::validate_settings(&settings)?;
    provider.settings_config = catalog::settings_value(&settings);
    Ok(())
}

/// 更新供应商前：校验乐观并发修订号（expectedRevision），递增修订号并补齐稳定 ID。
/// 旧弹窗拿旧修订号保存会被拒绝，避免覆盖较新的选择。
pub(crate) fn prepare_update(
    existing: Option<&Provider>,
    provider: &mut Provider,
) -> Result<(), AppError> {
    let mut incoming = catalog::parse_settings(&provider.settings_config)?;
    let stored_revision = existing
        .and_then(|row| catalog::parse_settings(&row.settings_config).ok())
        .map(|settings| settings.revision)
        .unwrap_or(0);
    if let Some(expected) = incoming.expected_revision {
        if expected != stored_revision {
            return Err(AppError::localized(
                "cursor.catalog.revision_conflict",
                "该供应商的模型目录已在其他窗口被修改，请重新加载后再保存",
                "This provider catalog was changed in another window; reload before saving",
            ));
        }
    }
    incoming.revision = stored_revision.saturating_add(1);
    incoming.expected_revision = None;
    catalog::finalize_models(&mut incoming);
    catalog::validate_settings(&incoming)?;
    provider.settings_config = catalog::settings_value(&incoming);
    Ok(())
}

/// 行结构校验（在 `validate_provider_settings` 里调用）。
pub(crate) fn validate_provider_row(provider: &Provider) -> Result<(), AppError> {
    let settings = catalog::parse_settings(&provider.settings_config)?;
    catalog::validate_settings(&settings)
}

/// Cursor 没有单家「直连配置」可以导入回供应商列表。
pub(crate) fn read_live_settings() -> Result<Value, AppError> {
    Ok(serde_json::json!({}))
}