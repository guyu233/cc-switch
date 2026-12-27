//! P4 版本兼容与发布元数据：内置已验证的 Cursor 版本范围、远程刷新失败回退的
//! 本地缓存判定，以及 macOS/Linux 首发「默认兼容，待用户反馈验证」标记。
//! 版本较新只提示待验证，不阻止使用；未知版本不误报通过。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatRange {
    /// 已验证的最低版本（含）。
    pub min_verified: String,
    /// 已验证的最高版本（含）。
    pub max_verified: String,
    pub cursor_ide: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatStatus {
    Verified,
    TooOld { min_verified: String },
    NewerPending { max_verified: String },
    Unknown,
}

pub fn builtin_range() -> CompatRange {
    CompatRange {
        min_verified: "3.30.0".into(),
        max_verified: "3.36.4".into(),
        cursor_ide: "3.36.4".into(),
    }
}

/// 只解析三段数字版本；带后缀（如 -beta）按数字段比较，不认识的格式返回 None。
pub fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let core = raw.trim().split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn classify(local_version: Option<&str>, range: &CompatRange) -> CompatStatus {
    let Some(local) = local_version.and_then(parse_version) else {
        return CompatStatus::Unknown;
    };
    let Some(min) = parse_version(&range.min_verified) else {
        return CompatStatus::Unknown;
    };
    let Some(max) = parse_version(&range.max_verified) else {
        return CompatStatus::Unknown;
    };
    if local < min {
        CompatStatus::TooOld { min_verified: range.min_verified.clone() }
    } else if local > max {
        CompatStatus::NewerPending { max_verified: range.max_verified.clone() }
    } else {
        CompatStatus::Verified
    }
}

/// 远程兼容配置缓存：带签名校验；刷新失败时回退到上次成功缓存，再退回内置范围。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatCache {
    pub range: CompatRange,
    pub signature: String,
    pub fetched_at: u64,
}

pub fn refresh(
    remote: Result<(CompatRange, String), String>,
    cached: Option<CompatCache>,
    verify_signature: impl Fn(&str) -> bool,
) -> (CompatRange, &'static str) {
    if let Ok((range, signature)) = remote {
        if verify_signature(&signature) {
            return (range, "remote");
        }
    }
    if let Some(cache) = cached {
        return (cache.range, "cache");
    }
    (builtin_range(), "builtin")
}

/// macOS/Linux 首发标记；Windows 为第二阶段唯一硬性真机平台，不适用该标记。
pub fn launch_status(platform: &str) -> &'static str {
    match platform {
        "windows" => "primary_verification_target",
        "macos" | "linux" => "default_compatible_pending_user_feedback",
        _ => "unknown_platform",
    }
}

/// 自动更新默认读取用户现值：本地路由只观察，不修改自动更新开关。
pub fn preserve_auto_update(current: Option<bool>) -> Option<bool> {
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_classification() {
        let range = builtin_range();
        assert_eq!(classify(Some("3.36.4"), &range), CompatStatus::Verified);
        assert_eq!(
            classify(Some("3.20.0"), &range),
            CompatStatus::TooOld { min_verified: "3.30.0".into() }
        );
        assert_eq!(
            classify(Some("3.40.0"), &range),
            CompatStatus::NewerPending { max_verified: "3.36.4".into() }
        );
        assert_eq!(classify(Some("dev"), &range), CompatStatus::Unknown);
        assert_eq!(classify(None, &range), CompatStatus::Unknown);
        assert_eq!(parse_version("3.36.4-beta.1"), Some((3, 36, 4)));
    }

    #[test]
    fn refresh_falls_back_from_remote_to_cache_to_builtin() {
        let cached = CompatCache {
            range: CompatRange {
                min_verified: "3.0.0".into(),
                max_verified: "3.50.0".into(),
                cursor_ide: "3.50.0".into(),
            },
            signature: "sig".into(),
            fetched_at: 1,
        };
        let (range, source) = refresh(
            Ok((builtin_range(), "bad".into())),
            Some(cached.clone()),
            |sig| sig == "good",
        );
        assert_eq!(source, "cache");
        assert_eq!(range.max_verified, "3.50.0");
        let (range, source) = refresh(Err("offline".into()), None, |_| true);
        assert_eq!(source, "builtin");
        assert_eq!(range, builtin_range());
        let (_, source) = refresh(Ok((builtin_range(), "good".into())), Some(cached), |s| s == "good");
        assert_eq!(source, "remote");
    }

    #[test]
    fn launch_flags_and_auto_update_preservation() {
        assert_eq!(launch_status("macos"), "default_compatible_pending_user_feedback");
        assert_eq!(launch_status("linux"), "default_compatible_pending_user_feedback");
        assert_eq!(launch_status("windows"), "primary_verification_target");
        assert_eq!(preserve_auto_update(Some(true)), Some(true));
        assert_eq!(preserve_auto_update(Some(false)), Some(false));
        assert_eq!(preserve_auto_update(None), None);
    }
}