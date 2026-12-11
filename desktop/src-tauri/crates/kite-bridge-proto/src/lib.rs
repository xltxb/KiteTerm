//! KiteTerm 桌面端与 `kite` 命令行之间的本机协议(设计见 docs/design/2026-12-11-local-cli-mcp-design.md)。
//!
//! - [`msg`]:JSON-RPC 2.0 消息与错误码
//! - [`frame`]:换行分隔的 JSON 分帧(单帧有上限,防内存耗尽)
//! - [`endpoint`]:端点位置与平台传输(macOS/Linux Unix socket,Windows 命名管道)

pub mod endpoint;
pub mod frame;
pub mod msg;

/// 协议版本。握手时双方比对,不一致返回 `PROTOCOL_MISMATCH`。
pub const PROTOCOL: u32 = 1;
