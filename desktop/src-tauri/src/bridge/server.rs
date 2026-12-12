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
    self, kind, HelloParams, HelloResult, HostView, HostsListParams, HostsListResult, PairRequestParams, PairRequestResult,
    PairWaitResult, Request, Response, RpcError, SessionView, SessionsListResult,
};
use kite_bridge_proto::PROTOCOL;
use serde::Serialize;
use tokio::io::{BufReader, ReadHalf, WriteHalf};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::pairing::{self, BeginError, PairGate};
use super::store;
use crate::db::Db;
use crate::error::Result;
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
}

/// 会话来源(Tauri 里是 `ssh::SessionManager`;测试里是假的)
pub trait SessionSource: Send + Sync + 'static {
    fn sessions(&self) -> Vec<SessionInfo>;
}

impl SessionSource for crate::ssh::SessionManager {
    fn sessions(&self) -> Vec<SessionInfo> {
        self.list()
    }
}

pub struct Bridge {
    db: Arc<Db>,
    ui: Arc<dyn Ui>,
    sessions: Arc<dyn SessionSource>,
    /// 前端上报的当前活动标签
    active: Mutex<Option<String>>,
    version: String,
    pair_timeout: Duration,
    gate: Mutex<PairGate>,
    waiters: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// 在线连接:客户端 id → 各连接的取消令牌
    conns: Mutex<HashMap<String, Vec<(u64, CancellationToken)>>>,
}

impl Bridge {
    pub fn new(db: Arc<Db>, ui: Arc<dyn Ui>, sessions: Arc<dyn SessionSource>, version: &str) -> Arc<Self> {
        Self::with_timeout(db, ui, sessions, version, pairing::PAIR_TIMEOUT)
    }

    pub(crate) fn with_timeout(
        db: Arc<Db>,
        ui: Arc<dyn Ui>,
        sessions: Arc<dyn SessionSource>,
        version: &str,
        pair_timeout: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            ui,
            sessions,
            active: Mutex::new(None),
            version: version.to_string(),
            pair_timeout,
            gate: Mutex::new(PairGate::default()),
            waiters: Mutex::new(HashMap::new()),
            conns: Mutex::new(HashMap::new()),
        })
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
                    self.dispatch(&req)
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
    fn dispatch(&self, req: &Request) -> (Response, bool) {
        let r = match req.method.as_str() {
            msg::M_PING => Ok(serde_json::json!("pong")),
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

    fn list_sessions(&self) -> SessionsListResult {
        let active = self.active.lock().unwrap().clone();
        let mut sessions: Vec<SessionView> = self
            .ssh_sessions()
            .into_iter()
            .map(|s| SessionView {
                active: active.as_deref() == Some(s.id.as_str()),
                busy: None,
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
        let begun = self.gate.lock().unwrap().begin(Instant::now(), id.clone(), name.clone(), pairing::new_code(), self.pair_timeout);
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
    }

    #[derive(Default)]
    struct FakeSessions(Mutex<Vec<SessionInfo>>);
    impl SessionSource for FakeSessions {
        fn sessions(&self) -> Vec<SessionInfo> {
            self.0.lock().unwrap().clone()
        }
    }
    impl FakeSessions {
        fn set(&self, v: Vec<SessionInfo>) {
            *self.0.lock().unwrap() = v;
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
            let dir = temp_dir("bridge-srv");
            let db = Arc::new(Db::open(dir.join("data")).unwrap());
            let (tx, ev) = mpsc::unbounded_channel();
            let sessions = Arc::new(FakeSessions::default());
            let bridge = Bridge::with_timeout(db.clone(), Arc::new(TestUi(tx)), sessions.clone(), "9.9.9", timeout);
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
                key_id: Some("k_secret_key_id".into()),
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
                key_id: None,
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
}
