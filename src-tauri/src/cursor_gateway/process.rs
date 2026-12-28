//! 检测并重启本机 Cursor 客户端。
//!
//! 仅在用户明确同意后由前端调用；不读写 Cursor 状态库，也不改动任何配置。
//! 重启流程尽量先请求正常退出，超时后才强制结束，避免直接丢失编辑器会话。

use std::path::PathBuf;
use std::time::Duration;

use tokio::process::Command;

use crate::error::AppError;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

/// 当前平台是否检测到 Cursor 正在运行。
pub async fn is_cursor_running() -> bool {
    is_platform_cursor_running().await
}

/// 请求 Cursor 退出并重新启动；返回时新进程已成功拉起。
pub async fn restart_cursor() -> Result<(), AppError> {
    restart_platform_cursor().await
}

/// 运行中进程探测到的路径可能带引号/空白；空串视为未探测到。
#[cfg(any(target_os = "windows", test))]
fn normalize_detected_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

#[cfg(any(target_os = "windows", test))]
fn first_existing_executable(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|path| path.is_file())
}

#[cfg(target_os = "windows")]
const CURSOR_IMAGE: &str = "Cursor.exe";

#[cfg(target_os = "windows")]
async fn is_windows_image_running(image: &str) -> bool {
    let mut list = Command::new("tasklist");
    hide_console(&mut list);
    let Ok(output) = list
        .args(["/FI", &format!("IMAGENAME eq {image}"), "/NH", "/FO", "CSV"])
        .output()
        .await
    else {
        return false;
    };
    output.status.success()
        && String::from_utf8_lossy(&output.stdout)
            .to_ascii_lowercase()
            .contains(&image.to_ascii_lowercase())
}

#[cfg(target_os = "windows")]
async fn is_platform_cursor_running() -> bool {
    is_windows_image_running(CURSOR_IMAGE).await
}

#[cfg(target_os = "windows")]
fn windows_cursor_candidates(running_path: Option<String>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = running_path.as_deref().and_then(normalize_detected_path) {
        candidates.push(path);
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let root = PathBuf::from(local_app_data);
        candidates.push(root.join("Programs").join("cursor").join(CURSOR_IMAGE));
    }
    for root_var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(root_var) {
            candidates.push(
                PathBuf::from(root)
                    .join("Cursor")
                    .join(CURSOR_IMAGE),
            );
        }
    }
    candidates
}

#[cfg(target_os = "windows")]
async fn detect_running_windows_cursor_path() -> Option<String> {
    let mut command = Command::new("powershell");
    hide_console(&mut command);
    let output = command
        .args([
            "-NoProfile",
            "-Command",
            "(Get-Process -Name 'Cursor' -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Path)",
        ])
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

#[cfg(target_os = "windows")]
async fn wait_for_windows_cursor_exit(timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if !is_windows_image_running(CURSOR_IMAGE).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    !is_windows_image_running(CURSOR_IMAGE).await
}

#[cfg(target_os = "windows")]
async fn terminate_windows_cursor(force: bool) -> Result<(), AppError> {
    let mut kill = Command::new("taskkill");
    hide_console(&mut kill);
    let mut args = vec!["/T", "/IM", CURSOR_IMAGE];
    if force {
        args.insert(0, "/F");
    }
    let status = kill
        .args(&args)
        .status()
        .await
        .map_err(|error| AppError::Config(format!("结束 Cursor 进程失败：{error}")))?;
    if status.success() || status.code() == Some(128) {
        // 128：进程已经不存在（并发退出），按已退出处理。
        return Ok(());
    }
    if !force && !is_windows_image_running(CURSOR_IMAGE).await {
        return Ok(());
    }
    Err(AppError::Config(format!(
        "结束 Cursor 进程失败（退出码 {:?}）",
        status.code()
    )))
}

#[cfg(target_os = "windows")]
async fn restart_platform_cursor() -> Result<(), AppError> {
    let running_path = detect_running_windows_cursor_path().await;
    if is_windows_image_running(CURSOR_IMAGE).await {
        // 先请求正常关闭，给 Cursor 保存窗口与工作区的时间；超时再强制结束。
        let _ = terminate_windows_cursor(false).await;
        if !wait_for_windows_cursor_exit(Duration::from_secs(3)).await {
            terminate_windows_cursor(true).await?;
            if !wait_for_windows_cursor_exit(Duration::from_secs(3)).await {
                return Err(AppError::Config(
                    "Cursor 未能在超时内完全退出，请先手动退出后再尝试重启".into(),
                ));
            }
        }
        tokio::time::sleep(Duration::from_millis(600)).await;
    }

    let executable = first_existing_executable(windows_cursor_candidates(running_path))
        .ok_or_else(|| AppError::Config("找不到 Cursor 可执行文件，无法重新启动".into()))?;
    let mut spawn = Command::new(&executable);
    hide_console(&mut spawn);
    spawn
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| {
            AppError::Config(format!(
                "无法重新启动 Cursor（{}）：{error}",
                executable.display()
            ))
        })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn is_unix_process_running(name: &str) -> bool {
    Command::new("pgrep")
        .args(["-x", name])
        .status()
        .await
        .is_ok_and(|status| status.success())
}

#[cfg(target_os = "macos")]
fn macos_app_tree_pattern() -> &'static str {
    "/Cursor\\.app/Contents/(MacOS|Frameworks)/"
}

#[cfg(target_os = "macos")]
async fn is_platform_cursor_running() -> bool {
    if is_unix_process_running("Cursor").await {
        return true;
    }
    Command::new("pgrep")
        .args(["-f", macos_app_tree_pattern()])
        .status()
        .await
        .is_ok_and(|status| status.success())
}

#[cfg(target_os = "macos")]
async fn wait_for_macos_cursor_exit(timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if !is_platform_cursor_running().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    !is_platform_cursor_running().await
}

#[cfg(target_os = "macos")]
async fn terminate_macos_cursor(force: bool) -> Result<(), AppError> {
    let mut command = Command::new("pkill");
    if force {
        command.arg("-9");
    } else {
        command.arg("-TERM");
    }
    let status = command
        .args(["-x", "Cursor"])
        .status()
        .await
        .map_err(|error| AppError::Config(format!("结束 Cursor 进程失败：{error}")))?;
    if status.success() || status.code() == Some(1) {
        Ok(())
    } else {
        Err(AppError::Config(format!(
            "结束 Cursor 进程失败（退出码 {:?}）",
            status.code()
        )))
    }
}

#[cfg(target_os = "macos")]
async fn restart_platform_cursor() -> Result<(), AppError> {
    if is_platform_cursor_running().await {
        // 1. 先尝试 AppleScript 优雅退出；没有 Automation 权限时直接走 SIGTERM。
        let mut apple_quit = Command::new("osascript");
        apple_quit
            .args(["-e", "tell application \"Cursor\" to quit"])
            .kill_on_drop(true);
        let apple_quit_ok = tokio::time::timeout(Duration::from_secs(3), apple_quit.status())
            .await
            .ok()
            .and_then(|result| result.ok())
            .is_some_and(|status| status.success());
        let exited = if apple_quit_ok {
            wait_for_macos_cursor_exit(Duration::from_secs(6)).await
        } else {
            !is_platform_cursor_running().await
        };
        if !exited {
            let _ = terminate_macos_cursor(false).await;
            if !wait_for_macos_cursor_exit(Duration::from_secs(4)).await {
                let _ = terminate_macos_cursor(true).await;
                if !wait_for_macos_cursor_exit(Duration::from_secs(3)).await {
                    return Err(AppError::Config(
                        "Cursor 未能在超时内完全退出，请先手动退出后再尝试重启".into(),
                    ));
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let launched = Command::new("open")
        .args(["-a", "Cursor"])
        .status()
        .await
        .map_err(|error| AppError::Config(format!("无法重新启动 Cursor：{error}")))?;
    if launched.success() {
        Ok(())
    } else {
        Err(AppError::Config("无法重新启动 Cursor".into()))
    }
}

#[cfg(target_os = "linux")]
const LINUX_PROCESS_NAMES: [&str; 2] = ["cursor", "Cursor"];

#[cfg(target_os = "linux")]
async fn is_platform_cursor_running() -> bool {
    for name in LINUX_PROCESS_NAMES {
        if is_unix_process_running(name).await {
            return true;
        }
    }
    false
}

#[cfg(target_os = "linux")]
async fn wait_for_unix_exit(name: &str, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if !is_unix_process_running(name).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    !is_unix_process_running(name).await
}

#[cfg(target_os = "linux")]
async fn terminate_unix_process(name: &str, force: bool) -> Result<(), AppError> {
    let mut command = Command::new("pkill");
    if force {
        command.arg("-9");
    } else {
        command.arg("-TERM");
    }
    let status = command
        .args(["-x", name])
        .status()
        .await
        .map_err(|error| AppError::Config(format!("结束 Cursor 进程失败：{error}")))?;
    if status.success() || status.code() == Some(1) {
        Ok(())
    } else {
        Err(AppError::Config(format!(
            "结束 Cursor 进程失败（退出码 {:?}）",
            status.code()
        )))
    }
}

#[cfg(target_os = "linux")]
async fn restart_platform_cursor() -> Result<(), AppError> {
    let mut had_running = false;
    for name in LINUX_PROCESS_NAMES {
        if !is_unix_process_running(name).await {
            continue;
        }
        had_running = true;
        let _ = terminate_unix_process(name, false).await;
        if !wait_for_unix_exit(name, Duration::from_secs(5)).await {
            terminate_unix_process(name, true).await?;
            if !wait_for_unix_exit(name, Duration::from_secs(3)).await {
                return Err(AppError::Config(format!(
                    "Cursor({name}) 未能在超时内完全退出，请先手动退出后再尝试重启"
                )));
            }
        }
    }
    if had_running {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Command::new("cursor")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| AppError::Config(format!("无法重新启动 Cursor：{error}")))
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
async fn is_platform_cursor_running() -> bool {
    false
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
async fn restart_platform_cursor() -> Result<(), AppError> {
    Err(AppError::Config(format!(
        "当前平台不支持重启 Cursor：{}",
        std::env::consts::OS
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_detected_path_trims_quotes_and_rejects_empty() {
        assert_eq!(
            normalize_detected_path("  \"C:\\Users\\demo\\Cursor.exe\" \r\n"),
            Some(PathBuf::from("C:\\Users\\demo\\Cursor.exe"))
        );
        assert_eq!(normalize_detected_path("   "), None);
        assert_eq!(normalize_detected_path("\"\""), None);
    }

    #[test]
    fn first_existing_executable_picks_first_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.exe");
        let existing = dir.path().join("Cursor.exe");
        std::fs::write(&existing, b"placeholder").unwrap();
        let picked = first_existing_executable([missing.clone(), existing.clone()]);
        assert_eq!(picked, Some(existing));
    }
}