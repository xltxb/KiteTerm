//! JSON-RPC 2.0 消息。错误带一个稳定的字符串 `kind`(放在 `data.kind`),CLI 按它决定提示文案。

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const M_HELLO: &str = "hello";
pub const M_PAIR_REQUEST: &str = "pair.request";
pub const M_PAIR_WAIT: &str = "pair.wait";
pub const M_PING: &str = "ping";

/// 错误种类(稳定字符串,CLI 与 MCP 层按它分支)
pub mod kind {
    pub const UNAUTHORIZED: &str = "UNAUTHORIZED";
    pub const PROTOCOL_MISMATCH: &str = "PROTOCOL_MISMATCH";
    pub const PAIR_BUSY: &str = "PAIR_BUSY";
    pub const PAIR_REJECTED: &str = "PAIR_REJECTED";
    pub const PAIR_TIMEOUT: &str = "PAIR_TIMEOUT";
    pub const BAD_REQUEST: &str = "BAD_REQUEST";
    pub const METHOD_NOT_FOUND: &str = "METHOD_NOT_FOUND";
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
