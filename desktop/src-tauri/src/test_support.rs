//! 测试共用的进程内服务器:一个 russh SSH 服务端,一个回显 TCP 服务。
//!
//! 抽在这里是因为 forward 的端到端测试和 ssh 的会话测试都要一个真的
//! `Handle<ClientHandler>`,而造它只能靠真地连一次 SSH。

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::net::{TcpListener, TcpStream};

/// 测试用 SSH 服务端:任何密码都放行,direct-tcpip 照实连到请求的目标,
/// tcpip-forward 照实在本机监听并把进来的连接经 forwarded-tcpip 回送给客户端
/// —— 与 OpenSSH sshd 对这两类请求的处理一致。
///
/// 会话通道支持 pty + shell:在伪终端里起一个真的 `/bin/sh`(提示符 `$ `,工作目录
/// `shell_dir`),通道数据写进它的输入,它的输出原样回送;shell 退出时回报退出码并关通道。
struct TestSshServer {
    /// tcpip-forward 起的监听任务。russh 在会话结束时丢弃 handler,
    /// 这里随之中止监听 —— 对应 sshd 在客户端断开后释放远程转发端口
    listeners: Vec<tokio::task::JoinHandle<()>>,
    /// 交互式 shell 的工作目录
    shell_dir: PathBuf,
    /// 各通道请求的终端尺寸(cols, rows),起 shell 时用
    ptys: HashMap<russh::ChannelId, (u16, u16)>,
    shells: HashMap<russh::ChannelId, TestShell>,
}

struct TestShell {
    writer: Box<dyn std::io::Write + Send>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
}

impl Drop for TestSshServer {
    fn drop(&mut self) {
        for t in &self.listeners {
            t.abort();
        }
        // 会话结束:像 sshd 一样结束 shell
        for sh in self.shells.values_mut() {
            let _ = sh.child.kill();
        }
    }
}

impl TestSshServer {
    fn spawn_shell(&mut self, channel: russh::ChannelId, handle: russh::server::Handle) -> std::io::Result<()> {
        use portable_pty::{native_pty_system, CommandBuilder, PtySize};
        let (cols, rows) = self.ptys.get(&channel).copied().unwrap_or((80, 24));
        let pair = native_pty_system()
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.cwd(&self.shell_dir);
        cmd.env("PS1", "$ ");
        cmd.env("TERM", "xterm-256color");
        cmd.env("HOME", &self.shell_dir);
        cmd.env_remove("ENV"); // 不读用户的 sh 启动文件
        let child = pair.slave.spawn_command(cmd).map_err(|e| std::io::Error::other(e.to_string()))?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|e| std::io::Error::other(e.to_string()))?;
        let writer = pair.master.take_writer().map_err(|e| std::io::Error::other(e.to_string()))?;

        // 读取线程:shell 输出 → 通道;读到 EOF 即 shell 已退出
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match std::io::Read::read(&mut reader, &mut buf) {
                    Ok(0) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        tokio::spawn(async move {
            while let Some(bytes) = rx.recv().await {
                if handle.data(channel, bytes).await.is_err() {
                    return;
                }
            }
            let _ = handle.exit_status_request(channel, 0).await;
            let _ = handle.eof(channel).await;
            let _ = handle.close(channel).await;
        });
        self.shells.insert(channel, TestShell { writer, master: pair.master, child });
        Ok(())
    }
}

impl russh::server::Handler for TestSshServer {
    type Error = russh::Error;

    async fn auth_password(
        &mut self,
        _user: &str,
        _password: &str,
    ) -> std::result::Result<russh::server::Auth, Self::Error> {
        Ok(russh::server::Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        _channel: russh::Channel<russh::server::Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> std::result::Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: russh::ChannelId,
        _term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut russh::server::Session,
    ) -> std::result::Result<(), Self::Error> {
        self.ptys.insert(channel, (col_width as u16, row_height as u16));
        session.channel_success(channel)
    }

    async fn shell_request(
        &mut self,
        channel: russh::ChannelId,
        session: &mut russh::server::Session,
    ) -> std::result::Result<(), Self::Error> {
        match self.spawn_shell(channel, session.handle()) {
            Ok(()) => session.channel_success(channel),
            Err(_) => session.channel_failure(channel),
        }
    }

    async fn data(
        &mut self,
        channel: russh::ChannelId,
        data: &[u8],
        _session: &mut russh::server::Session,
    ) -> std::result::Result<(), Self::Error> {
        if let Some(sh) = self.shells.get_mut(&channel) {
            let _ = sh.writer.write_all(data);
            let _ = sh.writer.flush();
        }
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: russh::ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _session: &mut russh::server::Session,
    ) -> std::result::Result<(), Self::Error> {
        if let Some(sh) = self.shells.get(&channel) {
            let size = portable_pty::PtySize { rows: row_height as u16, cols: col_width as u16, pixel_width: 0, pixel_height: 0 };
            let _ = sh.master.resize(size);
        }
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: russh::Channel<russh::server::Msg>,
        host: &str,
        port: u32,
        _originator: &str,
        _originator_port: u32,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> std::result::Result<(), Self::Error> {
        let addr = format!("{host}:{port}");
        reply.accept().await;
        tokio::spawn(async move {
            if let Ok(mut target) = TcpStream::connect(addr).await {
                let mut ch = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut ch, &mut target).await;
            }
        });
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut russh::server::Session,
    ) -> std::result::Result<bool, Self::Error> {
        let Ok(listener) = TcpListener::bind((address, *port as u16)).await else {
            return Ok(false); // 端口被占用等:按协议回绝,客户端收到失败
        };
        if *port == 0 {
            *port = listener.local_addr().unwrap().port() as u32;
        }
        let (address, port, handle) = (address.to_string(), *port, session.handle());
        self.listeners.push(tokio::spawn(async move {
            while let Ok((mut stream, peer)) = listener.accept().await {
                let (address, handle) = (address.clone(), handle.clone());
                tokio::spawn(async move {
                    // 客户端拒绝(未登记的端口)时打开失败,stream 随之 drop,对端读到 EOF
                    let opened = handle
                        .channel_open_forwarded_tcpip(
                            address,
                            port,
                            peer.ip().to_string(),
                            peer.port() as u32,
                        )
                        .await;
                    if let Ok(channel) = opened {
                        let mut ch = channel.into_stream();
                        let _ = tokio::io::copy_bidirectional(&mut ch, &mut stream).await;
                    }
                });
            }
        }));
        Ok(true)
    }
}

/// 起测试 SSH 服务端,返回监听端口
pub(crate) async fn spawn_ssh_server() -> u16 {
    spawn_ssh_server_in(std::env::temp_dir()).await
}

/// 同上;交互式 shell 以 `shell_dir` 为工作目录
pub(crate) async fn spawn_ssh_server_in(shell_dir: PathBuf) -> u16 {
    use russh::keys::ssh_key::getrandom::SysRng;
    use russh::keys::ssh_key::rand_core::UnwrapErr;
    use russh::keys::ssh_key::{Algorithm, PrivateKey};

    let mut rng = UnwrapErr(SysRng);
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let config = Arc::new(russh::server::Config {
        keys: vec![key],
        ..Default::default()
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (config, shell_dir) = (config.clone(), shell_dir.clone());
            tokio::spawn(async move {
                let handler = TestSshServer { listeners: Vec::new(), shell_dir: shell_dir.clone(), ptys: HashMap::new(), shells: HashMap::new() };
                if let Ok(session) = russh::server::run_stream(config, stream, handler).await
                {
                    let _ = session.await;
                }
            });
        }
    });
    port
}

/// 起回显 TCP 服务,返回监听端口
pub(crate) async fn spawn_echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}


// ---- 进程内 SFTP 服务端 ----
//
// 以一个本机目录为根,经内存管道接上 russh-sftp 的服务端,给需要真实读写远端文件的测试用
// (远程编辑等)。只实现了这些测试用到的请求;路径一律拼在 root 下面。

use russh_sftp::protocol::{
    Attrs, Data, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};

struct TestSftp {
    root: PathBuf,
    files: HashMap<String, std::fs::File>,
    next: u64,
    /// 累计读出的字节数,测试用来确认没有把大文件整个拉下来
    served: Arc<std::sync::atomic::AtomicU64>,
}

impl TestSftp {
    fn real(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }
    fn ok(id: u32) -> Status {
        Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() }
    }
}

fn io_status(e: std::io::Error) -> StatusCode {
    match e.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

impl russh_sftp::server::Handler for TestSftp {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _v: u32, _e: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn open(&mut self, id: u32, filename: String, pflags: OpenFlags, _a: FileAttributes) -> Result<Handle, Self::Error> {
        let mut opts: std::fs::OpenOptions = pflags.into();
        if pflags.contains(OpenFlags::TRUNCATE) {
            opts.truncate(true);
        }
        let f = opts.open(self.real(&filename)).map_err(io_status)?;
        self.next += 1;
        let h = self.next.to_string();
        self.files.insert(h.clone(), f);
        Ok(Handle { id, handle: h })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.files.remove(&handle);
        Ok(Self::ok(id))
    }

    async fn read(&mut self, id: u32, handle: String, offset: u64, len: u32) -> Result<Data, Self::Error> {
        use std::io::{Read, Seek, SeekFrom};
        let f = self.files.get_mut(&handle).ok_or(StatusCode::Failure)?;
        f.seek(SeekFrom::Start(offset)).map_err(io_status)?;
        let mut buf = vec![0u8; len as usize];
        let n = f.read(&mut buf).map_err(io_status)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);
        self.served.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(Data { id, data: buf })
    }

    async fn write(&mut self, id: u32, handle: String, offset: u64, data: Vec<u8>) -> Result<Status, Self::Error> {
        use std::io::{Seek, SeekFrom, Write};
        let f = self.files.get_mut(&handle).ok_or(StatusCode::Failure)?;
        f.seek(SeekFrom::Start(offset)).map_err(io_status)?;
        f.write_all(&data).map_err(io_status)?;
        Ok(Self::ok(id))
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let m = std::fs::metadata(self.real(&path)).map_err(io_status)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&m) })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let m = std::fs::symlink_metadata(self.real(&path)).map_err(io_status)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&m) })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        let f = self.files.get(&handle).ok_or(StatusCode::Failure)?;
        let m = f.metadata().map_err(io_status)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&m) })
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let p = if path == "." { "/".to_string() } else { path };
        Ok(Name { id, files: vec![russh_sftp::protocol::File::dummy(p)] })
    }
}

/// 起一个以 `root` 为根目录的 SFTP 服务端,返回连上它的客户端会话
pub(crate) async fn spawn_sftp(root: PathBuf) -> russh_sftp::client::SftpSession {
    spawn_sftp_counting(root).await.0
}

/// 同上,另外返回服务端累计读出的字节数
pub(crate) async fn spawn_sftp_counting(
    root: PathBuf,
) -> (russh_sftp::client::SftpSession, Arc<std::sync::atomic::AtomicU64>) {
    let served = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (client, server) = tokio::io::duplex(1 << 20);
    russh_sftp::server::run(server, TestSftp { root, files: HashMap::new(), next: 0, served: served.clone() }).await;
    (russh_sftp::client::SftpSession::new(client).await.expect("SFTP 会话"), served)
}

/// 测试用的临时目录(进程内唯一),测试结束不清理也无妨
pub(crate) fn temp_dir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "kiteterm-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
