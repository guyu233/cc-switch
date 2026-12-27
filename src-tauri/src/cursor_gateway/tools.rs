//! 本地工具执行层：把上游模型返回的 tool_calls 在 CCS 内执行，再把结果回灌上游。
//!
//! 对齐 CRBYOK 的工具循环职责，但适配 CC Switch：
//! - 工具定义直接作为上游 `tools` schema，不需要 Cursor 客户端参与；
//! - 路径限定在当前工作区根目录内，默认不执行任意 shell 命令（避免无审批的命令执行）。

use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct ToolCall {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub call_id: String,
    pub name: String,
    pub content: String,
    pub is_error: bool,
}

fn definition(name: &str, description: &str, parameters: Value) -> ToolDefinition {
    ToolDefinition {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
    }
}

/// 当前对外暴露给上游模型的本地工具。
pub fn definitions() -> Vec<ToolDefinition> {
    vec![
        definition(
            "read_file",
            "Read a UTF-8 text file in the workspace. Use start_line/end_line (1-based, inclusive) to limit large files.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to the workspace root" },
                    "start_line": { "type": "integer", "description": "Optional 1-based start line" },
                    "end_line": { "type": "integer", "description": "Optional 1-based end line" }
                },
                "required": ["path"]
            }),
        ),
        definition(
            "write_file",
            "Create or overwrite a UTF-8 text file in the workspace.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to the workspace root" },
                    "content": { "type": "string", "description": "Full file content" }
                },
                "required": ["path", "content"]
            }),
        ),
        definition(
            "edit_file",
            "Replace text in a workspace file. By default replaces the first exact match; set replace_all to replace every match.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "replace_all": { "type": "boolean" }
                },
                "required": ["path", "old_text", "new_text"]
            }),
        ),
        definition(
            "list_dir",
            "List entries in a workspace directory (non-recursive).",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory relative to the workspace root; defaults to root" }
                }
            }),
        ),
        definition(
            "grep",
            "Search text files in the workspace with a regular expression. Returns path:line: text matches.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Rust/PCRE-style regular expression" },
                    "path": { "type": "string", "description": "File or directory relative to workspace; defaults to root" },
                    "glob": { "type": "string", "description": "Optional file suffix filter, e.g. .rs or .ts" }
                },
                "required": ["pattern"]
            }),
        ),
    ]
}

/// 从 Cursor 请求携带的工作区环境解析工具根目录。
pub fn workspace_root(
    workspace_paths: &[String],
    project_folder: Option<&str>,
    process_working_directory: Option<&str>,
) -> PathBuf {
    let candidates = workspace_paths
        .iter()
        .map(String::as_str)
        .chain(project_folder)
        .chain(process_working_directory);
    for candidate in candidates {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if path.is_dir() {
            if let Ok(canonical) = path.canonicalize() {
                return canonical;
            }
            return path;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn resolve_confined(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("path is required".into());
    }
    let root = root
        .canonicalize()
        .map_err(|error| format!("workspace root is not accessible: {error}"))?;
    let requested = Path::new(raw);
    if requested.is_absolute() {
        return Err("absolute paths are not allowed; use a path relative to the workspace root".into());
    }
    let joined = root.join(requested);
    // 目标及其父目录可能都还不存在（write_file 嵌套新目录）：向上找到最近存在的祖先，
    // 规范化（解析符号链接）并确认仍在工作区内，再把不存在的尾部拼回去。
    let mut probe = joined.as_path();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if probe.exists() {
            let canonical = probe
                .canonicalize()
                .map_err(|error| format!("cannot resolve path: {error}"))?;
            if !canonical.starts_with(&root) {
                return Err("path escapes the workspace root".into());
            }
            let mut resolved = canonical;
            for component in suffix.iter().rev() {
                if component == ".." || component == "." {
                    return Err("path escapes the workspace root".into());
                }
                resolved.push(component);
            }
            if !resolved.starts_with(&root) {
                return Err("path escapes the workspace root".into());
            }
            return Ok(resolved);
        }
        let name = probe
            .file_name()
            .ok_or_else(|| "path has no existing ancestor".to_string())?
            .to_os_string();
        suffix.push(name);
        probe = probe
            .parent()
            .ok_or_else(|| "path has no existing ancestor".to_string())?;
    }
}

fn clip(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…[truncated {} bytes]", &text[..end], text.len() - end)
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string argument: {key}"))
}

/// 执行一次工具调用；所有错误都包装成 `ToolResult { is_error: true }` 回灌给模型。
pub async fn execute(call: &ToolCall, root: &Path) -> ToolResult {
    let result = execute_inner(call, root);
    match result {
        Ok(content) => ToolResult {
            call_id: call.id.clone(),
            name: call.name.clone(),
            content,
            is_error: false,
        },
        Err(error) => ToolResult {
            call_id: call.id.clone(),
            name: call.name.clone(),
            content: format!("tool error: {error}"),
            is_error: true,
        },
    }
}

fn execute_inner(call: &ToolCall, root: &Path) -> Result<String, String> {
    let args: Value = if call.arguments.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&call.arguments)
            .map_err(|error| format!("invalid JSON arguments: {error}"))?
    };
    match call.name.as_str() {
        "read_file" => read_file(&args, root),
        "write_file" => write_file(&args, root),
        "edit_file" => edit_file(&args, root),
        "list_dir" => list_dir(&args, root),
        "grep" => grep(&args, root),
        other => Err(format!("unsupported tool: {other}")),
    }
}

fn read_file(args: &Value, root: &Path) -> Result<String, String> {
    let path = resolve_confined(root, arg_str(args, "path")?)?;
    let content = std::fs::read_to_string(&path)
        .map_err(|error| format!("read {} failed: {error}", path.display()))?;
    let start = args.get("start_line").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
    let end = args
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(usize::MAX);
    let lines: Vec<String> = content
        .lines()
        .enumerate()
        .filter(|(index, _)| {
            let line = index + 1;
            line >= start && line <= end
        })
        .map(|(index, line)| format!("{}\t{}", index + 1, line))
        .collect();
    Ok(clip(&lines.join("\n"), 60_000))
}

fn write_file(args: &Value, root: &Path) -> Result<String, String> {
    let path = resolve_confined(root, arg_str(args, "path")?)?;
    let content = arg_str(args, "content")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create directory failed: {error}"))?;
    }
    std::fs::write(&path, content)
        .map_err(|error| format!("write {} failed: {error}", path.display()))?;
    Ok(format!(
        "Wrote {} bytes to {}",
        content.len(),
        path.strip_prefix(root).unwrap_or(&path).display()
    ))
}

fn edit_file(args: &Value, root: &Path) -> Result<String, String> {
    let path = resolve_confined(root, arg_str(args, "path")?)?;
    let old_text = arg_str(args, "old_text")?;
    let new_text = arg_str(args, "new_text")?;
    if old_text.is_empty() {
        return Err("old_text must not be empty".into());
    }
    let content = std::fs::read_to_string(&path)
        .map_err(|error| format!("read {} failed: {error}", path.display()))?;
    let replace_all = args
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (updated, count) = if replace_all {
        let count = content.matches(old_text).count();
        (content.replace(old_text, new_text), count)
    } else {
        let count = usize::from(content.contains(old_text));
        (content.replacen(old_text, new_text, 1), count)
    };
    if count == 0 {
        return Err("old_text was not found in the file".into());
    }
    std::fs::write(&path, updated)
        .map_err(|error| format!("write {} failed: {error}", path.display()))?;
    Ok(format!("Replaced {count} occurrence(s) in {}", path.display()))
}

fn list_dir(args: &Value, root: &Path) -> Result<String, String> {
    let raw = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let path = if raw.trim().is_empty() {
        root.to_path_buf()
    } else {
        resolve_confined(root, raw)?
    };
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&path).map_err(|error| format!("list dir failed: {error}"))? {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().to_string();
        let kind = if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            "dir"
        } else {
            "file"
        };
        entries.push(format!("{kind}\t{name}"));
    }
    entries.sort();
    Ok(clip(&entries.join("\n"), 20_000))
}

fn should_skip_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | "node_modules" | "target" | "dist" | "build" | ".next" | "vendor"
    )
}

fn grep(args: &Value, root: &Path) -> Result<String, String> {
    let pattern = Regex::new(arg_str(args, "pattern")?)
        .map_err(|error| format!("invalid regex: {error}"))?;
    let target = match args.get("path").and_then(Value::as_str) {
        Some(path) if !path.trim().is_empty() => resolve_confined(root, path)?,
        _ => root.to_path_buf(),
    };
    let suffix = args
        .get("glob")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let mut out = Vec::new();
    let mut stack = vec![target];
    let mut files_seen = 0usize;
    while let Some(path) = stack.pop() {
        if out.len() >= 200 || files_seen >= 4000 {
            break;
        }
        if path.is_dir() {
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    if !should_skip_dir(&name) {
                        stack.push(entry.path());
                    }
                } else {
                    stack.push(entry.path());
                }
            }
            continue;
        }
        if let Some(suffix) = suffix {
            if !path.to_string_lossy().ends_with(suffix) {
                continue;
            }
        }
        files_seen += 1;
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (index, line) in content.lines().enumerate() {
            if pattern.is_match(line) {
                out.push(format!(
                    "{}:{}: {}",
                    path.strip_prefix(root)
                        .unwrap_or(&path)
                        .display()
                        .to_string()
                        .replace('\\', "/"),
                    index + 1,
                    clip(line, 500)
                ));
                if out.len() >= 200 {
                    break;
                }
            }
        }
    }
    if out.is_empty() {
        Ok("No matches.".into())
    } else {
        Ok(out.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall {
            id: "c1".into(),
            name: name.into(),
            arguments: args.to_string(),
        }
    }

    #[tokio::test]
    async fn file_tools_work_inside_workspace_and_reject_escape() {
        let dir = std::env::temp_dir().join(format!("cc-tools-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.canonicalize().unwrap();

        let written = execute(
            &call("write_file", json!({"path": "a/hello.txt", "content": "one\ntwo\n"})),
            &root,
        )
        .await;
        assert!(!written.is_error);
        let read = execute(&call("read_file", json!({"path": "a/hello.txt"})), &root).await;
        assert!(read.content.contains("1\tone"), "{}", read.content);
        let edited = execute(
            &call(
                "edit_file",
                json!({"path": "a/hello.txt", "old_text": "two", "new_text": "TWO"}),
            ),
            &root,
        )
        .await;
        assert!(!edited.is_error);
        let grepped = execute(&call("grep", json!({"pattern": "TWO"})), &root).await;
        assert!(grepped.content.contains("a/hello.txt:2"));
        let listed = execute(&call("list_dir", json!({})), &root).await;
        assert!(listed.content.contains("dir\ta"));

        let escaped = execute(&call("read_file", json!({"path": "../outside.txt"})), &root).await;
        assert!(escaped.is_error);
        let unsupported = execute(&call("run_command", json!({"command": "echo hi"})), &root).await;
        assert!(unsupported.is_error);
        let _ = std::fs::remove_dir_all(&dir);
    }
}