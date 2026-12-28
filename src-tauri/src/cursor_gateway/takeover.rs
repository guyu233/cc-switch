//! 接管编排：把 CA、本地 MITM 代理、后端服务与 `settings.json` 托管串起来。
//!
//! 启用顺序：确认有可用模型 → 确认 CA 已受信任 → 启动本地后端与代理 → 写入托管设置。
//! 任一步失败都会回滚已启动的部分；停用时**先还原设置**，还原完整后才停代理——
//! 还原遇到用户外部修改（冲突）时保留用户的当前值、继续运行本地服务，绝不留下
//! 「配置还指着代理、服务却已停掉」的半截状态。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Mutex};
use tokio::task::JoinHandle;

use super::ca::{self, CaPaths, LocalCa};
use super::config::ConfigStore;
use super::diagnostics::{
    self, DiagnosticLog, DiagnosticRecord, GatewayCounters, GatewayCountersSnapshot,
};
use super::proxy::{self, RunningProxy};
use super::server::{self, AppState};
use super::settings::{self, RestoreReport, SettingsFiles, SettingsState, TakeoverStatus};
use super::DEFAULT_PROXY_PORT;
use crate::database::Database;
use crate::error::AppError;

const RESTORE_MARKER_RELATIVE_PATH: &str = "cursor-gateway/last-restore.json";

/// 应用对 Cursor 的接管状态（展示用，由实际文件/进程状态推导，不靠意图猜测）。
///
/// `not_installed` → `installed` → `config_only` → `providers_configured`
/// → `takeover_enabled`；异常分支：`runtime_error`（设置仍托管但代理没在跑）、
/// `pending_restore`（有冲突或未完成的还原待用户处理）、`restored`（刚成功恢复直连）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    NotInstalled,
    Installed,
    ConfigOnly,
    ProvidersConfigured,
    TakeoverEnabled,
    RuntimeError,
    PendingRestore,
    Restored,
}

impl Lifecycle {
    pub fn as_str(self) -> &'static str {
        match self {
            Lifecycle::NotInstalled => "not_installed",
            Lifecycle::Installed => "installed",
            Lifecycle::ConfigOnly => "config_only",
            Lifecycle::ProvidersConfigured => "providers_configured",
            Lifecycle::TakeoverEnabled => "takeover_enabled",
            Lifecycle::RuntimeError => "runtime_error",
            Lifecycle::PendingRestore => "pending_restore",
            Lifecycle::Restored => "restored",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStatus {
    pub ca_exists: bool,
    pub ca_trusted: bool,
    /// `disabled` | `applied` | `pending_restore` | `conflict`
    pub settings: String,
    pub settings_exists: bool,
    /// 被外部修改（或文件被删除）的托管键；空表示没有冲突。
    pub conflicts: Vec<String>,
    /// journal 里有未完成写入或还原。
    pub pending_restore: bool,
    /// 旧原型强制写过 `cursor.general.disableHttp2`，journal 里留有迁移证据。
    pub legacy_http2_managed: bool,
    pub proxy_running: bool,
    pub proxy_url: Option<String>,
    /// 网关注册表里的模型总数（已选且生效的）。
    pub model_count: usize,
    /// `not_installed` | `installed` | `config_only` | `providers_configured` |
    /// `takeover_enabled` | `runtime_error` | `pending_restore` | `restored`
    pub lifecycle: String,
    pub cursor_installed: bool,
    pub last_restored_at: Option<String>,
    /// 用户网络偏好（不代表实际协商协议）：`http2_default` | `http1_1` | `unknown`
    pub network_preference: String,
    pub cursor_settings_path: String,
    /// 应用离线时也能照做的手动恢复说明。
    pub manual_recovery: String,
    /// 脱敏运行计数：账号响应层命中、agent/v1/run、WebSocket 404 等（只记次数）。
    pub runtime_counters: GatewayCountersSnapshot,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestoreMarker {
    restored_at: Option<String>,
}

struct Backend {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

struct Runtime {
    proxy: RunningProxy,
    backend: Backend,
    counters: Arc<GatewayCounters>,
}

impl Runtime {
    async fn shutdown(self) {
        self.proxy.stop().await;
        let _ = self.backend.stop.send(());
        let _ = tokio::time::timeout(Duration::from_secs(5), self.backend.task).await;
    }
}

pub struct CursorGateway {
    data_dir: PathBuf,
    db: Option<Database>,
    /// 测试/隔离场景下用明确的设置文件路径，绝不碰真实用户的 Cursor 设置。
    settings_override: Option<SettingsFiles>,
    /// 测试/隔离场景下用明确的 Cursor `state.vscdb` 路径；未设置且处于隔离模式时拒绝解析真实用户目录。
    state_db_override: Option<PathBuf>,
    runtime: Mutex<Option<Runtime>>,
    last_counters: std::sync::Mutex<GatewayCountersSnapshot>,
}

impl CursorGateway {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            db: None,
            settings_override: None,
            state_db_override: None,
            runtime: Mutex::new(None),
            last_counters: std::sync::Mutex::new(GatewayCountersSnapshot::default()),
        }
    }

    pub fn with_db(data_dir: PathBuf, db: Database) -> Self {
        Self {
            data_dir,
            db: Some(db),
            settings_override: None,
            state_db_override: None,
            runtime: Mutex::new(None),
            last_counters: std::sync::Mutex::new(GatewayCountersSnapshot::default()),
        }
    }

    /// 隔离配置目录：所有读写落在显式指定的 settings/journal 路径上（测试或隔离环境用）。
    pub fn with_settings_files(data_dir: PathBuf, settings: SettingsFiles) -> Self {
        Self {
            data_dir,
            db: None,
            settings_override: Some(settings),
            state_db_override: None,
            runtime: Mutex::new(None),
            last_counters: std::sync::Mutex::new(GatewayCountersSnapshot::default()),
        }
    }

    /// 隔离 Cursor 状态库路径（测试或隔离环境用），绝不触碰真实 `%APPDATA%\\Cursor`。
    pub fn with_state_db(mut self, state_db: PathBuf) -> Self {
        self.state_db_override = Some(state_db);
        self
    }

    /// 账号状态注入目标：隔离模式下必须显式给出，未给出则返回错误而不是落到真实用户目录。
    fn account_target(&self) -> Result<PathBuf, AppError> {
        if let Some(path) = &self.state_db_override {
            return Ok(path.clone());
        }
        if self.settings_override.is_some() {
            return Err(AppError::Config(
                "隔离模式下未指定 Cursor 状态库路径，拒绝解析真实用户目录".into(),
            ));
        }
        super::account::state_db_path()
    }

    fn account_journal(&self) -> PathBuf {
        super::account::journal_path(&self.data_dir)
    }

    /// 账号状态模拟的只读状态（开关 + 库里实际状态 + journal 冲突）。
    pub fn account_status(&self) -> Result<super::account::AccountState, AppError> {
        let enabled = super::account::is_enabled(&self.data_dir);
        let mut state = if let Ok(target) = self.account_target() {
            super::account::inspect_at(&target, &self.account_journal())?
        } else if self.settings_override.is_some() {
            // 隔离模式未指定状态库：不解析真实用户目录。
            super::account::AccountState {
                enabled,
                db_path: String::new(),
                db_exists: false,
                injected: false,
                local_token_present: false,
                real_account_present: false,
                journal_pending: self.account_journal().exists(),
                journal_conflicts: Vec::new(),
            }
        } else {
            super::account::inspect_at(
                &super::account::state_db_path()?,
                &self.account_journal(),
            )?
        };
        state.enabled = enabled;
        Ok(state)
    }

    /// 接管启动时的自动账号状态：对齐 CRBYOK `apply_cursor_configuration` 的行为，
    /// 接管开启就尝试注入本地账号（真实账号/已有非本地 token 时跳过，逐字节不碰）；
    /// 隔离模式下未指定状态库则跳过，绝不解析真实用户目录。
    fn inject_account_for_takeover(&self) -> Result<Option<super::account::InjectOutcome>, AppError> {
        if self.settings_override.is_some() && self.state_db_override.is_none() {
            return Ok(None);
        }
        let target = self.account_target()?;
        let outcome = super::account::inject_at(&target, &self.account_journal())?;
        self.record_event(
            "account_inject",
            "ok",
            Some(format!("outcome={}", outcome.as_str())),
        );
        Ok(Some(outcome))
    }

    /// 注入账号状态（手动开关仍保留用于兼容旧命令；接管开启时自动调用）。
    fn inject_account_if_enabled(&self) -> Result<Option<super::account::InjectOutcome>, AppError> {
        if !super::account::is_enabled(&self.data_dir) {
            return Ok(None);
        }
        self.inject_account_for_takeover()
    }

    fn restore_account(&self, force: bool) -> Result<super::account::RestoreReport, AppError> {
        let journal = self.account_journal();
        let report = if force {
            super::account::restore_force_at(&journal)?
        } else {
            super::account::restore_at(&journal)?
        };
        Ok(report)
    }

    /// P3b/P4 功能路由设置（TAB / Commit / Molten / 自动更新保留值），存于 features.json。
    pub fn feature_settings(&self) -> super::runtime::FeatureSettings {
        super::runtime::FeatureSettings::load(&self.data_dir)
    }

    pub fn save_feature_settings(
        &self,
        settings: &super::runtime::FeatureSettings,
    ) -> Result<super::runtime::FeatureSettings, AppError> {
        if settings.molten.max_concurrency == 0 {
            return Err(AppError::InvalidInput("molten.max_concurrency 必须 >= 1".into()));
        }
        if settings.molten.timeout_ms == 0 {
            return Err(AppError::InvalidInput("molten.timeout_ms 必须 >= 1".into()));
        }
        if let Some(commit) = &settings.commit {
            if commit.provider_id.trim().is_empty() || commit.model_id.trim().is_empty() {
                return Err(AppError::InvalidInput("Commit 配置需要 provider_id 与 model_id".into()));
            }
        }
        settings.save(&self.data_dir).map_err(AppError::Config)?;
        Ok(settings.clone())
    }

    /// 独立开关：默认关闭；开启时一次性说明由前端确认，后端只持久化与执行注入；
    /// 关闭时立即还原已注入的账号状态；接管运行中切换则立刻生效。
    pub async fn set_account_simulation(
        &self,
        enabled: bool,
    ) -> Result<super::account::AccountState, AppError> {
        let previous = super::account::is_enabled(&self.data_dir);
        super::account::set_enabled(&self.data_dir, enabled)?;
        let running = {
            let runtime = self.runtime.lock().await;
            runtime
                .as_ref()
                .is_some_and(|active| active.proxy.is_running())
        };
        if running {
            if enabled {
                if let Err(error) = self.inject_account_if_enabled() {
                    let _ = super::account::set_enabled(&self.data_dir, previous);
                    return Err(error);
                }
            } else {
                match self.restore_account(false) {
                    Ok(report) if report.conflicts.is_empty() => {
                        self.record_event("account_restore", "ok", Some("disabled".into()));
                    }
                    Ok(report) => {
                        let _ = super::account::set_enabled(&self.data_dir, previous);
                        let conflicts = report.conflicts.join(", ");
                        return Err(AppError::Config(format!(
                            "账号状态仍有冲突待处理：{conflicts}；请选择强制还原或手动处理后重试"
                        )));
                    }
                    Err(error) => {
                        let _ = super::account::set_enabled(&self.data_dir, previous);
                        return Err(error);
                    }
                }
            }
        }
        self.account_status()
    }

    /// 强制还原账号状态（覆盖期间对注入键的外部修改），供关闭接管/卸载前调用。
    pub fn force_restore_account(&self) -> Result<super::account::RestoreReport, AppError> {
        self.restore_account(true)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn config(&self) -> ConfigStore {
        ConfigStore::from_data_dir(&self.data_dir)
    }

    pub fn diagnostics(&self) -> DiagnosticLog {
        DiagnosticLog::from_data_dir(&self.data_dir)
    }

    fn ca_paths(&self) -> CaPaths {
        CaPaths::from_data_dir(&self.data_dir)
    }

    fn settings_files(&self) -> Result<SettingsFiles, AppError> {
        if let Some(files) = &self.settings_override {
            return Ok(files.clone());
        }
        SettingsFiles::from_data_dir(&self.data_dir)
    }

    fn marker_path(&self) -> PathBuf {
        self.data_dir.join(RESTORE_MARKER_RELATIVE_PATH)
    }

    fn read_marker(&self) -> Option<RestoreMarker> {
        let text = std::fs::read_to_string(self.marker_path()).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn write_marker(&self) {
        let marker = RestoreMarker {
            restored_at: Some(Utc::now().to_rfc3339()),
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(&marker) {
            if let Some(parent) = self.marker_path().parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(self.marker_path(), bytes);
        }
    }

    fn clear_marker(&self) {
        let _ = std::fs::remove_file(self.marker_path());
    }

    /// 从数据库的供应商行重建无密钥目录快照与凭据映射。
    /// 没有数据库句柄（单元测试）时只重载现有快照。
    pub fn refresh_catalog(&self) -> Result<(), AppError> {
        if let Some(db) = &self.db {
            crate::services::provider::cursor_direct::rebuild_catalog_to(db, &self.data_dir)?;
        }
        Ok(())
    }

    pub fn db(&self) -> Result<&Database, AppError> {
        self.db
            .as_ref()
            .ok_or_else(|| AppError::Config("Cursor 供应商数据库尚未就绪".into()))
    }

    /// 原生 BYOK 只读状态（不写任何桌面端文件）。
    pub fn native_byok_status(&self) -> Result<super::native_byok::NativeByokStatus, AppError> {
        let db = self.db()?;
        let paths = super::native_byok::NativeByokPaths::live(&self.data_dir)?;
        Ok(super::native_byok::status(db, &paths))
    }

    /// 关闭本地代理接管的文件托管（保留 CA 与供应商数据），然后写入桌面端原生 BYOK 配置。
    /// 若当前有冲突导致无法正常恢复直连，则中止，交给用户先处理，绝不强写。
    pub async fn native_byok_apply(
        &self,
        provider_id: Option<String>,
    ) -> Result<super::native_byok::NativeByokStatus, AppError> {
        let target = {
            let db = self.db()?;
            super::native_byok::resolve_target(db, provider_id.as_deref())?
        };
        let paths = super::native_byok::NativeByokPaths::live(&self.data_dir)?;
        let status = self.status().await?;
        let needs_disable = status.settings != "disabled"
            || status.proxy_running
            || status.pending_restore
            || !status.conflicts.is_empty();
        if needs_disable {
            let after = self.disable().await?;
            if after.settings != "disabled" || after.proxy_running {
                let conflicts = if after.conflicts.is_empty() {
                    String::new()
                } else {
                    format!("（{}）", after.conflicts.join(", "))
                };
                return Err(AppError::localized(
                    "cursor.native_byok.disable_failed",
                    format!("无法先关闭本地代理接管：仍有冲突或本地服务未停止{conflicts}，未写入原生 BYOK"),
                    format!("Could not turn off local proxy takeover first: conflicts or the local proxy are still active{conflicts}. Native BYOK was not written"),
                ));
            }
        }
        let changed = super::native_byok::apply(&target, &paths)?;
        self.record_event(
            "native_byok_apply",
            "ok",
            Some(format!(
                "provider={} changed={} models={}",
                target.provider_id,
                changed,
                target.models.len()
            )),
        );
        let db = self.db()?;
        Ok(super::native_byok::status(db, &paths))
    }

    /// 收回原生 BYOK 写入：只清自己写入的 Key、模型与开关并还原原值。
    pub async fn native_byok_release(
        &self,
    ) -> Result<super::native_byok::NativeByokStatus, AppError> {
        let paths = super::native_byok::NativeByokPaths::live(&self.data_dir)?;
        let changed = super::native_byok::release(&paths)?;
        self.record_event(
            "native_byok_release",
            "ok",
            Some(format!("changed={changed}")),
        );
        let db = self.db()?;
        Ok(super::native_byok::status(db, &paths))
    }

    /// 只读的目录视图（不写任何文件）：给管理界面展示已配置供应商、模型生效状态与排除原因。
    pub fn catalog_view(&self) -> Result<super::catalog::CatalogView, AppError> {
        let db = self.db()?;
        let providers = db.get_all_providers(&crate::app_config::AppType::Cursor)?;
        let mut rows = Vec::new();
        let mut migration_needed = false;
        for provider in providers.values() {
            if super::catalog::is_legacy_settings(&provider.settings_config) {
                migration_needed = true;
            }
            match super::catalog::parse_settings(&provider.settings_config) {
                Ok(settings) => rows.push(super::catalog::CatalogRow {
                    id: provider.id.clone(),
                    name: provider.name.clone(),
                    settings,
                }),
                Err(error) => log::warn!(
                    "[Cursor] 目录视图跳过无法解析的供应商行 {}: {error}",
                    provider.id
                ),
            }
        }
        let settings_files = self.settings_files()?;
        let legacy_http2_managed = settings::inspect(&settings_files)
            .map(|state| state.legacy_http2_managed)
            .unwrap_or(false);
        let discovery = super::catalog::DiscoveryCacheStore::from_data_dir(&self.data_dir);
        Ok(super::catalog::build_catalog_view(
            &rows,
            &discovery,
            migration_needed,
            legacy_http2_managed,
        ))
    }

    pub async fn status(&self) -> Result<GatewayStatus, AppError> {
        let settings_files = self.settings_files()?;
        let settings_state = settings::inspect(&settings_files)?;
        let ca_state = ca::trust_state(&self.ca_paths())?;
        let model_count = self.config().load()?.models().len();
        let cursor_installed = crate::desktop_app::is_installed("Cursor");
        let settings_exists = settings_files.settings.exists();
        let (proxy_running, proxy_url, runtime_counters) = {
            let runtime = self.runtime.lock().await;
            match runtime.as_ref() {
                Some(active) if active.proxy.is_running() => (
                    true,
                    Some(active.proxy.url.clone()),
                    active.counters.snapshot(),
                ),
                _ => (
                    false,
                    None,
                    self.last_counters
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone(),
                ),
            }
        };
        let marker = self.read_marker();
        let lifecycle = decide_lifecycle(
            &settings_state,
            proxy_running,
            model_count,
            settings_exists,
            cursor_installed,
            marker.as_ref().and_then(|m| m.restored_at.as_deref()).is_some(),
        );
        Ok(GatewayStatus {
            ca_exists: ca_state.is_some(),
            ca_trusted: ca_state.unwrap_or(false),
            settings: settings_state.status.as_str().to_string(),
            settings_exists,
            conflicts: settings_state.conflicts.clone(),
            pending_restore: settings_state.status == TakeoverStatus::PendingRestore
                || settings_state.pending_write
                || settings_state.status == TakeoverStatus::Conflict,
            legacy_http2_managed: settings_state.legacy_http2_managed,
            proxy_running,
            proxy_url,
            model_count,
            lifecycle: lifecycle.as_str().to_string(),
            cursor_installed,
            last_restored_at: marker.and_then(|m| m.restored_at),
            network_preference: diagnostics::network_preference(&settings_files),
            cursor_settings_path: settings_files.settings.to_string_lossy().to_string(),
            manual_recovery: settings::manual_recovery_instructions(&settings_files),
            runtime_counters,
        })
    }

    /// 生成（或复用）根证书并加入当前用户的受信任根存储。
    pub fn install_ca(&self) -> Result<(), AppError> {
        let ca = LocalCa::load_or_create(&self.ca_paths())?;
        ca::install_trust(ca.cert_der())
    }

    pub fn remove_ca(&self) -> Result<(), AppError> {
        if self.runtime_is_running() {
            return Err(AppError::Config(
                "请先恢复直连并关闭接管，再移除本地根证书".into(),
            ));
        }
        if let Some(ca) = ca::load_existing(&self.ca_paths())? {
            ca::remove_trust(ca.cert_der())?;
        }
        Ok(())
    }

    /// 轮换根证书：接管运行中时先停止运行时，删除旧证书信任并安装新证书信任，
    /// 成功后按原接管状态重新启动本地代理（对齐 CRBYOK 的 reinstall_ca）。
    pub async fn regenerate_ca(&self) -> Result<(), AppError> {
        let mut runtime = self.runtime.lock().await;
        let was_running = runtime
            .as_ref()
            .is_some_and(|active| active.proxy.is_running());
        if was_running {
            if let Some(active) = runtime.take() {
                active.shutdown().await;
            }
        }
        let old_cert = ca::load_existing(&self.ca_paths())?
            .map(|ca| ca.cert_der().to_vec());
        let ca = LocalCa::regenerate(&self.ca_paths())?;
        if let Some(old_cert) = old_cert {
            if let Err(error) = ca::remove_trust(&old_cert) {
                log::warn!("Cursor gateway CA: failed to remove old root trust: {error}");
            }
        }
        ca::install_trust(ca.cert_der())?;
        if was_running {
            let started = self.start_runtime().await?;
            *runtime = Some(started);
        }
        Ok(())
    }

    pub fn export_ca(&self) -> Result<String, AppError> {
        Ok(LocalCa::load_or_create(&self.ca_paths())?
            .cert_pem()
            .to_string())
    }

    fn runtime_is_running(&self) -> bool {
        // 命令是同步入口，用 try_lock 读取运行标志；拿不到锁说明正在切换，按运行中处理。
        match self.runtime.try_lock() {
            Ok(runtime) => runtime.as_ref().is_some_and(|active| active.proxy.is_running()),
            Err(_) => true,
        }
    }

    pub async fn enable(&self) -> Result<GatewayStatus, AppError> {
        let mut runtime = self.runtime.lock().await;
        self.refresh_catalog()?;
        let config = self.config().load()?;
        if config.models().is_empty() {
            return Err(AppError::Config(
                "至少需要一款已启用且已选中的模型才能启用接管；请先在模型目录里勾选或添加模型".into(),
            ));
        }
        let settings_files = self.settings_files()?;
        let needs_start = !runtime
            .as_ref()
            .is_some_and(|active| active.proxy.is_running());
        if needs_start {
            if let Some(stale) = runtime.take() {
                stale.shutdown().await;
            }
            let started = self.start_runtime().await?;
            *runtime = Some(started);
        }
        let proxy_url = runtime
            .as_ref()
            .map(|active| active.proxy.url.clone())
            .unwrap_or_default();
        // 对齐 CRBYOK：接管开启即自动管理账号状态，不再依赖设置页手动开关。
        // 真实登录态在 inject_at 内条件跳过；状态库不可用的隔离模式直接跳过。
        let previous_account_enabled = super::account::is_enabled(&self.data_dir);
        super::account::set_enabled(&self.data_dir, true)?;
        let account_injected = match self.inject_account_for_takeover() {
            Ok(outcome) => outcome.is_some(),
            Err(error) => {
                let _ = super::account::set_enabled(&self.data_dir, previous_account_enabled);
                if needs_start {
                    if let Some(active) = runtime.take() {
                        active.shutdown().await;
                    }
                }
                self.record_event("account_inject", "error", Some(error.to_string()));
                return Err(error);
            }
        };
        if let Err(error) = settings::apply(&settings_files, &proxy_url) {
            if account_injected {
                if let Err(restore_error) = self.restore_account(false) {
                    log::warn!(
                        "[CursorAccount] 设置写入失败后回滚账号状态失败: {restore_error}"
                    );
                }
            }
            let _ = super::account::set_enabled(&self.data_dir, previous_account_enabled);
            // 设置没能写入：只回收本次刚启动的运行时；已在运行的保持原样。
            if needs_start {
                if let Some(active) = runtime.take() {
                    active.shutdown().await;
                }
            }
            self.record_event("takeover", "error", Some(error.to_string()));
            return Err(error);
        }
        self.clear_marker();
        let counters_snapshot = runtime
            .as_ref()
            .map(|active| active.counters.snapshot())
            .unwrap_or_default();
        drop(runtime);
        self.record_event("takeover", "ok", Some(format!("proxy={proxy_url}")));
        self.record_runtime_counters("takeover", &counters_snapshot);
        self.status().await
    }

    /// 构造后端运行期状态：必须把 CCS 数据库句柄注入，保证本地/官方请求的
    /// `proxy_request_logs` 记录（`app_type="cursor"`）真实落库。
    fn runtime_state(&self) -> Result<Arc<AppState>, AppError> {
        let mut state = AppState::new(self.config())?;
        if let Some(db) = self.db.clone() {
            state = state.with_db(db);
        }
        Ok(Arc::new(state))
    }

    async fn start_runtime(&self) -> Result<Runtime, AppError> {
        let ca = LocalCa::load_or_create(&self.ca_paths())?;
        if !ca::is_trusted(ca.cert_der()) {
            return Err(AppError::Config(
                "Cursor gateway CA is not trusted yet; install the CA before enabling takeover"
                    .into(),
            ));
        }
        let state = self.runtime_state()?;
        let counters = state.counters.clone();
        super::runtime::spawn_tab_health_probe(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| AppError::Config(format!("bind Cursor gateway backend: {error}")))?;
        let backend_addr = listener.local_addr().map_err(|error| {
            AppError::Config(format!("Cursor gateway backend address: {error}"))
        })?;
        let (backend_stop, backend_done) = oneshot::channel::<()>();
        let app = server::router(state);
        let task = tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async move {
                let _ = backend_done.await;
            });
            if let Err(error) = server.await {
                log::error!("Cursor gateway backend stopped unexpectedly: {error}");
            }
        });
        let backend = Backend {
            stop: backend_stop,
            task,
        };
        match proxy::start(backend_addr, ca.into_issuer(), DEFAULT_PROXY_PORT).await {
            Ok(proxy) => Ok(Runtime {
                proxy,
                backend,
                counters,
            }),
            Err(error) => {
                let _ = backend.stop.send(());
                let _ = tokio::time::timeout(Duration::from_secs(5), backend.task).await;
                Err(error)
            }
        }
    }

    /// 恢复直连。还原不完整（有冲突）时**不停止**本地服务，并返回错误让用户先处理冲突。
    pub async fn disable(&self) -> Result<GatewayStatus, AppError> {
        self.disable_impl(false).await
    }

    /// 用户明确确认「强制恢复直连」：把受管键写回原值（覆盖期间对受管键的外部修改），再停服务。
    pub async fn disable_force(&self) -> Result<GatewayStatus, AppError> {
        self.disable_impl(true).await
    }

    async fn disable_impl(&self, force: bool) -> Result<GatewayStatus, AppError> {
        let mut runtime = self.runtime.lock().await;
        let settings_files = self.settings_files()?;
        let report = if force {
            settings::restore_force(&settings_files)?
        } else {
            settings::restore(&settings_files)?
        };
        if !report.complete {
            // 设置仍有残留（冲突键保留用户值）：保留本地服务，不让 Cursor 指向一个已停掉的代理。
            let conflicts = report.conflicts.join(", ");
            self.record_restore("error", Some(report.clone()));
            return Err(AppError::Config(format!(
                "仍有托管设置冲突待处理：{conflicts}。已保留本地服务；请在诊断面板确认后选择「强制恢复直连」或手动改回"
            )));
        }
        // Q11(B)：关闭接管/切回官方必须还原 state.vscdb；冲突时与设置一样保留服务并报告。
        match self.restore_account(force) {
            Ok(account_report) if !account_report.conflicts.is_empty() => {
                let conflicts = account_report.conflicts.join(", ");
                self.record_event(
                    "account_restore",
                    "error",
                    Some(format!("conflicts={conflicts}")),
                );
                return Err(AppError::Config(format!(
                    "账号状态仍有冲突待处理：{conflicts}。已保留本地服务；请确认后选择强制恢复或手动改回"
                )));
            }
            Ok(account_report) => {
                if account_report.restored || account_report.note.is_none() {
                    self.record_event(
                        "account_restore",
                        "ok",
                        Some(format!("restored_keys={}", account_report.restored_keys.len())),
                    );
                }
            }
            Err(error) => {
                self.record_event("account_restore", "error", Some(error.to_string()));
                return Err(error);
            }
        }
        if let Some(active) = runtime.take() {
            let snapshot = active.counters.snapshot();
            *self
                .last_counters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot.clone();
            active.shutdown().await;
            self.record_runtime_counters("disable", &snapshot);
        }
        let _ = super::account::set_enabled(&self.data_dir, false);
        drop(runtime);
        self.write_marker();
        self.record_restore("ok", Some(report));
        self.status().await
    }

    /// 应用退出时的清理：先还原设置，再停服务。冲突只记日志，不阻塞退出。
    pub async fn shutdown_for_exit(&self) {
        let mut runtime = self.runtime.lock().await;
        if let Ok(settings_files) = self.settings_files() {
            match settings::restore(&settings_files) {
                Ok(report) if report.complete => {
                    if report.restored {
                        self.write_marker();
                    }
                }
                Ok(report) => {
                    log::warn!(
                        "[CursorGateway] 退出时仍有设置冲突，未覆盖用户修改: {:?}",
                        report.conflicts
                    );
                    self.record_restore("error", Some(report));
                }
                Err(error) => {
                    log::warn!("[CursorGateway] 退出时还原 Cursor 设置失败: {error}");
                    self.record_event("restore", "error", Some(error.to_string()));
                }
            }
        }
        if let Some(active) = runtime.take() {
            let snapshot = active.counters.snapshot();
            *self
                .last_counters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot.clone();
            active.shutdown().await;
            self.record_runtime_counters("exit", &snapshot);
        }
        // 退出时同样尽力还原账号状态（三路比较；冲突保留用户值并记录）。
        match self.restore_account(false) {
            Ok(report) if !report.conflicts.is_empty() => {
                log::warn!(
                    "[CursorAccount] 退出时账号状态有冲突，未覆盖用户修改: {:?}",
                    report.conflicts
                );
                self.record_event(
                    "account_restore",
                    "error",
                    Some(format!("conflicts={}", report.conflicts.join(","))),
                );
            }
            Ok(report) if report.restored => {
                self.record_event(
                    "account_restore",
                    "ok",
                    Some(format!("restored_keys={}", report.restored_keys.len())),
                );
                let _ = super::account::set_enabled(&self.data_dir, false);
            }
            Ok(_) => {
                let _ = super::account::set_enabled(&self.data_dir, false);
            }
            Err(error) => {
                log::warn!("[CursorAccount] 退出时还原账号状态失败: {error}");
                self.record_event("account_restore", "error", Some(error.to_string()));
            }
        }
    }

    /// 启动时检查遗留状态：设置 journal 只读记录；账号注入残留按事务自动还原（崩溃恢复）。
    pub fn startup_check(&self) {
        let account_journal = self.account_journal();
        if account_journal.exists() {
            match self.restore_account(false) {
                Ok(report) if !report.conflicts.is_empty() => {
                    self.record_event(
                        "self_check",
                        "error",
                        Some(format!(
                            "account_journal conflicts={}",
                            report.conflicts.join(",")
                        )),
                    );
                }
                Ok(report) => {
                    self.record_event(
                        "self_check",
                        "ok",
                        Some(format!(
                            "account_journal recovered keys={}",
                            report.restored_keys.len()
                        )),
                    );
                }
                Err(error) => {
                    self.record_event(
                        "self_check",
                        "error",
                        Some(format!("account_journal restore_failed: {error}")),
                    );
                }
            }
        }
        let Ok(settings_files) = self.settings_files() else {
            return;
        };
        match settings::inspect(&settings_files) {
            Ok(state) => {
                if state.has_journal && state.status != TakeoverStatus::Applied {
                    self.record_event(
                        "self_check",
                        "error",
                        Some(format!(
                            "leftover_journal status={} conflicts={}",
                            state.status.as_str(),
                            state.conflicts.join(",")
                        )),
                    );
                }
            }
            Err(error) => {
                self.record_event("self_check", "error", Some(error.to_string()));
            }
        }
    }

    /// 纯本机自检（不产生模型费用）。
    pub async fn self_check(&self) -> Result<DiagnosticRecord, AppError> {
        let status = self.status().await?;
        let record = DiagnosticRecord {
            provider_id: None,
            protocol: None,
            model_id: None,
            upstream_model: None,
            network_preference: status.network_preference.clone(),
            request_source: "self_check".into(),
            result: if status.lifecycle == "runtime_error"
                || status.settings == "conflict"
                || status.settings == "pending_restore"
            {
                "error".to_string()
            } else {
                "ok".to_string()
            },
            detail: Some(format!(
                "lifecycle={} settings={} conflicts={} caTrusted={} proxyRunning={} models={} cursorInstalled={} accountInterceptHits={} agentV1Run={} ws404={}",
                status.lifecycle,
                status.settings,
                status.conflicts.join(","),
                status.ca_trusted,
                status.proxy_running,
                status.model_count,
                status.cursor_installed,
                status.runtime_counters.account_intercept_hits,
                status.runtime_counters.agent_v1_run_requests,
                status.runtime_counters.ws_404_responses
            )),
            ..DiagnosticRecord::new("self_check", "ok")
        };
        self.diagnostics().try_append(&record)?;
        Ok(record)
    }

    fn record_event(&self, kind: &str, result: &str, detail: Option<String>) {
        let mut record = DiagnosticRecord::new(kind, result);
        record.request_source = "local".into();
        record.detail = detail.map(|text| diagnostics::redact_detail(&text));
        self.diagnostics().append(&record);
    }

    fn record_runtime_counters(&self, event: &str, counters: &GatewayCountersSnapshot) {
        let detail = format!(
            "event={event} account_intercept_hits={} account_local_token_hits={} account_free_cache_hits={} account_stripe_free_hits={} account_fallback_hits={} agent_v1_run_requests={} agent_v1_run_ws_upgrades={} ws_404_responses={}",
            counters.account_intercept_hits,
            counters.account_local_token_hits,
            counters.account_free_cache_hits,
            counters.account_stripe_free_hits,
            counters.account_fallback_hits,
            counters.agent_v1_run_requests,
            counters.agent_v1_run_ws_upgrades,
            counters.ws_404_responses
        );
        self.record_event("runtime_counters", "ok", Some(detail));
    }

    fn record_restore(&self, result: &str, report: Option<RestoreReport>) {
        let mut record = DiagnosticRecord::new("restore", result);
        record.request_source = "local".into();
        if let Some(report) = report {
            record.detail = Some(format!(
                "restored={} complete={} restoredKeys=[{}] conflicts=[{}]",
                report.restored,
                report.complete,
                report.restored_keys.join(","),
                report.conflicts.join(",")
            ));
        }
        self.diagnostics().append(&record);
    }

    pub fn diagnostics_list(&self, limit: usize) -> Vec<DiagnosticRecord> {
        self.diagnostics().list(limit.min(500))
    }

    pub fn clear_diagnostics(&self) -> Result<(), AppError> {
        self.diagnostics().clear()
    }

    /// 诊断抽屉用的「复制诊断报告」脱敏摘要。
    pub async fn export_report(&self) -> Result<String, AppError> {
        let status = self.status().await?;
        let records = self.diagnostics_list(20);
        let report = serde_json::json!({
            "generatedAt": Utc::now().to_rfc3339(),
            "status": status,
            "manualRecovery": status.manual_recovery,
            "recentDiagnostics": records,
        });
        Ok(serde_json::to_string_pretty(&report)
            .map_err(|error| AppError::Config(format!("serialize diagnostic report: {error}")))?)
    }
}

fn decide_lifecycle(
    settings: &SettingsState,
    proxy_running: bool,
    effective_models: usize,
    settings_exists: bool,
    cursor_installed: bool,
    restored_marker: bool,
) -> Lifecycle {
    match settings.status {
        TakeoverStatus::Conflict | TakeoverStatus::PendingRestore => Lifecycle::PendingRestore,
        TakeoverStatus::Applied => {
            if proxy_running {
                Lifecycle::TakeoverEnabled
            } else {
                // 设置还托管着，但本地服务没在跑：Cursor 现在连不上，必须如实提示。
                Lifecycle::RuntimeError
            }
        }
        TakeoverStatus::Disabled => {
            if restored_marker {
                Lifecycle::Restored
            } else if effective_models > 0 {
                Lifecycle::ProvidersConfigured
            } else if settings_exists {
                Lifecycle::ConfigOnly
            } else if cursor_installed {
                Lifecycle::Installed
            } else {
                Lifecycle::NotInstalled
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn state(status: TakeoverStatus) -> SettingsState {
        SettingsState {
            status,
            conflicts: Vec::new(),
            pending_write: false,
            has_journal: status != TakeoverStatus::Disabled,
            legacy_http2_managed: false,
        }
    }

    #[test]
    fn lifecycle_distinguishes_config_only_configured_enabled_and_failures() {
        // 仅配置文件存在 ≠ 已接入。
        assert_eq!(
            decide_lifecycle(&state(TakeoverStatus::Disabled), false, 0, true, true, false),
            Lifecycle::ConfigOnly
        );
        assert_eq!(
            decide_lifecycle(&state(TakeoverStatus::Disabled), false, 0, false, true, false),
            Lifecycle::Installed
        );
        assert_eq!(
            decide_lifecycle(&state(TakeoverStatus::Disabled), false, 0, false, false, false),
            Lifecycle::NotInstalled
        );
        assert_eq!(
            decide_lifecycle(&state(TakeoverStatus::Disabled), false, 2, true, true, false),
            Lifecycle::ProvidersConfigured
        );
        // 设置托管且代理在跑 = 接管启用。
        assert_eq!(
            decide_lifecycle(&state(TakeoverStatus::Applied), true, 2, true, true, false),
            Lifecycle::TakeoverEnabled
        );
        // 设置还托管着但代理没跑：运行异常，不能显示成已接入/成功。
        assert_eq!(
            decide_lifecycle(&state(TakeoverStatus::Applied), false, 2, true, true, false),
            Lifecycle::RuntimeError
        );
        assert_eq!(
            decide_lifecycle(&state(TakeoverStatus::Conflict), true, 2, true, true, false),
            Lifecycle::PendingRestore
        );
        assert_eq!(
            decide_lifecycle(&state(TakeoverStatus::PendingRestore), false, 2, true, true, false),
            Lifecycle::PendingRestore
        );
        assert_eq!(
            decide_lifecycle(&state(TakeoverStatus::Disabled), false, 0, true, true, true),
            Lifecycle::Restored
        );
    }

    #[test]
    fn runtime_state_carries_database_handle() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = CursorGateway::with_db(
            dir.path().to_path_buf(),
            Database::memory().unwrap(),
        );
        let state = gateway.runtime_state().unwrap();
        assert!(state.db.is_some(), "runtime state must carry the CCS database handle");
        let gateway_without_db = CursorGateway::new(dir.path().to_path_buf());
        assert!(gateway_without_db.runtime_state().unwrap().db.is_none());
    }

    #[test]
    fn runtime_counters_are_recorded_for_diagnostics() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = CursorGateway::new(dir.path().to_path_buf());
        let counters = GatewayCountersSnapshot {
            account_intercept_hits: 3,
            account_local_token_hits: 1,
            account_free_cache_hits: 1,
            account_stripe_free_hits: 1,
            account_fallback_hits: 2,
            agent_v1_run_requests: 4,
            agent_v1_run_ws_upgrades: 1,
            ws_404_responses: 0,
        };
        gateway.record_runtime_counters("disable", &counters);
        let records = gateway.diagnostics_list(5);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, "runtime_counters");
        assert_eq!(records[0].result, "ok");
        let detail = records[0].detail.clone().unwrap_or_default();
        assert!(detail.contains("event=disable"));
        assert!(detail.contains("account_intercept_hits=3"));
        assert!(detail.contains("account_fallback_hits=2"));
        assert!(detail.contains("agent_v1_run_requests=4"));
        assert!(detail.contains("ws_404_responses=0"));
        // 计数器是纯数字，不含 token/请求体/邮箱。
        assert!(!detail.to_lowercase().contains("bearer"));
    }

    #[test]
    fn disabling_without_conflicts_stops_runtime_and_marks_restored() {
        let dir = tempfile::tempdir().unwrap();
        // 没有 journal、也没有运行时：disable 是幂等的，并写入「已恢复」标记。
        let gateway = CursorGateway::with_settings_files(
            dir.path().to_path_buf(),
            SettingsFiles::new(
                dir.path().join("Cursor/User/settings.json"),
                dir.path().join("data/cursor-gateway/settings-journal.json"),
            ),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let status = gateway.disable().await.unwrap();
            assert!(!status.proxy_running);
            assert_eq!(status.settings, "disabled");
            assert!(status.last_restored_at.is_some());
            assert_eq!(status.lifecycle, "restored");
        });
    }

    #[test]
    fn disable_keeps_runtime_and_reports_error_when_restore_has_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = CursorGateway::with_settings_files(
            dir.path().to_path_buf(),
            SettingsFiles::new(
                dir.path().join("Cursor/User/settings.json"),
                dir.path().join("data/cursor-gateway/settings-journal.json"),
            ),
        );
        let files = gateway.settings_files().unwrap();
        std::fs::create_dir_all(files.settings.parent().unwrap()).unwrap();
        std::fs::write(&files.settings, "{}").unwrap();
        settings::apply(&files, "http://127.0.0.1:38471").unwrap();
        // 模拟用户在接管期间改了受管键。
        let text = std::fs::read_to_string(&files.settings).unwrap();
        let mut value: serde_json::Map<String, serde_json::Value> = json5::from_str(&text).unwrap();
        value.insert("http.proxy".into(), serde_json::json!("http://127.0.0.1:9999"));
        std::fs::write(&files.settings, serde_json::to_string_pretty(&value).unwrap()).unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let error = gateway.disable().await.unwrap_err();
            assert!(error.to_string().contains("http.proxy"), "{error}");
            // 用户的值保留；非冲突键已还原；journal 保留等待用户确认。
            let after: serde_json::Value =
                json5::from_str(&std::fs::read_to_string(&files.settings).unwrap()).unwrap();
            assert_eq!(after["http.proxy"], serde_json::json!("http://127.0.0.1:9999"));
            assert!(after.get("http.proxySupport").is_none());
            let inspected = settings::inspect(&files).unwrap();
            assert_eq!(inspected.status, TakeoverStatus::Conflict);
            // 强制恢复才会覆盖用户的受管键值。
            let status = gateway.disable_force().await.unwrap();
            assert_eq!(status.settings, "disabled");
            assert_eq!(status.conflicts.len(), 0);
        });
    }
}
