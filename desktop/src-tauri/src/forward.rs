//! 端口转发:L(本地)/ R(远程)/ D(SOCKS5 动态)实时转发与流量统计。
//!
//! R 型让服务器监听 `127.0.0.1:<端口>`,进站连接经 SSH 回送到本地目标,见 `start_remote_forward`。

/// 端到端测试:真 SSH 通道 + 真 TCP 目标(进程内起服务器,无需外部依赖)
#[cfg(test)]
mod e2e;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Emitter, Runtime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::db::Db;
use crate::error::{AppError, Result};
use crate::models::ForwardRule;
use crate::ssh::{self, ClientHandler, SessionManager};
use crate::vault::Vault;

pub struct ActiveForward {
    task: JoinHandle<()>,
    /// 取消已建立的连接。task 只是 accept 循环,abort 它拦不住已经接通的连接:
    /// 那些是循环里独立 spawn 的,且 L/D 型可能复用别处的 SSH 会话,不会随之断开。
    cancel: CancellationToken,
    pub up: Arc<AtomicU64>,
    pub down: Arc<AtomicU64>,
}

#[derive(Default)]
pub struct ForwardManager {
    pub active: Mutex<HashMap<String, ActiveForward>>,
    /// 启动恢复时因 NodeWarden 上锁而暂缓的规则 id:保持启用,解锁后再恢复
    pub deferred: Mutex<HashSet<String>>,
}

impl ForwardManager {
    /// 停用规则:中止转发任务,并把计数器里尚未落库的残留字节补写一次。
    /// 不补写的话,最后一轮 flush(每 3 秒)之后的流量会随规则移除一起丢掉。
    pub fn stop(&self, db: &Db, rule_id: &str) {
        // 先取出再操作,避免持 active 锁期间去拿 db 锁
        let removed = self.active.lock().unwrap().remove(rule_id);
        let Some(f) = removed else { return };
        f.cancel.cancel(); // 断开进行中的连接
        f.task.abort(); // 停下 accept 循环(R 型的 keeper 由 cancel 自行退出)
        let (u, d) = (f.up.swap(0, Ordering::Relaxed), f.down.swap(0, Ordering::Relaxed));
        if u > 0 || d > 0 {
            let _ = db.add_forward_traffic(rule_id, u, d);
        }
    }
}

pub(crate) type SshHandle = Arc<russh::client::Handle<ClientHandler>>;
type ConnectFutureOf<T> = Pin<Box<dyn Future<Output = Result<T>> + Send>>;
/// 建立(或取得)一条 SSH 连接的回调。每次重连都会再调一次
pub(crate) type ConnectorOf<T> = Arc<dyn Fn() -> ConnectFutureOf<T> + Send + Sync>;
/// L / D 用:到转发所经主机的连接
pub(crate) type Connector = ConnectorOf<SshHandle>;
/// R 用:专用连接,连同它的 R 登记表
pub(crate) type RConnector = ConnectorOf<(SshHandle, crate::ssh::RForwardMap)>;

/// 单次建连的上限。主机接受了 TCP 却卡在 SSH 握手时,不加上限会一直等下去:
/// L / D 的连接来源持锁建连,会堵住这条规则后续所有转发连接;R 的保活任务也走不到下一次重试
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// 给建连回调套上超时
pub(crate) fn with_timeout<T: Send + 'static>(connect: ConnectorOf<T>, limit: std::time::Duration) -> ConnectorOf<T> {
    Arc::new(move || {
        let attempt = connect();
        Box::pin(async move {
            tokio::time::timeout(limit, attempt)
                .await
                .map_err(|_| AppError(format!("连接主机超时({} 秒)", limit.as_secs_f32())))?
        })
    })
}

/// L / D 规则的建连回调:优先复用该主机的活跃会话,否则新建连接。
///
/// `password` 是用户启用规则时输入的密码(主机未配置密钥时才有),**只在这条规则运行期间
/// 保存在内存里**,供断线后重连使用:回调随转发任务一起释放,`Zeroizing` 在释放时清零。
/// 不落库 —— 应用重启后这类规则仍需重新输入密码。
pub(crate) fn host_connector(
    db: Arc<Db>,
    vault: Arc<Vault>,
    sessions: Arc<SessionManager>,
    host_id: String,
    password: Option<Zeroizing<String>>,
) -> Connector {
    let password = Arc::new(password);
    with_timeout(
        Arc::new(move || {
            let (db, vault, sessions, host_id, password) =
                (db.clone(), vault.clone(), sessions.clone(), host_id.clone(), password.clone());
            Box::pin(async move {
                let pw = password.as_ref().as_ref().map(|p| p.as_str());
                handle_for_host(&db, &vault, &sessions, &host_id, pw).await
            })
        }),
        CONNECT_TIMEOUT,
    )
}

/// R 规则的建连回调:每次新建一条专用连接。`password` 的保存方式同 `host_connector`
pub(crate) fn remote_host_connector(
    db: Arc<Db>,
    vault: Arc<Vault>,
    host_id: String,
    password: Option<Zeroizing<String>>,
) -> RConnector {
    let password = Arc::new(password);
    with_timeout(
        Arc::new(move || {
            let (db, vault, host_id, password) = (db.clone(), vault.clone(), host_id.clone(), password.clone());
            Box::pin(async move {
                let pw = password.as_ref().as_ref().map(|p| p.as_str());
                let (handle, _, _, r_targets) = ssh::connect_host_full(db, &vault, &host_id, pw, crate::nodewarden::ConnectOrigin::Background).await?;
                Ok((handle, r_targets))
            })
        }),
        CONNECT_TIMEOUT,
    )
}

/// L / D 转发的 SSH 连接来源:缓存一条连接,发现它断了就重新建立。
///
/// 转发规则的寿命远长于一条 SSH 连接 —— 电脑休眠、网络切换、服务器重启都会让连接断掉。
/// 早先每条规则启动时取一次连接、之后一直用它,连接一断规则就失效,只能手动停用再启用。
/// 现在每条新进来的转发连接都向这里要连接,断了就自动换一条新的,规则本身不受影响。
pub(crate) struct HandleSource {
    current: tokio::sync::Mutex<Option<SshHandle>>,
    connect: Connector,
}

impl HandleSource {
    pub(crate) fn new(connect: Connector) -> Self {
        Self { current: tokio::sync::Mutex::new(None), connect }
    }

    /// 取一条可用的连接。缓存的那条还活着就复用;断了(或还没有)就新建并缓存。
    /// 持锁建连:同时进来的多个转发连接只会触发一次重连,不会各建一条
    pub(crate) async fn get(&self) -> Result<SshHandle> {
        let mut cur = self.current.lock().await;
        if let Some(h) = cur.as_ref() {
            if !h.is_closed() {
                return Ok(h.clone());
            }
        }
        let h = (self.connect)().await?;
        *cur = Some(h.clone());
        Ok(h)
    }
}

/// 找到可用的 SSH 连接:优先复用该主机的活跃会话,否则新建专用连接
async fn handle_for_host(
    db: &Arc<Db>,
    vault: &Vault,
    sessions: &SessionManager,
    host_id: &str,
    password: Option<&str>,
) -> Result<Arc<russh::client::Handle<ClientHandler>>> {
    let existing = {
        let s = sessions.sessions.lock().unwrap();
        s.values()
            .find(|e| e.info.host_id == host_id && e.info.state == "connected" && e.handle.is_some())
            .map(|e| e.handle.as_ref().unwrap().lock().unwrap().clone())
    };
    if let Some(h) = existing {
        return Ok(h);
    }
    let (h, _, _) = ssh::connect_host(db.clone(), vault, host_id, password, crate::nodewarden::ConnectOrigin::Background).await?;
    Ok(h)
}

/// 启动恢复失败后的处置
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RestoreFailure {
    /// NodeWarden 上锁 / 未登录:保持启用,登记为待解锁,解锁后重试
    Defer,
    /// 其他错误:置为停用
    Disable,
}

pub(crate) fn restore_failure(err: &str) -> RestoreFailure {
    match ssh::reconnect_failure(err) {
        ssh::ReconnectFailure::VaultLocked => RestoreFailure::Defer,
        ssh::ReconnectFailure::Retry => RestoreFailure::Disable,
    }
}

async fn restore_rules<R: Runtime>(
    app: AppHandle<R>,
    db: Arc<Db>,
    vault: Arc<Vault>,
    sessions: Arc<SessionManager>,
    forwards: Arc<ForwardManager>,
    rules: Vec<ForwardRule>,
) {
    for rule in rules {
        if forwards.active.lock().unwrap().contains_key(&rule.id) {
            continue; // 期间已被用户手动启用
        }
        if let Err(e) = start_forward(
            app.clone(),
            db.clone(),
            vault.clone(),
            sessions.clone(),
            forwards.clone(),
            rule.clone(),
            None, // 启动恢复时没有密码:只配了密码的主机会恢复失败并被置为停用
        )
        .await
        {
            match restore_failure(&e.0) {
                RestoreFailure::Defer => {
                    // 后台取凭据时已登记 pending,顶部横幅会提示;这里静默
                    forwards.deferred.lock().unwrap().insert(rule.id.clone());
                }
                RestoreFailure::Disable => {
                    eprintln!("[forward] 启动恢复规则 {} 失败: {e}", rule.id);
                    let _ = db.set_forward_enabled(&rule.id, false);
                }
            }
        }
    }
    if let Ok(list) = db.list_forwards() {
        let _ = app.emit("forward://stats", list);
    }
}

/// 应用启动时恢复所有启用中的转发规则;起不来的规则自动置为停用(NodeWarden 上锁的除外)
pub fn spawn_restore_enabled<R: Runtime>(
    app: AppHandle<R>,
    db: Arc<Db>,
    vault: Arc<Vault>,
    sessions: Arc<SessionManager>,
    forwards: Arc<ForwardManager>,
) {
    tokio::spawn(async move {
        let rules: Vec<_> = db.list_forwards().unwrap_or_default().into_iter().filter(|r| r.enabled).collect();
        restore_rules(app, db, vault, sessions, forwards, rules).await;
    });
}

/// NodeWarden 解锁后:重新恢复先前因上锁暂缓、且仍处于启用的规则
pub fn spawn_restore_deferred<R: Runtime>(
    app: AppHandle<R>,
    db: Arc<Db>,
    vault: Arc<Vault>,
    sessions: Arc<SessionManager>,
    forwards: Arc<ForwardManager>,
) {
    let ids: HashSet<String> = std::mem::take(&mut *forwards.deferred.lock().unwrap());
    if ids.is_empty() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let rules: Vec<_> = db
            .list_forwards()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.enabled && ids.contains(&r.id))
            .collect();
        restore_rules(app, db, vault, sessions, forwards, rules).await;
    });
}

/// 定期把流量计数落库并推送前端;规则停用后任务自行退出
fn spawn_traffic_flush<R: Runtime>(
    app: AppHandle<R>,
    db: Arc<Db>,
    rule_id: String,
    up: Arc<AtomicU64>,
    down: Arc<AtomicU64>,
) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            let (u, d) = (up.swap(0, Ordering::Relaxed), down.swap(0, Ordering::Relaxed));
            if db.add_forward_traffic(&rule_id, u, d).is_err() {
                break;
            }
            match db.list_forwards() {
                Ok(list) if list.iter().any(|f| f.id == rule_id && f.enabled) => {
                    let _ = app.emit("forward://stats", list);
                }
                _ => break,
            }
        }
    });
}

pub async fn start_forward<R: Runtime>(
    app: AppHandle<R>,
    db: Arc<Db>,
    vault: Arc<Vault>,
    sessions: Arc<SessionManager>,
    forwards: Arc<ForwardManager>,
    rule: ForwardRule,
    password: Option<Zeroizing<String>>,
) -> Result<()> {
    if rule.kind == "R" {
        return start_remote_forward(app, db, vault, forwards, rule, password).await;
    }
    let source = Arc::new(HandleSource::new(host_connector(
        db.clone(),
        vault.clone(),
        sessions.clone(),
        rule.via_host_id.clone(),
        password,
    )));
    // 启用时先连一次:主机连不上就当场报错,而不是等第一条转发连接进来才发现
    source.get().await?;
    let listener = TcpListener::bind(("127.0.0.1", rule.local_port))
        .await
        .map_err(|e| AppError(format!("监听 127.0.0.1:{} 失败: {e}", rule.local_port)))?;

    let up = Arc::new(AtomicU64::new(0));
    let down = Arc::new(AtomicU64::new(0));
    let cancel = CancellationToken::new();
    let task = tokio::spawn(serve_local_forward(
        listener,
        source,
        rule.kind.clone(),
        rule.target.clone(),
        up.clone(),
        down.clone(),
        cancel.clone(),
    ));

    forwards.active.lock().unwrap().insert(
        rule.id.clone(),
        ActiveForward { task, cancel, up: up.clone(), down: down.clone() },
    );
    spawn_traffic_flush(app, db, rule.id.clone(), up, down);
    Ok(())
}

/// L / D 转发的 accept 循环:每条进来的连接向 `source` 要一条可用的 SSH 连接再转发。
/// SSH 连接断了由 `source` 重建,规则本身一直在。从 `start_forward` 拆出来,
/// 是因为那边要 `AppHandle`,端到端测试拿不到。
pub(crate) async fn serve_local_forward(
    listener: TcpListener,
    source: Arc<HandleSource>,
    kind: String,
    target: String,
    up: Arc<AtomicU64>,
    down: Arc<AtomicU64>,
    cancel: CancellationToken,
) {
    loop {
        let accepted = tokio::select! {
            _ = cancel.cancelled() => break,
            r = listener.accept() => r,
        };
        let Ok((stream, peer)) = accepted else { break };
        let source = source.clone();
        let kind = kind.clone();
        let target = target.clone();
        let (up, down) = (up.clone(), down.clone());
        // 子令牌:规则停用时连同这条连接一起取消,select 落空即 drop 掉
        // stream 与 SSH channel,双向搬运随之结束
        let conn_cancel = cancel.child_token();
        tokio::spawn(async move {
            let conn = async {
                // 在各自的任务里取连接:重连可能要几秒,不能卡住 accept 循环
                let handle = source.get().await?;
                if kind == "D" {
                    socks5_conn(handle, stream, peer.port(), up, down).await
                } else {
                    direct_conn(handle, stream, peer.port(), &target, up, down).await
                }
            };
            tokio::select! {
                _ = conn_cancel.cancelled() => {}
                r = conn => {
                    if let Err(e) = r {
                        eprintln!("[forward] 连接处理失败: {e}");
                    }
                }
            }
        });
    }
}

/// R 型远程转发:让服务器监听 rule.local_port,进站连接经 SSH 回送到本地 rule.target。
/// 使用专用 SSH 连接以持有 R 登记表;连接由 keeper 任务保活,停用时随任务中止而断开。
async fn start_remote_forward<R: Runtime>(
    app: AppHandle<R>,
    db: Arc<Db>,
    vault: Arc<Vault>,
    forwards: Arc<ForwardManager>,
    rule: ForwardRule,
    password: Option<Zeroizing<String>>,
) -> Result<()> {
    let connector = remote_host_connector(db.clone(), vault.clone(), rule.via_host_id.clone(), password);
    let up = Arc::new(AtomicU64::new(0));
    let down = Arc::new(AtomicU64::new(0));
    let cancel = CancellationToken::new();
    // 规则总是指定端口,返回值即 rule.local_port
    let (_port, task) = spawn_remote_forward(
        connector,
        rule.local_port,
        rule.target.clone(),
        up.clone(),
        down.clone(),
        cancel.clone(),
    )
    .await?;
    forwards.active.lock().unwrap().insert(
        rule.id.clone(),
        ActiveForward { task, cancel, up: up.clone(), down: down.clone() },
    );
    spawn_traffic_flush(app, db, rule.id.clone(), up, down);
    Ok(())
}

/// 保活任务检查连接是否断开的间隔
const R_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
/// 重连退避:失败后从 1 秒起翻倍,最长 30 秒一次
const R_RETRY_MIN: std::time::Duration = std::time::Duration::from_secs(1);
const R_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(30);

/// 建立 R 转发并启动保活任务,返回服务器实际监听的端口与保活任务。
///
/// 首次建立失败直接报错(启用规则时当场告诉用户)。之后保活任务持有专用连接;
/// 连接断了就按退避间隔重连,并在服务器上重新请求监听**同一个端口** —— 远端用户
/// 记住的端口不变。`cancel` 落下时保活任务退出,丢弃连接,服务器上的监听随之关闭。
pub(crate) async fn spawn_remote_forward(
    connect: RConnector,
    remote_port: u16,
    target: String,
    up: Arc<AtomicU64>,
    down: Arc<AtomicU64>,
    cancel: CancellationToken,
) -> Result<(u16, JoinHandle<()>)> {
    let (handle, r_targets) = connect().await?;
    let port = open_remote_forward(&handle, &r_targets, remote_port, &target, up.clone(), down.clone()).await?;
    let task = tokio::spawn(remote_keeper(connect, handle, port, target, up, down, cancel));
    Ok((port, task))
}

async fn remote_keeper(
    connect: RConnector,
    mut handle: SshHandle,
    port: u16,
    target: String,
    up: Arc<AtomicU64>,
    down: Arc<AtomicU64>,
    cancel: CancellationToken,
) {
    loop {
        // 守着当前连接,直到它断开或规则停用
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    // 主动断开,不靠「最后一份引用被丢弃时自动关闭」:
                    // 别处若还持有这条连接的引用,只丢自己这份关不掉它,服务器上的监听就会一直开着
                    let _ = handle.disconnect(russh::Disconnect::ByApplication, "转发规则已停用", "").await;
                    return;
                }
                _ = tokio::time::sleep(R_CHECK_INTERVAL) => {}
            }
            if handle.is_closed() {
                break;
            }
        }
        // 断了:退避重连,连上后在服务器上重新监听原端口
        let mut delay = R_RETRY_MIN;
        loop {
            let attempt = async {
                let (h, r_targets) = connect().await?;
                open_remote_forward(&h, &r_targets, port, &target, up.clone(), down.clone()).await?;
                Ok::<_, AppError>(h)
            };
            let result = tokio::select! {
                _ = cancel.cancelled() => return,
                r = attempt => r,
            };
            match result {
                Ok(h) => {
                    handle = h;
                    break;
                }
                Err(e) => eprintln!("[forward:R] 重连 127.0.0.1:{port} 失败,{}s 后重试: {e}", delay.as_secs()),
            }
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(delay) => {}
            }
            delay = (delay * 2).min(R_RETRY_MAX);
        }
    }
}

/// R 型的核心:在这条连接的登记表里记下「远端端口 → 本地目标」,并请服务器监听
/// `127.0.0.1:<remote_port>`,返回服务器实际监听的端口。之后服务器每收到一条连接,
/// 都会经 forwarded-tcpip 通道回送过来,由 `ClientHandler::server_channel_open_forwarded_tcpip`
/// 按登记表接到本地目标。
///
/// 指定端口时必须先登记再请求监听 —— 反过来的话,监听一开就进来的连接会因查不到目标
/// 而被拒。`remote_port` 为 0 时由服务器分配,只能拿到端口后再登记:这个端口此前只有
/// 调用方知道,登记前不会有连接进来。产品规则总是指定端口;0 供测试避开端口抢占。
///
/// 从 `start_remote_forward` 拆出来,是因为那边要 `AppHandle`,端到端测试拿不到。
async fn open_remote_forward(
    handle: &russh::client::Handle<ClientHandler>,
    r_targets: &crate::ssh::RForwardMap,
    remote_port: u16,
    target: &str,
    up: Arc<AtomicU64>,
    down: Arc<AtomicU64>,
) -> Result<u16> {
    let (host, port) = split_target(target)?;
    let entry = crate::ssh::RTarget { host: host.to_string(), port, up, down };
    if remote_port == 0 {
        let actual = handle
            .tcpip_forward("127.0.0.1", 0)
            .await
            .map_err(|e| AppError(format!("远端监听 127.0.0.1(服务器分配端口)被拒绝: {e}")))?;
        r_targets.lock().unwrap().insert(actual, entry);
        return Ok(actual as u16);
    }
    r_targets.lock().unwrap().insert(remote_port as u32, entry);
    handle
        .tcpip_forward("127.0.0.1", remote_port as u32)
        .await
        .map_err(|e| AppError(format!("远端监听 127.0.0.1:{remote_port} 被拒绝: {e}")))?;
    Ok(remote_port)
}

async fn direct_conn(
    handle: Arc<russh::client::Handle<ClientHandler>>,
    mut local: TcpStream,
    peer_port: u16,
    target: &str,
    up: Arc<AtomicU64>,
    down: Arc<AtomicU64>,
) -> Result<()> {
    let (host, port) = split_target(target)?;
    let channel = handle
        .channel_open_direct_tcpip(host, port as u32, "127.0.0.1", peer_port as u32)
        .await
        .map_err(|e| AppError(format!("direct-tcpip 失败: {e}")))?;
    pipe(local.split(), channel.into_stream(), up, down).await
}

async fn socks5_conn(
    handle: Arc<russh::client::Handle<ClientHandler>>,
    mut local: TcpStream,
    peer_port: u16,
    up: Arc<AtomicU64>,
    down: Arc<AtomicU64>,
) -> Result<()> {
    // 握手
    let mut head = [0u8; 2];
    local.read_exact(&mut head).await?;
    if head[0] != 5 {
        return Err(AppError("非 SOCKS5 请求".into()));
    }
    let mut methods = vec![0u8; head[1] as usize];
    local.read_exact(&mut methods).await?;
    local.write_all(&[5, 0]).await?; // no-auth

    // 请求
    let mut req = [0u8; 4];
    local.read_exact(&mut req).await?;
    if req[1] != 1 {
        local.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Err(AppError("仅支持 CONNECT".into()));
    }
    let host = match req[3] {
        1 => {
            let mut ip = [0u8; 4];
            local.read_exact(&mut ip).await?;
            std::net::Ipv4Addr::from(ip).to_string()
        }
        3 => {
            let mut len = [0u8; 1];
            local.read_exact(&mut len).await?;
            let mut name = vec![0u8; len[0] as usize];
            local.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).to_string()
        }
        4 => {
            let mut ip = [0u8; 16];
            local.read_exact(&mut ip).await?;
            std::net::Ipv6Addr::from(ip).to_string()
        }
        _ => return Err(AppError("未知地址类型".into())),
    };
    let mut port_buf = [0u8; 2];
    local.read_exact(&mut port_buf).await?;
    let port = u16::from_be_bytes(port_buf);

    let channel = match handle
        .channel_open_direct_tcpip(&host, port as u32, "127.0.0.1", peer_port as u32)
        .await
    {
        Ok(c) => c,
        Err(e) => {
            local.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            return Err(AppError(format!("SOCKS5 目标不可达 {host}:{port}: {e}")));
        }
    };
    local.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    pipe(local.split(), channel.into_stream(), up, down).await
}

async fn pipe(
    (mut lr, mut lw): (tokio::net::tcp::ReadHalf<'_>, tokio::net::tcp::WriteHalf<'_>),
    remote: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    up: Arc<AtomicU64>,
    down: Arc<AtomicU64>,
) -> Result<()> {
    let (mut rr, mut rw) = tokio::io::split(remote);
    let upload = async {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = lr.read(&mut buf).await?;
            if n == 0 { break; }
            rw.write_all(&buf[..n]).await?;
            up.fetch_add(n as u64, Ordering::Relaxed);
        }
        rw.shutdown().await.ok();
        Ok::<_, std::io::Error>(())
    };
    let download = async {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = rr.read(&mut buf).await?;
            if n == 0 { break; }
            lw.write_all(&buf[..n]).await?;
            down.fetch_add(n as u64, Ordering::Relaxed);
        }
        lw.shutdown().await.ok();
        Ok::<_, std::io::Error>(())
    };
    let _ = tokio::join!(upload, download);
    Ok(())
}

fn split_target(target: &str) -> Result<(&str, u16)> {
    let (h, p) = target
        .rsplit_once(':')
        .ok_or_else(|| AppError(format!("目标格式应为 host:port: {target}")))?;
    Ok((h, p.parse().map_err(|_| AppError(format!("端口无效: {p}")))?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ForwardInput;

    fn scratch_db(name: &str) -> Db {
        let dir = std::env::temp_dir().join("kite-forward-test").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Db::open(dir).unwrap()
    }

    fn sample_rule(db: &Db) -> ForwardRule {
        db.insert_forward(&ForwardInput {
            kind: "L".into(),
            local_port: 18080,
            target: "127.0.0.1:80".into(),
            via_host_id: "h1".into(),
        })
        .unwrap()
    }

    /// 往活跃表塞一条规则,其计数器已累积到 (up, down) 但还没轮到 flush。
    /// 返回它的取消令牌,供测试挂模拟连接
    fn park(mgr: &ForwardManager, rule_id: &str, up: u64, down: u64) -> CancellationToken {
        let cancel = CancellationToken::new();
        let f = ActiveForward {
            task: tokio::spawn(std::future::pending::<()>()),
            cancel: cancel.clone(),
            up: Arc::new(AtomicU64::new(up)),
            down: Arc::new(AtomicU64::new(down)),
        };
        mgr.active.lock().unwrap().insert(rule_id.to_string(), f);
        cancel
    }

    fn traffic_of(db: &Db, id: &str) -> (u64, u64) {
        let r = db.list_forwards().unwrap().into_iter().find(|f| f.id == id).unwrap();
        (r.bytes_up, r.bytes_down)
    }

    /// 停用时计数器里的残留字节要补写入库,且在既有累计值上累加而非覆盖
    #[tokio::test]
    async fn stop_flushes_residual_traffic_on_top_of_existing() {
        let db = scratch_db("flush");
        let rule = sample_rule(&db);
        db.add_forward_traffic(&rule.id, 100, 200).unwrap();

        let mgr = ForwardManager::default();
        park(&mgr, &rule.id, 7, 9);
        mgr.stop(&db, &rule.id);

        assert_eq!(traffic_of(&db, &rule.id), (107, 209), "残留字节应累加到既有流量上");
        assert!(mgr.active.lock().unwrap().is_empty(), "规则应已移出活跃表");
    }

    /// 计数器为空时不应改动已落库的流量
    #[tokio::test]
    async fn stop_with_empty_counters_keeps_traffic_unchanged() {
        let db = scratch_db("empty");
        let rule = sample_rule(&db);
        db.add_forward_traffic(&rule.id, 42, 43).unwrap();

        let mgr = ForwardManager::default();
        park(&mgr, &rule.id, 0, 0);
        mgr.stop(&db, &rule.id);

        assert_eq!(traffic_of(&db, &rule.id), (42, 43));
    }

    /// 单向流量也要落库(只有上行或只有下行时不能整条跳过)
    #[tokio::test]
    async fn stop_flushes_one_sided_traffic() {
        let db = scratch_db("onesided");
        let rule = sample_rule(&db);

        let mgr = ForwardManager::default();
        park(&mgr, &rule.id, 0, 512);
        mgr.stop(&db, &rule.id);

        assert_eq!(traffic_of(&db, &rule.id), (0, 512));
    }

    /// 停用一条不在活跃表里的规则应安静返回,不 panic 也不动数据
    #[tokio::test]
    async fn locked_restore_keeps_enabled() {
        assert_eq!(restore_failure("NODEWARDEN_LOCKED: NodeWarden 已上锁,请先解锁"), RestoreFailure::Defer);
        assert_eq!(restore_failure("NODEWARDEN_NOT_CONFIGURED: 尚未登录 NodeWarden"), RestoreFailure::Defer);
        assert_eq!(restore_failure("监听 127.0.0.1:8080 失败: in use"), RestoreFailure::Disable);
    }

    #[tokio::test]
    async fn stop_on_unknown_rule_is_noop() {
        let db = scratch_db("unknown");
        let rule = sample_rule(&db);
        db.add_forward_traffic(&rule.id, 5, 5).unwrap();

        let mgr = ForwardManager::default();
        mgr.stop(&db, &rule.id);
        mgr.stop(&db, "no-such-rule");

        assert_eq!(traffic_of(&db, &rule.id), (5, 5));
    }

    /// 停用必须掐断进行中的连接。这些连接是 accept 循环里独立 spawn 的,
    /// abort 那个循环任务碰不到它们,只能靠子令牌级联取消收口
    #[tokio::test]
    async fn stop_cancels_in_flight_connections() {
        let db = scratch_db("inflight");
        let rule = sample_rule(&db);
        let mgr = ForwardManager::default();
        let cancel = park(&mgr, &rule.id, 0, 0);

        // 模拟一条已接通的连接:与真实连接一样挂在子令牌上,自身永不主动结束
        let conn_cancel = cancel.child_token();
        let conn = tokio::spawn(async move {
            tokio::select! {
                _ = conn_cancel.cancelled() => "cancelled",
                _ = std::future::pending::<()>() => "never",
            }
        });

        mgr.stop(&db, &rule.id);

        let ended = tokio::time::timeout(std::time::Duration::from_secs(1), conn).await;
        assert_eq!(
            ended.expect("连接任务应在停用后结束,而不是继续搬运数据").unwrap(),
            "cancelled"
        );
    }
}
