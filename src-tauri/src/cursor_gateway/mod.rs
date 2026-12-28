//! Cursor / Grok Build 桌面客户端的本地接管层。
//!
//! 这一层可逆地托管 Cursor 用户的 `settings.json` 代理项，配合本地 CA 与 MITM 代理把
//! Agent 请求导向本机网关，再由网关把请求翻译成用户配置的供应商模型调用（四类上游协议）。
//! 所有对客户端文件的写入都必须有 journal 与还原路径；目录快照不含 API Key。

pub mod account;
pub mod account_response;
pub mod adapters;
pub mod ca;
pub mod catalog;
pub mod commands;
pub mod config;
pub mod features;
pub mod compat;
pub mod policy;
pub mod runtime;
pub mod session;
pub mod diagnostics;
pub mod migration;
pub mod native_byok;
pub mod molten;
pub mod proto;
pub mod proxy;
pub mod run;
pub mod server;
pub mod settings;
pub mod takeover;
pub mod tool_frames;
pub mod tools;
pub mod usage;

/// 接管层只解密这个域名及其子域的 TLS 流量，其余目标一律原样隧道转发。
pub const INTERCEPT_DOMAIN: &str = "cursor.sh";

/// 默认的本地代理监听端口；被占用时退回系统分配的空闲端口。
pub const DEFAULT_PROXY_PORT: u16 = 38471;

/// 真实 Cursor 后端（未接管的请求原样转发到这里）。
pub const CURSOR_UPSTREAM: &str = "https://api2.cursor.sh";

pub fn is_intercept_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == INTERCEPT_DOMAIN || host.ends_with(&format!(".{INTERCEPT_DOMAIN}"))
}