//! 端点位置与平台传输。
//!
//! - macOS / Linux:`<数据目录>/com.kiteterm.app/bridge/kite.sock`。目录 0700、socket 0600,
//!   accept 后再校验对端 uid,不等即断。启动时残留的 socket 文件先试连,连得上说明另一个实例在用,
//!   报 `AddrInUse`;连不上才删除重建。
//! - Windows:`\\.\pipe\kiteterm-bridge-<当前用户 SID 的短哈希>`,`first_pipe_instance` 防抢注、
//!   拒绝远程客户端,并显式传安全描述符只授权当前用户(默认 DACL 给 Everyone 读权限)。
//!
//! `KITE_BRIDGE` 环境变量可覆盖端点(仅测试用)。

use std::io;
use std::path::PathBuf;

use tokio::io::{AsyncRead, AsyncWrite};

/// 应用标识,与 tauri.conf.json 的 identifier 一致(决定 app_data_dir)
pub const APP_IDENTIFIER: &str = "com.kiteterm.app";
pub const ENV_OVERRIDE: &str = "KITE_BRIDGE";

/// 双向字节流(Unix socket 或命名管道)
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// 对端信息。pid 仅供弹窗展示,不作为信任依据。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Peer {
    pub pid: Option<u32>,
}

/// 默认端点。Unix 为 socket 路径;Windows 为管道名。
pub fn default_endpoint() -> io::Result<PathBuf> {
    if let Some(v) = std::env::var_os(ENV_OVERRIDE) {
        if !v.is_empty() {
            return Ok(PathBuf::from(v));
        }
    }
    platform_default()
}

#[cfg(unix)]
fn platform_default() -> io::Result<PathBuf> {
    let base = dirs::data_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "找不到应用数据目录"))?;
    Ok(base.join(APP_IDENTIFIER).join("bridge").join("kite.sock"))
}

#[cfg(windows)]
fn platform_default() -> io::Result<PathBuf> {
    windows::default_pipe_name()
}

#[cfg(unix)]
pub use unix::{bind, connect, Listener};
#[cfg(windows)]
pub use windows::{bind, connect, Listener};

#[cfg(unix)]
mod unix {
    use super::*;
    use std::path::Path;

    pub struct Listener {
        inner: tokio::net::UnixListener,
        path: PathBuf,
    }

    /// 绑定端点:建目录(0700)、清理残留、绑定、socket 设 0600
    pub async fn bind(path: &Path) -> io::Result<Listener> {
        use std::os::unix::fs::PermissionsExt;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            // 目录早已存在时 create_dir_all 不改权限,这里统一收紧
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        if std::fs::symlink_metadata(path).is_ok() {
            if tokio::net::UnixStream::connect(path).await.is_ok() {
                return Err(io::Error::new(io::ErrorKind::AddrInUse, "另一个 KiteTerm 正在使用该端点"));
            }
            std::fs::remove_file(path)?;
        }
        let inner = tokio::net::UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Listener { inner, path: path.to_path_buf() })
    }

    impl Listener {
        /// 接受下一个**同 uid** 的连接;uid 不符的连接直接丢弃,继续等。
        pub async fn accept(&self) -> io::Result<(Box<dyn Io>, Peer)> {
            loop {
                let (s, _) = self.inner.accept().await?;
                let Ok(cred) = s.peer_cred() else { continue };
                if !peer_allowed(cred.uid()) {
                    continue;
                }
                let pid = cred.pid().and_then(|p| u32::try_from(p).ok());
                return Ok((Box::new(s), Peer { pid }));
            }
        }
        pub fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub async fn connect(path: &Path) -> io::Result<Box<dyn Io>> {
        Ok(Box::new(tokio::net::UnixStream::connect(path).await?))
    }

    /// 对端 uid 是否允许(只允许与本进程同一用户)
    pub(crate) fn peer_allowed(uid: u32) -> bool {
        // SAFETY: getuid 无参数、总是成功
        uid == unsafe { libc::getuid() }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::ffi::c_void;
    use std::path::Path;
    use std::ptr::null_mut;
    use std::sync::Mutex;

    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_PIPE_BUSY, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 当前用户 SID 的字符串形式(如 `S-1-5-21-...`)
    fn current_user_sid() -> io::Result<String> {
        // SAFETY:标准的「查令牌 → 取 TokenUser → 转字符串」流程;所有句柄与 LocalAlloc 内存都在本函数内释放
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
            let mut buf = vec![0u8; len as usize];
            let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as *mut c_void, len, &mut len);
            CloseHandle(token);
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut pw: *mut u16 = null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut pw) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut n = 0;
            while *pw.add(n) != 0 {
                n += 1;
            }
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(pw, n));
            LocalFree(pw as *mut c_void);
            Ok(sid)
        }
    }

    pub(super) fn default_pipe_name() -> io::Result<PathBuf> {
        use sha2::{Digest, Sha256};
        let sid = current_user_sid()?;
        let h = Sha256::digest(sid.as_bytes());
        let short: String = h[..8].iter().map(|b| format!("{b:02x}")).collect();
        Ok(PathBuf::from(format!(r"\\.\pipe\kiteterm-bridge-{short}")))
    }

    /// 只授权当前用户的安全描述符(`D:P` = 受保护 DACL,不继承;唯一一条 ACE 给当前 SID 全部权限)
    struct OwnerOnly {
        sd: PSECURITY_DESCRIPTOR,
    }
    // SAFETY:描述符创建后只读,跨线程共享安全
    unsafe impl Send for OwnerOnly {}
    unsafe impl Sync for OwnerOnly {}

    impl OwnerOnly {
        fn new() -> io::Result<Self> {
            let sddl = wide(&format!("D:P(A;;GA;;;{})", current_user_sid()?));
            let mut sd: PSECURITY_DESCRIPTOR = null_mut();
            // SAFETY:sddl 以 NUL 结尾;成功后 sd 由 LocalAlloc 分配,Drop 里 LocalFree
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut())
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { sd })
        }
        fn create(&self, name: &Path, first: bool) -> io::Result<NamedPipeServer> {
            let mut sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.sd,
                bInheritHandle: 0,
            };
            // SAFETY:sa 在调用期间有效,sd 由 self 持有
            unsafe {
                ServerOptions::new()
                    .first_pipe_instance(first)
                    .reject_remote_clients(true)
                    .create_with_security_attributes_raw(name, &mut sa as *mut _ as *mut c_void)
            }
        }
    }

    impl Drop for OwnerOnly {
        fn drop(&mut self) {
            // SAFETY:sd 来自 ConvertStringSecurityDescriptorToSecurityDescriptorW
            unsafe { LocalFree(self.sd as *mut c_void) };
        }
    }

    pub struct Listener {
        name: PathBuf,
        sd: OwnerOnly,
        next: Mutex<Option<NamedPipeServer>>,
    }

    /// 创建第一个管道实例。`first_pipe_instance` 保证名字被别人(哪怕同名恶意进程)先占时失败。
    pub async fn bind(name: &Path) -> io::Result<Listener> {
        let sd = OwnerOnly::new()?;
        let first = sd.create(name, true).map_err(|e| {
            if e.raw_os_error() == Some(5) || e.raw_os_error() == Some(231) {
                io::Error::new(io::ErrorKind::AddrInUse, "另一个进程已占用该管道名")
            } else {
                e
            }
        })?;
        Ok(Listener { name: name.to_path_buf(), sd, next: Mutex::new(Some(first)) })
    }

    impl Listener {
        pub async fn accept(&self) -> io::Result<(Box<dyn Io>, Peer)> {
            let server = match self.next.lock().unwrap().take() {
                Some(s) => s,
                None => self.sd.create(&self.name, false)?,
            };
            server.connect().await?;
            // 先备好下一个实例,再把已连上的交出去,避免两个连接之间出现无实例的空窗
            *self.next.lock().unwrap() = Some(self.sd.create(&self.name, false)?);
            let mut pid = 0u32;
            use std::os::windows::io::AsRawHandle;
            // SAFETY:句柄来自刚连上的管道实例
            let ok = unsafe { GetNamedPipeClientProcessId(server.as_raw_handle() as HANDLE, &mut pid) };
            let peer = Peer { pid: (ok != 0).then_some(pid) };
            Ok((Box::new(server), peer))
        }
        pub fn path(&self) -> &Path {
            &self.name
        }
    }

    pub async fn connect(name: &Path) -> io::Result<Box<dyn Io>> {
        for _ in 0..40 {
            match ClientOptions::new().open(name) {
                Ok(c) => return Ok(Box::new(c)),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "管道一直忙"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("kbp-{}-{}", std::process::id(), rand_suffix()));
        d
    }
    fn rand_suffix() -> u128 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    }
    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }
    use std::path::Path;

    #[test]
    fn 默认端点在应用数据目录的_bridge_下() {
        // 不设置 KITE_BRIDGE 的情况只在本测试里检查;其余测试都传显式路径,互不影响
        std::env::remove_var(ENV_OVERRIDE);
        let p = default_endpoint().unwrap();
        let expect = dirs::data_dir().unwrap().join(APP_IDENTIFIER).join("bridge").join("kite.sock");
        assert_eq!(p, expect);
        assert!(p.as_os_str().len() < 104, "sun_path 上限 104 字节");
        std::env::set_var(ENV_OVERRIDE, "/tmp/x.sock");
        assert_eq!(default_endpoint().unwrap(), PathBuf::from("/tmp/x.sock"));
        std::env::remove_var(ENV_OVERRIDE);
    }

    #[tokio::test]
    async fn 绑定后目录_0700_socket_0600() {
        let dir = tmp().join("bridge");
        let sock = dir.join("kite.sock");
        let l = bind(&sock).await.unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&sock), 0o600);
        drop(l);
        assert!(!sock.exists(), "监听结束删除 socket 文件");
    }

    #[tokio::test]
    async fn 已存在且权限过宽的目录会被收紧() {
        let dir = tmp().join("bridge");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _l = bind(&dir.join("kite.sock")).await.unwrap();
        assert_eq!(mode(&dir), 0o700);
    }

    #[tokio::test]
    async fn 残留的死_socket_文件被清理后重建() {
        let dir = tmp().join("bridge");
        let sock = dir.join("kite.sock");
        {
            let l = bind(&sock).await.unwrap();
            std::mem::forget(l); // 模拟崩溃:文件留着,但没人监听
        }
        // forget 让 listener fd 泄漏但仍在监听——换成真正的死文件
        std::fs::remove_file(&sock).unwrap();
        std::fs::write(&sock, b"").unwrap();
        let _l = bind(&sock).await.expect("死文件应被删除重建");
    }

    #[tokio::test]
    async fn 另一个实例正在监听时报_addr_in_use_且不删它的文件() {
        let dir = tmp().join("bridge");
        let sock = dir.join("kite.sock");
        let _first = bind(&sock).await.unwrap();
        let e = bind(&sock).await.err().expect("第二个实例不能抢");
        assert_eq!(e.kind(), io::ErrorKind::AddrInUse);
        assert!(sock.exists());
        // 第一个实例仍可用
        let mut c = connect(&sock).await.unwrap();
        c.write_all(b"x").await.unwrap();
    }

    #[tokio::test]
    async fn 同用户的连接能收发并拿到对端_pid() {
        let sock = tmp().join("bridge").join("kite.sock");
        let l = bind(&sock).await.unwrap();
        let client = tokio::spawn({
            let sock = sock.clone();
            async move {
                let mut c = connect(&sock).await.unwrap();
                c.write_all(b"ping").await.unwrap();
                let mut b = [0u8; 4];
                c.read_exact(&mut b).await.unwrap();
                b
            }
        });
        let (mut s, peer) = l.accept().await.unwrap();
        assert_eq!(peer.pid, Some(std::process::id()));
        let mut b = [0u8; 4];
        s.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"ping");
        s.write_all(b"pong").await.unwrap();
        assert_eq!(&client.await.unwrap(), b"pong");
    }

    #[test]
    fn uid_不同的对端被拒绝() {
        assert!(unix::peer_allowed(unsafe { libc::getuid() }));
        assert!(!unix::peer_allowed(unsafe { libc::getuid() } + 1));
    }
}
