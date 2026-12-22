//! 端到端转发测试:真实 SSH 通道 + 真实 TCP 目标,不打桩。
//!
//! 进程内起两个服务器 —— 一个 russh 测试 SSH 服务端(任何密码放行,direct-tcpip
//! 请求照实连出去,tcpip-forward 请求照实在本机监听),一个回显 TCP 服务 —— 然后让
//! `direct_conn` / `socks5_conn` / `open_remote_forward` 在两者之间真地搬运字节,
//! 验证 L / D / R 三类的通路、流量计数与取消语义。
//!
//! 覆盖不到 `start_forward`:它要 `AppHandle`。函数本身对 runtime 泛型,给得出
//! `mock_app()` 的句柄就能测,但那要把 tauri 的 `test` feature 放进
//! dev-dependencies —— cargo test 与 cargo build 的 feature 集就此分家,tauri 得
//! 各编译一份。为这一个用例不值,遂作罢。listener 管理与 stop 的联动由 forward.rs
//! 里的单元测试覆盖。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use super::{
    direct_conn, host_connector, open_remote_forward, remote_host_connector, serve_local_forward, socks5_conn,
    spawn_remote_forward, with_timeout, Connector, HandleSource, RConnector, SshHandle,
};
use zeroize::Zeroizing;
use crate::db::Db;
use crate::test_support::{spawn_echo_server, spawn_ssh_server};
use crate::models::Host;
use crate::ssh::{ClientHandler, RForwardMap};
use crate::vault::Vault;

// ---- 脚手架 ----

/// 连上测试 SSH 服务端,拿到与产品代码同款的 client handle
async fn connect(name: &str, ssh_port: u16) -> Arc<russh::client::Handle<ClientHandler>> {
    connect_full(name, ssh_port).await.0
}

/// 同 `connect`,另外带回这条连接的 R 转发登记表
async fn connect_full(
    name: &str,
    ssh_port: u16,
) -> (Arc<russh::client::Handle<ClientHandler>>, RForwardMap) {
    // 每次重编译都是新二进制,系统钥匙串会弹授权框卡住无人值守的测试
    std::env::set_var("KITE_NO_KEYCHAIN", "1");

    let dir = std::env::temp_dir().join("kite-forward-e2e").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let db = Arc::new(Db::open(dir.clone()).unwrap());
    let vault = Vault::open(&dir).unwrap();
    let host = Host {
        id: "h-e2e".into(),
        name: "e2e".into(),
        addr: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        group_id: String::new(),
        tags: vec![],
        key_id: None, vault_item_id: None,
        last_connected_at: None,
        latency_ms: None,
        space: crate::models::personal_space(),
    };
    db.upsert_host_raw(&host).unwrap();

    let (handle, _, _, r_targets) =
        crate::ssh::connect_host_full(db, &vault, &host.id, Some("pw"), crate::nodewarden::ConnectOrigin::Interactive)
            .await
            .expect("应能连上测试 SSH 服务端");
    (handle, r_targets)
}


/// 造一对互联的 TcpStream:返回 (交给被测函数的一端, 测试自己持有的一端)
async fn stream_pair() -> (TcpStream, TcpStream) {
    let bridge = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = bridge.local_addr().unwrap();
    let dialing = tokio::spawn(async move { TcpStream::connect(addr).await.unwrap() });
    let (accepted, _) = bridge.accept().await.unwrap();
    (accepted, dialing.await.unwrap())
}

/// 轮询等待条件成立;计数器的 fetch_add 排在 write_all 之后,读到数据不等于计数已落定
async fn wait_for(mut cond: impl FnMut() -> bool, what: &str) {
    for _ in 0..200 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("等待超时: {what}");
}

fn counters() -> (Arc<AtomicU64>, Arc<AtomicU64>) {
    (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)))
}

// ---- 测试 ----

/// L 型:字节真地穿过 SSH direct-tcpip 通道抵达目标并回来,上下行分别计数
#[tokio::test]
async fn direct_conn_pipes_through_real_ssh_channel() {
    let echo_port = spawn_echo_server().await;
    let ssh_port = spawn_ssh_server().await;
    let handle = connect("direct", ssh_port).await;
    let (server_side, mut client) = stream_pair().await;
    let (up, down) = counters();

    let target = format!("127.0.0.1:{echo_port}");
    let (u, d) = (up.clone(), down.clone());
    tokio::spawn(async move { direct_conn(handle, server_side, 1234, &target, u, d).await });

    client.write_all(b"hello").await.unwrap();
    let mut buf = [0u8; 5];
    tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut buf))
        .await
        .expect("回显应在 5 秒内返回")
        .unwrap();
    assert_eq!(&buf, b"hello");

    wait_for(|| up.load(Ordering::Relaxed) == 5, "上行计数为 5").await;
    wait_for(|| down.load(Ordering::Relaxed) == 5, "下行计数为 5").await;
}

/// D 型:走完 SOCKS5 握手后同样能把字节送到目标
#[tokio::test]
async fn socks5_conn_handshakes_then_pipes() {
    let echo_port = spawn_echo_server().await;
    let ssh_port = spawn_ssh_server().await;
    let handle = connect("socks5", ssh_port).await;
    let (server_side, mut client) = stream_pair().await;
    let (up, down) = counters();

    let (u, d) = (up.clone(), down.clone());
    tokio::spawn(async move { socks5_conn(handle, server_side, 1234, u, d).await });

    // 握手:版本 5,一种方法(no-auth)
    client.write_all(&[5, 1, 0]).await.unwrap();
    let mut greet = [0u8; 2];
    client.read_exact(&mut greet).await.unwrap();
    assert_eq!(greet, [5, 0], "应选中 no-auth");

    // CONNECT 到 127.0.0.1:echo_port(地址类型 1 = IPv4)
    let mut req = vec![5, 1, 0, 1, 127, 0, 0, 1];
    req.extend_from_slice(&echo_port.to_be_bytes());
    client.write_all(&req).await.unwrap();
    let mut reply = [0u8; 10];
    client.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[..2], [5, 0], "CONNECT 应成功");

    client.write_all(b"socks").await.unwrap();
    let mut buf = [0u8; 5];
    tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut buf))
        .await
        .expect("回显应在 5 秒内返回")
        .unwrap();
    assert_eq!(&buf, b"socks");

    wait_for(|| up.load(Ordering::Relaxed) == 5, "上行计数为 5").await;
    wait_for(|| down.load(Ordering::Relaxed) == 5, "下行计数为 5").await;
}

/// 取消令牌落下时,真实连接必须断开 —— 这是 stop() 掐断进行中连接的底层依据
#[tokio::test]
async fn cancelling_closes_a_live_connection() {
    let echo_port = spawn_echo_server().await;
    let ssh_port = spawn_ssh_server().await;
    let handle = connect("cancel", ssh_port).await;
    let (server_side, mut client) = stream_pair().await;
    let (up, down) = counters();

    // 与 start_forward 中每条连接的包法一致
    let cancel = CancellationToken::new();
    let conn_cancel = cancel.clone();
    let target = format!("127.0.0.1:{echo_port}");
    tokio::spawn(async move {
        tokio::select! {
            _ = conn_cancel.cancelled() => {}
            _ = direct_conn(handle, server_side, 1234, &target, up, down) => {}
        }
    });

    // 先确认通路是活的
    client.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut buf))
        .await
        .expect("回显应在 5 秒内返回")
        .unwrap();
    assert_eq!(&buf, b"ping");

    cancel.cancel();

    // 取消后被测那端的 TcpStream 被 drop,本端应读到 EOF 而不是继续等数据
    let mut tail = [0u8; 8];
    let n = tokio::time::timeout(Duration::from_secs(5), client.read(&mut tail))
        .await
        .expect("取消后连接应关闭,而不是挂住")
        .unwrap();
    assert_eq!(n, 0, "取消后应读到 EOF");
}

/// R 型:服务器上有连接进入被监听端口时,字节经 SSH 回送到本地目标再原样回来。
/// 方向与计数:远端→本地记 down,本地→远端记 up(见 ssh::pipe_counted)
#[tokio::test]
async fn remote_forward_pipes_server_side_connections_to_local_target() {
    let echo_port = spawn_echo_server().await;
    let ssh_port = spawn_ssh_server().await;
    let (handle, r_targets) = connect_full("remote", ssh_port).await;
    let (up, down) = counters();

    // 端口传 0 由服务器分配:先取空闲端口再让服务器去绑,两步之间可能被别人抢走(#20)
    let remote_port = open_remote_forward(
        &handle,
        &r_targets,
        0,
        &format!("127.0.0.1:{echo_port}"),
        up.clone(),
        down.clone(),
    )
    .await
    .expect("服务器应接受 tcpip-forward");
    assert_ne!(remote_port, 0, "应返回服务器实际分配的端口");

    // 扮演服务器那一侧的用户:连服务器上被监听的端口
    let mut client = TcpStream::connect(("127.0.0.1", remote_port)).await.unwrap();
    client.write_all(b"remote").await.unwrap();
    let mut buf = [0u8; 6];
    tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut buf))
        .await
        .expect("回显应在 5 秒内返回")
        .unwrap();
    assert_eq!(&buf, b"remote");

    wait_for(|| down.load(Ordering::Relaxed) == 6, "远端→本地计数为 6").await;
    wait_for(|| up.load(Ordering::Relaxed) == 6, "本地→远端计数为 6").await;
}

/// 服务器回送的连接若指向没登记过的端口,客户端必须拒绝,不能随便接到哪个本地服务上
#[tokio::test]
async fn remote_forward_rejects_unregistered_port() {
    let ssh_port = spawn_ssh_server().await;
    let (handle, _r_targets) = connect_full("remote-unreg", ssh_port).await;

    // 绕过 open_remote_forward:只请求远端监听,不登记本地目标
    let remote_port = handle
        .tcpip_forward("127.0.0.1", 0)
        .await
        .expect("服务器应接受 tcpip-forward") as u16;

    let mut client = TcpStream::connect(("127.0.0.1", remote_port)).await.unwrap();
    let _ = client.write_all(b"x").await;
    let mut tail = [0u8; 8];
    let n = tokio::time::timeout(Duration::from_secs(5), client.read(&mut tail))
        .await
        .expect("被拒绝的连接应关闭,而不是挂住")
        .unwrap_or(0);
    assert_eq!(n, 0, "未登记端口的连接应被关闭");
}

/// 停用 R 转发靠丢弃专用连接(见 start_remote_forward 的 keeper):连接一断,
/// 服务器上的监听必须随之失效
#[tokio::test]
async fn dropping_the_connection_stops_the_remote_listener() {
    let echo_port = spawn_echo_server().await;
    let ssh_port = spawn_ssh_server().await;
    let (handle, r_targets) = connect_full("remote-drop", ssh_port).await;
    let (up, down) = counters();
    let remote_port =
        open_remote_forward(&handle, &r_targets, 0, &format!("127.0.0.1:{echo_port}"), up, down)
            .await
            .expect("服务器应接受 tcpip-forward");
    assert!(TcpStream::connect(("127.0.0.1", remote_port)).await.is_ok(), "转发生效时应能连上");

    drop(handle);

    let mut refused = false;
    for _ in 0..200 {
        if TcpStream::connect(("127.0.0.1", remote_port)).await.is_err() {
            refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(refused, "连接断开后,服务器上的监听应在 2 秒内关闭");
}

// ---- 断线重连(L / D) ----

/// 每次被调用都新建一条到测试 SSH 服务端的连接,并记下来 —— 测试拿得到它们,
/// 可以主动断开某一条来模拟掉线,也能数一数一共建了几条
fn counting_source(name: &'static str, ssh_port: u16) -> (Arc<HandleSource>, Arc<Mutex<Vec<SshHandle>>>) {
    let made: Arc<Mutex<Vec<SshHandle>>> = Arc::new(Mutex::new(Vec::new()));
    let m = made.clone();
    let source = HandleSource::new(Arc::new(move || {
        let m = m.clone();
        Box::pin(async move {
            let h = connect(name, ssh_port).await;
            m.lock().unwrap().push(h.clone());
            Ok(h)
        })
    }));
    (Arc::new(source), made)
}

/// 连上本机端口,写一段数据,期望原样回显
async fn echo_roundtrip(port: u16, payload: &[u8]) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.expect("应能连上转发端口");
    s.write_all(payload).await.unwrap();
    let mut buf = vec![0u8; payload.len()];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut buf))
        .await
        .expect("回显应在 5 秒内返回")
        .expect("连接不应被断开");
    assert_eq!(buf, payload);
}

/// L 型:SSH 连接断了之后,规则不用停用再启用,新来的连接自动走一条新建的 SSH 连接
#[tokio::test]
async fn local_forward_survives_ssh_reconnect() {
    let echo_port = spawn_echo_server().await;
    let ssh_port = spawn_ssh_server().await;
    let (source, made) = counting_source("reconnect-l", ssh_port);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (up, down) = counters();
    let cancel = CancellationToken::new();
    tokio::spawn(serve_local_forward(
        listener,
        source,
        "L".to_string(),
        format!("127.0.0.1:{echo_port}"),
        up,
        down,
        cancel.clone(),
    ));

    echo_roundtrip(port, b"one").await;
    echo_roundtrip(port, b"two").await;
    assert_eq!(made.lock().unwrap().len(), 1, "连接健在时复用,不重复建连");

    // 模拟掉线:主动断开当前这条 SSH 连接
    let first = made.lock().unwrap()[0].clone();
    let _ = first.disconnect(russh::Disconnect::ByApplication, "", "").await;
    wait_for(|| first.is_closed(), "第一条 SSH 连接已关闭").await;

    echo_roundtrip(port, b"after-reconnect").await;
    assert_eq!(made.lock().unwrap().len(), 2, "断线后应新建一条连接");
    cancel.cancel();
}

/// D 型同样走连接来源:断线后 SOCKS5 新连接也能用
#[tokio::test]
async fn socks5_forward_survives_ssh_reconnect() {
    let echo_port = spawn_echo_server().await;
    let ssh_port = spawn_ssh_server().await;
    let (source, made) = counting_source("reconnect-d", ssh_port);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (up, down) = counters();
    let cancel = CancellationToken::new();
    tokio::spawn(serve_local_forward(listener, source, "D".to_string(), String::new(), up, down, cancel.clone()));

    async fn socks_roundtrip(port: u16, echo_port: u16, payload: &[u8]) {
        let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        c.write_all(&[5, 1, 0]).await.unwrap();
        let mut greet = [0u8; 2];
        c.read_exact(&mut greet).await.unwrap();
        let mut req = vec![5, 1, 0, 1, 127, 0, 0, 1];
        req.extend_from_slice(&echo_port.to_be_bytes());
        c.write_all(&req).await.unwrap();
        let mut reply = [0u8; 10];
        c.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply[..2], [5, 0], "CONNECT 应成功");
        c.write_all(payload).await.unwrap();
        let mut buf = vec![0u8; payload.len()];
        tokio::time::timeout(Duration::from_secs(5), c.read_exact(&mut buf)).await.unwrap().unwrap();
        assert_eq!(buf, payload);
    }

    socks_roundtrip(port, echo_port, b"one").await;
    let first = made.lock().unwrap()[0].clone();
    let _ = first.disconnect(russh::Disconnect::ByApplication, "", "").await;
    wait_for(|| first.is_closed(), "第一条 SSH 连接已关闭").await;
    socks_roundtrip(port, echo_port, b"two").await;
    assert_eq!(made.lock().unwrap().len(), 2, "断线后应新建一条连接");
    cancel.cancel();
}

// ---- 断线重连(R) ----

/// 同 counting_source,但带回这条连接的 R 转发登记表
fn counting_r_connector(name: &'static str, ssh_port: u16) -> (RConnector, Arc<Mutex<Vec<SshHandle>>>) {
    let made: Arc<Mutex<Vec<SshHandle>>> = Arc::new(Mutex::new(Vec::new()));
    let m = made.clone();
    let connector: RConnector = Arc::new(move || {
        let m = m.clone();
        Box::pin(async move {
            let (h, map) = connect_full(name, ssh_port).await;
            m.lock().unwrap().push(h.clone());
            Ok((h, map))
        })
    });
    (connector, made)
}

/// 试一次回显;连不上、被断开或超时都算失败,供重连期间反复尝试
async fn try_echo(port: u16, payload: &[u8]) -> bool {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)).await else { return false };
    if s.write_all(payload).await.is_err() {
        return false;
    }
    let mut buf = vec![0u8; payload.len()];
    matches!(
        tokio::time::timeout(Duration::from_secs(2), s.read_exact(&mut buf)).await,
        Ok(Ok(_))
    ) && buf == payload
}

/// R 型:专用 SSH 连接断了之后,保活任务自动重连,并在服务器上重新监听**同一个端口**
#[tokio::test]
async fn remote_forward_survives_ssh_reconnect() {
    let echo_port = spawn_echo_server().await;
    let ssh_port = spawn_ssh_server().await;
    let (connector, made) = counting_r_connector("reconnect-r", ssh_port);
    let (up, down) = counters();
    let cancel = CancellationToken::new();

    let (port, _keeper) =
        spawn_remote_forward(connector, 0, format!("127.0.0.1:{echo_port}"), up, down, cancel.clone())
            .await
            .expect("首次建立远程转发应成功");
    assert!(try_echo(port, b"one").await, "转发生效时应能回显");

    let first = made.lock().unwrap()[0].clone();
    let _ = first.disconnect(russh::Disconnect::ByApplication, "", "").await;
    wait_for(|| first.is_closed(), "第一条 SSH 连接已关闭").await;

    // 保活任务发现断线、重连、重新请求监听原端口 —— 期间连不上是正常的,反复试
    let mut ok = false;
    for _ in 0..40 {
        if try_echo(port, b"after-reconnect").await {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(ok, "重连后同一端口应恢复转发");
    assert_eq!(made.lock().unwrap().len(), 2, "应恰好新建一条连接");

    // 停用规则:保活任务退出、连接关闭,服务器上的监听随之消失,不会在后台无限重试
    cancel.cancel();
    let mut refused = false;
    for _ in 0..40 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(refused, "停用后服务器上的监听应关闭");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(made.lock().unwrap().len(), 2, "停用后不应再重连");
}

// ---- 密码认证主机的重连,与建连超时 ----

/// 建一个只配了密码、没有密钥的测试主机(测试 SSH 服务端接受任意密码)
fn password_host(name: &str, ssh_port: u16) -> (Arc<Db>, Arc<Vault>, String) {
    std::env::set_var("KITE_NO_KEYCHAIN", "1");
    let dir = std::env::temp_dir().join("kite-forward-e2e").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = Arc::new(Db::open(dir.clone()).unwrap());
    let vault = Arc::new(Vault::open(&dir).unwrap());
    let host = Host {
        id: "h-pw".into(),
        name: "pw".into(),
        addr: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        group_id: String::new(),
        tags: vec![],
        key_id: None, vault_item_id: None,
        last_connected_at: None,
        latency_ms: None,
        space: crate::models::personal_space(),
    };
    db.upsert_host_raw(&host).unwrap();
    (db, vault, host.id)
}

/// 没有密码就连不上只配了密码的主机 —— 这正是断线后重连失败的原因
#[tokio::test]
async fn connector_without_password_cannot_reach_password_host() {
    let ssh_port = spawn_ssh_server().await;
    let (db, vault, id) = password_host("pw-none", ssh_port);
    let connect = host_connector(db, vault, Arc::new(crate::ssh::SessionManager::default()), id, None);
    let err = connect().await.err().expect("没有密码不应连上");
    assert!(err.to_string().contains("PASSWORD_REQUIRED"), "{err}");
}

/// 启用规则时给过的密码在规则运行期间记住:断线后重连用得上
#[tokio::test]
async fn connector_keeps_password_for_reconnects() {
    let ssh_port = spawn_ssh_server().await;
    let (db, vault, id) = password_host("pw-l", ssh_port);
    let connect = host_connector(
        db,
        vault,
        Arc::new(crate::ssh::SessionManager::default()),
        id,
        Some(Zeroizing::new("pw".to_string())),
    );
    let first = connect().await.expect("带密码应能连上");
    let _ = first.disconnect(russh::Disconnect::ByApplication, "", "").await;
    wait_for(|| first.is_closed(), "第一条 SSH 连接已关闭").await;
    let second = connect().await.expect("断线后应能用记住的密码重连");
    assert!(!second.is_closed());
}

/// R 型的专用连接同样记住密码
#[tokio::test]
async fn remote_connector_keeps_password_for_reconnects() {
    let ssh_port = spawn_ssh_server().await;
    let (db, vault, id) = password_host("pw-r", ssh_port);
    let connect = remote_host_connector(db, vault, id, Some(Zeroizing::new("pw".to_string())));
    let (first, _) = connect().await.expect("带密码应能连上");
    let _ = first.disconnect(russh::Disconnect::ByApplication, "", "").await;
    wait_for(|| first.is_closed(), "第一条 SSH 连接已关闭").await;
    let (second, _) = connect().await.expect("断线后应能用记住的密码重连");
    assert!(!second.is_closed());
}

/// 主机接受了 TCP 却卡在 SSH 握手时,建连不能无限等下去
#[tokio::test]
async fn connect_attempts_time_out() {
    let stall: Connector = Arc::new(|| Box::pin(std::future::pending()));
    let connect = with_timeout(stall, Duration::from_millis(200));
    let started = std::time::Instant::now();
    // 外层再套一个上限:超时逻辑坏了时测试应直接失败,而不是把整个测试套件挂死
    let err = tokio::time::timeout(Duration::from_secs(5), connect())
        .await
        .expect("建连应自己超时返回,而不是一直挂着")
        .err()
        .expect("卡住的建连应超时报错");
    assert!(started.elapsed() < Duration::from_secs(2), "应在超时附近返回");
    assert!(err.to_string().contains("超时"), "{err}");
}

/// L/D 的连接来源持锁建连:一次卡住的建连超时后,下一条转发连接要能重新尝试,不能一直堵着
#[tokio::test]
async fn handle_source_retries_after_a_timed_out_attempt() {
    let ssh_port = spawn_ssh_server().await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = calls.clone();
    let flaky: Connector = Arc::new(move || {
        let n = c.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if n == 0 {
                std::future::pending::<()>().await; // 第一次卡死在握手
            }
            Ok(connect("pw-flaky", ssh_port).await)
        })
    });
    // 上限不能太紧:第二次是真实建连(要开数据库与密钥库),负载高时 200ms 不够,会误判超时
    let source = HandleSource::new(with_timeout(flaky, Duration::from_secs(2)));
    let first = tokio::time::timeout(Duration::from_secs(5), source.get())
        .await
        .expect("建连应自己超时返回,而不是一直挂着");
    assert!(first.is_err(), "第一次应超时");
    assert!(source.get().await.is_ok(), "超时后下一次应重新建连并成功");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
