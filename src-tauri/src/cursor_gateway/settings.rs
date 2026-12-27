//! Reversibly manage Cursor's flat JSONC user settings.
//!
//! 只托管代理接管所需的固定键，其余设置（含 `http.noProxy`）完全属于用户。
//! 写入前先把原始文本、托管键原值和待提交快照落进 journal，确保崩溃后能
//! 精确还原；若接管期间用户编辑了其它设置，则退化为只还原托管键。
//!
//! 恢复采用三路比较（原值 / CC Switch 最后写入值 / 当前值）：
//! - 当前值 == 最后写入值 → 还原为原值（或删除原本不存在的键）；
//! - 当前值 == 原值 → 已经恢复，无需动作；
//! - 第三种值，或用户删掉/重写了文件 → 保留用户的值并报告冲突，绝不覆盖。
//!
//! 网络兼容偏好：默认**不写** `cursor.general.disableHttp2`，用户自己的选择原样保留。
//! 旧原型曾把这个键强制写成 `true`，journal 里留有证据时按同一三路比较规则清理：
//! 只有能证明该值就是旧版本写的、且没有被外部改动时，才恢复为旧版本之前的原值。

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::AppError;
use crate::jsonc_document::JsoncDocument;

/// Cursor 用户设置中由接管层独占的键。带点的键是扁平键名，不是嵌套对象。
pub const MANAGED_KEYS: [&str; 5] = [
    "http.proxy",
    "http.proxyKerberosServicePrincipal",
    "http.proxySupport",
    "http.experimental.systemCertificatesV2",
    "cursorAgentHost.remoteInferenceRoute",
];

/// 旧原型写过的网络兼容键。新版不再写入；只按 journal 证据清理或尊重用户值。
pub const LEGACY_HTTP2_KEY: &str = "cursor.general.disableHttp2";

const CONFLICT_PREFIX: &str = "Cursor proxy settings conflict: ";
const JOURNAL_RELATIVE_PATH: &str = "cursor-gateway/settings-journal.json";
const JOURNAL_VERSION: u32 = 2;

static SETTINGS_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeoverStatus {
    /// 没有接管记录。
    Disabled,
    /// 托管键与最后写入值一致。
    Applied,
    /// 上次写入/还原被中断（journal 有 pending，磁盘还是旧状态）。
    PendingRestore,
    /// 托管键被外部修改，或设置文件被删除/损坏；需要用户确认才能继续。
    Conflict,
}

impl TakeoverStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TakeoverStatus::Disabled => "disabled",
            TakeoverStatus::Applied => "applied",
            TakeoverStatus::PendingRestore => "pending_restore",
            TakeoverStatus::Conflict => "conflict",
        }
    }
}

/// 只读检查结果：状态 + 冲突/差异键 + 其它诊断信息。
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsState {
    pub status: TakeoverStatus,
    /// 当前值既不是最后写入值也不是原值的键（需要用户决定怎么处理）。
    pub conflicts: Vec<String>,
    /// journal 里存在未完成的写入（上次 apply 被中断）或上次还原未完成。
    pub pending_write: bool,
    pub has_journal: bool,
    /// 旧原型写入过 `cursor.general.disableHttp2` 的迁移证据。
    pub legacy_http2_managed: bool,
}

impl SettingsState {
    fn disabled() -> Self {
        Self {
            status: TakeoverStatus::Disabled,
            conflicts: Vec::new(),
            pending_write: false,
            has_journal: false,
            legacy_http2_managed: false,
        }
    }
}

/// 还原结果。`complete == false` 表示仍有冲突键或文件级冲突需要用户处理。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreReport {
    /// 是否真的改写了设置文件。
    pub restored: bool,
    pub complete: bool,
    pub restored_keys: Vec<String>,
    /// 被保留的用户值对应的键（或 `settings.json` 文件本身）。
    pub conflicts: Vec<String>,
}

impl RestoreReport {
    fn nothing() -> Self {
        Self {
            restored: false,
            complete: true,
            restored_keys: Vec::new(),
            conflicts: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SettingsFiles {
    pub settings: PathBuf,
    pub journal: PathBuf,
}

impl SettingsFiles {
    /// 使用应用托管数据目录和当前平台的 Cursor 用户设置路径。
    pub fn from_data_dir(data_dir: &Path) -> Result<Self, AppError> {
        Ok(Self {
            settings: cursor_settings_path()?,
            journal: data_dir.join(JOURNAL_RELATIVE_PATH),
        })
    }

    pub fn new(settings: PathBuf, journal: PathBuf) -> Self {
        Self { settings, journal }
    }
}

/// 当前平台的 Cursor 用户 `settings.json` 路径。设置页里覆盖了目录时用覆盖目录。
pub fn cursor_settings_path() -> Result<PathBuf, AppError> {
    if let Some(custom) = crate::settings::get_override_dir(&crate::app_config::AppType::Cursor) {
        return Ok(custom.join("settings.json"));
    }
    let home = dirs::home_dir().ok_or_else(|| {
        AppError::Config("Cannot resolve home directory for Cursor settings".into())
    })?;
    let path = match std::env::consts::OS {
        "macos" => home
            .join("Library/Application Support")
            .join("Cursor/User/settings.json"),
        "windows" => std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Cursor/User/settings.json"),
        "linux" => std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Cursor/User/settings.json"),
        other => {
            return Err(AppError::Config(format!(
                "Cursor settings are unsupported on {other}"
            )))
        }
    };
    Ok(path)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct AppliedSettings {
    text: String,
    values: BTreeMap<String, Value>,
}

/// 旧原型把 `cursor.general.disableHttp2` 当成受管键时留下的证据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct LegacyHttp2 {
    /// 接管前该键的原值；`None` 表示原本没有这个键。
    #[serde(default)]
    before: Option<Value>,
    /// 旧原型最后写入的值（正常是 `true`）。
    applied: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SettingsJournal {
    #[serde(default)]
    version: u32,
    /// `None` 表示接管前文件不存在；`Some("")` 表示原本存在但为空。
    #[serde(default)]
    original_text: Option<String>,
    /// 接管前设置原文的 SHA-256 摘要（脱敏，仅作完整性记录）。
    #[serde(default)]
    original_digest: String,
    /// 接管前各托管键的原值；缺失表示原本没有这个键。
    #[serde(default)]
    before: BTreeMap<String, Value>,
    #[serde(default)]
    applied: Option<AppliedSettings>,
    #[serde(default)]
    pending: Option<AppliedSettings>,
    #[serde(default)]
    restore_original: bool,
    /// 旧版 `disableHttp2` 的迁移证据；新版创建的 journal 为 `None`。
    #[serde(default)]
    legacy_disable_http2: Option<LegacyHttp2>,
    /// 上次还原仍然冲突的键（保留给用户确认）。
    #[serde(default)]
    conflicts: Vec<String>,
}

impl SettingsJournal {
    fn latest(&self) -> Option<&AppliedSettings> {
        self.pending.as_ref().or(self.applied.as_ref())
    }

    fn validate(&self) -> Result<(), AppError> {
        if self.pending.is_none() && self.applied.is_none() {
            return Err(AppError::Config("invalid cursor settings journal".into()));
        }
        let legacy_only = self.legacy_disable_http2.is_some();
        for snapshot in [self.pending.as_ref(), self.applied.as_ref()]
            .into_iter()
            .flatten()
        {
            // 旧版只托管了 disableHttp2 时，归一化后 5 个受管键为空，但旧键证据仍在。
            if (snapshot.values.is_empty() && !legacy_only)
                || snapshot
                    .values
                    .keys()
                    .any(|key| !MANAGED_KEYS.contains(&key.as_str()))
            {
                return Err(AppError::Config("invalid cursor settings journal".into()));
            }
        }
        if self
            .before
            .keys()
            .any(|key| !MANAGED_KEYS.contains(&key.as_str()))
        {
            return Err(AppError::Config("invalid cursor settings journal".into()));
        }
        Ok(())
    }

    /// 旧版 journal（没有 version / 把 disableHttp2 当受管键）读入后转成 v2 结构。
    fn normalize(mut self) -> Self {
        if self.version >= JOURNAL_VERSION {
            return self;
        }
        self.version = JOURNAL_VERSION;
        let mut legacy_before = self.before.remove(LEGACY_HTTP2_KEY);
        let mut legacy_applied: Option<Value> = None;
        for snapshot in [self.applied.as_mut(), self.pending.as_mut()]
            .into_iter()
            .flatten()
        {
            if let Some(value) = snapshot.values.remove(LEGACY_HTTP2_KEY) {
                legacy_applied = Some(value);
            }
        }
        if let Some(applied) = legacy_applied {
            self.legacy_disable_http2 = Some(LegacyHttp2 {
                before: legacy_before.take(),
                applied,
            });
        }
        self
    }

    /// 旧版 journal 缺少摘要时补上摘要，避免后续比较失真。
    fn fill_digest(&mut self) {
        if self.original_digest.is_empty() {
            if let Some(text) = &self.original_text {
                self.original_digest = sha256_hex(text);
            }
        }
    }
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 接管层写入的受管键。**不包含** `cursor.general.disableHttp2`：默认保留 HTTP/2。
fn desired_values(proxy_url: &str) -> BTreeMap<String, Value> {
    BTreeMap::from([
        ("http.proxy".into(), Value::String(proxy_url.to_string())),
        (
            "http.proxyKerberosServicePrincipal".into(),
            Value::String(proxy_url.to_string()),
        ),
        ("http.proxySupport".into(), Value::String("on".into())),
        (
            "http.experimental.systemCertificatesV2".into(),
            Value::Bool(true),
        ),
        (
            "cursorAgentHost.remoteInferenceRoute".into(),
            Value::String("always".into()),
        ),
    ])
}

fn read_text(path: &Path) -> Result<Option<String>, AppError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::io(path, error)),
    }
}

fn read_journal(files: &SettingsFiles) -> Result<Option<SettingsJournal>, AppError> {
    let Some(text) = read_text(&files.journal)? else {
        return Ok(None);
    };
    let journal: SettingsJournal = serde_json::from_str(&text)
        .map_err(|error| AppError::Config(format!("parse Cursor settings journal: {error}")))?;
    let mut journal = journal.normalize();
    journal.validate()?;
    journal.fill_digest();
    Ok(Some(journal))
}

fn write_journal(files: &SettingsFiles, journal: &SettingsJournal) -> Result<(), AppError> {
    let mut journal = journal.clone();
    journal.version = JOURNAL_VERSION;
    journal.fill_digest();
    let bytes = serde_json::to_vec_pretty(&journal)
        .map_err(|error| AppError::Config(format!("serialize Cursor settings journal: {error}")))?;
    write_private(&files.journal, &bytes)
}

fn remove_journal(files: &SettingsFiles) -> Result<(), AppError> {
    match fs::remove_file(&files.journal) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AppError::io(&files.journal, error)),
    }
}

fn parse_document(text: Option<&str>) -> Result<JsoncDocument, AppError> {
    JsoncDocument::parse(text.unwrap_or("{}"))
}

fn managed_values(text: Option<&str>) -> Result<BTreeMap<String, Value>, AppError> {
    let doc = parse_document(text)?;
    let object = doc
        .value()
        .as_object()
        .ok_or_else(|| AppError::Config("Cursor settings root must be a JSON object".into()))?;
    Ok(MANAGED_KEYS
        .iter()
        .filter_map(|key| {
            object
                .get(*key)
                .map(|value| ((*key).to_string(), value.clone()))
        })
        .collect())
}

fn read_key(text: Option<&str>, key: &str) -> Result<Option<Value>, AppError> {
    let doc = parse_document(text)?;
    let object = doc
        .value()
        .as_object()
        .ok_or_else(|| AppError::Config("Cursor settings root must be a JSON object".into()))?;
    Ok(object.get(key).cloned())
}

fn conflict(detail: impl std::fmt::Display) -> AppError {
    AppError::Config(format!(
        "{CONFLICT_PREFIX}{detail}. Open the Cursor diagnostics drawer to review the changed keys; values modified outside CC Switch are never overwritten"
    ))
}

pub fn is_conflict(error: &AppError) -> bool {
    error.to_string().contains(CONFLICT_PREFIX)
}

/// 当前磁盘状态与 journal 记录的最后写入值（含旧版 `disableHttp2` 证据）做比较。
fn expected_values(journal: &SettingsJournal) -> BTreeMap<String, Value> {
    let mut expected = journal
        .latest()
        .map(|snapshot| snapshot.values.clone())
        .unwrap_or_default();
    if let Some(legacy) = &journal.legacy_disable_http2 {
        expected.insert(LEGACY_HTTP2_KEY.to_string(), legacy.applied.clone());
    }
    expected
}

fn actual_values(journal: &SettingsJournal, text: Option<&str>) -> Result<BTreeMap<String, Value>, AppError> {
    let mut actual = managed_values(text)?;
    if journal.legacy_disable_http2.is_some() {
        if let Some(value) = read_key(text, LEGACY_HTTP2_KEY)? {
            actual.insert(LEGACY_HTTP2_KEY.to_string(), value);
        }
    }
    Ok(actual)
}

fn original_of(journal: &SettingsJournal, key: &str) -> Option<Value> {
    if key == LEGACY_HTTP2_KEY {
        return journal
            .legacy_disable_http2
            .as_ref()
            .and_then(|legacy| legacy.before.clone());
    }
    journal.before.get(key).cloned()
}

/// 只读查询接管状态，不修改任何文件。
pub fn inspect(files: &SettingsFiles) -> Result<SettingsState, AppError> {
    let _guard = SETTINGS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    inspect_locked(files)
}

fn inspect_locked(files: &SettingsFiles) -> Result<SettingsState, AppError> {
    let Some(journal) = read_journal(files)? else {
        return Ok(SettingsState::disabled());
    };
    let legacy_managed = journal.legacy_disable_http2.is_some();
    let mut state = SettingsState {
        status: TakeoverStatus::Disabled,
        conflicts: Vec::new(),
        pending_write: journal.pending.is_some(),
        has_journal: true,
        legacy_http2_managed: legacy_managed,
    };
    let Some(latest) = journal.latest() else {
        return Ok(state);
    };
    let current = read_text(&files.settings)?;
    let Some(_) = current.as_deref() else {
        // 设置文件在接管期间被删除：不能悄悄重建，交给用户处理。
        state.status = TakeoverStatus::Conflict;
        state.conflicts.push("settings.json".into());
        return Ok(state);
    };
    let actual = actual_values(&journal, current.as_deref())?;
    let latest_expected = {
        let mut expected = latest.values.clone();
        if let Some(legacy) = &journal.legacy_disable_http2 {
            expected.insert(LEGACY_HTTP2_KEY.to_string(), legacy.applied.clone());
        }
        expected
    };
    if actual == latest_expected {
        state.status = TakeoverStatus::Applied;
        return Ok(state);
    }
    // 待完成写入：设置写成功但 journal 没来得及收尾，算作已生效；
    // 设置仍是上一份（或原值）则算作“待恢复/待重试”。
    if journal.pending.is_some() {
        if let Some(applied) = &journal.applied {
            let mut applied_expected = applied.values.clone();
            if let Some(legacy) = &journal.legacy_disable_http2 {
                applied_expected.insert(LEGACY_HTTP2_KEY.to_string(), legacy.applied.clone());
            }
            if actual == applied_expected {
                state.status = TakeoverStatus::PendingRestore;
                return Ok(state);
            }
        } else if is_original_state(&journal, &actual) {
            state.status = TakeoverStatus::PendingRestore;
            return Ok(state);
        }
    }
    state.status = TakeoverStatus::Conflict;
    let mut keys: Vec<String> = latest_expected
        .keys()
        .chain(actual.keys())
        .filter(|key| actual.get(*key) != latest_expected.get(*key))
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    state.conflicts = keys;
    Ok(state)
}

/// 当前值是否已经完全等于接管前的原值。
fn is_original_state(journal: &SettingsJournal, actual: &BTreeMap<String, Value>) -> bool {
    MANAGED_KEYS
        .iter()
        .copied()
        .chain(std::iter::once(LEGACY_HTTP2_KEY))
        .all(|key| actual.get(key) == original_of(journal, key).as_ref())
}

/// 只读查询接管状态（兼容旧调用）。
pub fn status(files: &SettingsFiles) -> Result<TakeoverStatus, AppError> {
    Ok(inspect(files)?.status)
}

/// 将 5 个托管键写入 `settings.json`。返回是否真的发生了写入。
///
/// 前置条件：调用方必须已确认本地 CA 受信任。已有 journal 且托管键与最后
/// 写入值不一致时返回冲突错误，不覆盖用户的改动。
pub fn apply(files: &SettingsFiles, proxy_url: &str) -> Result<bool, AppError> {
    let _guard = SETTINGS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let journal = read_journal(files)?;
    let current_text = read_text(&files.settings)?;
    let desired = desired_values(proxy_url);

    if let Some(existing) = journal.as_ref() {
        let actual = actual_values(existing, current_text.as_deref())?;
        let expected = expected_values(existing);
        if actual != expected {
            // 上次写入被中断（pending 落盘、设置没写）时允许重试：当前值仍是上一份。
            let interrupted_retry = existing.pending.is_some()
                && existing
                    .applied
                    .as_ref()
                    .map(|applied| {
                        let mut applied_expected = applied.values.clone();
                        if let Some(legacy) = &existing.legacy_disable_http2 {
                            applied_expected
                                .insert(LEGACY_HTTP2_KEY.to_string(), legacy.applied.clone());
                        }
                        actual == applied_expected
                    })
                    .unwrap_or_else(|| is_original_state(existing, &actual));
            if !interrupted_retry {
                return Err(conflict("managed proxy keys changed outside of takeover"));
            }
        }
    }

    let current_managed = managed_values(current_text.as_deref())?;
    if current_managed == desired
        && journal
            .as_ref()
            .is_some_and(|existing| existing.pending.is_none())
    {
        return Ok(false);
    }

    let mut doc = parse_document(current_text.as_deref())?;
    let mut target = doc.value().clone();
    let object = target
        .as_object_mut()
        .ok_or_else(|| AppError::Config("Cursor settings root must be a JSON object".into()))?;
    for (key, value) in &desired {
        object.insert(key.clone(), value.clone());
    }
    doc.apply(&target)?;
    let new_text = doc.validated_source()?;

    if current_text.as_deref() == Some(new_text.as_str()) {
        // 文件已经是目标内容；如果 journal 里有 pending（上次写一半崩了），收尾。
        if let Some(existing) = journal {
            if existing.pending.is_some() {
                let mut next = existing;
                next.applied = next.pending.take();
                write_journal(files, &next)?;
            }
        }
        return Ok(false);
    }

    let mut next = journal.unwrap_or_default();
    next.version = JOURNAL_VERSION;
    if next.applied.is_none() && next.pending.is_none() {
        next.original_text = current_text.clone();
        next.original_digest = current_text
            .as_deref()
            .map(sha256_hex)
            .unwrap_or_else(|| sha256_hex(""));
        next.before = current_managed.clone();
        next.restore_original = true;
        next.conflicts.clear();
    } else if next.restore_original
        && next
            .latest()
            .is_some_and(|last| current_text.as_deref() != Some(last.text.as_str()))
    {
        // 接管期间用户改过其它设置，不能整文件覆盖还原。
        next.restore_original = false;
    }
    next.pending = Some(AppliedSettings {
        text: new_text.clone(),
        values: desired.clone(),
    });
    // 先把 intent 落盘，再写设置文件；写设置失败时 journal 保留 pending，
    // 状态为「待恢复」，重试 apply / restore 都能接着处理。
    write_journal(files, &next)?;
    atomic_write(&files.settings, new_text.as_bytes())?;

    next.applied = next.pending.take();
    next.conflicts.clear();
    write_journal(files, &next)?;
    Ok(true)
}

/// 还原接管前的设置。三路比较，不覆盖用户的外部修改。
///
/// - 当前值 == 最后写入值 → 还原为原值（或删除原本不存在的键）；
/// - 当前值 == 原值 → 已经恢复；
/// - 第三种值 → 保留用户的值并放入 `conflicts`，journal 保留等待用户确认。
///
/// 若能整文件逐字节精确还原（用户没改过文件），优先走精确还原。
pub fn restore(files: &SettingsFiles) -> Result<RestoreReport, AppError> {
    restore_impl(files, false)
}

/// 强制还原：用户明确确认「恢复直连」后，把所有受管键写回原值（或删除），
/// 覆盖期间对受管键的外部修改。非受管键与注释尽量保留。
pub fn restore_force(files: &SettingsFiles) -> Result<RestoreReport, AppError> {
    restore_impl(files, true)
}

fn restore_impl(files: &SettingsFiles, force: bool) -> Result<RestoreReport, AppError> {
    let _guard = SETTINGS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(journal) = read_journal(files)? else {
        return Ok(RestoreReport::nothing());
    };
    let Some(latest) = journal.latest() else {
        remove_journal(files)?;
        return Ok(RestoreReport::nothing());
    };
    let current_text = read_text(&files.settings)?;

    // 整文件精确还原：仅当用户没有改过文件内容（与最后一次写入一致）时可用。
    if !force
        && journal.restore_original
        && current_text.as_deref() == Some(latest.text.as_str())
    {
        match &journal.original_text {
            Some(original) => atomic_write(&files.settings, original.as_bytes())?,
            None => match fs::remove_file(&files.settings) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(AppError::io(&files.settings, error)),
            },
        }
        remove_journal(files)?;
        let mut keys: Vec<String> = MANAGED_KEYS.iter().map(|key| key.to_string()).collect();
        if journal.legacy_disable_http2.is_some() {
            keys.push(LEGACY_HTTP2_KEY.to_string());
        }
        return Ok(RestoreReport {
            restored: true,
            complete: true,
            restored_keys: keys,
            conflicts: Vec::new(),
        });
    }

    // 设置文件在接管期间被删除：没有可还原的载体，保留 journal 并报告冲突。
    if current_text.is_none() {
        if force {
            // 明确要求恢复：按原值重建（原来不存在则无需重建）。
            if let Some(original) = &journal.original_text {
                atomic_write(&files.settings, original.as_bytes())?;
                remove_journal(files)?;
                return Ok(RestoreReport {
                    restored: true,
                    complete: true,
                    restored_keys: MANAGED_KEYS.iter().map(|key| key.to_string()).collect(),
                    conflicts: Vec::new(),
                });
            }
            remove_journal(files)?;
            return Ok(RestoreReport::nothing());
        }
        return Ok(RestoreReport {
            restored: false,
            complete: false,
            restored_keys: Vec::new(),
            conflicts: vec!["settings.json".into()],
        });
    }

    let actual = actual_values(&journal, current_text.as_deref())?;
    let expected = expected_values(&journal);
    let candidate_keys: Vec<&str> = MANAGED_KEYS
        .iter()
        .copied()
        .chain(
            journal
                .legacy_disable_http2
                .as_ref()
                .map(|_| LEGACY_HTTP2_KEY),
        )
        .collect();

    let mut doc = parse_document(current_text.as_deref())?;
    let mut target = doc.value().clone();
    let object = target
        .as_object_mut()
        .ok_or_else(|| AppError::Config("Cursor settings root must be a JSON object".into()))?;
    let mut restored_keys = Vec::new();
    let mut conflicts = Vec::new();
    for key in candidate_keys {
        let current = actual.get(key).cloned();
        let written = expected.get(key).cloned(); // None = 该键不属于最后写入值（例如已手动恢复）
        let original = original_of(&journal, key);
        let decision = if force {
            if current == original {
                None
            } else {
                Some(true)
            }
        } else if current == written && written.is_some() {
            Some(true)
        } else if current == original {
            None
        } else if written.is_none() {
            // 上次写入没有这个键（旧版 journal 的 disableHttp2 也总是有 applied，
            // 走到这里说明该键从未由 CC Switch 写过），视为用户自己的值。
            None
        } else {
            conflicts.push(key.to_string());
            continue;
        };
        if decision.is_some() {
            match original {
                Some(value) => {
                    object.insert(key.to_string(), value);
                }
                None => {
                    object.remove(key);
                }
            }
            restored_keys.push(key.to_string());
        }
    }

    let mut restored = false;
    if !restored_keys.is_empty() {
        doc.apply(&target)?;
        let restored_text = doc.validated_source()?;
        if current_text.as_deref() != Some(restored_text.as_str()) {
            atomic_write(&files.settings, restored_text.as_bytes())?;
            restored = true;
        }
    }

    if conflicts.is_empty() {
        remove_journal(files)?;
        return Ok(RestoreReport {
            restored,
            complete: true,
            restored_keys,
            conflicts,
        });
    }

    // 仍有冲突：保留 journal（并记下冲突键），不要把用户的值覆盖回去。
    let mut kept = journal;
    kept.conflicts = conflicts.clone();
    kept.restore_original = false;
    write_journal(files, &kept)?;
    Ok(RestoreReport {
        restored,
        complete: false,
        restored_keys,
        conflicts,
    })
}

/// 给用户看的独立手动恢复说明（不依赖应用在线）。
pub fn manual_recovery_instructions(files: &SettingsFiles) -> String {
    format!(
        "如果 CC Switch 已退出但 Cursor 仍连不上：打开 {} ，删除或改回这些键：{}。\nIf CC Switch is no longer running and Cursor cannot connect, open {} and remove or restore these keys: {}.",
        files.settings.display(),
        MANAGED_KEYS.join(", "),
        files.settings.display(),
        MANAGED_KEYS.join(", "),
    )
}

fn write_private(path: &Path, data: &[u8]) -> Result<(), AppError> {
    let parent = path.parent().ok_or_else(|| {
        AppError::Config(format!(
            "target path has no parent directory: {}",
            path.display()
        ))
    })?;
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

fn atomic_write(path: &Path, data: &[u8]) -> Result<(), AppError> {
    let parent = path.parent().ok_or_else(|| {
        AppError::Config(format!(
            "target path has no parent directory: {}",
            path.display()
        ))
    })?;
    fs::create_dir_all(parent).map_err(|error| AppError::io(parent, error))?;
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| AppError::io(parent, error))?;
    temp.write_all(data)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|error| AppError::io(path, error))?;
    temp.persist(path)
        .map_err(|error| AppError::io(path, error.error))?;
    sync_parent(parent);
    Ok(())
}

#[cfg(unix)]
fn sync_parent(parent: &Path) {
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent(_parent: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PROXY: &str = "http://127.0.0.1:38471";

    fn files(dir: &Path) -> SettingsFiles {
        SettingsFiles::new(
            dir.join("Cursor/User/settings.json"),
            dir.join("data/cursor-gateway/settings-journal.json"),
        )
    }

    fn parse(text: &str) -> Value {
        json5::from_str(text).unwrap()
    }

    fn edit_settings(f: &SettingsFiles, edit: impl FnOnce(&mut serde_json::Map<String, Value>)) {
        let mut current: serde_json::Map<String, Value> =
            json5::from_str(&fs::read_to_string(&f.settings).unwrap()).unwrap();
        edit(&mut current);
        fs::write(
            &f.settings,
            serde_json::to_string_pretty(&Value::Object(current)).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn apply_is_reversible_and_preserves_comments_and_user_keys() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        let original = "{\n  // user comment\n  \"editor.tabSize\": 2,\n  \"http.noProxy\": [\"localhost\"]\n}\n";
        fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        fs::write(&f.settings, original).unwrap();

        assert_eq!(status(&f).unwrap(), TakeoverStatus::Disabled);
        assert!(apply(&f, PROXY).unwrap());
        assert_eq!(status(&f).unwrap(), TakeoverStatus::Applied);

        let taken_over = fs::read_to_string(&f.settings).unwrap();
        assert!(taken_over.contains("// user comment"));
        assert!(taken_over.contains("\"editor.tabSize\": 2"));
        assert!(taken_over.contains("\"http.noProxy\": [\"localhost\"]"));
        assert!(taken_over.contains("\"cursorAgentHost.remoteInferenceRoute\": \"always\""));
        // 默认保留 HTTP/2：不再把 disableHttp2 写进用户设置。
        let value = parse(&taken_over);
        assert!(value.get(LEGACY_HTTP2_KEY).is_none());
        assert!(!apply(&f, PROXY).unwrap());

        let report = restore(&f).unwrap();
        assert!(report.complete && report.restored);
        assert_eq!(fs::read_to_string(&f.settings).unwrap(), original);
        assert_eq!(status(&f).unwrap(), TakeoverStatus::Disabled);
        let again = restore(&f).unwrap();
        assert!(!again.restored && again.complete);
    }

    #[test]
    fn user_http2_preference_is_never_touched() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        // 用户已手动禁用 HTTP/2（或显式启用）：接管与恢复都必须原样保留。
        fs::write(
            &f.settings,
            "{\n  \"cursor.general.disableHttp2\": true,\n  \"editor.tabSize\": 2\n}\n",
        )
        .unwrap();
        assert!(apply(&f, PROXY).unwrap());
        let during = parse(&fs::read_to_string(&f.settings).unwrap());
        assert_eq!(during[LEGACY_HTTP2_KEY], json!(true));
        assert_eq!(status(&f).unwrap(), TakeoverStatus::Applied);
        let report = restore(&f).unwrap();
        assert!(report.complete && !report.conflicts.contains(&LEGACY_HTTP2_KEY.to_string()));
        let after = parse(&fs::read_to_string(&f.settings).unwrap());
        assert_eq!(after[LEGACY_HTTP2_KEY], json!(true));
        assert!(after.get("http.proxy").is_none());
    }

    #[test]
    fn absent_settings_file_is_created_then_removed() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        assert!(apply(&f, "http://127.0.0.1:40000").unwrap());
        assert!(f.settings.exists());
        assert!(restore(&f).unwrap().complete);
        assert!(!f.settings.exists());
    }

    #[test]
    fn user_edits_to_other_keys_survive_selective_restore() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        fs::write(&f.settings, "{\n  \"editor.tabSize\": 2\n}\n").unwrap();

        assert!(apply(&f, "http://127.0.0.1:40000").unwrap());
        edit_settings(&f, |map| {
            map.insert("editor.tabSize".into(), json!(4));
            map.insert("editor.fontSize".into(), json!(15));
        });

        assert!(restore(&f).unwrap().complete);
        let restored = parse(&fs::read_to_string(&f.settings).unwrap());
        assert_eq!(restored["editor.tabSize"], json!(4));
        assert_eq!(restored["editor.fontSize"], json!(15));
        for key in MANAGED_KEYS {
            assert!(restored.get(key).is_none(), "{key} should be removed");
        }
    }

    #[test]
    fn external_change_to_managed_key_is_reported_as_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        assert!(apply(&f, "http://127.0.0.1:40000").unwrap());
        edit_settings(&f, |map| {
            map.insert("http.proxy".into(), json!("http://127.0.0.1:9999"));
        });

        let state = inspect(&f).unwrap();
        assert_eq!(state.status, TakeoverStatus::Conflict);
        assert_eq!(state.conflicts, vec!["http.proxy".to_string()]);
        let error = apply(&f, "http://127.0.0.1:40000").unwrap_err();
        assert!(is_conflict(&error), "{error}");

        // 非冲突的托管键照常还原；用户改过的 http.proxy 必须保留并报冲突。
        let report = restore(&f).unwrap();
        assert!(!report.complete);
        assert_eq!(report.conflicts, vec!["http.proxy".to_string()]);
        assert!(report.restored_keys.contains(&"http.proxySupport".to_string()));
        let current = parse(&fs::read_to_string(&f.settings).unwrap());
        assert_eq!(current["http.proxy"], json!("http://127.0.0.1:9999"));
        assert!(current.get("http.proxySupport").is_none());
        // journal 保留，状态仍是冲突，等待用户明确决定。
        assert_eq!(inspect(&f).unwrap().status, TakeoverStatus::Conflict);

        // 用户明确选择「强制恢复直连」后才覆盖回原值（原来没有 http.proxy → 删除）。
        let forced = restore_force(&f).unwrap();
        assert!(forced.complete);
        let current = parse(&fs::read_to_string(&f.settings).unwrap());
        assert!(current.get("http.proxy").is_none());
        assert_eq!(inspect(&f).unwrap().status, TakeoverStatus::Disabled);
    }

    #[test]
    fn user_restoring_original_value_by_hand_needs_no_write() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        fs::write(&f.settings, "{\n  \"http.proxy\": \"http://corp:8080\"\n}\n").unwrap();
        assert!(apply(&f, PROXY).unwrap());
        // 用户把托管键全部改回原值：restore 只清 journal，不产生冲突。
        edit_settings(&f, |map| {
            map.insert("http.proxy".into(), json!("http://corp:8080"));
            for key in &MANAGED_KEYS[1..] {
                map.remove(*key);
            }
        });
        let report = restore(&f).unwrap();
        assert!(report.complete);
        assert!(report.conflicts.is_empty());
        assert!(!report.restored, "nothing left to write");
        assert_eq!(inspect(&f).unwrap().status, TakeoverStatus::Disabled);
    }

    #[test]
    fn existing_user_proxy_is_saved_and_restored() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        fs::write(
            &f.settings,
            "{\"http.proxy\": \"http://corporate.example:8080\", \"http.noProxy\": [\".corp\"]}\n",
        )
        .unwrap();

        assert!(apply(&f, "http://127.0.0.1:40000").unwrap());
        assert!(restore(&f).unwrap().complete);
        let restored = parse(&fs::read_to_string(&f.settings).unwrap());
        assert_eq!(
            restored["http.proxy"],
            json!("http://corporate.example:8080")
        );
        assert_eq!(restored["http.noProxy"], json!([".corp"]));
    }

    #[test]
    fn legacy_journal_with_forced_http2_is_migrated_on_restore() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        // 模拟旧原型：原文件没有 disableHttp2；旧版把 6 个键（含 disableHttp2=true）写了进去。
        let original = "{\n  \"editor.tabSize\": 2\n}\n";
        let applied_text = "{\n  \"editor.tabSize\": 2,\n  \"http.proxy\": \"http://127.0.0.1:38471\",\n  \"http.proxyKerberosServicePrincipal\": \"http://127.0.0.1:38471\",\n  \"http.proxySupport\": \"on\",\n  \"cursor.general.disableHttp2\": true,\n  \"http.experimental.systemCertificatesV2\": true,\n  \"cursorAgentHost.remoteInferenceRoute\": \"always\"\n}\n";
        fs::write(&f.settings, applied_text).unwrap();
        let legacy_journal = json!({
            "original_text": original,
            "before": {},
            "applied": {
                "text": applied_text,
                "values": {
                    "http.proxy": "http://127.0.0.1:38471",
                    "http.proxyKerberosServicePrincipal": "http://127.0.0.1:38471",
                    "http.proxySupport": "on",
                    "cursor.general.disableHttp2": true,
                    "http.experimental.systemCertificatesV2": true,
                    "cursorAgentHost.remoteInferenceRoute": "always"
                }
            },
            "pending": null,
            "restore_original": true
        });
        fs::create_dir_all(f.journal.parent().unwrap()).unwrap();        fs::write(
            &f.journal,
            serde_json::to_string_pretty(&legacy_journal).unwrap(),
        )
        .unwrap();

        let state = inspect(&f).unwrap();
        assert_eq!(state.status, TakeoverStatus::Applied);
        assert!(state.legacy_http2_managed);

        let report = restore(&f).unwrap();
        assert!(report.complete && report.restored);
        assert!(report
            .restored_keys
            .contains(&LEGACY_HTTP2_KEY.to_string()));
        assert_eq!(fs::read_to_string(&f.settings).unwrap(), original);
    }

    #[test]
    fn legacy_journal_respects_user_changing_http2_during_takeover() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        let applied_text = "{\n  \"http.proxy\": \"http://127.0.0.1:38471\",\n  \"cursor.general.disableHttp2\": true\n}\n";
        fs::write(
            &f.settings,
            "{\n  \"http.proxy\": \"http://127.0.0.1:38471\",\n  \"cursor.general.disableHttp2\": false\n}\n",
        )
        .unwrap();
        let legacy_journal = json!({
            "original_text": null,
            "before": {},
            "applied": {
                "text": applied_text,
                "values": {
                    "http.proxy": "http://127.0.0.1:38471",
                    "cursor.general.disableHttp2": true
                }
            },
            "pending": null,
            "restore_original": true
        });
        fs::create_dir_all(f.journal.parent().unwrap()).unwrap();        fs::write(
            &f.journal,
            serde_json::to_string_pretty(&legacy_journal).unwrap(),
        )
        .unwrap();

        let state = inspect(&f).unwrap();
        assert_eq!(state.status, TakeoverStatus::Conflict);
        assert_eq!(state.conflicts, vec![LEGACY_HTTP2_KEY.to_string()]);

        // 用户已经把 disableHttp2 改成 false（自己的选择）：还原时必须保留，不能删掉或改回 true。
        let report = restore(&f).unwrap();
        assert!(!report.complete);
        assert_eq!(report.conflicts, vec![LEGACY_HTTP2_KEY.to_string()]);
        let current = parse(&fs::read_to_string(&f.settings).unwrap());
        assert_eq!(current[LEGACY_HTTP2_KEY], json!(false));
        assert!(current.get("http.proxy").is_none());
    }

    #[test]
    fn legacy_journal_restores_user_original_http2_value() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        let applied_text = "{\n  \"cursor.general.disableHttp2\": true\n}\n";
        fs::write(&f.settings, applied_text).unwrap();
        let legacy_journal = json!({
            "original_text": "{\n  \"cursor.general.disableHttp2\": false\n}\n",
            "before": { "cursor.general.disableHttp2": false },
            "applied": { "text": applied_text, "values": { "cursor.general.disableHttp2": true } },
            "pending": null,
            "restore_original": true
        });
        fs::create_dir_all(f.journal.parent().unwrap()).unwrap();        fs::write(
            &f.journal,
            serde_json::to_string_pretty(&legacy_journal).unwrap(),
        )
        .unwrap();
        let report = restore(&f).unwrap();
        assert!(report.complete);
        let current = parse(&fs::read_to_string(&f.settings).unwrap());
        assert_eq!(current[LEGACY_HTTP2_KEY], json!(false));
    }

    #[test]
    fn interrupted_write_reports_pending_and_can_retry() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        fs::create_dir_all(f.settings.parent().unwrap()).unwrap();
        fs::write(&f.settings, "{}").unwrap();
        assert!(apply(&f, PROXY).unwrap());
        // 模拟：写 settings 前崩了（journal 有 pending，文件还是旧的）。
        let mut journal: Value = serde_json::from_str(&fs::read_to_string(&f.journal).unwrap()).unwrap();
        let pending = journal["applied"].clone();
        journal["pending"] = pending;
        journal["applied"] = Value::Null;
        fs::write(&f.settings, "{}").unwrap();
        fs::create_dir_all(f.journal.parent().unwrap()).unwrap();        fs::write(&f.journal, serde_json::to_string_pretty(&journal).unwrap()).unwrap();

        let state = inspect(&f).unwrap();
        assert_eq!(state.status, TakeoverStatus::PendingRestore);
        assert!(state.pending_write);
        // 重试 apply 能接着完成。
        assert!(apply(&f, PROXY).unwrap());
        assert_eq!(status(&f).unwrap(), TakeoverStatus::Applied);
        assert!(restore(&f).unwrap().complete);
    }

    #[test]
    fn deleted_settings_file_is_reported_and_never_silently_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        assert!(apply(&f, PROXY).unwrap());
        fs::remove_file(&f.settings).unwrap();
        let state = inspect(&f).unwrap();
        assert_eq!(state.status, TakeoverStatus::Conflict);
        assert_eq!(state.conflicts, vec!["settings.json".to_string()]);
        let report = restore(&f).unwrap();
        assert!(!report.complete);
        assert!(!f.settings.exists());
    }
}