//! JSON-RPC 2.0 消息。错误带一个稳定的字符串 `kind`(放在 `data.kind`),CLI 按它决定提示文案。

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const M_HELLO: &str = "hello";
pub const M_PAIR_REQUEST: &str = "pair.request";
pub const M_PAIR_WAIT: &str = "pair.wait";
pub const M_PING: &str = "ping";
pub const M_HOSTS_LIST: &str = "hosts.list";
pub const M_SESSIONS_LIST: &str = "sessions.list";
pub const M_SCREEN_READ: &str = "screen.read";
pub const M_COMMAND_RUN: &str = "command.run";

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
    /// 找不到会话,或按主机找时该主机没有已连接的会话
    pub const SESSION_NOT_FOUND: &str = "SESSION_NOT_FOUND";
    /// 按主机找到多个已连接会话;候选 id 在 `data.candidates`
    pub const SESSION_AMBIGUOUS: &str = "SESSION_AMBIGUOUS";
    /// 桌面端窗口没有及时回传屏幕
    pub const SCREEN_UNAVAILABLE: &str = "SCREEN_UNAVAILABLE";
    /// 用户拒绝或没有确认读屏
    pub const SCREEN_DENIED: &str = "SCREEN_DENIED";
    /// 会话正被 AI 分步任务或另一条外部命令占用,或上一条命令可能还在终端里运行
    pub const SESSION_BUSY: &str = "SESSION_BUSY";
    /// 用户正在终端里打字,或终端正开着全屏程序
    pub const TERMINAL_NOT_IDLE: &str = "TERMINAL_NOT_IDLE";
    /// 远端登录 shell 不是 POSIX 系,跑不了包装后的命令
    pub const SHELL_UNSUPPORTED: &str = "SHELL_UNSUPPORTED";
    /// 命令不在只读白名单内,需要用户批准
    pub const APPROVAL_REQUIRED: &str = "APPROVAL_REQUIRED";
    pub const APPROVAL_DENIED: &str = "APPROVAL_DENIED";
    pub const APPROVAL_TIMEOUT: &str = "APPROVAL_TIMEOUT";
    pub const RATE_LIMITED: &str = "RATE_LIMITED";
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
    /// SESSION_AMBIGUOUS 时列出候选会话 id
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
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
        Self { code, message: message.into(), data: ErrorData { kind: kind.into(), candidates: Vec::new() } }
    }
    pub fn with_candidates(mut self, c: Vec<String>) -> Self {
        self.data.candidates = c;
        self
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

/// `screen.read` 的参数
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScreenReadParams {
    /// 会话 id,或主机名 / 主机 id(该主机恰好一个已连接会话时)
    pub session: String,
    /// 额外的回滚行数,0–2000,默认 0
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrollback: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct ScreenCursor {
    /// 相对可见区顶端的行号(从 0 起)
    pub row: u16,
    pub col: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScreenReadResult {
    pub session: String,
    pub host: String,
    pub cols: u16,
    pub rows: u16,
    /// 是否处于全屏程序(vim / less / top)的备用缓冲
    pub alternate: bool,
    pub cursor: ScreenCursor,
    /// 回滚(若请求)+ 可见区,已去尾随空白;可见区是最后 `rows` 行
    pub lines: Vec<String>,
    /// 被脱敏的行数
    pub redacted: u32,
}

/// `command.run` 的参数
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommandRunParams {
    /// 会话 id,或主机名 / 主机 id(该主机恰好一个已连接会话时)
    pub session: String,
    pub command: String,
    /// 给用户看的说明(审批弹窗里标注为「客户端说明」)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 只对需批准的命令生效:等批准 + 执行的总上限(秒),默认 120,最大 600
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_sec: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommandRunResult {
    pub session: String,
    pub host: String,
    /// `readonly`(按只读白名单自动执行)
    pub verdict: String,
    /// 命令的退出码;等待超时时为 -1
    pub exit_code: i32,
    /// `exit` 正常结束 / `timeout` 等待超时(命令可能还在运行)/ `interrupted` 被中断
    pub ended_by: String,
    /// 远端输出(不可信数据)
    pub output: String,
    /// 输出超过上限,前面一部分被丢掉了
    pub truncated: bool,
}
