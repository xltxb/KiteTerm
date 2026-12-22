//! 桥的连接处理:握手鉴权、配对流程、在线连接登记与撤销。
//!
//! 每个连接的第一条消息只能是 `hello`(带令牌)或 `pair.request`(无令牌,走配对)。
//! 其他一律 `UNAUTHORIZED` 并断开。配对结束(无论结果)后连接即关闭,客户端拿令牌重连。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kite_bridge_proto::endpoint::{Io, Listener, Peer};
use kite_bridge_proto::frame::{read_frame, write_frame, MAX_FRAME};
use kite_bridge_proto::msg::{
    self, kind, CommandRunParams, CommandRunResult, HelloParams, HelloResult, HostView, HostsListParams, HostsListResult, PairRequestParams, PairRequestResult,
    PairWaitResult, Request, Response, RpcError, ScreenReadParams, ScreenReadResult, SessionView, SessionsListResult,
};
use kite_bridge_proto::PROTOCOL;
use serde::Serialize;
use tokio::io::{BufReader, ReadHalf, WriteHalf};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::pairing::{self, BeginError, PairGate};
use super::activity;
use super::screen::{self, ConsentPrompt, ScreenPolicy, ScreenRequest, Screens, Snapshot};
use super::store;
use crate::db::Db;
use crate::error::Result;
use crate::agent::AgentStepResult;
use crate::models::SessionInfo;

const DISABLED_MSG: &str = "管理员已关闭 KiteTerm 的外部工具访问";

/// 连上后第一条消息的等待上限
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(10);

/// 桌面端弹窗需要的信息
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PairPrompt {
    pub id: String,
    pub name: String,
    /// 展示形式,如 `482 913`
    pub code: String,
    /// 请求进程的 pid 与可执行文件路径,仅供参考(不作为信任依据)
    pub pid: Option<u32>,
    pub exe: Option<String>,
}

/// 与界面的交互(Tauri 里发事件;测试里收集起来)
pub trait Ui: Send + Sync + 'static {
    fn pair_prompt(&self, p: &PairPrompt);
    fn pair_closed(&self, id: &str);
    fn clients_changed(&self);
    /// 请前端回传某个会话的屏幕(前端调 `Bridge::screen_reply`)
    fn screen_request(&self, _r: &ScreenRequest) {}
    /// 请用户确认读屏
    fn screen_consent(&self, _p: &ConsentPrompt) {}
    /// 读屏许可弹窗已失效(超时 / 客户端离开)
    fn screen_consent_closed(&self, _id: &str) {}
    fn activity_changed(&self) {}
    /// 请前端确认终端空闲
    fn idle_check(&self, _r: &IdleRequest) {}
    /// 请用户批准一条外部命令
    fn approval_request(&self, _p: &ApprovalPrompt) {}
    /// 审批弹窗已失效(超时 / 客户端离开)
    fn approval_closed(&self, _id: &str) {}
    /// 放弃等待一条外部命令:它可能还在终端里运行,请前端给出「终端已空闲」入口
    fn terminal_stale(&self, _session_id: &str) {}
}

/// 审批弹窗的内容;命令原文由后端保存,前端只回 批准 / 拒绝 + id
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalPrompt {
    pub id: String,
    /// 配对时登记的名称(不是本次请求自报的)
    pub client_name: String,
    pub session_id: String,
    pub host_name: String,
    pub user: String,
    pub addr: String,
    pub command: String,
    /// 只读判定给出的「需批准」原因
    pub why: String,
    /// 客户端附带的说明(不可信,界面上明确标注出处)
    pub client_reason: Option<String>,
    /// 多少秒后自动拒绝
    pub timeout_sec: u64,
}

/// 各类等待的上限
#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    pub pair: Duration,
    /// 等前端回传屏幕
    pub screen: Duration,
    /// 等用户确认读屏
    pub consent: Duration,
    /// 等前端回答终端是否空闲
    pub idle: Duration,
    /// 需批准的命令:等批准 + 执行的默认总上限(请求可用 timeoutSec 另指定)
    pub approval: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            pair: pairing::PAIR_TIMEOUT,
            screen: Duration::from_secs(2),
            consent: Duration::from_secs(60),
            idle: Duration::from_secs(2),
            approval: Duration::from_secs(DEFAULT_APPROVAL_SEC),
        }
    }
}

pub const DEFAULT_APPROVAL_SEC: u64 = 120;
pub const MAX_APPROVAL_SEC: u32 = 600;
/// 每个客户端每分钟最多发起多少次 command.run
pub const RATE_PER_MIN: usize = 30;

pub type BoxFut<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// 会话来源与命令执行(Tauri 里是 `ssh::SessionManager`;测试里是假的)
pub trait SessionSource: Send + Sync + 'static {
    fn sessions(&self) -> Vec<SessionInfo>;
    /// 远端登录 shell 能不能跑包装后的命令;`Err` 带给用户看的原因。探测本身失败按能跑处理
    fn check_shell<'a>(&'a self, session_id: &'a str) -> BoxFut<'a, std::result::Result<(), String>>;
    /// 在会话终端里执行命令(与 AI 分步执行同一条注入链路)。`approved=false` 只用于本地判定为只读的命令
    /// (自动执行,30 秒上限);`approved=true` 只在用户于桌面端点了批准后传入
    fn exec<'a>(&'a self, session_id: &'a str, step_id: &'a str, command: &'a str, approved: bool) -> BoxFut<'a, Result<AgentStepResult>>;
    /// 放弃等待指明的那一步(命令可能还在跑,会话转入残留状态)
    fn cancel(&self, session_id: &str, step_id: &str);
}

impl SessionSource for crate::ssh::SessionManager {
    fn sessions(&self) -> Vec<SessionInfo> {
        self.list()
    }
    fn check_shell<'a>(&'a self, session_id: &'a str) -> BoxFut<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            match crate::agent::check_shell(self, session_id).await {
                Err(e) if e.0.starts_with("AGENT_SHELL_UNSUPPORTED") => {
                    Err(e.0.split_once(": ").map(|(_, m)| m.to_string()).unwrap_or(e.0))
                }
                _ => Ok(()),
            }
        })
    }
    fn exec<'a>(&'a self, session_id: &'a str, step_id: &'a str, command: &'a str, approved: bool) -> BoxFut<'a, Result<AgentStepResult>> {
        Box::pin(crate::agent::exec_step(self, session_id, step_id, command, !approved, approved))
    }
    fn cancel(&self, session_id: &str, step_id: &str) {
        let _ = crate::agent::send_gate_control(self, session_id, crate::ssh::Ctl::AgentCancel(step_id.to_string()));
    }
}

/// 请前端确认终端空闲(没在打字、没开全屏程序);前端调 `Bridge::idle_reply`
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IdleRequest {
    pub req_id: String,
    pub session_id: String,
}

pub struct Bridge {
    db: Arc<Db>,
    ui: Arc<dyn Ui>,
    sessions: Arc<dyn SessionSource>,
    /// 前端上报的当前活动标签
    active: Mutex<Option<String>>,
    version: String,
    t: Timeouts,
    pub(crate) screens: Screens,
    gate: Mutex<PairGate>,
    waiters: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// 在线连接:客户端 id → 各连接的取消令牌
    conns: Mutex<HashMap<String, Vec<(u64, CancellationToken)>>>,
    /// 会话占用:AI 分步任务(前端上报)与正在执行的外部命令
    leases: Mutex<Leases>,
    /// 等前端回答终端是否空闲:请求 id → 回执(`Err` 带不空闲的原因)
    idle: Mutex<HashMap<String, oneshot::Sender<std::result::Result<(), String>>>>,
    /// 已确认登录 shell 能跑包装后命令的会话(断开后作废)
    shell_ok: Mutex<std::collections::HashSet<String>>,
    /// 挂起中的审批:审批 id → 回复通道
    pub(crate) approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// 各客户端最近一分钟内 command.run 的时间
    rate: Mutex<HashMap<String, std::collections::VecDeque<Instant>>>,
}

/// 外部命令对会话的占用;离开作用域即释放
struct LeaseGuard<'a> {
    bridge: &'a Bridge,
    session_id: String,
}

impl Drop for LeaseGuard<'_> {
    fn drop(&mut self) {
        self.bridge.leases.lock().unwrap().external.remove(&self.session_id);
    }
}

#[derive(Default)]
struct Leases {
    agent: std::collections::HashSet<String>,
    external: std::collections::HashSet<String>,
}

impl Bridge {
    pub fn new(db: Arc<Db>, ui: Arc<dyn Ui>, sessions: Arc<dyn SessionSource>, version: &str) -> Arc<Self> {
        Self::with_timeouts(db, ui, sessions, version, Timeouts::default())
    }

    pub(crate) fn with_timeouts(
        db: Arc<Db>,
        ui: Arc<dyn Ui>,
        sessions: Arc<dyn SessionSource>,
        version: &str,
        t: Timeouts,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            ui,
            sessions,
            active: Mutex::new(None),
            version: version.to_string(),
            t,
            screens: Screens::default(),
            gate: Mutex::new(PairGate::default()),
            waiters: Mutex::new(HashMap::new()),
            conns: Mutex::new(HashMap::new()),
            leases: Mutex::new(Leases::default()),
            idle: Mutex::new(HashMap::new()),
            shell_ok: Mutex::new(std::collections::HashSet::new()),
            approvals: Mutex::new(HashMap::new()),
            rate: Mutex::new(HashMap::new()),
        })
    }

    /// 前端上报 AI 分步任务开始 / 结束占用某会话
    pub fn set_agent_lease(&self, session_id: &str, on: bool) {
        let mut l = self.leases.lock().unwrap();
        if on {
            l.agent.insert(session_id.to_string());
        } else {
            l.agent.remove(session_id);
        }
    }

    /// 前端回答终端是否空闲;`req_id` 不是挂起中的请求时返回 false
    pub fn idle_reply(&self, req_id: &str, r: std::result::Result<(), String>) -> bool {
        match self.idle.lock().unwrap().remove(req_id) {
            Some(tx) => tx.send(r).is_ok(),
            None => false,
        }
    }

    /// 用户在弹窗里点了允许/拒绝。id 不是当前待确认的请求时返回 false。
    pub fn respond_pair(&self, id: &str, approve: bool) -> bool {
        if !self.gate.lock().unwrap().finish(id, approve, Instant::now()) {
            return false;
        }
        if let Some(tx) = self.waiters.lock().unwrap().remove(id) {
            let _ = tx.send(approve);
        }
        true
    }

    /// 撤销一个客户端:令牌立即失效,现有连接立即断开
    pub fn revoke(&self, id: &str) -> Result<bool> {
        let done = store::revoke(&self.db, id)?;
        self.disconnect(id);
        self.ui.clients_changed();
        Ok(done)
    }

    pub fn revoke_all(&self) -> Result<()> {
        for id in store::revoke_all(&self.db)? {
            self.disconnect(&id);
        }
        self.ui.clients_changed();
        Ok(())
    }

    /// 前端回传屏幕;`req_id` 不是挂起中的请求(已超时等)时返回 false
    pub fn screen_reply(&self, req_id: &str, r: std::result::Result<Snapshot, String>) -> bool {
        match self.screens.pending.lock().unwrap().remove(req_id) {
            Some(tx) => tx.send(r).is_ok(),
            None => false,
        }
    }

    /// 用户在读屏许可弹窗里点了允许/拒绝;`id` 不是当前弹窗时返回 false
    pub fn respond_screen_consent(&self, id: &str, allow: bool) -> bool {
        let mut slot = self.screens.consent.lock().unwrap();
        if slot.as_ref().map(|(i, _)| i.as_str()) != Some(id) {
            return false;
        }
        let (_, tx) = slot.take().unwrap();
        tx.send(allow).is_ok()
    }

    /// 用户在审批弹窗里点了批准 / 拒绝;`id` 不是挂起中的审批(已超时、已处理)时返回 false
    pub fn respond_approval(&self, id: &str, approve: bool) -> bool {
        // 持锁发送:等待方在锁内移除失败后 try_recv,一定能看到这里发出的决定
        let mut m = self.approvals.lock().unwrap();
        match m.remove(id) {
            Some(tx) => tx.send(approve).is_ok(),
            None => false,
        }
    }

    /// 滑动一分钟窗口内的次数限制
    fn check_rate(&self, client_id: &str) -> std::result::Result<(), RpcError> {
        let now = Instant::now();
        let mut m = self.rate.lock().unwrap();
        let q = m.entry(client_id.to_string()).or_default();
        while q.front().is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60)) {
            q.pop_front();
        }
        if q.len() >= RATE_PER_MIN {
            return Err(RpcError::new(kind::RATE_LIMITED, format!("每分钟最多执行 {RATE_PER_MIN} 条命令,稍后再试")));
        }
        q.push_back(now);
        Ok(())
    }

    /// 弹审批并等用户决定;到 `deadline` 自动拒绝
    #[allow(clippy::too_many_arguments)]
    async fn ask_approval(
        &self,
        client: &store::BridgeClient,
        s: &SessionInfo,
        command: &str,
        why: String,
        client_reason: Option<String>,
        total: Duration,
        deadline: tokio::time::Instant,
        r: &mut Reader,
        tok: &CancellationToken,
    ) -> std::result::Result<(), RpcError> {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, mut rx) = oneshot::channel();
        self.approvals.lock().unwrap().insert(id.clone(), tx);
        self.ui.approval_request(&ApprovalPrompt {
            id: id.clone(),
            client_name: client.name.clone(),
            session_id: s.id.clone(),
            host_name: s.host_name.clone(),
            user: s.user.clone(),
            addr: s.addr.clone(),
            command: command.to_string(),
            why,
            client_reason,
            timeout_sec: total.as_secs(),
        });
        // None = 超时,Some(None) = 客户端离开,Some(Some(b)) = 用户决定
        let got = tokio::select! {
            d = &mut rx => Some(d.ok()),
            _ = tokio::time::sleep_until(deadline) => None,
            _ = tok.cancelled() => Some(None),
            _ = client_gone(r) => Some(None),
        };
        let decided = match got {
            Some(Some(b)) => Some(b),
            other => {
                if self.approvals.lock().unwrap().remove(&id).is_some() {
                    self.ui.approval_closed(&id);
                    return Err(match other {
                        None => RpcError::new(kind::APPROVAL_TIMEOUT, "用户没有及时批准,已自动拒绝"),
                        _ => RpcError::new(kind::BAD_REQUEST, "连接已断开"),
                    });
                }
                // 用户恰好在到期的同时点了:以用户的决定为准
                rx.try_recv().ok()
            }
        };
        if decided == Some(true) {
            return Ok(());
        }
        let _ = activity::log(
            &self.db,
            &activity::Entry {
                client_id: &client.id,
                client_name: &client.name,
                session_id: &s.id,
                host_name: &s.host_name,
                action: activity::ACT_COMMAND_DENIED,
                detail: command,
            },
        );
        self.ui.activity_changed();
        Err(RpcError::new(kind::APPROVAL_DENIED, "用户拒绝执行这条命令"))
    }

    /// 放弃等待一步:命令可能还在跑,会话转入残留,请前端给出「终端已空闲」入口
    fn abandon_step(&self, session_id: &str, step_id: &str) {
        self.sessions.cancel(session_id, step_id);
        self.ui.terminal_stale(session_id);
    }

    /// 前端切换标签时上报当前活动会话
    pub fn set_active(&self, id: Option<String>) {
        *self.active.lock().unwrap() = id;
    }

    pub fn is_online(&self, id: &str) -> bool {
        self.conns.lock().unwrap().get(id).is_some_and(|v| !v.is_empty())
    }

    fn disconnect(&self, id: &str) {
        if let Some(v) = self.conns.lock().unwrap().remove(id) {
            for (_, t) in v {
                t.cancel();
            }
        }
    }

    fn register(&self, id: &str, tok: &CancellationToken) -> u64 {
        static N: AtomicU64 = AtomicU64::new(1);
        let n = N.fetch_add(1, Ordering::Relaxed);
        self.conns.lock().unwrap().entry(id.to_string()).or_default().push((n, tok.clone()));
        n
    }

    fn unregister(&self, id: &str, n: u64) {
        let mut m = self.conns.lock().unwrap();
        if let Some(v) = m.get_mut(id) {
            v.retain(|(k, _)| *k != n);
            if v.is_empty() {
                m.remove(id);
            }
        }
    }

    /// 接受连接直到 `stop`;停止时断开所有连接(连接令牌都是 `stop` 的子令牌)
    pub async fn serve(self: Arc<Self>, listener: Listener, stop: CancellationToken) {
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                r = listener.accept() => match r {
                    Ok((io, peer)) => {
                        let me = self.clone();
                        let tok = stop.child_token();
                        tokio::spawn(async move { me.handle(io, peer, tok).await });
                    }
                    Err(e) => {
                        eprintln!("[bridge] accept 失败: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                },
            }
        }
        // listener 在这里 drop:Unix 下删除 socket 文件
    }

    async fn handle(self: Arc<Self>, io: Box<dyn Io>, peer: Peer, tok: CancellationToken) {
        let (r, mut w) = tokio::io::split(io);
        let mut r = BufReader::new(r);
        let first: Request = tokio::select! {
            _ = tok.cancelled() => return,
            f = tokio::time::timeout(FIRST_FRAME_TIMEOUT, read_frame(&mut r, MAX_FRAME)) => match f {
                Ok(Ok(Some(req))) => req,
                _ => return,
            },
        };
        if !self.allowed() {
            return drop(reply_err(&mut w, first.id, kind::BRIDGE_DISABLED, DISABLED_MSG).await);
        }
        match first.method.as_str() {
            msg::M_HELLO => self.session(first, r, w, tok).await,
            msg::M_PAIR_REQUEST => self.pair(first, r, w, peer, tok).await,
            _ => {
                let _ = reply_err(&mut w, first.id, kind::UNAUTHORIZED, "需要先运行 kite pair 配对").await;
            }
        }
    }

    /// 已配对客户端的会话:握手成功后循环处理请求
    async fn session(&self, hello: Request, mut r: Reader, mut w: Writer, tok: CancellationToken) {
        let p: HelloParams = match params(&hello) {
            Ok(p) => p,
            Err(e) => return drop(write_frame(&mut w, &Response::err(hello.id, e)).await),
        };
        if p.protocol != PROTOCOL {
            let m = format!("协议版本不一致(桌面端 {PROTOCOL},命令行 {}),请把两者升级到同一版本", p.protocol);
            return drop(reply_err(&mut w, hello.id, kind::PROTOCOL_MISMATCH, m).await);
        }
        let hash = pairing::token_hash(&p.token);
        let Ok(Some(client)) = store::find_active(&self.db, &hash) else {
            return drop(reply_err(&mut w, hello.id, kind::UNAUTHORIZED, "令牌无效或已被撤销,请重新运行 kite pair").await);
        };
        let n = self.register(&client.id, &tok);
        // 查库与登记之间若刚好被撤销,登记会漏掉这次断开 —— 登记后再查一次
        if !matches!(store::find_active(&self.db, &hash), Ok(Some(_))) {
            self.unregister(&client.id, n);
            return drop(reply_err(&mut w, hello.id, kind::UNAUTHORIZED, "令牌已被撤销").await);
        }
        let _ = store::touch(&self.db, &client.id);
        self.ui.clients_changed();
        let res = HelloResult {
            client_id: client.id.clone(),
            client_name: client.name.clone(),
            desktop_version: self.version.clone(),
        };
        if write_frame(&mut w, &Response::ok(hello.id, json(&res))).await.is_ok() {
            loop {
                let req: Request = tokio::select! {
                    _ = tok.cancelled() => break,
                    f = read_frame(&mut r, MAX_FRAME) => match f {
                        Ok(Some(req)) => req,
                        _ => break,
                    },
                };
                // 平台随时可能关掉开关:每个请求都查一次缓存
                let (resp, close) = if !self.allowed() {
                    (Response::err(req.id, RpcError::new(kind::BRIDGE_DISABLED, DISABLED_MSG)), true)
                } else {
                    self.dispatch(&client, &req, &mut r, &tok).await
                };
                if write_frame(&mut w, &resp).await.is_err() || close {
                    break;
                }
            }
        }
        self.unregister(&client.id, n);
        self.ui.clients_changed();
    }

    /// 已握手连接上的业务请求;返回响应与是否随后断开
    async fn dispatch(
        &self,
        client: &store::BridgeClient,
        req: &Request,
        r: &mut Reader,
        tok: &CancellationToken,
    ) -> (Response, bool) {
        let r = match req.method.as_str() {
            msg::M_PING => Ok(serde_json::json!("pong")),
            msg::M_SCREEN_READ => self.read_screen(client, req, r, tok).await,
            msg::M_COMMAND_RUN => self.run_command(client, req, r, tok).await,
            msg::M_HOSTS_LIST => self.list_hosts(req),
            msg::M_SESSIONS_LIST => Ok(json(&self.list_sessions())),
            msg::M_HELLO => {
                return (Response::err(req.id, RpcError::new(kind::BAD_REQUEST, "同一连接内不能再次握手")), true);
            }
            m => Err(RpcError::new(kind::METHOD_NOT_FOUND, format!("未知方法 {m}"))),
        };
        match r {
            Ok(v) => (Response::ok(req.id, v), false),
            Err(e) => (Response::err(req.id, e), false),
        }
    }

    fn allowed(&self) -> bool {
        crate::features::cached(&self.db).bridge_allowed()
    }

    /// 只连接已打开的 SSH 会话:本地终端不对外
    fn ssh_sessions(&self) -> Vec<SessionInfo> {
        self.sessions.sessions().into_iter().filter(|s| s.kind != "local").collect()
    }

    fn list_hosts(&self, req: &Request) -> std::result::Result<serde_json::Value, RpcError> {
        let p: HostsListParams = if req.params.is_null() { HostsListParams::default() } else { params(req)? };
        let internal = |e: crate::error::AppError| RpcError::new("INTERNAL", e.to_string());
        let groups: HashMap<String, String> =
            self.db.list_groups().map_err(internal)?.into_iter().map(|g| (g.id, g.name)).collect();
        let sessions = self.ssh_sessions();
        let q = p.query.as_deref().map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
        let hosts = self
            .db
            .list_hosts()
            .map_err(internal)?
            .into_iter()
            .map(|h| HostView {
                group: groups.get(&h.group_id).cloned().unwrap_or_default(),
                auth: if h.key_id.is_some() { "key" } else { "password" }.into(),
                sessions: sessions
                    .iter()
                    .filter(|s| s.host_id == h.id && s.state == "connected")
                    .map(|s| s.id.clone())
                    .collect(),
                id: h.id,
                name: h.name,
                addr: h.addr,
                port: h.port,
                user: h.user,
                tags: h.tags,
            })
            .filter(|h| match &q {
                None => true,
                Some(q) => [&h.name, &h.addr, &h.user, &h.group]
                    .into_iter()
                    .chain(h.tags.iter())
                    .any(|f| f.to_lowercase().contains(q.as_str())),
            })
            .collect();
        Ok(json(&HostsListResult { hosts }))
    }

    /// 按会话 id、主机名(不区分大小写)或主机 id 找会话。按主机找时只认恰好一个已连接会话 —— 不猜。
    fn resolve_session(&self, all: &[SessionInfo], q: &str) -> std::result::Result<SessionInfo, RpcError> {
        let q = q.trim();
        if q.is_empty() {
            return Err(RpcError::new(kind::BAD_REQUEST, "需要指定会话 id 或主机名"));
        }
        if let Some(s) = all.iter().find(|s| s.id == q) {
            return Ok(s.clone());
        }
        let ql = q.to_lowercase();
        let on_host: Vec<&SessionInfo> = all.iter().filter(|s| s.host_id == q || s.host_name.to_lowercase() == ql).collect();
        let mut connected: Vec<&SessionInfo> = on_host.iter().copied().filter(|s| s.state == "connected").collect();
        connected.sort_by(|a, b| a.id.cmp(&b.id));
        match connected.as_slice() {
            [one] => Ok((*one).clone()),
            [] => {
                let known = !on_host.is_empty()
                    || self.db.list_hosts().is_ok_and(|hs| hs.iter().any(|h| h.id == q || h.name.to_lowercase() == ql));
                Err(RpcError::new(
                    kind::SESSION_NOT_FOUND,
                    if known {
                        format!("主机「{q}」没有已连接的会话,请先在 KiteTerm 中连接该主机")
                    } else {
                        format!("找不到会话或主机「{q}」,可用 kite sessions 查看已打开的会话")
                    },
                ))
            }
            many => {
                let ids: Vec<String> = many.iter().map(|s| s.id.clone()).collect();
                Err(RpcError::new(
                    kind::SESSION_AMBIGUOUS,
                    format!("主机「{q}」有多个已连接的会话,请用会话 id 指定:{}", ids.join("、")),
                )
                .with_candidates(ids))
            }
        }
    }

    /// `screen.read`:许可 → 向前端要屏幕 → 截到请求的行数 → 脱敏 → 记日志
    async fn read_screen(
        &self,
        client: &store::BridgeClient,
        req: &Request,
        r: &mut Reader,
        tok: &CancellationToken,
    ) -> std::result::Result<serde_json::Value, RpcError> {
        let p: ScreenReadParams = params(req)?;
        let all = self.ssh_sessions();
        // 会话断开或关闭后许可作废(同 id 重连也要重新确认)
        {
            let live: std::collections::HashSet<&str> =
                all.iter().filter(|s| s.state == "connected").map(|s| s.id.as_str()).collect();
            self.screens.grants.lock().unwrap().retain(|(_, sid)| live.contains(sid.as_str()));
        }
        let s = self.resolve_session(&all, &p.session)?;
        let scrollback = p.scrollback.unwrap_or(0).min(screen::MAX_SCROLLBACK);
        let entry = |action: &'static str, detail: &str| {
            let _ = activity::log(
                &self.db,
                &activity::Entry {
                    client_id: &client.id,
                    client_name: &client.name,
                    session_id: &s.id,
                    host_name: &s.host_name,
                    action,
                    detail,
                },
            );
            self.ui.activity_changed();
        };

        let key = (client.id.clone(), s.id.clone());
        let granted = screen::policy(&self.db) == ScreenPolicy::Always || self.screens.grants.lock().unwrap().contains(&key);
        if !granted {
            let denied = |m: &str| RpcError::new(kind::SCREEN_DENIED, m);
            match self.ask_consent(client, &s, r, tok).await {
                Consent::Allowed => {
                    self.screens.grants.lock().unwrap().insert(key);
                }
                Consent::Denied => {
                    entry(activity::ACT_SCREEN_DENIED, "");
                    return Err(denied("用户拒绝了读屏"));
                }
                Consent::Timeout => return Err(denied("没有在 KiteTerm 中确认读屏,已取消")),
                Consent::Busy => return Err(denied("另一个读屏请求正在等待确认,请稍后再试")),
                Consent::Gone => return Err(denied("连接已断开")),
            }
        }

        let req_id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.screens.pending.lock().unwrap().insert(req_id.clone(), tx);
        self.ui.screen_request(&ScreenRequest { req_id: req_id.clone(), session_id: s.id.clone(), scrollback });
        let got = tokio::select! {
            v = rx => v.ok(),
            _ = tokio::time::sleep(self.t.screen) => None,
            _ = tok.cancelled() => None,
        };
        self.screens.pending.lock().unwrap().remove(&req_id);
        let snap = match got {
            Some(Ok(snap)) => snap,
            Some(Err(m)) => return Err(RpcError::new(kind::SCREEN_UNAVAILABLE, format!("KiteTerm 读取屏幕失败:{m}"))),
            None => return Err(RpcError::new(kind::SCREEN_UNAVAILABLE, "KiteTerm 窗口没有及时回传屏幕,请确认应用没有卡住")),
        };

        let mut lines = snap.lines;
        let keep = snap.rows as usize + scrollback as usize;
        if lines.len() > keep {
            lines.drain(..lines.len() - keep);
        }
        let (lines, redacted) = screen::redact(lines);
        let mut detail = if scrollback > 0 { format!("可见区 + 回滚 {scrollback} 行") } else { "可见区".to_string() };
        if redacted > 0 {
            detail.push_str(&format!(",已隐藏 {redacted} 行"));
        }
        entry(activity::ACT_SCREEN_READ, &detail);
        Ok(json(&ScreenReadResult {
            session: s.id,
            host: s.host_name,
            cols: snap.cols,
            rows: snap.rows,
            alternate: snap.alternate,
            cursor: snap.cursor,
            lines,
            redacted,
        }))
    }

    /// 会话被谁占着:`agent`(AI 分步任务)/ `external`(外部命令正在执行)
    fn busy(&self, session_id: &str) -> Option<&'static str> {
        let l = self.leases.lock().unwrap();
        if l.agent.contains(session_id) {
            Some("agent")
        } else if l.external.contains(session_id) {
            Some("external")
        } else {
            None
        }
    }

    /// `command.run`:解析会话 → 只读判定 → 占用会话 → 检查登录 shell → 前端确认空闲 → 注入执行。
    ///
    /// 只认本地 `cmdguard::judge`:外部客户端没有「声明只读」这一票。需批准的命令本步一律不执行。
    async fn run_command(
        &self,
        client: &store::BridgeClient,
        req: &Request,
        r: &mut Reader,
        tok: &CancellationToken,
    ) -> std::result::Result<serde_json::Value, RpcError> {
        let p: CommandRunParams = params(req)?;
        let command = p.command.trim();
        if command.is_empty() {
            return Err(RpcError::new(kind::BAD_REQUEST, "命令不能为空"));
        }
        let total = match p.timeout_sec {
            None => self.t.approval,
            Some(n) if (1..=MAX_APPROVAL_SEC).contains(&n) => Duration::from_secs(n.into()),
            Some(_) => return Err(RpcError::new(kind::BAD_REQUEST, format!("timeoutSec 需在 1–{MAX_APPROVAL_SEC} 之间"))),
        };
        let deadline = tokio::time::Instant::now() + total;
        self.check_rate(&client.id)?;
        let all = self.ssh_sessions();
        {
            let live: std::collections::HashSet<&str> =
                all.iter().filter(|s| s.state == "connected").map(|s| s.id.as_str()).collect();
            self.shell_ok.lock().unwrap().retain(|sid| live.contains(sid.as_str()));
        }
        let s = self.resolve_session(&all, &p.session)?;
        if s.state != "connected" {
            return Err(RpcError::new(kind::SESSION_NOT_FOUND, format!("会话 {} 当前未连接,请先在 KiteTerm 中重新连接", s.id)));
        }
        let needs = match crate::cmdguard::judge(command) {
            crate::cmdguard::Verdict::NeedsApproval(why) => Some(why),
            _ => None,
        };

        let _lease = self.take_lease(&s.id)?;
        if !self.shell_ok.lock().unwrap().contains(&s.id) {
            if let Err(m) = self.sessions.check_shell(&s.id).await {
                return Err(RpcError::new(kind::SHELL_UNSUPPORTED, m));
            }
            self.shell_ok.lock().unwrap().insert(s.id.clone());
        }
        let approved = needs.is_some();
        if let Some(why) = needs {
            self.ask_approval(client, &s, command, why.to_string(), p.reason.clone(), total, deadline, r, tok).await?;
        }
        // 批准后再确认一次:等批准期间用户可能开始打字了
        self.ensure_idle(&s.id, tok).await?;

        let step_id = uuid::Uuid::new_v4().to_string();
        let exec = self.sessions.exec(&s.id, &step_id, command, approved);
        tokio::pin!(exec);
        let out = tokio::select! {
            res = &mut exec => res,
            // 批准的步骤:到总时限放弃等待,交回已收到的输出(命令可能还在跑,不补发 Ctrl-C)
            _ = tokio::time::sleep_until(deadline), if approved => {
                self.abandon_step(&s.id, &step_id);
                match tokio::time::timeout(Duration::from_secs(5), &mut exec).await {
                    Ok(res) => res,
                    Err(_) => return Err(RpcError::new("INTERNAL", "放弃等待后会话没有交回输出")),
                }
            }
            _ = client_gone(r) => {
                self.abandon_step(&s.id, &step_id);
                return Err(RpcError::new(kind::BAD_REQUEST, "连接已断开"));
            }
            _ = tok.cancelled() => {
                self.abandon_step(&s.id, &step_id);
                return Err(RpcError::new(kind::BAD_REQUEST, "连接已断开"));
            }
        };
        let res = out.map_err(|e| {
            let m = e.0;
            if m.starts_with("AGENT_BUSY") {
                RpcError::new(kind::SESSION_BUSY, "上一条命令可能还在终端里运行,等它结束或在 KiteTerm 里确认终端已空闲后再试")
            } else if m.starts_with("AGENT_NO_SESSION") || m.starts_with("AGENT_SESSION_CLOSED") || m.starts_with("AGENT_STEP_ABORTED") {
                RpcError::new(kind::SESSION_NOT_FOUND, "会话已关闭或断开")
            } else {
                RpcError::new("INTERNAL", m)
            }
        })?;

        let ended_by = serde_json::to_value(res.ended_by).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        let outcome = match res.ended_by {
            crate::agent::StepEnd::Exit => format!("退出码 {}", res.exit_code),
            crate::agent::StepEnd::TimedOut => "等待超时".to_string(),
            crate::agent::StepEnd::Interrupted => "被中断".to_string(),
        };
        let _ = activity::log(
            &self.db,
            &activity::Entry {
                client_id: &client.id,
                client_name: &client.name,
                session_id: &s.id,
                host_name: &s.host_name,
                action: if approved { activity::ACT_COMMAND_APPROVED } else { activity::ACT_COMMAND_RUN },
                detail: &format!("{command}({outcome})"),
            },
        );
        self.ui.activity_changed();
        Ok(json(&CommandRunResult {
            session: s.id.clone(),
            host: s.host_name.clone(),
            verdict: if approved { "approved" } else { "readonly" }.into(),
            exit_code: res.exit_code,
            ended_by,
            output: res.output,
            truncated: res.truncated,
        }))
    }

    /// 占用会话执行一条外部命令;AI 分步任务或另一条外部命令正占着时返回 `SESSION_BUSY`
    fn take_lease(&self, session_id: &str) -> std::result::Result<LeaseGuard<'_>, RpcError> {
        let mut l = self.leases.lock().unwrap();
        if l.agent.contains(session_id) {
            return Err(RpcError::new(kind::SESSION_BUSY, "AI 分步任务正在使用这个会话,等任务结束后再试"));
        }
        if !l.external.insert(session_id.to_string()) {
            return Err(RpcError::new(kind::SESSION_BUSY, "另一条外部命令正在这个会话里执行,稍后再试"));
        }
        Ok(LeaseGuard { bridge: self, session_id: session_id.to_string() })
    }

    /// 请前端确认终端空闲:用户没在打字、没开全屏程序。确认不了一律当作不空闲
    async fn ensure_idle(&self, session_id: &str, tok: &CancellationToken) -> std::result::Result<(), RpcError> {
        let req_id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.idle.lock().unwrap().insert(req_id.clone(), tx);
        self.ui.idle_check(&IdleRequest { req_id: req_id.clone(), session_id: session_id.to_string() });
        let got = tokio::select! {
            v = rx => v.ok(),
            _ = tokio::time::sleep(self.t.idle) => None,
            _ = tok.cancelled() => None,
        };
        self.idle.lock().unwrap().remove(&req_id);
        match got {
            Some(Ok(())) => Ok(()),
            Some(Err(why)) => Err(RpcError::new(kind::TERMINAL_NOT_IDLE, format!("{why},稍后再试"))),
            None => Err(RpcError::new(kind::TERMINAL_NOT_IDLE, "KiteTerm 没有及时确认终端是否空闲,稍后再试")),
        }
    }

    /// 弹读屏许可;同时只允许一个
    async fn ask_consent(&self, client: &store::BridgeClient, s: &SessionInfo, r: &mut Reader, tok: &CancellationToken) -> Consent {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, mut rx) = oneshot::channel();
        {
            let mut slot = self.screens.consent.lock().unwrap();
            if slot.is_some() {
                return Consent::Busy;
            }
            *slot = Some((id.clone(), tx));
        }
        self.ui.screen_consent(&ConsentPrompt {
            id: id.clone(),
            client_name: client.name.clone(),
            session_id: s.id.clone(),
            host_name: s.host_name.clone(),
        });
        let out = tokio::select! {
            d = &mut rx => if d.unwrap_or(false) { Consent::Allowed } else { Consent::Denied },
            _ = tokio::time::sleep(self.t.consent) => Consent::Timeout,
            _ = tok.cancelled() => Consent::Gone,
            _ = client_gone(r) => Consent::Gone,
        };
        if matches!(out, Consent::Allowed | Consent::Denied) {
            return out;
        }
        let mut slot = self.screens.consent.lock().unwrap();
        if slot.as_ref().map(|(i, _)| i.as_str()) == Some(id.as_str()) {
            *slot = None;
            drop(slot);
            self.ui.screen_consent_closed(&id);
            out
        } else {
            // 用户恰好在到期的同时点了:以用户的决定为准
            drop(slot);
            match rx.try_recv() {
                Ok(true) if matches!(out, Consent::Timeout) => Consent::Allowed,
                Ok(false) => Consent::Denied,
                _ => out,
            }
        }
    }

    fn list_sessions(&self) -> SessionsListResult {
        let active = self.active.lock().unwrap().clone();
        let mut sessions: Vec<SessionView> = self
            .ssh_sessions()
            .into_iter()
            .map(|s| SessionView {
                active: active.as_deref() == Some(s.id.as_str()),
                busy: self.busy(&s.id).map(str::to_string),
                id: s.id,
                host_id: s.host_id,
                host_name: s.host_name,
                user: s.user,
                addr: s.addr,
                state: s.state,
                cols: s.cols,
                rows: s.rows,
            })
            .collect();
        sessions.sort_by(|a, b| (&a.host_name, &a.id).cmp(&(&b.host_name, &b.id)));
        SessionsListResult { sessions }
    }

    /// 配对:登记待确认请求 → 弹窗 → 等 `pair.wait` → 等用户决定 / 到期 / 客户端离开
    async fn pair(&self, req: Request, mut r: Reader, mut w: Writer, peer: Peer, tok: CancellationToken) {
        let p: PairRequestParams = match params(&req) {
            Ok(p) => p,
            Err(e) => return drop(write_frame(&mut w, &Response::err(req.id, e)).await),
        };
        if p.protocol != PROTOCOL {
            let m = format!("协议版本不一致(桌面端 {PROTOCOL},命令行 {}),请把两者升级到同一版本", p.protocol);
            return drop(reply_err(&mut w, req.id, kind::PROTOCOL_MISMATCH, m).await);
        }
        let name = pairing::sanitize_name(&p.name);
        let id = uuid::Uuid::new_v4().to_string();
        let begun = self.gate.lock().unwrap().begin(Instant::now(), id.clone(), name.clone(), pairing::new_code(), self.t.pair);
        let pending = match begun {
            Ok(p) => p,
            Err(BeginError::Busy) => {
                return drop(reply_err(&mut w, req.id, kind::PAIR_BUSY, "已有一个配对请求在等待确认").await)
            }
            Err(BeginError::Cooldown) => {
                return drop(reply_err(&mut w, req.id, kind::PAIR_BUSY, "刚拒绝过配对请求,请稍后再试").await)
            }
        };
        let (tx, mut rx) = oneshot::channel();
        self.waiters.lock().unwrap().insert(id.clone(), tx);
        self.ui.pair_prompt(&PairPrompt {
            id: id.clone(),
            name: name.clone(),
            code: pairing::display_code(&pending.code),
            pid: peer.pid,
            exe: peer.pid.and_then(exe_path),
        });
        let deadline = tokio::time::Instant::from_std(pending.deadline);
        let started = write_frame(
            &mut w,
            &Response::ok(req.id, json(&PairRequestResult { pairing_id: id.clone(), code: pending.code.clone() })),
        )
        .await
        .is_ok();

        // 1) 等客户端发 pair.wait
        let wait_id: std::result::Result<u64, Outcome> = if !started {
            Err(Outcome::Gone)
        } else {
            tokio::select! {
                _ = tok.cancelled() => Err(Outcome::Gone),
                _ = tokio::time::sleep_until(deadline) => Err(Outcome::Timeout),
                f = read_frame::<_, Request>(&mut r, MAX_FRAME) => match f {
                    Ok(Some(q)) if q.method == msg::M_PAIR_WAIT
                        && q.params.get("pairingId").and_then(|v| v.as_str()) == Some(id.as_str()) => Ok(q.id),
                    Ok(Some(q)) => Err(Outcome::BadWait(q.id)),
                    _ => Err(Outcome::Gone),
                },
            }
        };
        // 2) 等用户决定
        let wait_rid = wait_id.as_ref().ok().copied();
        let outcome = match wait_id {
            Err(o) => o,
            Ok(_) => tokio::select! {
                d = &mut rx => if d.unwrap_or(false) { Outcome::Approved } else { Outcome::Rejected },
                _ = tok.cancelled() => Outcome::Gone,
                _ = tokio::time::sleep_until(deadline) => Outcome::Timeout,
                // 等待期间客户端不该再发任何东西;读到数据或断开都按取消处理
                _ = read_frame::<_, serde_json::Value>(&mut r, MAX_FRAME) => Outcome::Gone,
            },
        };
        // 用户的决定与到期/离开同时发生时,以门上的结果为准
        let outcome = match outcome {
            Outcome::Approved | Outcome::Rejected => outcome,
            other => {
                if self.gate.lock().unwrap().finish(&id, false, Instant::now()) {
                    self.waiters.lock().unwrap().remove(&id);
                    self.ui.pair_closed(&id);
                    other
                } else {
                    match rx.try_recv() {
                        Ok(true) if !matches!(other, Outcome::Gone | Outcome::BadWait(_)) => Outcome::Approved,
                        _ => other,
                    }
                }
            }
        };
        let rid = match (wait_rid, &outcome) {
            (Some(i), _) => Some(i),
            (_, Outcome::BadWait(i)) => Some(*i),
            _ => None,
        };
        let Some(rid) = rid else { return };
        let resp = match outcome {
            Outcome::Approved => {
                let token = pairing::new_token();
                match store::insert(&self.db, &name, &pairing::token_hash(&token)) {
                    Ok(c) => {
                        self.ui.clients_changed();
                        Response::ok(rid, json(&PairWaitResult { client_id: c.id, token }))
                    }
                    Err(e) => Response::err(rid, RpcError::new(kind::BAD_REQUEST, format!("保存配对失败: {e}"))),
                }
            }
            Outcome::Rejected => Response::err(rid, RpcError::new(kind::PAIR_REJECTED, "配对请求被拒绝")),
            Outcome::Timeout => Response::err(rid, RpcError::new(kind::PAIR_TIMEOUT, "配对请求无人确认,已超时")),
            Outcome::BadWait(_) => Response::err(rid, RpcError::new(kind::BAD_REQUEST, "配对请求之后只能发送对应的 pair.wait")),
            Outcome::Gone => return,
        };
        let _ = write_frame(&mut w, &resp).await;
    }
}

enum Outcome {
    Approved,
    Rejected,
    Timeout,
    /// 客户端断开或桥停止
    Gone,
    /// 发来的不是对应的 pair.wait(带请求 id 以便回错)
    BadWait(u64),
}

type Reader = BufReader<ReadHalf<Box<dyn Io>>>;
type Writer = WriteHalf<Box<dyn Io>>;

enum Consent {
    Allowed,
    Denied,
    Timeout,
    Busy,
    Gone,
}

/// 客户端断开时返回;等待期间收到数据(客户端不该发)就一直挂着,留给之后的读循环处理
async fn client_gone(r: &mut Reader) {
    use tokio::io::AsyncBufReadExt;
    if let Ok(b) = r.fill_buf().await {
        if !b.is_empty() {
            std::future::pending::<()>().await;
        }
    }
}

fn params<T: serde::de::DeserializeOwned>(req: &Request) -> std::result::Result<T, RpcError> {
    serde_json::from_value(req.params.clone()).map_err(|e| RpcError::new(kind::BAD_REQUEST, format!("参数不合法: {e}")))
}

fn json<T: Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

async fn reply_err(w: &mut Writer, id: u64, k: &str, m: impl Into<String>) -> std::io::Result<()> {
    write_frame(w, &Response::err(id, RpcError::new(k, m))).await
}

/// 对端进程的可执行文件路径(仅供弹窗展示)
fn exe_path(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| p.display().to_string())
    }
    #[cfg(target_os = "macos")]
    {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY:buf 长度与传入的大小一致
        let n = unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr() as *mut libc::c_void, buf.len() as u32) };
        (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;
    use kite_bridge_proto::endpoint::{bind, connect};
    use kite_bridge_proto::msg::*;
    use crate::models::SessionInfo;
    use kite_bridge_proto::PROTOCOL;
    use serde_json::{json, Value};
    use tokio::sync::mpsc;

    #[derive(Debug, Clone, PartialEq)]
    enum Ev {
        Prompt(PairPrompt),
        Closed(String),
        Changed,
        Screen(ScreenRequest),
        Consent(ConsentPrompt),
        ConsentClosed(String),
        Activity,
        Idle(IdleRequest),
        Approval(ApprovalPrompt),
        ApprovalClosed(String),
        Stale(String),
    }
    struct TestUi(mpsc::UnboundedSender<Ev>);
    impl Ui for TestUi {
        fn pair_prompt(&self, p: &PairPrompt) {
            let _ = self.0.send(Ev::Prompt(p.clone()));
        }
        fn pair_closed(&self, id: &str) {
            let _ = self.0.send(Ev::Closed(id.into()));
        }
        fn clients_changed(&self) {
            let _ = self.0.send(Ev::Changed);
        }
        fn screen_request(&self, r: &ScreenRequest) {
            let _ = self.0.send(Ev::Screen(r.clone()));
        }
        fn screen_consent(&self, p: &ConsentPrompt) {
            let _ = self.0.send(Ev::Consent(p.clone()));
        }
        fn screen_consent_closed(&self, id: &str) {
            let _ = self.0.send(Ev::ConsentClosed(id.into()));
        }
        fn activity_changed(&self) {
            let _ = self.0.send(Ev::Activity);
        }
        fn idle_check(&self, r: &IdleRequest) {
            let _ = self.0.send(Ev::Idle(r.clone()));
        }
        fn approval_request(&self, p: &ApprovalPrompt) {
            let _ = self.0.send(Ev::Approval(p.clone()));
        }
        fn approval_closed(&self, id: &str) {
            let _ = self.0.send(Ev::ApprovalClosed(id.into()));
        }
        fn terminal_stale(&self, sid: &str) {
            let _ = self.0.send(Ev::Stale(sid.into()));
        }
    }

    /// 假会话:列表可设;shell 探测结果可设;执行按队列依次给结果,队列空时一直挂着
    #[derive(Default)]
    struct FakeSessions {
        list: Mutex<Vec<SessionInfo>>,
        shell_err: Mutex<Option<String>>,
        shell_calls: Mutex<Vec<String>>,
        results: Mutex<std::collections::VecDeque<std::result::Result<AgentStepResult, String>>>,
        execs: Mutex<Vec<(String, String, String)>>,
        approved: Mutex<Vec<bool>>,
        cancels: Mutex<Vec<(String, String)>>,
        cancel_note: tokio::sync::Notify,
    }
    impl SessionSource for FakeSessions {
        fn sessions(&self) -> Vec<SessionInfo> {
            self.list.lock().unwrap().clone()
        }
        fn check_shell<'a>(&'a self, sid: &'a str) -> BoxFut<'a, std::result::Result<(), String>> {
            self.shell_calls.lock().unwrap().push(sid.to_string());
            let r = self.shell_err.lock().unwrap().clone();
            Box::pin(async move { r.map_or(Ok(()), Err) })
        }
        fn exec<'a>(&'a self, sid: &'a str, step: &'a str, cmd: &'a str, approved: bool) -> BoxFut<'a, Result<AgentStepResult>> {
            self.execs.lock().unwrap().push((sid.into(), step.into(), cmd.into()));
            self.approved.lock().unwrap().push(approved);
            let next = self.results.lock().unwrap().pop_front();
            Box::pin(async move {
                match next {
                    Some(r) => r.map_err(crate::error::AppError),
                    // 队列空:一直跑,直到被 cancel(像真的 gate 一样交回已收到的输出)
                    None => {
                        self.cancel_note.notified().await;
                        Ok(step_result(130, "partial", crate::agent::StepEnd::Interrupted))
                    }
                }
            })
        }
        fn cancel(&self, sid: &str, step: &str) {
            self.cancels.lock().unwrap().push((sid.into(), step.into()));
            self.cancel_note.notify_one();
        }
    }
    impl FakeSessions {
        fn set(&self, v: Vec<SessionInfo>) {
            *self.list.lock().unwrap() = v;
        }
        fn push(&self, r: std::result::Result<AgentStepResult, String>) {
            self.results.lock().unwrap().push_back(r);
        }
        fn execs(&self) -> Vec<(String, String, String)> {
            self.execs.lock().unwrap().clone()
        }
    }

    fn sess(id: &str, host_id: &str, kind: &str, state: &str) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            host_id: host_id.into(),
            host_name: format!("名-{host_id}"),
            user: "deploy".into(),
            addr: "10.0.1.5".into(),
            port: 22,
            state: state.into(),
            latency_ms: Some(3),
            cipher: "chacha20-poly1305".into(),
            cols: 120,
            rows: 32,
            recording: false,
            recording_since: None,
            kind: kind.into(),
        }
    }

    struct Fx {
        bridge: Arc<Bridge>,
        sessions: Arc<FakeSessions>,
        db: Arc<Db>,
        sock: std::path::PathBuf,
        ev: mpsc::UnboundedReceiver<Ev>,
        stop: CancellationToken,
    }
    impl Fx {
        async fn new(timeout: Duration) -> Fx {
            Fx::with(Timeouts { pair: timeout, screen: Duration::from_millis(500), consent: Duration::from_secs(3), idle: Duration::from_millis(500), approval: Duration::from_secs(3) }).await
        }
        async fn with(t: Timeouts) -> Fx {
            let dir = temp_dir("bridge-srv");
            let db = Arc::new(Db::open(dir.join("data")).unwrap());
            let (tx, ev) = mpsc::unbounded_channel();
            let sessions = Arc::new(FakeSessions::default());
            let bridge = Bridge::with_timeouts(db.clone(), Arc::new(TestUi(tx)), sessions.clone(), "9.9.9", t);
            let sock = dir.join("b").join("kite.sock");
            let l = bind(&sock).await.unwrap();
            let stop = CancellationToken::new();
            tokio::spawn(bridge.clone().serve(l, stop.clone()));
            Fx { bridge, sessions, db, sock, ev, stop }
        }
        async fn client(&self) -> C {
            let io = connect(&self.sock).await.unwrap();
            let (r, w) = tokio::io::split(io);
            C { r: BufReader::new(r), w, id: 0 }
        }
        /// 下一个读屏相关事件(跳过 Changed / Activity)
        async fn next_screen_ev(&mut self) -> Ev {
            loop {
                match tokio::time::timeout(Duration::from_secs(2), self.ev.recv()).await.expect("等事件超时").unwrap() {
                    Ev::Changed | Ev::Activity => continue,
                    e => return e,
                }
            }
        }
        async fn screen_req(&mut self) -> ScreenRequest {
            match self.next_screen_ev().await {
                Ev::Screen(r) => r,
                e => panic!("期望读屏请求,得到 {e:?}"),
            }
        }
        async fn consent(&mut self) -> ConsentPrompt {
            match self.next_screen_ev().await {
                Ev::Consent(p) => p,
                e => panic!("期望读屏许可弹窗,得到 {e:?}"),
            }
        }
        /// 回答下一个读屏请求
        async fn answer(&mut self, snap: Snapshot) -> ScreenRequest {
            let r = self.screen_req().await;
            assert!(self.bridge.screen_reply(&r.req_id, Ok(snap)));
            r
        }
        /// 下一个弹窗事件(跳过 Changed)
        async fn prompt(&mut self) -> PairPrompt {
            loop {
                match tokio::time::timeout(Duration::from_secs(2), self.ev.recv()).await.unwrap().unwrap() {
                    Ev::Prompt(p) => return p,
                    Ev::Changed => continue,
                    e => panic!("期望弹窗,得到 {e:?}"),
                }
            }
        }
        async fn closed_event(&mut self) -> String {
            loop {
                match tokio::time::timeout(Duration::from_secs(2), self.ev.recv()).await.unwrap().unwrap() {
                    Ev::Closed(id) => return id,
                    _ => continue,
                }
            }
        }
        /// 走完一次批准的配对,返回令牌与客户端 id
        async fn pair(&mut self, name: &str) -> (String, String) {
            let mut c = self.client().await;
            let r = c.call(M_PAIR_REQUEST, json!({"name": name, "cliVersion": "1", "protocol": PROTOCOL})).await.unwrap();
            let pr: PairRequestResult = serde_json::from_value(r.into_result().unwrap()).unwrap();
            let p = self.prompt().await;
            assert!(self.bridge.respond_pair(&p.id, true));
            let r = c.call(M_PAIR_WAIT, json!({"pairingId": pr.pairing_id})).await.unwrap();
            let w: PairWaitResult = serde_json::from_value(r.into_result().unwrap()).unwrap();
            (w.token, w.client_id)
        }
    }

    struct C {
        r: Reader,
        w: Writer,
        id: u64,
    }
    impl C {
        /// 发请求并读响应;连接已被对端关闭时返回 None
        async fn call(&mut self, method: &str, params: Value) -> Option<Response> {
            self.id += 1;
            if write_frame(&mut self.w, &Request::new(self.id, method, params)).await.is_err() {
                return None;
            }
            self.read().await
        }
        async fn read(&mut self) -> Option<Response> {
            tokio::time::timeout(Duration::from_secs(3), read_frame(&mut self.r, MAX_FRAME))
                .await
                .expect("读响应超时")
                .ok()
                .flatten()
        }
        async fn hello(&mut self, token: &str) -> Option<Response> {
            self.call(M_HELLO, json!({"token": token, "cliVersion": "1", "protocol": PROTOCOL})).await
        }
        /// 对端是否已关闭连接
        async fn is_closed(&mut self) -> bool {
            self.read().await.is_none()
        }
    }

    fn err_kind(r: Option<Response>) -> String {
        r.expect("应有响应").into_result().expect_err("应为错误").kind().to_string()
    }

    const T: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn 未知令牌握手被拒并断开() {
        let fx = Fx::new(T).await;
        let mut c = fx.client().await;
        assert_eq!(err_kind(c.hello("nope").await), kind::UNAUTHORIZED);
        assert!(c.is_closed().await);
    }

    #[tokio::test]
    async fn 第一条不是握手或配对请求时被拒并断开() {
        let fx = Fx::new(T).await;
        let mut c = fx.client().await;
        assert_eq!(err_kind(c.call(M_PING, json!(null)).await), kind::UNAUTHORIZED);
        assert!(c.is_closed().await);
        let mut c = fx.client().await;
        assert_eq!(err_kind(c.call(M_PAIR_WAIT, json!({"pairingId": "x"})).await), kind::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn 参数不合法返回_bad_request() {
        let fx = Fx::new(T).await;
        let mut c = fx.client().await;
        assert_eq!(err_kind(c.call(M_HELLO, json!({"token": 1})).await), kind::BAD_REQUEST);
        assert!(c.is_closed().await);
    }

    #[tokio::test]
    async fn 协议版本不符返回_protocol_mismatch() {
        let mut fx = Fx::new(T).await;
        let (token, _) = fx.pair("a").await;
        let mut c = fx.client().await;
        let r = c.call(M_HELLO, json!({"token": token, "cliVersion": "1", "protocol": PROTOCOL + 1})).await;
        assert_eq!(err_kind(r), kind::PROTOCOL_MISMATCH);
        let mut c = fx.client().await;
        let r = c.call(M_PAIR_REQUEST, json!({"name": "a", "cliVersion": "1", "protocol": 0})).await;
        assert_eq!(err_kind(r), kind::PROTOCOL_MISMATCH);
    }

    #[tokio::test]
    async fn 批准配对后拿到令牌_能握手_库里只有哈希() {
        let mut fx = Fx::new(T).await;
        let mut c = fx.client().await;
        let r = c
            .call(M_PAIR_REQUEST, json!({"name": "  Claude\u{1b} Code ", "cliVersion": "1", "protocol": PROTOCOL}))
            .await
            .unwrap();
        let pr: PairRequestResult = serde_json::from_value(r.into_result().unwrap()).unwrap();
        let p = fx.prompt().await;
        assert_eq!(p.id, pr.pairing_id);
        assert_eq!(p.name, "Claude Code", "名称经过清理");
        assert_eq!(p.code, pairing::display_code(&pr.code), "弹窗与命令行的比对码一致");
        assert_eq!(p.pid, Some(std::process::id()));
        assert!(fx.bridge.respond_pair(&p.id, true));
        let r = c.call(M_PAIR_WAIT, json!({"pairingId": pr.pairing_id})).await.unwrap();
        let w: PairWaitResult = serde_json::from_value(r.into_result().unwrap()).unwrap();
        assert!(c.is_closed().await, "配对结束即断开");

        let raw: Vec<String> = {
            let conn = fx.db.conn.lock().unwrap();
            let mut st = conn.prepare("SELECT token_hash FROM bridge_clients").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect()
        };
        assert_eq!(raw, vec![pairing::token_hash(&w.token)], "只存哈希,不存令牌原文");

        let mut c = fx.client().await;
        let h: HelloResult = serde_json::from_value(c.hello(&w.token).await.unwrap().into_result().unwrap()).unwrap();
        assert_eq!(h.client_id, w.client_id);
        assert_eq!(h.client_name, "Claude Code");
        assert_eq!(h.desktop_version, "9.9.9");
        assert_eq!(c.call(M_PING, json!(null)).await.unwrap().into_result().unwrap(), json!("pong"));
        assert!(store::find_active(&fx.db, &pairing::token_hash(&w.token)).unwrap().unwrap().last_used_at.is_some());
    }

    #[tokio::test]
    async fn 拒绝配对返回_pair_rejected_冷却期内再请求被拒() {
        let mut fx = Fx::new(T).await;
        let mut c = fx.client().await;
        let r = c.call(M_PAIR_REQUEST, json!({"name": "x", "cliVersion": "1", "protocol": PROTOCOL})).await.unwrap();
        let pr: PairRequestResult = serde_json::from_value(r.into_result().unwrap()).unwrap();
        let p = fx.prompt().await;
        assert!(fx.bridge.respond_pair(&p.id, false));
        assert_eq!(err_kind(c.call(M_PAIR_WAIT, json!({"pairingId": pr.pairing_id})).await), kind::PAIR_REJECTED);
        assert!(store::list(&fx.db).unwrap().is_empty());
        let mut c = fx.client().await;
        let r = c.call(M_PAIR_REQUEST, json!({"name": "x", "cliVersion": "1", "protocol": PROTOCOL})).await;
        assert_eq!(err_kind(r), kind::PAIR_BUSY);
    }

    #[tokio::test]
    async fn 已有待确认请求时第二个配对请求被拒() {
        let mut fx = Fx::new(T).await;
        let mut a = fx.client().await;
        a.call(M_PAIR_REQUEST, json!({"name": "a", "cliVersion": "1", "protocol": PROTOCOL})).await.unwrap();
        fx.prompt().await;
        let mut b = fx.client().await;
        let r = b.call(M_PAIR_REQUEST, json!({"name": "b", "cliVersion": "1", "protocol": PROTOCOL})).await;
        assert_eq!(err_kind(r), kind::PAIR_BUSY);
    }

    #[tokio::test]
    async fn 无人处理到期返回_pair_timeout_并关闭弹窗() {
        let mut fx = Fx::new(Duration::from_millis(200)).await;
        let mut c = fx.client().await;
        let r = c.call(M_PAIR_REQUEST, json!({"name": "a", "cliVersion": "1", "protocol": PROTOCOL})).await.unwrap();
        let pr: PairRequestResult = serde_json::from_value(r.into_result().unwrap()).unwrap();
        let p = fx.prompt().await;
        assert_eq!(err_kind(c.call(M_PAIR_WAIT, json!({"pairingId": pr.pairing_id})).await), kind::PAIR_TIMEOUT);
        assert_eq!(fx.closed_event().await, p.id);
        assert!(!fx.bridge.respond_pair(&p.id, true), "过期后再点允许无效");
        assert!(store::list(&fx.db).unwrap().is_empty());
    }

    #[tokio::test]
    async fn 等待确认时客户端断开_弹窗关闭() {
        let mut fx = Fx::new(T).await;
        let mut c = fx.client().await;
        let r = c.call(M_PAIR_REQUEST, json!({"name": "a", "cliVersion": "1", "protocol": PROTOCOL})).await.unwrap();
        let pr: PairRequestResult = serde_json::from_value(r.into_result().unwrap()).unwrap();
        let p = fx.prompt().await;
        // 发出 wait 后立刻断开(用户在命令行按了 Ctrl-C)
        write_frame(&mut c.w, &Request::new(9, M_PAIR_WAIT, json!({"pairingId": pr.pairing_id}))).await.unwrap();
        drop(c);
        assert_eq!(fx.closed_event().await, p.id);
        assert!(!fx.bridge.respond_pair(&p.id, true));
        assert!(store::list(&fx.db).unwrap().is_empty());
    }

    #[tokio::test]
    async fn pair_wait_的_id_不对时被拒且取消这次配对() {
        let mut fx = Fx::new(T).await;
        let mut c = fx.client().await;
        c.call(M_PAIR_REQUEST, json!({"name": "a", "cliVersion": "1", "protocol": PROTOCOL})).await.unwrap();
        let p = fx.prompt().await;
        assert_eq!(err_kind(c.call(M_PAIR_WAIT, json!({"pairingId": "other"})).await), kind::BAD_REQUEST);
        assert_eq!(fx.closed_event().await, p.id);
        assert!(!fx.bridge.respond_pair(&p.id, true));
    }

    #[tokio::test]
    async fn 同一连接再次握手被拒并断开() {
        let mut fx = Fx::new(T).await;
        let (token, _) = fx.pair("a").await;
        let mut c = fx.client().await;
        c.hello(&token).await.unwrap().into_result().unwrap();
        assert_eq!(err_kind(c.hello(&token).await), kind::BAD_REQUEST);
        assert!(c.is_closed().await);
    }

    #[tokio::test]
    async fn 未知方法返回_method_not_found_但不断开() {
        let mut fx = Fx::new(T).await;
        let (token, _) = fx.pair("a").await;
        let mut c = fx.client().await;
        c.hello(&token).await.unwrap().into_result().unwrap();
        assert_eq!(err_kind(c.call("list_hosts", json!({})).await), kind::METHOD_NOT_FOUND);
        assert_eq!(c.call(M_PING, json!(null)).await.unwrap().into_result().unwrap(), json!("pong"));
    }

    #[tokio::test]
    async fn 撤销立即断开在线连接_令牌失效() {
        let mut fx = Fx::new(T).await;
        let (token, id) = fx.pair("a").await;
        let (token_b, id_b) = fx.pair("b").await;
        let mut c = fx.client().await;
        c.hello(&token).await.unwrap().into_result().unwrap();
        let mut cb = fx.client().await;
        cb.hello(&token_b).await.unwrap().into_result().unwrap();
        assert!(fx.bridge.is_online(&id));
        assert!(fx.bridge.revoke(&id).unwrap());
        assert!(c.is_closed().await);
        assert!(!fx.bridge.is_online(&id));
        let mut c = fx.client().await;
        assert_eq!(err_kind(c.hello(&token).await), kind::UNAUTHORIZED);
        // 另一个客户端不受影响
        assert!(fx.bridge.is_online(&id_b));
        assert_eq!(cb.call(M_PING, json!(null)).await.unwrap().into_result().unwrap(), json!("pong"));
        fx.bridge.revoke_all().unwrap();
        assert!(cb.is_closed().await);
        assert!(store::list(&fx.db).unwrap().is_empty());
    }

    #[tokio::test]
    async fn 断开后不再在线() {
        let mut fx = Fx::new(T).await;
        let (token, id) = fx.pair("a").await;
        let mut c = fx.client().await;
        c.hello(&token).await.unwrap().into_result().unwrap();
        assert!(fx.bridge.is_online(&id));
        drop(c);
        for _ in 0..50 {
            if !fx.bridge.is_online(&id) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("断开后仍显示在线");
    }

    #[tokio::test]
    async fn 停止后断开所有连接_也不再接受新连接() {
        let mut fx = Fx::new(T).await;
        let (token, _) = fx.pair("a").await;
        let mut c = fx.client().await;
        c.hello(&token).await.unwrap().into_result().unwrap();
        fx.stop.cancel();
        assert!(c.is_closed().await);
        for _ in 0..50 {
            if connect(&fx.sock).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("停止后仍能连上");
    }

    // ---- 端到端:真实的 kite 命令行库 ----

    async fn cli(fx: &Fx, store: &std::path::Path, args: &[&str]) -> (i32, String, String) {
        let ctx = kite_cli::Ctx { endpoint: fx.sock.clone(), store: kite_cli::TokenStore::file(store.to_path_buf()) };
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let code = kite_cli::run(&args, &ctx, &mut o, &mut e).await;
        (code, String::from_utf8(o).unwrap(), String::from_utf8(e).unwrap())
    }

    #[tokio::test]
    async fn 命令行配对_确认后_status_成功_撤销后提示重新配对() {
        let mut fx = Fx::new(T).await;
        let store = temp_dir("bridge-cli-store");
        let fx_sock = fx.sock.clone();
        let st = store.clone();
        let task = tokio::spawn(async move {
            let ctx = kite_cli::Ctx { endpoint: fx_sock, store: kite_cli::TokenStore::file(st) };
            let args: Vec<String> = ["pair", "--name", "Claude Code"].iter().map(|s| s.to_string()).collect();
            let (mut o, mut e) = (Vec::new(), Vec::new());
            let code = kite_cli::run(&args, &ctx, &mut o, &mut e).await;
            (code, String::from_utf8(o).unwrap())
        });
        let p = fx.prompt().await;
        assert_eq!(p.name, "Claude Code");
        assert!(fx.bridge.respond_pair(&p.id, true));
        let (code, out) = task.await.unwrap();
        assert_eq!(code, kite_cli::exit::OK, "{out}");
        assert!(out.contains(&p.code), "命令行打印的比对码与弹窗一致:{out}");

        let (code, out, _) = cli(&fx, &store, &["status"]).await;
        assert_eq!(code, kite_cli::exit::OK);
        assert!(out.contains("9.9.9") && out.contains("Claude Code"), "{out}");

        let id = store::list(&fx.db).unwrap()[0].id.clone();
        fx.bridge.revoke(&id).unwrap();
        let (code, _, err) = cli(&fx, &store, &["status"]).await;
        assert_eq!(code, kite_cli::exit::UNPAIRED);
        assert!(err.contains("kite pair"), "{err}");
    }

    #[tokio::test]
    async fn 命令行配对被拒绝时不保存令牌() {
        let mut fx = Fx::new(T).await;
        let store = temp_dir("bridge-cli-store");
        let (sock, st) = (fx.sock.clone(), store.clone());
        let task = tokio::spawn(async move {
            let ctx = kite_cli::Ctx { endpoint: sock, store: kite_cli::TokenStore::file(st) };
            let (mut o, mut e) = (Vec::new(), Vec::new());
            let code = kite_cli::run(&["pair".to_string()], &ctx, &mut o, &mut e).await;
            (code, String::from_utf8(e).unwrap())
        });
        let p = fx.prompt().await;
        fx.bridge.respond_pair(&p.id, false);
        let (code, err) = task.await.unwrap();
        assert_eq!(code, kite_cli::exit::PAIR_FAILED);
        assert!(err.contains("拒绝"), "{err}");
        assert_eq!(kite_cli::TokenStore::file(store).get("default").unwrap(), None);
    }

    // ---- #80:列主机、列会话、cliBridge 开关 ----

    /// 配对并握手,返回可发业务请求的连接与令牌
    async fn authed(fx: &mut Fx) -> (C, String) {
        let (tok, _) = fx.pair("工具").await;
        let mut c = fx.client().await;
        c.hello(&tok).await.unwrap().into_result().unwrap();
        (c, tok)
    }

    /// 两台主机:prod-web-1(分组「线上」,用密钥,标签 nginx)与 Backup-DB(默认分组,用密码)
    fn seed_hosts(db: &Db) -> (crate::models::Host, crate::models::Host, String) {
        use crate::models::HostInput;
        let default_group = db.list_groups().unwrap()[0].name.clone();
        let g = db.create_group("线上").unwrap();
        let web = db
            .save_host(HostInput {
                id: None,
                name: "prod-web-1".into(),
                addr: Some("10.0.1.5".into()),
                port: Some(2222),
                user: Some("deploy".into()),
                group_id: Some(g.id),
                tags: Some(vec!["nginx".into()]),
                key_id: Some("k_secret_key_id".into()), vault_item_id: None,
            })
            .unwrap();
        let bk = db
            .save_host(HostInput {
                id: None,
                name: "Backup-DB".into(),
                addr: Some("db.internal".into()),
                port: Some(22),
                user: Some("root".into()),
                group_id: None,
                tags: Some(vec!["db".into()]),
                key_id: None, vault_item_id: None,
            })
            .unwrap();
        (web, bk, default_group)
    }

    /// 递归收集 JSON 里所有对象的键
    fn keys(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    out.push(k.to_lowercase());
                    keys(x, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| keys(x, out)),
            _ => {}
        }
    }

    fn assert_no_credentials(v: &Value) {
        let mut ks = Vec::new();
        keys(v, &mut ks);
        for k in &ks {
            for bad in ["key", "password", "passphrase", "secret", "token", "cipher"] {
                assert!(!k.contains(bad), "输出里不该有字段 {k}:{v}");
            }
        }
    }

    fn set_flags(db: &Db, f: impl FnOnce(&mut crate::features::Features)) {
        let mut x = crate::features::Features::unknown();
        f(&mut x);
        db.kv_set(crate::features::KV_CACHE, &serde_json::to_string(&x).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn 列主机_不含凭据_带分组认证方式与已连接的_ssh_会话() {
        let mut fx = Fx::new(T).await;
        let (web, bk, default_group) = seed_hosts(&fx.db);
        fx.sessions.set(vec![
            sess("s1", &web.id, "ssh", "connected"),
            sess("s2", &web.id, "ssh", "disconnected"),
            sess("l1", &web.id, "local", "connected"),
            sess("s3", &bk.id, "ssh", "connecting"),
        ]);
        let (mut c, _) = authed(&mut fx).await;
        let v = c.call(M_HOSTS_LIST, json!({})).await.unwrap().into_result().unwrap();
        assert_no_credentials(&v);
        assert!(!v.to_string().contains("k_secret_key_id"), "不暴露用的是哪把钥匙:{v}");
        let r: HostsListResult = serde_json::from_value(v).unwrap();
        assert_eq!(r.hosts.len(), 2);
        let w = r.hosts.iter().find(|h| h.id == web.id).unwrap();
        assert_eq!(
            (w.name.as_str(), w.addr.as_str(), w.port, w.user.as_str(), w.group.as_str(), w.auth.as_str()),
            ("prod-web-1", "10.0.1.5", 2222, "deploy", "线上", "key")
        );
        assert_eq!(w.tags, vec!["nginx".to_string()]);
        assert_eq!(w.sessions, vec!["s1".to_string()], "只列已连接的 SSH 会话,本地终端与断开的不算");
        let b = r.hosts.iter().find(|h| h.id == bk.id).unwrap();
        assert_eq!((b.auth.as_str(), b.group.as_str()), ("password", default_group.as_str()));
        assert!(b.sessions.is_empty(), "连接中的不算已连接");
    }

    async fn host_ids(c: &mut C, q: &str) -> Vec<String> {
        let v = c.call(M_HOSTS_LIST, json!({ "query": q })).await.unwrap().into_result().unwrap();
        let r: HostsListResult = serde_json::from_value(v).unwrap();
        let mut ids: Vec<String> = r.hosts.into_iter().map(|h| h.id).collect();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn 列主机_按名称地址用户分组标签过滤_不区分大小写() {
        let mut fx = Fx::new(T).await;
        let (web, bk, _) = seed_hosts(&fx.db);
        let (mut c, _) = authed(&mut fx).await;
        let mut both = vec![web.id.clone(), bk.id.clone()];
        both.sort();
        assert_eq!(host_ids(&mut c, "WEB-1").await, vec![web.id.clone()], "名称");
        assert_eq!(host_ids(&mut c, "db.INTERNAL").await, vec![bk.id.clone()], "地址");
        assert_eq!(host_ids(&mut c, "deploy").await, vec![web.id.clone()], "用户");
        assert_eq!(host_ids(&mut c, "线上").await, vec![web.id.clone()], "分组");
        assert_eq!(host_ids(&mut c, "NGINX").await, vec![web.id.clone()], "标签");
        assert_eq!(host_ids(&mut c, "  ").await, both, "空白查询等于不过滤");
        assert!(host_ids(&mut c, "nothing-here").await.is_empty());
        let v = c.call(M_HOSTS_LIST, json!(null)).await.unwrap().into_result().expect("不带参数也可以");
        assert_eq!(serde_json::from_value::<HostsListResult>(v).unwrap().hosts.len(), 2);
    }

    #[tokio::test]
    async fn 列会话_只有_ssh_会话_标出当前活动标签() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![
            sess("s2", "h2", "ssh", "disconnected"),
            sess("l1", "h1", "local", "connected"),
            sess("s1", "h1", "ssh", "connected"),
        ]);
        fx.bridge.set_active(Some("s2".into()));
        let (mut c, _) = authed(&mut fx).await;
        let v = c.call(M_SESSIONS_LIST, json!({})).await.unwrap().into_result().unwrap();
        assert_no_credentials(&v);
        let r: SessionsListResult = serde_json::from_value(v).unwrap();
        let ids: Vec<&str> = r.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["s1", "s2"], "本地终端不出现;按主机名、id 排序");
        let s1 = &r.sessions[0];
        assert_eq!(
            (s1.host_id.as_str(), s1.host_name.as_str(), s1.user.as_str(), s1.addr.as_str(), s1.state.as_str()),
            ("h1", "名-h1", "deploy", "10.0.1.5", "connected")
        );
        assert_eq!((s1.cols, s1.rows, s1.active, s1.busy.clone()), (120, 32, false, None));
        assert!(r.sessions[1].active);

        fx.bridge.set_active(Some("l1".into()));
        let v = c.call(M_SESSIONS_LIST, json!(null)).await.unwrap().into_result().unwrap();
        let r: SessionsListResult = serde_json::from_value(v).unwrap();
        assert!(r.sessions.iter().all(|s| !s.active), "活动标签是本地终端时没有活动的 SSH 会话");
    }

    #[tokio::test]
    async fn 平台关闭_cli_bridge_后请求返回_bridge_disabled_并断开_也不能再握手或配对() {
        let mut fx = Fx::new(T).await;
        let (mut c, tok) = authed(&mut fx).await;
        set_flags(&fx.db, |f| f.cli_bridge = false);
        assert_eq!(err_kind(c.call(M_HOSTS_LIST, json!({})).await), kind::BRIDGE_DISABLED);
        assert!(c.is_closed().await, "关闭后断开连接");

        let mut c = fx.client().await;
        assert_eq!(err_kind(c.hello(&tok).await), kind::BRIDGE_DISABLED);
        let mut c = fx.client().await;
        let r = c.call(M_PAIR_REQUEST, json!({"name": "x", "cliVersion": "1", "protocol": PROTOCOL})).await;
        assert_eq!(err_kind(r), kind::BRIDGE_DISABLED);

        set_flags(&fx.db, |_| {});
        let mut c = fx.client().await;
        c.hello(&tok).await.unwrap().into_result().expect("重新打开后可以继续用");
    }

    #[tokio::test]
    async fn 平台关闭_ai_时同样不可用() {
        let mut fx = Fx::new(T).await;
        let (mut c, _) = authed(&mut fx).await;
        set_flags(&fx.db, |f| f.ai = false);
        assert_eq!(err_kind(c.call(M_SESSIONS_LIST, json!({})).await), kind::BRIDGE_DISABLED);
    }

    #[tokio::test]
    async fn 命令行_hosts_与_sessions() {
        let mut fx = Fx::new(T).await;
        let (web, _, _) = seed_hosts(&fx.db);
        let store = temp_dir("bridge-cli-store");
        let (tok, _) = fx.pair("Codex").await;
        kite_cli::TokenStore::file(store.clone()).set("default", &tok).unwrap();

        let (code, out, _) = cli(&fx, &store, &["sessions"]).await;
        assert_eq!(code, kite_cli::exit::OK);
        assert!(out.contains("没有已连接的 SSH 会话"), "{out}");

        fx.sessions.set(vec![sess("s1", &web.id, "ssh", "connected"), sess("l1", &web.id, "local", "connected")]);
        let (code, out, _) = cli(&fx, &store, &["hosts"]).await;
        assert_eq!(code, kite_cli::exit::OK);
        assert!(out.contains("prod-web-1") && out.contains("deploy@10.0.1.5:2222") && out.contains("线上"), "{out}");
        assert!(out.contains("Backup-DB") && out.contains("s1"), "{out}");
        assert!(!out.contains("k_secret_key_id"), "{out}");

        let (code, out, _) = cli(&fx, &store, &["hosts", "backup"]).await;
        assert_eq!(code, kite_cli::exit::OK);
        assert!(out.contains("Backup-DB") && !out.contains("prod-web-1"), "{out}");

        let (code, out, _) = cli(&fx, &store, &["hosts", "nothing-here"]).await;
        assert_eq!(code, kite_cli::exit::OK);
        assert!(out.contains("没有匹配"), "{out}");

        let (code, out, _) = cli(&fx, &store, &["hosts", "--json"]).await;
        assert_eq!(code, kite_cli::exit::OK);
        let r: HostsListResult = serde_json::from_str(&out).expect("--json 输出合法 JSON");
        assert_eq!(r.hosts.len(), 2);

        let (code, out, _) = cli(&fx, &store, &["sessions"]).await;
        assert_eq!(code, kite_cli::exit::OK);
        assert!(out.contains("s1") && out.contains("deploy@10.0.1.5") && !out.contains("l1"), "{out}");
        let (code, out, _) = cli(&fx, &store, &["sessions", "--json"]).await;
        assert_eq!(code, kite_cli::exit::OK);
        let r: SessionsListResult = serde_json::from_str(&out).unwrap();
        assert_eq!(r.sessions.len(), 1);

        set_flags(&fx.db, |f| f.cli_bridge = false);
        let (code, _, err) = cli(&fx, &store, &["hosts"]).await;
        assert_eq!(code, kite_cli::exit::UNAVAILABLE);
        assert!(err.contains("管理员"), "{err}");
    }

    // ---- #81:读屏 ----

    use super::super::activity;
    use super::super::screen::{self as scr, ScreenPolicy};

    fn snap(lines: &[&str]) -> Snapshot {
        Snapshot {
            cols: 80,
            rows: lines.len() as u16,
            alternate: false,
            cursor: ScreenCursor { row: lines.len().saturating_sub(1) as u16, col: 2 },
            lines: lines.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// 发 screen.read,不等结果(连接交给后台任务,结束时还回来)
    fn read_bg(mut c: C, params: Value) -> tokio::task::JoinHandle<(Option<Response>, C)> {
        tokio::spawn(async move {
            let r = c.call(M_SCREEN_READ, params).await;
            (r, c)
        })
    }

    fn result(r: Option<Response>) -> ScreenReadResult {
        serde_json::from_value(r.expect("应有响应").into_result().expect("应成功")).unwrap()
    }

    #[tokio::test]
    async fn 读屏_首次确认后返回屏幕_同会话再读不再询问_活动日志有记录() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        let task = read_bg(c, json!({"session": "s1"}));
        let p = fx.consent().await;
        assert_eq!((p.client_name.as_str(), p.session_id.as_str(), p.host_name.as_str()), ("工具", "s1", "名-h1"));
        assert!(fx.bridge.respond_screen_consent(&p.id, true));
        let r = fx.answer(snap(&["$ uptime", " 10:00 up 3 days", "$ "])).await;
        assert_eq!((r.session_id.as_str(), r.scrollback), ("s1", 0));
        let (resp, c) = task.await.unwrap();
        let res = result(resp);
        assert_eq!((res.session.as_str(), res.host.as_str(), res.cols, res.rows), ("s1", "名-h1", 80, 3));
        assert_eq!(res.lines, vec!["$ uptime", " 10:00 up 3 days", "$ "]);
        assert_eq!((res.alternate, res.cursor, res.redacted), (false, ScreenCursor { row: 2, col: 2 }, 0));
        assert!(!fx.bridge.respond_screen_consent(&p.id, true), "弹窗已处理过");

        // 同一客户端、同一会话:不再询问;备用缓冲标记原样带回
        let task = read_bg(c, json!({"session": "s1"}));
        let mut vim = snap(&["~", "~", "\"a.txt\" 2L"]);
        vim.alternate = true;
        fx.answer(vim).await;
        let (resp, _) = task.await.unwrap();
        assert!(result(resp).alternate);

        let log = activity::list(&fx.db).unwrap();
        assert_eq!(log.len(), 2);
        assert!(log.iter().all(|a| a.action == activity::ACT_SCREEN_READ
            && a.client_name == "工具"
            && a.session_id == "s1"
            && a.host_name == "名-h1"));
    }

    #[tokio::test]
    async fn 拒绝读屏返回_screen_denied_不向前端要屏幕_再读还会询问() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        let task = read_bg(c, json!({"session": "s1"}));
        let p = fx.consent().await;
        assert!(fx.bridge.respond_screen_consent(&p.id, false));
        let (resp, c) = task.await.unwrap();
        assert_eq!(err_kind(resp), kind::SCREEN_DENIED);
        let log = activity::list(&fx.db).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].action, activity::ACT_SCREEN_DENIED);

        let task = read_bg(c, json!({"session": "s1"}));
        let p = fx.consent().await;
        fx.bridge.respond_screen_consent(&p.id, false);
        assert_eq!(err_kind(task.await.unwrap().0), kind::SCREEN_DENIED);
    }

    #[tokio::test]
    async fn 无人确认到期返回_screen_denied_并关闭弹窗() {
        let mut fx = Fx::with(Timeouts { pair: T, screen: Duration::from_millis(500), consent: Duration::from_millis(300), idle: Duration::from_millis(500), approval: Duration::from_secs(3) }).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        let task = read_bg(c, json!({"session": "s1"}));
        let p = fx.consent().await;
        match fx.next_screen_ev().await {
            Ev::ConsentClosed(id) => assert_eq!(id, p.id),
            e => panic!("期望弹窗关闭,得到 {e:?}"),
        }
        let (resp, _) = task.await.unwrap();
        let e = resp.unwrap().into_result().unwrap_err();
        assert_eq!(e.kind(), kind::SCREEN_DENIED);
        assert!(e.message.contains("确认"), "{}", e.message);
        assert!(!fx.bridge.respond_screen_consent(&p.id, true), "到期后再点无效");
    }

    #[tokio::test]
    async fn 等待读屏确认时客户端断开_弹窗关闭() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (mut c, _) = authed(&mut fx).await;
        c.id += 1;
        write_frame(&mut c.w, &Request::new(c.id, M_SCREEN_READ, json!({"session": "s1"}))).await.unwrap();
        let p = fx.consent().await;
        drop(c);
        match fx.next_screen_ev().await {
            Ev::ConsentClosed(id) => assert_eq!(id, p.id),
            e => panic!("期望弹窗关闭,得到 {e:?}"),
        }
    }

    #[tokio::test]
    async fn 同时只有一个读屏许可弹窗() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (a, _) = authed(&mut fx).await;
        let (mut b, _) = authed(&mut fx).await;
        let task = read_bg(a, json!({"session": "s1"}));
        let p = fx.consent().await;
        let e = b.call(M_SCREEN_READ, json!({"session": "s1"})).await.unwrap().into_result().unwrap_err();
        assert_eq!(e.kind(), kind::SCREEN_DENIED);
        assert!(e.message.contains("等待确认"), "{}", e.message);
        fx.bridge.respond_screen_consent(&p.id, false);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn 许可按客户端与会话分别生效_会话断开或关闭后失效() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected"), sess("s2", "h2", "ssh", "connected")]);
        let (a, _) = authed(&mut fx).await;
        let (b, _) = authed(&mut fx).await;

        let task = read_bg(a, json!({"session": "s1"}));
        let p = fx.consent().await;
        fx.bridge.respond_screen_consent(&p.id, true);
        fx.answer(snap(&["x"])).await;
        let (_, a) = task.await.unwrap();

        // 另一个客户端读同一会话:要确认
        let task = read_bg(b, json!({"session": "s1"}));
        let p = fx.consent().await;
        fx.bridge.respond_screen_consent(&p.id, false);
        let (_, _b) = task.await.unwrap();
        // 同一客户端读另一个会话:要确认
        let task = read_bg(a, json!({"session": "s2"}));
        let p = fx.consent().await;
        fx.bridge.respond_screen_consent(&p.id, false);
        let (_, a) = task.await.unwrap();

        // s1 断开后(同 id 重连也一样)要重新确认
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "disconnected")]);
        let task = read_bg(a, json!({"session": "s1"}));
        let p = fx.consent().await;
        fx.bridge.respond_screen_consent(&p.id, true);
        fx.answer(snap(&["x"])).await;
        let (_, a) = task.await.unwrap();
        // 关闭后读不到;重新打开同 id 的会话也要重新确认
        fx.sessions.set(vec![]);
        let (r, a) = read_bg(a, json!({"session": "s1"})).await.unwrap();
        assert_eq!(err_kind(r), kind::SESSION_NOT_FOUND);
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let task = read_bg(a, json!({"session": "s1"}));
        let p = fx.consent().await;
        fx.bridge.respond_screen_consent(&p.id, false);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn 始终允许时不询问() {
        let mut fx = Fx::new(T).await;
        scr::set_policy(&fx.db, ScreenPolicy::Always).unwrap();
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        let task = read_bg(c, json!({"session": "s1"}));
        fx.answer(snap(&["hi"])).await;
        assert_eq!(result(task.await.unwrap().0).lines, vec!["hi"]);
    }

    #[tokio::test]
    async fn 前端不响应时超时返回_screen_unavailable_前端报错也一样() {
        let mut fx = Fx::with(Timeouts { pair: T, screen: Duration::from_millis(200), consent: Duration::from_secs(3), idle: Duration::from_millis(500), approval: Duration::from_secs(3) }).await;
        scr::set_policy(&fx.db, ScreenPolicy::Always).unwrap();
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        let started = std::time::Instant::now();
        let task = read_bg(c, json!({"session": "s1"}));
        let r = fx.screen_req().await;
        let (resp, c) = task.await.unwrap();
        assert_eq!(err_kind(resp), kind::SCREEN_UNAVAILABLE);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(fx.bridge.screens.pending.lock().unwrap().is_empty(), "超时后不留下等待项");
        assert!(!fx.bridge.screen_reply(&r.req_id, Ok(snap(&["late"]))), "超时后回传无效");

        let task = read_bg(c, json!({"session": "s1"}));
        let r = fx.screen_req().await;
        assert!(fx.bridge.screen_reply(&r.req_id, Err("会话的终端不存在".into())));
        let e = task.await.unwrap().0.unwrap().into_result().unwrap_err();
        assert_eq!(e.kind(), kind::SCREEN_UNAVAILABLE);
        assert!(e.message.contains("会话的终端不存在"), "{}", e.message);
        assert!(activity::list(&fx.db).unwrap().is_empty(), "没读到就不记读屏");
    }

    #[tokio::test]
    async fn 回滚行数有上限_多给的行被截掉() {
        let mut fx = Fx::new(T).await;
        scr::set_policy(&fx.db, ScreenPolicy::Always).unwrap();
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        let task = read_bg(c, json!({"session": "s1", "scrollback": 5000}));
        assert_eq!(fx.answer(snap(&["a"])).await.scrollback, scr::MAX_SCROLLBACK);
        let (_, c) = task.await.unwrap();

        let task = read_bg(c, json!({"session": "s1", "scrollback": 1}));
        let mut s = snap(&["h1", "h2", "h3", "v1", "v2"]);
        s.rows = 2;
        fx.answer(s).await;
        assert_eq!(result(task.await.unwrap().0).lines, vec!["h3", "v1", "v2"], "只留 rows + scrollback 行");
    }

    #[tokio::test]
    async fn 私钥块被替换_计入_redacted_日志里写明() {
        let mut fx = Fx::new(T).await;
        scr::set_policy(&fx.db, ScreenPolicy::Always).unwrap();
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        let task = read_bg(c, json!({"session": "s1"}));
        fx.answer(snap(&["$ cat k", "-----BEGIN RSA PRIVATE KEY-----", "MIIEowIBAAKCAQEA", "-----END RSA PRIVATE KEY-----"]))
            .await;
        let res = result(task.await.unwrap().0);
        assert_eq!(res.lines, vec!["$ cat k", scr::HIDDEN, scr::HIDDEN, scr::HIDDEN]);
        assert_eq!(res.redacted, 3);
        assert!(!serde_json::to_string(&res).unwrap().contains("MIIE"));
        assert!(activity::list(&fx.db).unwrap()[0].detail.contains("隐藏 3 行"));
    }

    #[tokio::test]
    async fn 会话按_id_或主机名或主机_id_选择_不猜() {
        let mut fx = Fx::new(T).await;
        scr::set_policy(&fx.db, ScreenPolicy::Always).unwrap();
        fx.sessions.set(vec![
            sess("s1", "h1", "ssh", "connected"),
            sess("s3", "h3", "ssh", "connected"),
            sess("s4", "h3", "ssh", "connected"),
            sess("s5", "h5", "ssh", "disconnected"),
            sess("l1", "h1", "local", "connected"),
        ]);
        let (mut c, _) = authed(&mut fx).await;
        // 主机名(不区分大小写)/ 主机 id:恰好一个已连接会话
        for q in ["名-H1", "h1"] {
            let task = read_bg(c, json!({ "session": q }));
            assert_eq!(fx.answer(snap(&["x"])).await.session_id, "s1", "{q}");
            let (resp, c2) = task.await.unwrap();
            assert_eq!(result(resp).session, "s1");
            c = c2;
        }
        let e = c.call(M_SCREEN_READ, json!({"session": "名-h3"})).await.unwrap().into_result().unwrap_err();
        assert_eq!(e.kind(), kind::SESSION_AMBIGUOUS);
        assert_eq!(e.data.candidates, vec!["s3", "s4"]);
        let e = c.call(M_SCREEN_READ, json!({"session": "h5"})).await.unwrap().into_result().unwrap_err();
        assert_eq!(e.kind(), kind::SESSION_NOT_FOUND);
        assert!(e.message.contains("请先在 KiteTerm 中连接"), "{}", e.message);
        assert_eq!(err_kind(c.call(M_SCREEN_READ, json!({"session": "nope"})).await), kind::SESSION_NOT_FOUND);
        assert_eq!(err_kind(c.call(M_SCREEN_READ, json!({"session": "l1"})).await), kind::SESSION_NOT_FOUND, "本地终端不对外");
        assert_eq!(err_kind(c.call(M_SCREEN_READ, json!({"session": " "})).await), kind::BAD_REQUEST);
        assert_eq!(err_kind(c.call(M_SCREEN_READ, json!({})).await), kind::BAD_REQUEST);
        // 按 id 可以读已断开的会话(屏幕还在)
        let task = read_bg(c, json!({"session": "s5"}));
        assert_eq!(fx.answer(snap(&["x"])).await.session_id, "s5");
        task.await.unwrap();
    }

    #[tokio::test]
    async fn 命令行_screen() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected"), sess("s3", "h3", "ssh", "connected"), sess("s4", "h3", "ssh", "connected")]);
        let store = temp_dir("bridge-cli-store");
        let (tok, _) = fx.pair("Codex").await;
        kite_cli::TokenStore::file(store.clone()).set("default", &tok).unwrap();
        let sock = fx.sock.clone();
        let run = |args: &'static [&'static str]| {
            let ctx = kite_cli::Ctx { endpoint: sock.clone(), store: kite_cli::TokenStore::file(store.clone()) };
            tokio::spawn(async move {
                let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
                let (mut o, mut e) = (Vec::new(), Vec::new());
                let code = kite_cli::run(&args, &ctx, &mut o, &mut e).await;
                (code, String::from_utf8(o).unwrap(), String::from_utf8(e).unwrap())
            })
        };

        // 拒绝:退出码 DENIED
        let t = run(&["screen", "s1"]);
        let p = fx.consent().await;
        fx.bridge.respond_screen_consent(&p.id, false);
        let (code, _, err) = t.await.unwrap();
        assert_eq!(code, kite_cli::exit::DENIED);
        assert!(err.contains("拒绝"), "{err}");

        // 允许:打印屏幕;有隐藏时在 stderr 说明
        let t = run(&["screen", "名-h1"]);
        let p = fx.consent().await;
        fx.bridge.respond_screen_consent(&p.id, true);
        fx.answer(snap(&["$ ls", "a b", "key AKIAIOSFODNN7EXAMPLE"])).await;
        let (code, out, err) = t.await.unwrap();
        assert_eq!(code, kite_cli::exit::OK, "{err}");
        assert_eq!(out, "$ ls\na b\nkey [已隐藏]\n");
        assert!(err.contains("隐藏了 1 行"), "{err}");

        let t = run(&["screen", "s1", "--json", "--scrollback", "10"]);
        assert_eq!(fx.answer(snap(&["x"])).await.scrollback, 10);
        let (code, out, _) = t.await.unwrap();
        assert_eq!(code, kite_cli::exit::OK);
        assert_eq!(serde_json::from_str::<ScreenReadResult>(&out).unwrap().lines, vec!["x"]);

        // 有多个会话:列出候选
        let (code, _, err) = run(&["screen", "名-h3"]).await.unwrap();
        assert_eq!(code, kite_cli::exit::OTHER);
        assert!(err.contains("s3") && err.contains("s4"), "{err}");
    }

    // ---- command.run (#82) ----

    fn step_result(code: i32, out: &str, ended: crate::agent::StepEnd) -> AgentStepResult {
        step(code, out, ended)
    }

    fn step(code: i32, out: &str, ended: crate::agent::StepEnd) -> AgentStepResult {
        AgentStepResult {
            auto_ran: true,
            verdict: "readonly".into(),
            reason: String::new(),
            output: out.into(),
            exit_code: code,
            truncated: false,
            ended_by: ended,
        }
    }

    fn run_bg(mut c: C, params: Value) -> tokio::task::JoinHandle<(Option<Response>, C)> {
        tokio::spawn(async move {
            let r = c.call(M_COMMAND_RUN, params).await;
            (r, c)
        })
    }

    fn run_result(r: Option<Response>) -> CommandRunResult {
        serde_json::from_value(r.expect("应有响应").into_result().expect("应成功")).unwrap()
    }

    fn run_err(r: Option<Response>) -> RpcError {
        r.expect("应有响应").into_result().expect_err("应为错误")
    }

    impl Fx {
        async fn idle_req(&mut self) -> IdleRequest {
            match self.next_screen_ev().await {
                Ev::Idle(r) => r,
                e => panic!("期望空闲检查,得到 {e:?}"),
            }
        }
        /// 回答下一个空闲检查
        async fn idle(&mut self, r: std::result::Result<(), String>) -> IdleRequest {
            let q = self.idle_req().await;
            assert!(self.bridge.idle_reply(&q.req_id, r));
            q
        }
        async fn approval(&mut self) -> ApprovalPrompt {
            match self.next_screen_ev().await {
                Ev::Approval(p) => p,
                e => panic!("期望审批弹窗,得到 {e:?}"),
            }
        }
        async fn approval_closed(&mut self) -> String {
            match self.next_screen_ev().await {
                Ev::ApprovalClosed(id) => id,
                e => panic!("期望审批弹窗关闭,得到 {e:?}"),
            }
        }
        async fn stale(&mut self) -> String {
            match self.next_screen_ev().await {
                Ev::Stale(sid) => sid,
                e => panic!("期望「终端已空闲」入口,得到 {e:?}"),
            }
        }
        /// 一段时间内没有空闲检查(说明没走到执行那一步)
        async fn no_idle_req(&mut self) {
            while let Ok(Some(e)) = tokio::time::timeout(Duration::from_millis(150), self.ev.recv()).await {
                assert!(!matches!(e, Ev::Idle(_)), "不该发起空闲检查");
            }
        }
    }

    async fn run_fx() -> (Fx, C) {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        (fx, c)
    }

    #[tokio::test]
    async fn 只读命令确认空闲后自动执行_返回退出码与输出_记活动日志() {
        let (mut fx, c) = run_fx().await;
        fx.sessions.push(Ok(step(0, "nginx.service: active", crate::agent::StepEnd::Exit)));
        let task = run_bg(c, json!({"session": "名-h1", "command": "systemctl status nginx"}));
        let q = fx.idle(Ok(())).await;
        assert_eq!(q.session_id, "s1");
        let res = run_result(task.await.unwrap().0);
        assert_eq!(
            res,
            CommandRunResult {
                session: "s1".into(),
                host: "名-h1".into(),
                verdict: "readonly".into(),
                exit_code: 0,
                ended_by: "exit".into(),
                output: "nginx.service: active".into(),
                truncated: false,
            }
        );
        let execs = fx.sessions.execs();
        assert_eq!(execs.len(), 1);
        assert_eq!((execs[0].0.as_str(), execs[0].2.as_str()), ("s1", "systemctl status nginx"));
        let log = activity::list(&fx.db).unwrap();
        assert_eq!(log[0].action, activity::ACT_COMMAND_RUN);
        assert!(log[0].detail.contains("systemctl status nginx") && log[0].detail.contains("退出码 0"), "{}", log[0].detail);
        assert!(!log[0].detail.contains("active"), "日志不存输出");
    }

    #[tokio::test]
    async fn 失败与超时如实返回() {
        let (mut fx, c) = run_fx().await;
        fx.sessions.push(Ok(step(2, "ls: no such file", crate::agent::StepEnd::Exit)));
        let task = run_bg(c, json!({"session": "s1", "command": "ls nope"}));
        fx.idle(Ok(())).await;
        let (r, c) = task.await.unwrap();
        assert_eq!(run_result(r).exit_code, 2);

        fx.sessions.push(Ok(step(-1, "partial", crate::agent::StepEnd::TimedOut)));
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        fx.idle(Ok(())).await;
        let res = run_result(task.await.unwrap().0);
        assert_eq!((res.exit_code, res.ended_by.as_str(), res.output.as_str()), (-1, "timeout", "partial"));
        assert!(activity::list(&fx.db).unwrap()[0].detail.contains("等待超时"));
    }

    #[tokio::test]
    async fn 需批准的命令一律先弹审批_拒绝则不执行() {
        let (mut fx, c) = run_fx().await;
        let mut c = Some(c);
        let samples = [
            "rm -rf /tmp/x",
            "sudo systemctl restart nginx",
            "echo hi > /etc/motd",
            "ls; reboot",
            "ls && rm a",
            "cat $(whoami)",
            "cat `id`",
            "cat x(e:reboot:)",
            "cat /etc/shadow",
            "cat /etc/[[:alpha:]]hadow",
            "grep -r . /root",
            "git -c core.pager=sh log",
            "find . -exec sh -c id \\;",
            "head -n1 /dev/tty",
            "systemctl show nginx",
            "git show HEAD:.env",
            "PAGER=sh git log",
            "ls | sh",
            "",
        ];
        for cmd in samples {
            let task = run_bg(c.take().unwrap(), json!({"session": "s1", "command": cmd}));
            if !cmd.is_empty() {
                let p = fx.approval().await;
                assert_eq!(p.command, cmd, "弹窗里是命令原文");
                assert!(fx.bridge.respond_approval(&p.id, false));
            }
            let (r, back) = task.await.unwrap();
            c = Some(back);
            let want = if cmd.is_empty() { kind::BAD_REQUEST } else { kind::APPROVAL_DENIED };
            assert_eq!(run_err(r).kind(), want, "{cmd}");
        }
        assert!(fx.sessions.execs().is_empty(), "一条都不能执行");
        fx.no_idle_req().await;
    }

    #[tokio::test]
    async fn 终端不空闲时不执行_返回_terminal_not_idle() {
        let mut fx = Fx::with(Timeouts { pair: T, screen: Duration::from_millis(500), consent: Duration::from_secs(3), idle: Duration::from_millis(300), approval: Duration::from_secs(3) }).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        fx.idle(Err("终端里有正在输入的内容".into())).await;
        let (r, c) = task.await.unwrap();
        let e = run_err(r);
        assert_eq!(e.kind(), kind::TERMINAL_NOT_IDLE);
        assert!(e.message.contains("正在输入"), "{}", e.message);

        // 前端没回答:确认不了就不执行
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        let q = fx.idle_req().await;
        let e = run_err(task.await.unwrap().0);
        assert_eq!(e.kind(), kind::TERMINAL_NOT_IDLE);
        assert!(!fx.bridge.idle_reply(&q.req_id, Ok(())), "超时后回答无效");
        assert!(fx.bridge.idle.lock().unwrap().is_empty());
        assert!(fx.sessions.execs().is_empty());
    }

    #[tokio::test]
    async fn ai_分步任务占用会话时返回_session_busy() {
        let (mut fx, mut c) = run_fx().await;
        fx.bridge.set_agent_lease("s1", true);
        let e = run_err(c.call(M_COMMAND_RUN, json!({"session": "s1", "command": "ls"})).await);
        assert_eq!(e.kind(), kind::SESSION_BUSY);
        assert!(e.message.contains("AI"), "{}", e.message);
        let l: SessionsListResult = serde_json::from_value(c.call(M_SESSIONS_LIST, json!({})).await.unwrap().into_result().unwrap()).unwrap();
        assert_eq!(l.sessions[0].busy.as_deref(), Some("agent"));
        fx.no_idle_req().await;

        fx.bridge.set_agent_lease("s1", false);
        fx.sessions.push(Ok(step(0, "", crate::agent::StepEnd::Exit)));
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        fx.idle(Ok(())).await;
        assert_eq!(run_result(task.await.unwrap().0).exit_code, 0);
    }

    #[tokio::test]
    async fn 外部命令执行中_同会话再来一条返回_session_busy_列表显示占用() {
        let (mut fx, c) = run_fx().await;
        let _first = run_bg(c, json!({"session": "s1", "command": "ls"})); // 结果队列为空:一直挂着
        fx.idle(Ok(())).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut c2 = fx.client().await;
        let (tok, _) = fx.pair("另一个").await;
        c2.hello(&tok).await.unwrap().into_result().unwrap();
        let e = run_err(c2.call(M_COMMAND_RUN, json!({"session": "s1", "command": "ls"})).await);
        assert_eq!(e.kind(), kind::SESSION_BUSY);
        let l: SessionsListResult = serde_json::from_value(c2.call(M_SESSIONS_LIST, json!({})).await.unwrap().into_result().unwrap()).unwrap();
        assert_eq!(l.sessions[0].busy.as_deref(), Some("external"));
    }

    #[tokio::test]
    async fn 终端里上一条命令还在跑_返回_session_busy() {
        let (mut fx, c) = run_fx().await;
        fx.sessions.push(Err("AGENT_BUSY_STALE: 上一步的命令可能还在终端里运行。".into()));
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        fx.idle(Ok(())).await;
        let (r, mut c) = task.await.unwrap();
        assert_eq!(run_err(r).kind(), kind::SESSION_BUSY);
        // 占用随之释放
        let l: SessionsListResult = serde_json::from_value(c.call(M_SESSIONS_LIST, json!({})).await.unwrap().into_result().unwrap()).unwrap();
        assert_eq!(l.sessions[0].busy, None);
    }

    #[tokio::test]
    async fn 非_posix_shell_返回_shell_unsupported_探测每个会话只做一次() {
        let (mut fx, c) = run_fx().await;
        *fx.sessions.shell_err.lock().unwrap() = Some("远端登录 shell 不是 POSIX 系".into());
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        let (r, c) = task.await.unwrap();
        assert_eq!(run_err(r).kind(), kind::SHELL_UNSUPPORTED);
        assert!(fx.sessions.execs().is_empty());

        *fx.sessions.shell_err.lock().unwrap() = None;
        fx.sessions.push(Ok(step(0, "", crate::agent::StepEnd::Exit)));
        fx.sessions.push(Ok(step(0, "", crate::agent::StepEnd::Exit)));
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        fx.idle(Ok(())).await;
        let (r, c) = task.await.unwrap();
        run_result(r);
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        fx.idle(Ok(())).await;
        let (r, c) = task.await.unwrap();
        run_result(r);
        assert_eq!(fx.sessions.shell_calls.lock().unwrap().len(), 2, "失败一次 + 成功后不再探测");

        // 断开后重连要重新探测
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "disconnected")]);
        let mut c = c;
        let e = run_err(c.call(M_COMMAND_RUN, json!({"session": "s1", "command": "ls"})).await);
        assert_eq!(e.kind(), kind::SESSION_NOT_FOUND, "未连接的会话不能执行: {}", e.message);
        fx.no_idle_req().await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        fx.sessions.push(Ok(step(0, "", crate::agent::StepEnd::Exit)));
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        fx.idle(Ok(())).await;
        run_result(task.await.unwrap().0);
        assert_eq!(fx.sessions.shell_calls.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn 执行中客户端断开_放弃等待这一步并释放占用() {
        let (mut fx, c) = run_fx().await;
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        fx.idle(Ok(())).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        task.abort(); // 连接随任务一起被丢弃
        let mut cancelled = Vec::new();
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancelled = fx.sessions.cancels.lock().unwrap().clone();
            if !cancelled.is_empty() {
                break;
            }
        }
        let execs = fx.sessions.execs();
        assert_eq!(cancelled, vec![("s1".to_string(), execs[0].1.clone())], "放弃的必须是正在执行的那一步");
        assert!(fx.bridge.leases.lock().unwrap().external.is_empty());
    }

    #[tokio::test]
    async fn 命令行_run() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let store = temp_dir("bridge-cli-run-store");
        let (tok, _) = fx.pair("Codex").await;
        kite_cli::TokenStore::file(store.clone()).set("default", &tok).unwrap();
        let sock = fx.sock.clone();
        let run = |args: &'static [&'static str]| {
            let ctx = kite_cli::Ctx { endpoint: sock.clone(), store: kite_cli::TokenStore::file(store.clone()) };
            tokio::spawn(async move {
                let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
                let (mut o, mut e) = (Vec::new(), Vec::new());
                let code = kite_cli::run(&args, &ctx, &mut o, &mut e).await;
                (code, String::from_utf8(o).unwrap(), String::from_utf8(e).unwrap())
            })
        };
        use crate::agent::StepEnd;

        // 远端退出码原样作为 kite 的退出码,输出打到 stdout
        fx.sessions.push(Ok(step(3, "a\nb", StepEnd::Exit)));
        let t = run(&["run", "s1", "ls", "-la"]);
        fx.idle(Ok(())).await;
        let (code, out, _) = t.await.unwrap();
        assert_eq!(code, 3);
        assert_eq!(out, "a\nb\n");
        assert_eq!(fx.sessions.execs().last().unwrap().2, "ls -la");

        // 等待超时 → 124,并在 stderr 说明命令可能还在跑
        fx.sessions.push(Ok(step(-1, "part", StepEnd::TimedOut)));
        let t = run(&["run", "s1", "uptime"]);
        fx.idle(Ok(())).await;
        let (code, out, err) = t.await.unwrap();
        assert_eq!(code, kite_cli::exit::TIMED_OUT);
        assert_eq!(out, "part\n");
        assert!(err.contains("超时"), "{err}");

        // 被中断 → 130(按结束方式判断,不看远端给的退出码)
        fx.sessions.push(Ok(step(0, "", StepEnd::Interrupted)));
        let t = run(&["run", "s1", "uptime"]);
        fx.idle(Ok(())).await;
        assert_eq!(t.await.unwrap().0, kite_cli::exit::INTERRUPTED);

        // --json:打印结果,退出码 0(远端退出码在 JSON 里)
        fx.sessions.push(Ok(step(2, "x", StepEnd::Exit)));
        let t = run(&["run", "--json", "s1", "uptime"]);
        fx.idle(Ok(())).await;
        let (code, out, _) = t.await.unwrap();
        assert_eq!(code, kite_cli::exit::OK);
        let r: CommandRunResult = serde_json::from_str(&out).unwrap();
        assert_eq!((r.exit_code, r.output.as_str(), r.verdict.as_str()), (2, "x", "readonly"));

        // 需批准:用户拒绝 → DENIED
        let t = run(&["run", "s1", "rm", "-rf", "/tmp/x"]);
        let p = fx.approval().await;
        assert_eq!(p.command, "rm -rf /tmp/x");
        fx.bridge.respond_approval(&p.id, false);
        let (code, _, err) = t.await.unwrap();
        assert_eq!(code, kite_cli::exit::DENIED);
        assert!(err.contains("拒绝"), "{err}");

        // 批准后执行,退出码同远端;--timeout 传给桌面端
        fx.sessions.push(Ok(step(0, "done", StepEnd::Exit)));
        let t = run(&["run", "--timeout", "300", "s1", "rm", "a"]);
        let p = fx.approval().await;
        assert_eq!(p.timeout_sec, 300);
        fx.bridge.respond_approval(&p.id, true);
        fx.idle(Ok(())).await;
        let (code, out, _) = t.await.unwrap();
        assert_eq!((code, out.as_str()), (0, "done\n"));

        // 终端不空闲 → BUSY
        let t = run(&["run", "s1", "uptime"]);
        fx.idle(Err("用户正在输入".into())).await;
        let (code, _, err) = t.await.unwrap();
        assert_eq!(code, kite_cli::exit::BUSY);
        assert!(err.contains("用户正在输入"), "{err}");

        // AI 任务占用 → BUSY
        fx.bridge.set_agent_lease("s1", true);
        let (code, _, err) = run(&["run", "s1", "uptime"]).await.unwrap();
        assert_eq!(code, kite_cli::exit::BUSY);
        assert!(err.contains("AI"), "{err}");
    }


    // ---- 审批 (#83) ----

    fn approval_fx_timeouts(approval: Duration) -> Timeouts {
        Timeouts { pair: T, screen: Duration::from_millis(500), consent: Duration::from_secs(3), idle: Duration::from_millis(500), approval }
    }

    #[tokio::test]
    async fn 需批准的命令弹审批_批准后按已批准执行_记活动日志() {
        let (mut fx, c) = run_fx().await;
        fx.sessions.push(Ok(step(0, "restarted", crate::agent::StepEnd::Exit)));
        let task = run_bg(c, json!({"session": "名-h1", "command": "sudo systemctl restart nginx", "reason": "重新加载配置"}));
        let p = fx.approval().await;
        assert_eq!(p.client_name, "工具", "来自配对记录里的名称");
        assert_eq!((p.session_id.as_str(), p.host_name.as_str(), p.user.as_str(), p.addr.as_str()), ("s1", "名-h1", "deploy", "10.0.1.5"));
        assert_eq!(p.command, "sudo systemctl restart nginx");
        assert!(!p.why.is_empty(), "要写明需批准的原因");
        assert_eq!(p.client_reason.as_deref(), Some("重新加载配置"));
        assert_eq!(p.timeout_sec, 3);
        assert!(fx.sessions.execs().is_empty(), "批准前不执行");
        assert!(fx.bridge.respond_approval(&p.id, true));
        assert!(!fx.bridge.respond_approval(&p.id, true), "同一个审批只能回复一次");
        // 批准后再确认终端空闲(等批准期间用户可能开始打字了)
        fx.idle(Ok(())).await;
        let res = run_result(task.await.unwrap().0);
        assert_eq!(res.verdict, "approved");
        assert_eq!((res.exit_code, res.output.as_str()), (0, "restarted"));
        assert_eq!(fx.sessions.execs()[0].2, "sudo systemctl restart nginx", "执行的是登记时的原文");
        assert_eq!(*fx.sessions.approved.lock().unwrap(), vec![true]);
        let a = &activity::list(&fx.db).unwrap()[0];
        assert_eq!(a.action, activity::ACT_COMMAND_APPROVED);
        assert!(a.detail.contains("sudo systemctl restart nginx") && a.detail.contains("退出码 0"), "{}", a.detail);
    }

    #[tokio::test]
    async fn 只读命令不弹审批_按自动执行() {
        let (mut fx, c) = run_fx().await;
        fx.sessions.push(Ok(step(0, "up", crate::agent::StepEnd::Exit)));
        let task = run_bg(c, json!({"session": "s1", "command": "uptime"}));
        fx.idle(Ok(())).await;
        assert_eq!(run_result(task.await.unwrap().0).verdict, "readonly");
        assert_eq!(*fx.sessions.approved.lock().unwrap(), vec![false]);
    }

    #[tokio::test]
    async fn 拒绝审批返回_approval_denied_不执行_记活动日志() {
        let (mut fx, c) = run_fx().await;
        let task = run_bg(c, json!({"session": "s1", "command": "rm -rf /tmp/x"}));
        let p = fx.approval().await;
        assert!(fx.bridge.respond_approval(&p.id, false));
        let e = run_err(task.await.unwrap().0);
        assert_eq!(e.kind(), kind::APPROVAL_DENIED);
        assert!(fx.sessions.execs().is_empty());
        fx.no_idle_req().await;
        let a = &activity::list(&fx.db).unwrap()[0];
        assert_eq!(a.action, activity::ACT_COMMAND_DENIED);
        assert!(a.detail.contains("rm -rf /tmp/x"), "{}", a.detail);
        assert!(!fx.bridge.respond_approval("nope", true), "未知 id 无效");
    }

    #[tokio::test]
    async fn 审批超时自动拒绝并关闭弹窗() {
        let mut fx = Fx::with(approval_fx_timeouts(Duration::from_millis(300))).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        let task = run_bg(c, json!({"session": "s1", "command": "rm a"}));
        let p = fx.approval().await;
        assert_eq!(fx.approval_closed().await, p.id);
        let (r, c) = task.await.unwrap();
        assert_eq!(run_err(r).kind(), kind::APPROVAL_TIMEOUT);
        assert!(!fx.bridge.respond_approval(&p.id, true), "到期后再点无效");
        assert!(fx.sessions.execs().is_empty());
        assert!(fx.bridge.approvals.lock().unwrap().is_empty(), "不留挂起的审批");
        // 租约已释放:下一条照常
        let task = run_bg(c, json!({"session": "s1", "command": "rm b"}));
        let p = fx.approval().await;
        fx.bridge.respond_approval(&p.id, false);
        assert_eq!(run_err(task.await.unwrap().0).kind(), kind::APPROVAL_DENIED);
    }

    #[tokio::test]
    async fn timeout_sec_指定审批总时限_超出范围报错() {
        let (mut fx, mut c) = run_fx().await;
        for bad in [0, MAX_APPROVAL_SEC + 1] {
            let e = run_err(c.call(M_COMMAND_RUN, json!({"session": "s1", "command": "rm a", "timeoutSec": bad})).await);
            assert_eq!(e.kind(), kind::BAD_REQUEST, "{bad}");
        }
        let task = run_bg(c, json!({"session": "s1", "command": "rm a", "timeoutSec": 600}));
        let p = fx.approval().await;
        assert_eq!(p.timeout_sec, 600);
        fx.bridge.respond_approval(&p.id, false);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn 批准后执行超过总时限_放弃等待_交回已收到的输出_给出终端已空闲入口() {
        let mut fx = Fx::with(approval_fx_timeouts(Duration::from_millis(800))).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let (c, _) = authed(&mut fx).await;
        let task = run_bg(c, json!({"session": "s1", "command": "make deploy"}));
        let p = fx.approval().await;
        fx.bridge.respond_approval(&p.id, true);
        fx.idle(Ok(())).await;
        // 执行一直不结束:到总时限放弃等待
        assert_eq!(fx.stale().await, "s1");
        let res = run_result(task.await.unwrap().0);
        assert_eq!((res.ended_by.as_str(), res.output.as_str()), ("interrupted", "partial"));
        let (execs, cancels) = (fx.sessions.execs(), fx.sessions.cancels.lock().unwrap().clone());
        assert_eq!(cancels, vec![("s1".to_string(), execs[0].1.clone())], "取消的是同一步");
    }

    #[tokio::test]
    async fn 等审批时客户端断开_关闭弹窗不执行() {
        let (mut fx, c) = run_fx().await;
        let task = run_bg(c, json!({"session": "s1", "command": "rm a"}));
        let p = fx.approval().await;
        task.abort();
        assert_eq!(fx.approval_closed().await, p.id);
        assert!(!fx.bridge.respond_approval(&p.id, true), "弹窗已失效");
        assert!(fx.sessions.execs().is_empty());
        // 租约已释放
        let (c2, _) = authed(&mut fx).await;
        fx.sessions.push(Ok(step(0, "", crate::agent::StepEnd::Exit)));
        let task = run_bg(c2, json!({"session": "s1", "command": "ls"}));
        fx.idle(Ok(())).await;
        run_result(task.await.unwrap().0);
    }

    #[tokio::test]
    async fn 执行中客户端断开_取消同一步并给出终端已空闲入口() {
        let (mut fx, c) = run_fx().await;
        let task = run_bg(c, json!({"session": "s1", "command": "ls"}));
        fx.idle(Ok(())).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        task.abort();
        assert_eq!(fx.stale().await, "s1");
        assert_eq!(fx.sessions.cancels.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn 多个审批各自独立() {
        let (mut fx, c1) = run_fx().await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected"), sess("s2", "h2", "ssh", "connected")]);
        let (c2, _) = authed(&mut fx).await;
        let t1 = run_bg(c1, json!({"session": "s1", "command": "rm a"}));
        let p1 = fx.approval().await;
        let t2 = run_bg(c2, json!({"session": "s2", "command": "rm b"}));
        let p2 = fx.approval().await;
        assert_ne!(p1.id, p2.id);
        assert!(fx.bridge.respond_approval(&p2.id, false));
        assert_eq!(run_err(t2.await.unwrap().0).kind(), kind::APPROVAL_DENIED);
        assert!(fx.bridge.respond_approval(&p1.id, false));
        assert_eq!(run_err(t1.await.unwrap().0).kind(), kind::APPROVAL_DENIED);
    }

    #[tokio::test]
    async fn 每个客户端每分钟最多_30_次() {
        let (mut fx, mut c) = run_fx().await;
        for i in 0..RATE_PER_MIN {
            let e = run_err(c.call(M_COMMAND_RUN, json!({"session": "nope", "command": "ls"})).await);
            assert_eq!(e.kind(), kind::SESSION_NOT_FOUND, "第 {i} 次");
        }
        let e = run_err(c.call(M_COMMAND_RUN, json!({"session": "s1", "command": "ls"})).await);
        assert_eq!(e.kind(), kind::RATE_LIMITED);
        // 另一个客户端不受影响
        let (mut c2, _) = authed(&mut fx).await;
        let e = run_err(c2.call(M_COMMAND_RUN, json!({"session": "nope", "command": "ls"})).await);
        assert_eq!(e.kind(), kind::SESSION_NOT_FOUND);
    }


    // ---- kite mcp 端到端:真桥 + 假会话 ----

    struct Mcp {
        w: tokio::io::DuplexStream,
        r: tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
        done: tokio::task::JoinHandle<i32>,
    }
    impl Mcp {
        async fn start(fx: &mut Fx, progress_every: Duration) -> Mcp {
            let store = temp_dir("bridge-mcp-store");
            let (tok, _) = fx.pair("Claude Code").await;
            kite_cli::TokenStore::file(store.clone()).set("default", &tok).unwrap();
            let ctx = kite_cli::Ctx { endpoint: fx.sock.clone(), store: kite_cli::TokenStore::file(store) };
            let (cw, sr) = tokio::io::duplex(1 << 20);
            let (sw, cr) = tokio::io::duplex(1 << 20);
            let opts = kite_cli::mcp::McpOptions { progress_every };
            let done = tokio::spawn(kite_cli::mcp::serve(Arc::new(ctx), "default".into(), opts, sr, sw));
            use tokio::io::AsyncBufReadExt;
            let mut m = Mcp { w: cw, r: BufReader::new(cr).lines(), done };
            let r = m.call(json!(0), "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}})).await;
            assert!(r["result"].is_object(), "{r}");
            m.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
            m
        }
        async fn send(&mut self, v: Value) {
            use tokio::io::AsyncWriteExt;
            self.w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        }
        async fn recv(&mut self) -> Value {
            let line = tokio::time::timeout(Duration::from_secs(3), self.r.next_line()).await.expect("等 MCP 输出超时").unwrap().expect("MCP 输出结束");
            serde_json::from_str(&line).unwrap()
        }
        async fn call(&mut self, id: Value, method: &str, params: Value) -> Value {
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await;
            let r = self.recv().await;
            assert_eq!(r["id"], id, "{r}");
            r
        }
        fn start_tool(&mut self, id: u64, name: &str, args: Value) -> impl std::future::Future<Output = ()> + '_ {
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}}))
        }
        async fn tool(&mut self, id: u64, name: &str, args: Value) -> Value {
            self.start_tool(id, name, args).await;
            let r = self.recv().await;
            assert_eq!(r["id"], id, "{r}");
            r["result"].clone()
        }
    }
    fn mcp_ok(r: &Value) -> Value {
        assert_ne!(r["isError"], true, "不应是工具错误:{r}");
        serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    fn mcp_err(r: &Value) -> Value {
        assert_eq!(r["isError"], true, "应是工具错误:{r}");
        serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    const P: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn mcp_列主机_列会话_读屏() {
        let mut fx = Fx::new(T).await;
        let (web, _, _) = seed_hosts(&fx.db);
        fx.sessions.set(vec![sess("s1", &web.id, "ssh", "connected")]);
        let mut m = Mcp::start(&mut fx, P).await;

        let r = mcp_ok(&m.tool(1, "list_sessions", json!({})).await);
        assert_eq!(r["sessions"][0]["id"], "s1");

        let r = mcp_ok(&m.tool(2, "list_hosts", json!({"query": "web"})).await);
        assert_eq!(r["hosts"].as_array().unwrap().len(), 1, "{r}");
        assert_eq!(r["hosts"][0]["name"], "prod-web-1");
        assert_eq!(r["hosts"][0]["sessions"], json!(["s1"]));
        assert!(!r.to_string().contains("k_secret_key_id"), "不得输出钥匙 id:{r}");

        // 读屏:首次需许可;scrollback 原样传给桌面端
        m.start_tool(3, "read_screen", json!({"session": "s1", "scrollback": 5})).await;
        let p = fx.consent().await;
        assert_eq!(p.client_name, "Claude Code");
        fx.bridge.respond_screen_consent(&p.id, true);
        assert_eq!(fx.answer(snap(&["$ uptime", "up 3 days"])).await.scrollback, 5);
        let r = m.recv().await;
        assert_eq!(r["id"], 3);
        let screen = mcp_ok(&r["result"]);
        assert_eq!(screen["lines"], json!(["$ uptime", "up 3 days"]));

        // 拒绝读屏 → 工具错误,带错误码
        fx.sessions.set(vec![sess("s1", &web.id, "ssh", "connected"), sess("s2", &web.id, "ssh", "connected")]);
        m.start_tool(4, "read_screen", json!({"session": "s2"})).await;
        let p = fx.consent().await;
        fx.bridge.respond_screen_consent(&p.id, false);
        let r = m.recv().await;
        assert_eq!(mcp_err(&r["result"])["error"], kind::SCREEN_DENIED);

        // 主机名对应多个会话 → SESSION_AMBIGUOUS,消息里列出候选
        let e = mcp_err(&m.tool(5, "read_screen", json!({"session": web.id})).await);
        assert_eq!(e["error"], kind::SESSION_AMBIGUOUS);
        assert!(e["message"].as_str().unwrap().contains("s2"), "{e}");
    }

    #[tokio::test]
    async fn mcp_只读命令自动执行_需批准的命令走审批() {
        use crate::agent::StepEnd;
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let mut m = Mcp::start(&mut fx, P).await;

        fx.sessions.push(Ok(step(3, "active", StepEnd::Exit)));
        m.start_tool(1, "run_command", json!({"session": "s1", "command": "systemctl status nginx"})).await;
        fx.idle(Ok(())).await;
        let r = m.recv().await;
        let out = mcp_ok(&r["result"]);
        assert_eq!((out["verdict"].as_str(), out["exitCode"].as_i64(), out["output"].as_str()), (Some("readonly"), Some(3), Some("active")));
        assert_eq!(out["endedBy"], "exit");

        // 需批准:说明和时限传给弹窗;拒绝 → 工具错误,命令不执行
        let n = fx.sessions.execs().len();
        m.start_tool(2, "run_command", json!({"session": "s1", "command": "systemctl restart nginx", "reason": "配置已改", "timeoutSec": 300})).await;
        let p = fx.approval().await;
        assert_eq!(p.command, "systemctl restart nginx");
        assert_eq!(p.client_reason.as_deref(), Some("配置已改"));
        assert_eq!(p.client_name, "Claude Code");
        assert_eq!(p.timeout_sec, 300);
        fx.bridge.respond_approval(&p.id, false);
        let r = m.recv().await;
        assert_eq!(mcp_err(&r["result"])["error"], kind::APPROVAL_DENIED);
        assert_eq!(fx.sessions.execs().len(), n);

        // 批准 → 执行,verdict = approved
        fx.sessions.push(Ok(step(0, "ok", StepEnd::Exit)));
        m.start_tool(3, "run_command", json!({"session": "s1", "command": "systemctl restart nginx"})).await;
        let p = fx.approval().await;
        fx.bridge.respond_approval(&p.id, true);
        fx.idle(Ok(())).await;
        let r = m.recv().await;
        assert_eq!(mcp_ok(&r["result"])["verdict"], "approved");
        assert_eq!(fx.sessions.execs().last().unwrap().2, "systemctl restart nginx");

        // 终端不空闲 → 工具错误 TERMINAL_NOT_IDLE
        m.start_tool(4, "run_command", json!({"session": "s1", "command": "uptime"})).await;
        fx.idle(Err("正在输入".into())).await;
        let r = m.recv().await;
        assert_eq!(mcp_err(&r["result"])["error"], kind::TERMINAL_NOT_IDLE);
    }

    #[tokio::test]
    async fn mcp_等审批时其他调用照常_取消后弹窗关闭且不回响应() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let mut m = Mcp::start(&mut fx, P).await;

        m.start_tool(7, "run_command", json!({"session": "s1", "command": "reboot"})).await;
        let p = fx.approval().await;
        // 等审批期间,别的调用不被挡住
        let r = mcp_ok(&m.tool(8, "list_sessions", json!({})).await);
        assert_eq!(r["sessions"][0]["id"], "s1");

        m.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7, "reason": "用户中止"}})).await;
        assert_eq!(fx.approval_closed().await, p.id);
        // 被取消的请求不再回响应:下一条输出就是 ping 的
        assert_eq!(m.call(json!(9), "ping", json!({})).await["result"], json!({}));
        assert!(fx.sessions.execs().is_empty(), "取消的命令不得执行");
    }

    #[tokio::test]
    async fn mcp_输入结束时放弃进行中的调用() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let mut m = Mcp::start(&mut fx, P).await;
        m.start_tool(1, "run_command", json!({"session": "s1", "command": "reboot"})).await;
        let p = fx.approval().await;
        let Mcp { w, r, done } = m;
        drop(w);
        assert_eq!(tokio::time::timeout(Duration::from_secs(3), done).await.expect("应退出").unwrap(), 0);
        assert_eq!(fx.approval_closed().await, p.id);
        drop(r);
    }

    #[tokio::test]
    async fn mcp_给了进度令牌时_等待期间定期发进度通知() {
        let mut fx = Fx::new(T).await;
        fx.sessions.set(vec![sess("s1", "h1", "ssh", "connected")]);
        let mut m = Mcp::start(&mut fx, Duration::from_millis(40)).await;
        m.send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "run_command", "arguments": {"session": "s1", "command": "reboot"}, "_meta": {"progressToken": "tok-1"}}})).await;
        let p = fx.approval().await;
        let mut last = -1.0;
        for _ in 0..3 {
            let n = m.recv().await;
            assert_eq!(n["method"], "notifications/progress", "{n}");
            assert!(n.get("id").is_none(), "通知不能带 id:{n}");
            assert_eq!(n["params"]["progressToken"], "tok-1");
            let v = n["params"]["progress"].as_f64().unwrap();
            assert!(v > last, "进度值必须递增");
            last = v;
        }
        fx.bridge.respond_approval(&p.id, false);
        loop {
            let r = m.recv().await;
            if r["id"] == 1 {
                assert_eq!(mcp_err(&r["result"])["error"], kind::APPROVAL_DENIED);
                break;
            }
            assert_eq!(r["method"], "notifications/progress");
        }
        // 结束后不再发进度
        assert!(tokio::time::timeout(Duration::from_millis(150), m.r.next_line()).await.is_err(), "调用结束后不应再有输出");

        // 没给进度令牌:不发进度通知
        m.start_tool(2, "run_command", json!({"session": "s1", "command": "reboot"})).await;
        let p = fx.approval().await;
        assert!(tokio::time::timeout(Duration::from_millis(150), m.r.next_line()).await.is_err(), "没有进度令牌时不该发通知");
        fx.bridge.respond_approval(&p.id, false);
        assert_eq!(m.recv().await["id"], 2);
    }
}
