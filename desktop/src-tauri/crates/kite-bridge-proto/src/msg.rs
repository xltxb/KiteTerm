//! JSON-RPC 2.0 消息。错误带一个稳定的字符串 `kind`(放在 `data.kind`),CLI 按它决定提示文案。

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const M_HELLO: &str = "hello";
pub const M_PAIR_REQUEST: &str = "pair.request";
pub const M_PAIR_WAIT: &str = "pair.wait";
pub const M_PING: &str = "ping";
pub const M_HOSTS_LIST: &str = "hosts.list";
pub const M_SESSIONS_LIST: &str = "sessions.list";

/// 错误种类(稳定字符串,CLI 与 MCP 层按它分支)
pub mod kind {
    pub const UNAUTHORIZED: &str = "UNAUTHORIZED";
    pub const PROTOCOL_MISMATCH: &str = "PROTOCOL_MISMATCH";
    pub const PAIR_BUSY: &str = "PAIR_BUSY";
    pub const PAIR_REJECTED: &str = "PAIR_REJECTED";
    pub const PAIR_TIMEOUT: &str = "PAIR_TIMEOUT";
    pub const BAD_REQUEST: &str = "BAD_REQUEST";
    pub const METHOD_NOT_FOUND: &str = "METHOD_NOT_FOUND";
    /// 管理平台关闭了 `cliBridge`(或 `ai`)开关
    pub const BRIDGE_DISABLED: &str = "BRIDGE_DISABLED";
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Request {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl Request {
    pub fn new(id: u64, method: &str, params: Value) -> Self {
        Self { jsonrpc: "2.0".into(), id, method: method.into(), params }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErrorData {
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: ErrorData,
}

impl RpcError {
    pub fn new(kind: &str, message: impl Into<String>) -> Self {
        let code = match kind {
            kind::BAD_REQUEST => -32600,
            kind::METHOD_NOT_FOUND => -32601,
            _ => -32000,
        };
        Self { code, message: message.into(), data: ErrorData { kind: kind.into() } }
    }
    pub fn kind(&self) -> &str {
        &self.data.kind
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Response {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: u64, result: Value) -> Self {
        Self { jsonrpc: "2.0".into(), id, result: Some(result), error: None }
    }
    pub fn err(id: u64, error: RpcError) -> Self {
        Self { jsonrpc: "2.0".into(), id, result: None, error: Some(error) }
    }
    /// 拆成 Result,便于调用方 `?`
    pub fn into_result(self) -> Result<Value, RpcError> {
        match (self.error, self.result) {
            (Some(e), _) => Err(e),
            (None, Some(v)) => Ok(v),
            (None, None) => Ok(Value::Null),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HelloParams {
    pub token: String,
    pub cli_version: String,
    pub protocol: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HelloResult {
    pub client_id: String,
    pub client_name: String,
    pub desktop_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PairRequestParams {
    pub name: String,
    pub cli_version: String,
    pub protocol: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PairRequestResult {
    pub pairing_id: String,
    /// 6 位比对码,CLI 打印出来让用户与桌面弹窗核对
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PairWaitResult {
    pub client_id: String,
    pub token: String,
}

/// `hosts.list` 的参数
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostsListParams {
    /// 按名称 / 地址 / 用户 / 分组 / 标签过滤,不区分大小写
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

/// 对外的主机视图:**不含任何凭据**,也不说用的是哪把钥匙
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostView {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub port: u16,
    pub user: String,
    /// 分组名(未分组时为空)
    pub group: String,
    pub tags: Vec<String>,
    /// "key" | "password":只说方式
    pub auth: String,
    /// 该主机当前已连接的 SSH 会话 id
    pub sessions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostsListResult {
    pub hosts: Vec<HostView>,
}

/// 对外的会话视图:只有 SSH 会话,本地终端不出现
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    pub id: String,
    pub host_id: String,
    pub host_name: String,
    pub user: String,
    pub addr: String,
    /// connecting | connected | disconnected
    pub state: String,
    pub cols: u16,
    pub rows: u16,
    /// 是否是用户当前看着的标签
    pub active: bool,
    /// "agent" | "external" | null(占用检查在后续步骤加入,目前恒为 null)
    pub busy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionsListResult {
    pub sessions: Vec<SessionView>,
}
