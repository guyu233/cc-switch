//! 请求来源元数据分类：把 Cursor 客户端请求路径/请求头映射为统一的
//! `feature` 与 `window_type` 维度（写入 `proxy_request_logs.cursor_meta`），
//! 供全局用量页按窗口/功能筛选；不做任何内容留存。

/// 认得出的一等 Cursor 功能分类；未命中时归入 `agent` 或 `other`。
pub fn classify_feature(path: &str) -> &'static str {
    let path = path.split('?').next().unwrap_or(path).to_ascii_lowercase();
    if path.contains("cpp") || path.contains("completion") || path.contains("/tab") || path.contains("tab_") {
        return "tab";
    }
    if path.contains("commit") {
        return "commit";
    }
    if path.contains("checkpoint") {
        return "checkpoint";
    }
    if path.contains("molten") {
        return "molten";
    }
    if path.contains("mcp") {
        return "mcp";
    }
    if path.contains("bidiservice") || path.contains("/run") || path.contains("chat") {
        return "agent";
    }
    "other"
}

/// 窗口类型：优先显式请求头，其次 User-Agent；无法判断时记 `unknown`。
pub fn classify_window(path: &str, header_value: Option<&str>) -> &'static str {
    if let Some(value) = header_value {
        let v = value.to_ascii_lowercase();
        if v.contains("agents") || v.contains("agents_window") || v.contains("agents-window") {
            return "agents_window";
        }
        if v.contains("remote") || v.contains("ssh") || v.contains("wsl") || v.contains("host") {
            return "remote_agent_host";
        }
        if v.contains("ide") || v.contains("cursor") {
            return "ide";
        }
    }
    if path.to_ascii_lowercase().contains("agents") {
        return "agents_window";
    }
    "unknown"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_classification_covers_first_class_flows() {
        assert_eq!(
            classify_feature("/aiserver.v1.CppService/GetCompletion"),
            "tab"
        );
        assert_eq!(
            classify_feature("/aiserver.v1.CommitService/GenerateCommitMessage"),
            "commit"
        );
        assert_eq!(
            classify_feature("/aiserver.v1.CheckpointService/ListCheckpoints"),
            "checkpoint"
        );
        assert_eq!(classify_feature("/aiserver.v1.McpService/ListTools"), "mcp");
        assert_eq!(
            classify_feature("/aiserver.v1.BidiService/BidiAppend"),
            "agent"
        );
        assert_eq!(classify_feature("/health"), "other");
        assert_eq!(classify_feature("/molten.v1.Molten/Exec"), "molten");
    }

    #[test]
    fn window_type_prefers_explicit_signal() {
        assert_eq!(classify_window("/x", Some("cursor-agents-window")), "agents_window");
        assert_eq!(classify_window("/x", Some("Cursor/3.36")), "ide");
        assert_eq!(classify_window("/x", Some("ssh-remote")), "remote_agent_host");
        assert_eq!(classify_window("/aiserver.v1.AgentsService/List", None), "agents_window");
        assert_eq!(classify_window("/x", None), "unknown");
    }
}