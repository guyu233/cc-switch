//! Molten Connect 帧级 relay 的纯协议与请求关联部分（对照 CRBYOK molten_relay.js 的 Connect 帧逻辑，
//! 适配为 CCS 网关侧实现：不修改 Molten 本地引擎包，直接在网关转发 Connect 帧）。
//!
//! - Connect 流帧格式：`[flags: u8][length: u32 BE][payload]`；flags bit0=压缩（不支持，拒绝），
//!   bit1=end-stream（payload 为 JSON，可能包含 error）。
//! - 请求关联：`RunSSE` / `BidiStream` 为 owner；`BidiAppend` / `RunPoll` 等为 follower。
//!   同一 request_id 的 owner 断开时，级联取消同 ID 的在途流，并拒绝后续 follower 再进入。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
const MAX_BUFFERED_BYTES: usize = MAX_FRAME_BYTES + 32;
const ENTRY_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectFrame {
    pub flags: u8,
    pub payload: Vec<u8>,
}

impl ConnectFrame {
    pub fn is_end_stream(&self) -> bool {
        self.flags & 0x02 != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    CompressedUnsupported,
    ReservedFlags,
    TooLarge,
    Truncated,
}

/// 增量 Connect 帧解码器：跨 chunk 缓存半帧，凑齐完整帧后一次返回。
#[derive(Default)]
pub struct ConnectFrameDecoder {
    buffer: Vec<u8>,
}

impl ConnectFrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<ConnectFrame>, FrameError> {
        self.buffer.extend_from_slice(chunk);
        if self.buffer.len() > MAX_BUFFERED_BYTES {
            return Err(FrameError::TooLarge);
        }
        let mut frames = Vec::new();
        loop {
            if self.buffer.len() < 5 {
                break;
            }
            let flags = self.buffer[0];
            if flags & 0x01 != 0 {
                return Err(FrameError::CompressedUnsupported);
            }
            if flags & !0x03 != 0 {
                return Err(FrameError::ReservedFlags);
            }
            let length = u32::from_be_bytes([
                self.buffer[1],
                self.buffer[2],
                self.buffer[3],
                self.buffer[4],
            ]) as usize;
            if length > MAX_FRAME_BYTES {
                return Err(FrameError::TooLarge);
            }
            if self.buffer.len() < 5 + length {
                break;
            }
            let payload = self.buffer[5..5 + length].to_vec();
            self.buffer.drain(..5 + length);
            frames.push(ConnectFrame { flags, payload });
        }
        Ok(frames)
    }

    pub fn finish(&self) -> Result<(), FrameError> {
        if self.buffer.is_empty() {
            Ok(())
        } else {
            Err(FrameError::Truncated)
        }
    }

    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }
}

pub fn encode_frame(flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(flags);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// 从 Connect end-stream JSON 中判断是否有错误（Connect 协议错误放在 `error` 字段）。
pub fn end_stream_error(payload: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(payload).ok()?;
    let error = value.get("error")?;
    if error.is_null() {
        return None;
    }
    let code = error.get("code").and_then(|v| v.as_str());
    let message = error.get("message").and_then(|v| v.as_str());
    Some(match (code, message) {
        (Some(code), Some(message)) => format!("{code}: {message}"),
        (Some(code), None) => code.to_string(),
        (None, Some(message)) => message.to_string(),
        (None, None) => "connect stream error".to_string(),
    })
}

fn read_varint(buf: &[u8], cursor: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
    while *cursor < buf.len() && shift < 64 {
        let byte = buf[*cursor];
        *cursor += 1;
        value |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

/// 读取 protobuf 顶层字段中的 length-delimited 字节片段（不依赖生成代码）。
fn len_field(buf: &[u8], field: u32) -> Option<&[u8]> {
    let mut cursor = 0usize;
    while cursor < buf.len() {
        let key = read_varint(buf, &mut cursor)?;
        let field_no = (key >> 3) as u32;
        let wire_type = (key & 0x07) as u8;
        match wire_type {
            0 => {
                read_varint(buf, &mut cursor)?;
            }
            1 => {
                if cursor + 8 > buf.len() {
                    return None;
                }
                cursor += 8;
            }
            2 => {
                let len = read_varint(buf, &mut cursor)? as usize;
                if cursor + len > buf.len() {
                    return None;
                }
                if field_no == field {
                    return Some(&buf[cursor..cursor + len]);
                }
                cursor += len;
            }
            5 => {
                if cursor + 4 > buf.len() {
                    return None;
                }
                cursor += 4;
            }
            _ => return None,
        }
    }
    None
}

fn string_field(buf: &[u8], field: u32) -> Option<String> {
    let bytes = len_field(buf, field)?;
    let text = std::str::from_utf8(bytes).ok()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// 从 RPC 路径 + 第一帧 payload 中提取 Cursor request_id。
/// - `RunSSE` / `BidiStream` / `RunPoll`：`BidiRequestId { request_id = 1 }`
/// - `BidiAppend`：`BidiAppendRequest { request_id = 2 -> BidiRequestId.request_id = 1 }`
pub fn extract_request_id(path: &str, payload: &[u8]) -> Option<String> {
    let clean = path.split('?').next().unwrap_or(path);
    if clean.ends_with("/BidiAppend") {
        let request = len_field(payload, 2)?;
        return string_field(request, 1);
    }
    if clean.ends_with("/RunSSE")
        || clean.ends_with("/BidiStream")
        || clean.ends_with("/RunPoll")
    {
        return string_field(payload, 1);
    }
    None
}

pub fn is_streaming_rpc(path: &str) -> bool {
    let clean = path.split('?').next().unwrap_or(path);
    clean.ends_with("/RunSSE") || clean.ends_with("/BidiStream") || clean.ends_with("/RunPoll")
}

struct CallEntry {
    generation: u64,
    sender: watch::Sender<bool>,
    updated_at: Instant,
}

/// request_id -> 取消通道注册表。只保存生命周期状态，不保存请求正文。
#[derive(Default)]
pub struct MoltenCallRegistry {
    inner: Mutex<RegistryInner>,
}

#[derive(Default)]
struct RegistryInner {
    next_generation: u64,
    calls: HashMap<String, CallEntry>,
}

pub struct MoltenCallGuard {
    registry: Arc<MoltenCallRegistry>,
    id: Option<String>,
    generation: u64,
    owner: bool,
    pub cancel_rx: watch::Receiver<bool>,
}

impl MoltenCallGuard {
    pub fn request_id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }
}

impl Drop for MoltenCallGuard {
    fn drop(&mut self) {
        if !self.owner {
            return;
        }
        let Some(id) = self.id.as_deref() else {
            return;
        };
        let Ok(mut inner) = self.registry.inner.lock() else {
            return;
        };
        if let Some(entry) = inner.calls.get(id) {
            if entry.generation == self.generation {
                entry.sender.send_replace(true);
                // 保留取消标记一段时间，让同 request_id 的后续 BidiAppend 立刻失败。
            }
        }
    }
}

impl MoltenCallRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn prune(inner: &mut RegistryInner, now: Instant) {
        inner
            .calls
            .retain(|_, entry| now.duration_since(entry.updated_at) < ENTRY_TTL);
    }

    /// owner（RunSSE / BidiStream）注册：同一 request_id 旧 owner 的通道被丢弃 → 旧流自动取消。
    pub fn register_owner(self: &Arc<Self>, request_id: Option<String>) -> MoltenCallGuard {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut inner, now);
        inner.next_generation = inner.next_generation.wrapping_add(1).max(1);
        let generation = inner.next_generation;
        let (sender, cancel_rx) = watch::channel(false);
        if let Some(id) = request_id.as_deref() {
            // 覆盖旧 entry：旧 sender 被 drop，旧 receiver 的 changed() 返回 Err。
            inner.calls.insert(
                id.to_string(),
                CallEntry {
                    generation,
                    sender,
                    updated_at: now,
                },
            );
        }
        MoltenCallGuard {
            registry: Arc::clone(self),
            id: request_id,
            generation,
            owner: true,
            cancel_rx,
        }
    }

    /// follower（BidiAppend 等）注册：共享同 ID owner 的取消通道；已取消则拒绝。
    pub fn register_follower(
        self: &Arc<Self>,
        request_id: Option<String>,
    ) -> Result<MoltenCallGuard, &'static str> {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut inner, now);
        inner.next_generation = inner.next_generation.wrapping_add(1).max(1);
        let generation = inner.next_generation;
        if let Some(id) = request_id.as_deref() {
            if let Some(entry) = inner.calls.get_mut(id) {
                if *entry.sender.borrow() {
                    return Err("canceled");
                }
                entry.updated_at = now;
                let cancel_rx = entry.sender.subscribe();
                return Ok(MoltenCallGuard {
                    registry: Arc::clone(self),
                    id: request_id,
                    generation,
                    owner: false,
                    cancel_rx,
                });
            }
        }
        let (sender, cancel_rx) = watch::channel(false);
        if let Some(id) = request_id.as_deref() {
            inner.calls.insert(
                id.to_string(),
                CallEntry {
                    generation,
                    sender,
                    updated_at: now,
                },
            );
        }
        Ok(MoltenCallGuard {
            registry: Arc::clone(self),
            id: request_id,
            generation,
            owner: false,
            cancel_rx,
        })
    }

    pub fn is_cancelled(&self, request_id: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .calls
            .get(request_id)
            .is_some_and(|entry| *entry.sender.borrow())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proto_string(field: u32, value: &str) -> Vec<u8> {
        let mut out = vec![((field << 3) | 2) as u8];
        out.push(value.len() as u8);
        out.extend_from_slice(value.as_bytes());
        out
    }

    fn proto_bytes(field: u32, value: &[u8]) -> Vec<u8> {
        let mut out = vec![((field << 3) | 2) as u8];
        out.push(value.len() as u8);
        out.extend_from_slice(value);
        out
    }

    #[test]
    fn decoder_handles_partial_and_multiple_frames() {
        let mut decoder = ConnectFrameDecoder::new();
        let first = encode_frame(0, b"hello");
        let second = encode_frame(2, b"{\"error\":null}");
        let mut joined = first.clone();
        joined.extend_from_slice(&second);
        assert!(decoder.push(&joined[..3]).unwrap().is_empty());
        let frames = decoder.push(&joined[3..]).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].payload, b"hello");
        assert!(frames[1].is_end_stream());
        assert!(end_stream_error(&frames[1].payload).is_none());
        decoder.finish().unwrap();
    }

    #[test]
    fn decoder_rejects_compressed_reserved_and_truncated_frames() {
        let mut decoder = ConnectFrameDecoder::new();
        assert_eq!(decoder.push(&[0x01, 0, 0, 0, 0]), Err(FrameError::CompressedUnsupported));
        let mut decoder = ConnectFrameDecoder::new();
        assert_eq!(decoder.push(&[0x04, 0, 0, 0, 0]), Err(FrameError::ReservedFlags));
        let mut decoder = ConnectFrameDecoder::new();
        decoder.push(&encode_frame(0, b"abc")[..4]).unwrap();
        assert_eq!(decoder.finish(), Err(FrameError::Truncated));
    }

    #[test]
    fn end_stream_error_extracts_connect_error() {
        let payload = br#"{"error":{"code":"unavailable","message":"upstream down"}}"#;
        assert_eq!(
            end_stream_error(payload),
            Some("unavailable: upstream down".to_string())
        );
        assert_eq!(
            end_stream_error(br#"{"error":{"code":"canceled"}}"#),
            Some("canceled".to_string())
        );
    }

    #[test]
    fn request_id_extraction_covers_run_sse_and_bidi_append() {
        let run_sse = proto_string(1, "req-42");
        assert_eq!(
            extract_request_id("/agent.v1.AgentService/RunSSE", &run_sse).as_deref(),
            Some("req-42")
        );
        let bidi_id = proto_string(1, "req-7");
        let append = proto_bytes(2, &bidi_id);
        assert_eq!(
            extract_request_id("/aiserver.v1.BidiService/BidiAppend", &append).as_deref(),
            Some("req-7")
        );
        assert!(extract_request_id("/aiserver.v1.McpService/ListTools", &bidi_id).is_none());
        assert!(is_streaming_rpc("/agent.v1.AgentService/RunSSE"));
        assert!(!is_streaming_rpc("/aiserver.v1.BidiService/BidiAppend"));
    }

    #[test]
    fn owner_disconnect_cascades_cancel_to_followers_and_rejects_late_followers() {
        let registry = Arc::new(MoltenCallRegistry::new());
        let owner = registry.register_owner(Some("req-1".into()));
        let follower = registry.register_follower(Some("req-1".into())).unwrap();
        assert!(!owner.is_cancelled());
        assert!(!follower.is_cancelled());
        drop(owner);
        assert!(registry.is_cancelled("req-1"));
        assert!(follower.cancel_rx.borrow().to_owned());
        assert_eq!(registry.register_follower(Some("req-1".into())).err(), Some("canceled"));
        // 新 owner 建立新一代，清掉旧取消状态。
        let fresh = registry.register_owner(Some("req-1".into()));
        assert!(!registry.is_cancelled("req-1"));
        assert!(!fresh.is_cancelled());
    }

    #[test]
    fn new_owner_on_same_request_id_cancels_previous_owner() {
        let registry = Arc::new(MoltenCallRegistry::new());
        let old = registry.register_owner(Some("req-2".into()));
        let new = registry.register_owner(Some("req-2".into()));
        assert!(!new.is_cancelled());
        assert!(old.cancel_rx.has_changed().is_err() || old.cancel_rx.has_changed().unwrap());
    }
}