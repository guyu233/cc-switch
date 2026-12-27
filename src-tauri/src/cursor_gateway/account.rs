//! Cursor 本地账号状态注入（Q11 选项 B）。
//!
//! 两条互相独立的路径：
//! 1. **本地库注入**：向 `Cursor/User/globalStorage/state.vscdb` 的 `ItemTable` 写入
//!    一组 `cursorAuth/*` 键，让未登录的客户端呈现「已登录 + ultra/active」。
//!    仅在 accessToken 缺失、为空或等于本机虚拟 token 时写入；真实账号登录态**逐字节不动**。
//! 2. **响应层**：由 `server::router` 对账号/用量/Stripe 接口返回本地档案（见 `account_response.rs`）。
//!
//! 工程约束（对应 docs/cursor-account-state-injection-zh.md 第 8 节）：
//! - 隔离：测试与隔离环境用显式路径，绝不解析真实用户目录；
//! - 条件注入：读判定与写入在同一事务（BEGIN IMMEDIATE）内完成；
//! - 可还原：写入前做文件级快照并把原值写入 journal，停用/卸载/崩溃恢复都走还原；
//! - 默认关闭：独立开关默认 `false`，只有显式开启且接管运行时才注入；
//! - 日志脱敏：只记录键名，不记录 token 值。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::AppError;

pub const EMAIL: &str = "cursor@ai.com";
pub const SIGN_UP_TYPE: &str = "Google";
pub const SUBJECT: &str = "cursor-local-user";
pub const MEMBERSHIP_TYPE: &str = "ultra";
pub const SUBSCRIPTION_STATUS: &str = "active";

/// 注入的全部键，顺序固定，便于逐键比对与日志。
pub const AUTH_KEYS: [&str; 7] = [
    "cursorAuth/accessToken",
    "cursorAuth/refreshToken",
    "cursorAuth/cachedEmail",
    "cursorAuth/cachedSignUpType",
    "cursorAuth/stripeMembershipAuthId",
    "cursorAuth/stripeMembershipType",
    "cursorAuth/stripeSubscriptionStatus",
];

const ACCESS_TOKEN_KEY: &str = "cursorAuth/accessToken";
const ITEM_TABLE_DDL: &str =
    "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)";
const BUSY_TIMEOUT_MS: u32 = 2000;
pub const ACCOUNT_SETTINGS_RELATIVE_PATH: &str = "cursor-gateway/account-settings.json";
pub const ACCOUNT_JOURNAL_RELATIVE_PATH: &str = "cursor-gateway/account-journal.json";

/// 虚拟 token：确定性假 JWT，无随机数、无密钥。
///
/// `header.payload.<字面量 subject>`，第三段不是 HMAC 签名，只在本地代理的字符串比对
/// 中有意义；发往 Cursor 官方必然鉴权失败。`exp` 固定为 2099-01-01，实际不设过期。
pub fn local_token() -> String {
    const HEADER: &str = r#"{"alg":"HS256","typ":"JWT"}"#;
    let payload = format!(
        r#"{{"sub":"{SUBJECT}","email":"{EMAIL}","type":"session","iss":"cursor-client","scope":"openid profile email","exp":4070908800}}"#
    );
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    format!(
        "{}.{}.{}",
        engine.encode(HEADER),
        engine.encode(payload),
        SUBJECT
    )
}

/// `Authorization` 头是否为本机虚拟 token（区分大小写比对，只认完全相等）。
pub fn is_local_authorization(authorization: &str) -> bool {
    authorization
        .strip_prefix("Bearer ")
        .is_some_and(|token| token == local_token())
}

/// 客户端状态库路径。平台不支持时返回错误，由调用方决定是否跳过。
pub fn state_db_path() -> Result<PathBuf, AppError> {
    let home = dirs::home_dir()
        .ok_or_else(|| AppError::Config("无法解析用户主目录，无法定位 Cursor 状态库".into()))?;
    match std::env::consts::OS {
        "macos" => Ok(home.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb")),
        "windows" => Ok(std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Cursor/User/globalStorage/state.vscdb")),
        "linux" => Ok(std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Cursor/User/globalStorage/state.vscdb")),
        platform => Err(AppError::Config(format!(
            "当前平台 {platform} 不支持 Cursor 账号状态注入"
        ))),
    }
}

/// 注入结果。`skipped` 表示检测到真实登录态、没有写入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InjectOutcome {
    Injected,
    Reinjected,
    SkippedRealAccount,
}

impl InjectOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            InjectOutcome::Injected => "injected",
            InjectOutcome::Reinjected => "reinjected",
            InjectOutcome::SkippedRealAccount => "skipped_real_account",
        }
    }
}

/// journal 里记录的单个键的原值。`None` 表示该键原本不存在。
pub type Snapshot = BTreeMap<String, Option<String>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Journal {
    /// 目标库的绝对路径，用于校验 journal 与当前平台/用户匹配。
    pub target: String,
    /// 写入时间（RFC 3339）。
    pub written_at: String,
    /// 每个键在注入前的原值；缺失 = 原本不存在。
    pub original: Snapshot,
    /// 本次写入的值，用于三路比较（原值 / 最后写入值 / 现值）。
    pub applied: Snapshot,
    /// 写入前目标文件的 SHA-256（文件级快照摘要）。
    #[serde(default)]
    pub file_sha256_before: Option<String>,
    /// 文件级快照路径（成功还原后删除）。
    #[serde(default)]
    pub backup_path: Option<String>,
}

/// journal 固定落在应用数据目录，与 Cursor 自己的文件分开。
pub fn journal_path(data_dir: &Path) -> PathBuf {
    data_dir.join(ACCOUNT_JOURNAL_RELATIVE_PATH)
}

fn io_error(path: &Path, source: std::io::Error) -> AppError {
    AppError::Io {
        path: path.display().to_string(),
        source,
    }
}

pub fn read_journal(path: &Path) -> Result<Option<Journal>, AppError> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| AppError::Config(format!("解析 Cursor 账号 journal 失败：{error}"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(path, error)),
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
    }
    let unique = format!(
        "{}-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("main").len(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let tmp = path.with_extension(format!("tmp-{unique}"));
    std::fs::write(&tmp, bytes).map_err(|error| io_error(&tmp, error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|error| io_error(path, error))?;
    Ok(())
}

fn write_journal_at(path: &Path, journal: &Journal) -> Result<(), AppError> {
    let bytes = serde_json::to_vec_pretty(journal)
        .map_err(|error| AppError::Config(format!("序列化 Cursor 账号 journal 失败：{error}")))?;
    write_private_file(path, &bytes)
}

// ---- 独立开关（默认关闭） ----

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountSettingsFile {
    #[serde(default)]
    enabled: bool,
}

pub fn settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join(ACCOUNT_SETTINGS_RELATIVE_PATH)
}

/// 账号状态模拟默认关闭；文件不存在/损坏都按关闭处理。
pub fn is_enabled(data_dir: &Path) -> bool {
    std::fs::read_to_string(settings_path(data_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<AccountSettingsFile>(&text).ok())
        .is_some_and(|settings| settings.enabled)
}

pub fn set_enabled(data_dir: &Path, enabled: bool) -> Result<(), AppError> {
    let settings = AccountSettingsFile { enabled };
    let bytes = serde_json::to_vec_pretty(&settings)
        .map_err(|error| AppError::Config(format!("序列化账号模拟开关失败：{error}")))?;
    write_private_file(&settings_path(data_dir), &bytes)?;
    log::info!("[CursorAccount] simulation_enabled={enabled}");
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn open(path: &Path) -> Result<Connection, AppError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
    }
    let connection = Connection::open(path)?;
    connection.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS as u64))?;
    connection.execute(ITEM_TABLE_DDL, [])?;
    Ok(connection)
}

fn read_value(connection: &Connection, key: &str) -> Result<Option<String>, AppError> {
    let value = connection
        .query_row(
            "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(value)
}

fn read_snapshot(connection: &Connection) -> Result<Snapshot, AppError> {
    let mut snapshot = Snapshot::new();
    for key in AUTH_KEYS {
        snapshot.insert(key.to_string(), read_value(connection, key)?);
    }
    Ok(snapshot)
}

fn applied_snapshot() -> Snapshot {
    let token = local_token();
    let mut applied = Snapshot::new();
    for key in AUTH_KEYS {
        let value = match key {
            ACCESS_TOKEN_KEY | "cursorAuth/refreshToken" => token.clone(),
            "cursorAuth/cachedEmail" => EMAIL.to_string(),
            "cursorAuth/cachedSignUpType" => SIGN_UP_TYPE.to_string(),
            "cursorAuth/stripeMembershipAuthId" => SUBJECT.to_string(),
            "cursorAuth/stripeMembershipType" => MEMBERSHIP_TYPE.to_string(),
            "cursorAuth/stripeSubscriptionStatus" => SUBSCRIPTION_STATUS.to_string(),
            _ => unreachable!("AUTH_KEYS 与 applied_snapshot 必须同步维护"),
        };
        applied.insert(key.to_string(), Some(value));
    }
    applied
}

/// 判断当前库里的登录态是否允许注入。
///
/// 只有三种情况允许写：键不存在、值为空/纯空白、值恰好等于本机虚拟 token。
/// 其余（真实登录态）一律跳过，保证「与官方账号并存」。
fn allows_injection(current: Option<&String>) -> bool {
    match current {
        None => true,
        Some(value) => {
            let trimmed = value.trim();
            trimmed.is_empty() || trimmed == local_token()
        }
    }
}

/// 合并首次注入前的原值：若上次 journal 仍在且当前值仍等于上次写入值，
/// 沿用旧原值，避免重复注入把「最初不存在」覆盖成虚拟 token。
fn merge_original(previous: Option<&Journal>, target: &Path, current: &Snapshot) -> Snapshot {
    let Some(previous) = previous.filter(|journal| Path::new(&journal.target) == target) else {
        return current.clone();
    };
    let mut merged = Snapshot::new();
    for key in AUTH_KEYS {
        let now = current.get(key).cloned().flatten();
        let applied_before = previous.applied.get(key).cloned().flatten();
        let original_before = previous.original.get(key).cloned().flatten();
        let value = if now == applied_before {
            original_before
        } else {
            now
        };
        merged.insert(key.to_string(), value);
    }
    merged
}

/// 条件注入。读判定、写 journal 与写入在同一数据库连接/事务内完成。
///
/// `target` 为 `state.vscdb` 路径；`journal_file` 为 journal 落点。
/// 目标库不存在时创建父目录与库（与 Cursor 首次启动的形态一致）。
pub fn inject_at(target: &Path, journal_file: &Path) -> Result<InjectOutcome, AppError> {
    let existed = target.exists();
    let mut connection = open(target)?;
    let mut transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current_token = read_value(&transaction, ACCESS_TOKEN_KEY)?;
    if !allows_injection(current_token.as_ref()) {
        log::info!("[CursorAccount] skipped injection: real account token present");
        return Ok(InjectOutcome::SkippedRealAccount);
    }
    let current = read_snapshot(&transaction)?;
    let previous = read_journal(journal_file).ok().flatten();
    let original = merge_original(previous.as_ref(), target, &current);
    let applied = applied_snapshot();
    // 库里已是本机虚拟 token（上次注入留下的，即使 journal 丢失/被清理）也算重新注入；
    // journal 指向同一目标库时同样保留原值后重写。
    let reinjected = current_token
        .as_deref()
        .is_some_and(|token| token.trim() == local_token())
        || previous
            .as_ref()
            .is_some_and(|journal| journal.target == target.to_string_lossy());

    // 写入前文件级快照（尽力而为；只在库文件原本存在时生成）。
    let mut file_sha256_before = None;
    let mut backup_path = None;
    if existed {
        if let Ok(bytes) = std::fs::read(target) {
            file_sha256_before = Some(sha256_hex(&bytes));
            let backup_dir = journal_file
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("account-backups");
            if std::fs::create_dir_all(&backup_dir).is_ok() {
                let backup = backup_dir.join(format!(
                    "state-{}.vscdb",
                    chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
                ));
                if std::fs::write(&backup, &bytes).is_ok() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(
                            &backup,
                            std::fs::Permissions::from_mode(0o600),
                        );
                    }
                    backup_path = Some(backup.to_string_lossy().to_string());
                }
            }
        }
    }
    let journal = Journal {
        target: target.to_string_lossy().to_string(),
        written_at: chrono::Utc::now().to_rfc3339(),
        original,
        applied: applied.clone(),
        file_sha256_before,
        backup_path,
    };
    // 先落 journal 再改库：中途崩溃时至少能按 journal 还原。
    write_journal_at(journal_file, &journal)?;
    {
        let mut statement = transaction
            .prepare("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?1, ?2)")?;
        for (key, value) in &applied {
            statement.execute(params![key, value])?;
        }
    }
    transaction.commit()?;
    log::info!(
        "[CursorAccount] injected keys={} target={} reinjected={}",
        AUTH_KEYS.len(),
        if existed { "existing-db" } else { "created-db" },
        reinjected
    );
    Ok(if reinjected {
        InjectOutcome::Reinjected
    } else {
        InjectOutcome::Injected
    })
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreReport {
    pub restored: bool,
    /// journal 不存在或目标库不存在时说明原因。
    pub note: Option<String>,
    /// 现值既不是原值也不是我们写入的值：保留用户值，逐键报告。
    pub conflicts: Vec<String>,
    pub restored_keys: Vec<String>,
}

fn cleanup_after_restore(journal_file: &Path, journal: &Journal) {
    let _ = std::fs::remove_file(journal_file);
    if let Some(backup) = &journal.backup_path {
        let _ = std::fs::remove_file(backup);
    }
}

/// 按 journal 三路比较还原。
///
/// - 现值 == 我们写入的值 → 写回原值（原来不存在则删除该行）；
/// - 现值 == 原值 → 无需动作；
/// - 其他 → 用户自己改过，保留现值并记入 conflicts。
pub fn restore_at(journal_file: &Path) -> Result<RestoreReport, AppError> {
    restore_impl(journal_file, false)
}

/// 用户明确确认的强制还原：把 journal 记录的全部键写回原值（覆盖期间外部修改）。
pub fn restore_force_at(journal_file: &Path) -> Result<RestoreReport, AppError> {
    restore_impl(journal_file, true)
}

fn restore_impl(journal_file: &Path, force: bool) -> Result<RestoreReport, AppError> {
    let Some(journal) = read_journal(journal_file)? else {
        return Ok(RestoreReport {
            restored: false,
            note: Some("没有待还原的账号 journal".into()),
            ..Default::default()
        });
    };
    let target = PathBuf::from(&journal.target);
    if !target.exists() {
        cleanup_after_restore(journal_file, &journal);
        return Ok(RestoreReport {
            restored: false,
            note: Some("状态库已不存在，已清理账号 journal".into()),
            ..Default::default()
        });
    }
    let mut connection = open(&target)?;
    let mut transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut conflicts = Vec::new();
    let mut restored_keys = Vec::new();
    for key in AUTH_KEYS {
        let current = read_value(&transaction, key)?;
        let original = journal.original.get(key).cloned().flatten();
        let applied = journal.applied.get(key).cloned().flatten();
        let matches_applied = current == applied;
        let matches_original = current == original;
        if matches_original {
            continue;
        }
        if !force && !matches_applied {
            conflicts.push(key.to_string());
            continue;
        }
        match original {
            Some(value) => {
                transaction.execute(
                    "INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?1, ?2)",
                    params![key, value],
                )?;
            }
            None => {
                transaction.execute("DELETE FROM ItemTable WHERE key = ?1", params![key])?;
            }
        }
        restored_keys.push(key.to_string());
    }
    transaction.commit()?;
    if conflicts.is_empty() {
        cleanup_after_restore(journal_file, &journal);
    }
    log::info!(
        "[CursorAccount] restore force={} restored_keys={:?} conflicts={:?}",
        force,
        restored_keys,
        conflicts
    );
    Ok(RestoreReport {
        restored: !restored_keys.is_empty(),
        note: None,
        conflicts,
        restored_keys,
    })
}

/// 只读状态：是否已注入、库里是否是虚拟账号、journal 是否待还原。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountState {
    /// 独立开关（默认关闭）。
    pub enabled: bool,
    pub db_path: String,
    pub db_exists: bool,
    pub injected: bool,
    pub local_token_present: bool,
    pub real_account_present: bool,
    pub journal_pending: bool,
    pub journal_conflicts: Vec<String>,
}

pub fn inspect_at(target: &Path, journal_file: &Path) -> Result<AccountState, AppError> {
    let journal = read_journal(journal_file)?;
    let db_exists = target.exists();
    let mut injected = false;
    let mut real_account = false;
    let mut conflicts = Vec::new();
    if db_exists {
        let connection = Connection::open_with_flags(target, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS as u64))?;
        let read = |key: &str| read_value(&connection, key).ok().flatten();
        let current = read(ACCESS_TOKEN_KEY);
        let membership = read("cursorAuth/stripeMembershipType");
        let is_local = current
            .as_ref()
            .is_some_and(|value| value.trim() == local_token());
        let is_real = current
            .as_ref()
            .is_some_and(|value| !value.trim().is_empty() && value.trim() != local_token());
        let ultra = membership
            .as_ref()
            .is_some_and(|value| value.eq_ignore_ascii_case(MEMBERSHIP_TYPE));
        injected = is_local && ultra;
        real_account = is_real;
        if let Some(journal) = &journal {
            for key in AUTH_KEYS {
                let now = read(key);
                let original = journal.original.get(key).cloned().flatten();
                let applied = journal.applied.get(key).cloned().flatten();
                if now != original && now != applied {
                    conflicts.push(key.to_string());
                }
            }
        }
    }
    Ok(AccountState {
        enabled: false,
        db_path: target.to_string_lossy().to_string(),
        db_exists,
        injected,
        local_token_present: injected,
        real_account_present: real_account,
        journal_pending: journal.is_some(),
        journal_conflicts: conflicts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn memory_db(token: Option<&str>) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute(ITEM_TABLE_DDL, []).unwrap();
        if let Some(token) = token {
            connection
                .execute(
                    "INSERT INTO ItemTable(key, value) VALUES(?1, ?2)",
                    params![ACCESS_TOKEN_KEY, token],
                )
                .unwrap();
        }
        connection
    }

    fn db_with_token(path: &Path, token: Option<&str>) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let connection = Connection::open(path).unwrap();
        connection.execute(ITEM_TABLE_DDL, []).unwrap();
        if let Some(token) = token {
            connection
                .execute(
                    "INSERT INTO ItemTable(key, value) VALUES(?1, ?2)",
                    params![ACCESS_TOKEN_KEY, token],
                )
                .unwrap();
        }
    }

    fn values(path: &Path) -> Snapshot {
        let connection = Connection::open(path).unwrap();
        read_snapshot(&connection).unwrap()
    }

    #[test]
    fn local_token_is_deterministic_and_matches_spec_shape() {
        let token = local_token();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[2], SUBJECT);
        assert_eq!(local_token(), token);
        assert!(is_local_authorization(&format!("Bearer {token}")));
        assert!(!is_local_authorization(&format!("Bearer {token}x")));
    }

    #[test]
    fn injection_conditions_cover_missing_empty_local_and_real() {
        // 1. 不存在
        let dir = tempdir().unwrap();
        let db = dir.path().join("Cursor/User/globalStorage/state.vscdb");
        let journal = dir.path().join("data/account-journal.json");
        assert_eq!(inject_at(&db, &journal).unwrap(), InjectOutcome::Injected);
        assert_eq!(
            values(&db)[ACCESS_TOKEN_KEY].as_deref(),
            Some(local_token().as_str())
        );
        assert!(journal.exists());
        let report = restore_at(&journal).unwrap();
        assert!(report.conflicts.is_empty());
        assert_eq!(report.restored_keys.len(), AUTH_KEYS.len());
        assert!(!values(&db)[ACCESS_TOKEN_KEY].is_some());
        assert!(!journal.exists());

        // 2. 空值
        let db = dir.path().join("empty.vscdb");
        db_with_token(&db, Some("   "));
        assert_eq!(inject_at(&db, &journal).unwrap(), InjectOutcome::Injected);
        assert_eq!(
            values(&db)[ACCESS_TOKEN_KEY].as_deref(),
            Some(local_token().as_str())
        );
        restore_force_at(&journal).unwrap();

        // 3. 等于虚拟 token（重复注入修复）
        let db = dir.path().join("local.vscdb");
        db_with_token(&db, Some(&local_token()));
        assert_eq!(inject_at(&db, &journal).unwrap(), InjectOutcome::Reinjected);
        restore_at(&journal).unwrap();

        // 4. 真实 token：逐键零改动
        let db = dir.path().join("real.vscdb");
        db_with_token(&db, Some("real-official-token"));
        let before = values(&db);
        let bytes_before = std::fs::read(&db).unwrap();
        assert_eq!(
            inject_at(&db, &journal).unwrap(),
            InjectOutcome::SkippedRealAccount
        );
        assert_eq!(values(&db), before);
        assert_eq!(std::fs::read(&db).unwrap(), bytes_before);
        assert!(!journal.exists());
    }

    #[test]
    fn first_original_values_survive_reinjection() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("state.vscdb");
        let journal = dir.path().join("account-journal.json");
        db_with_token(&db, None);
        inject_at(&db, &journal).unwrap();
        let first = read_journal(&journal).unwrap().unwrap();
        assert!(first.original[ACCESS_TOKEN_KEY].is_none());
        // 模拟客户端改写会员字段后重复注入：原值不能被虚拟 token 覆盖。
        inject_at(&db, &journal).unwrap();
        let second = read_journal(&journal).unwrap().unwrap();
        assert!(second.original[ACCESS_TOKEN_KEY].is_none());
        assert!(second.backup_path.is_some());
        assert_eq!(second.file_sha256_before.as_ref().unwrap().len(), 64);
        let report = restore_at(&journal).unwrap();
        assert!(report.conflicts.is_empty());
        assert!(!values(&db)[ACCESS_TOKEN_KEY].is_some());
        // 清理后备份文件也已删除
        assert!(!Path::new(second.backup_path.as_ref().unwrap()).exists());
    }

    #[test]
    fn restore_reports_conflict_and_force_overrides() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("state.vscdb");
        let journal = dir.path().join("account-journal.json");
        db_with_token(&db, None);
        inject_at(&db, &journal).unwrap();
        // 用户/客户端改动其中一个键
        {
            let connection = Connection::open(&db).unwrap();
            connection
                .execute(
                    "UPDATE ItemTable SET value = ?1 WHERE key = ?2",
                    params!["user@example.com", "cursorAuth/cachedEmail"],
                )
                .unwrap();
        }
        let report = restore_at(&journal).unwrap();
        assert_eq!(report.conflicts, vec!["cursorAuth/cachedEmail"]);
        assert!(journal.exists());
        assert_eq!(
            values(&db)["cursorAuth/cachedEmail"].as_deref(),
            Some("user@example.com")
        );
        // 冲突时已还原的其它键不再重复写入；强制还原覆盖冲突键
        let forced = restore_force_at(&journal).unwrap();
        assert!(forced.conflicts.is_empty());
        assert!(!journal.exists());
        assert!(values(&db)["cursorAuth/cachedEmail"].is_none());
    }

    #[test]
    fn crash_recovery_consumes_leftover_journal_idempotently() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("state.vscdb");
        let journal = dir.path().join("account-journal.json");
        db_with_token(&db, Some(""));
        inject_at(&db, &journal).unwrap();
        // 模拟崩溃：journal 保留，重启后调用 restore_at 自动处理。
        assert!(journal.exists());
        let first = restore_at(&journal).unwrap();
        assert!(first.restored);
        assert!(!journal.exists());
        let second = restore_at(&journal).unwrap();
        assert!(!second.restored);
        assert!(second.note.is_some());
        assert_eq!(values(&db)[ACCESS_TOKEN_KEY].as_deref(), Some(""));
    }

    #[test]
    fn concurrent_injections_serialize_without_corruption() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("state.vscdb");
        let journal = dir.path().join("account-journal.json");
        db_with_token(&db, None);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let db = db.clone();
            let journal = journal.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                inject_at(&db, &journal).unwrap()
            }));
        }
        for handle in handles {
            let outcome = handle.join().unwrap();
            assert!(matches!(
                outcome,
                InjectOutcome::Injected | InjectOutcome::Reinjected
            ));
        }
        let report = restore_at(&journal).unwrap();
        assert!(report.conflicts.is_empty());
        assert!(values(&db)[ACCESS_TOKEN_KEY].is_none());
    }

    #[test]
    fn switch_defaults_off_and_persists() {
        let dir = tempdir().unwrap();
        assert!(!is_enabled(dir.path()));
        set_enabled(dir.path(), true).unwrap();
        assert!(is_enabled(dir.path()));
        let state = inspect_at(&dir.path().join("missing.vscdb"), &journal_path(dir.path())).unwrap();
        assert!(!state.db_exists);
        assert!(!state.journal_pending);
        set_enabled(dir.path(), false).unwrap();
        assert!(!is_enabled(dir.path()));
    }
}
