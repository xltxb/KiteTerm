//! 令牌存储。macOS 钥匙串 / Windows 凭据管理器(service `com.kiteterm.cli`,账户名 = 配置名);
//! 其他平台、钥匙串不可用,或设置了 `KITE_CLI_NO_KEYCHAIN=1` 时,存 `<配置目录>/kite/tokens.json`(0600)。
//! `KITE_CLI_CONFIG` 可覆盖配置目录(测试用)。

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

pub const KEYRING_SERVICE: &str = "com.kiteterm.cli";

#[derive(Debug, Clone)]
pub enum TokenStore {
    #[cfg(any(target_os = "macos", windows))]
    Keyring { fallback: PathBuf },
    File(PathBuf),
}

impl TokenStore {
    pub fn from_env() -> io::Result<Self> {
        let dir = match std::env::var_os("KITE_CLI_CONFIG").filter(|v| !v.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => dirs::config_dir()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "找不到配置目录"))?
                .join("kite"),
        };
        let no_keychain = std::env::var("KITE_CLI_NO_KEYCHAIN").is_ok_and(|v| v == "1");
        #[cfg(any(target_os = "macos", windows))]
        if !no_keychain {
            return Ok(TokenStore::Keyring { fallback: dir });
        }
        let _ = no_keychain;
        Ok(TokenStore::File(dir))
    }

    /// 只用文件(目录下的 tokens.json)
    pub fn file(dir: PathBuf) -> Self {
        TokenStore::File(dir)
    }

    pub fn get(&self, profile: &str) -> io::Result<Option<String>> {
        match self {
            #[cfg(any(target_os = "macos", windows))]
            TokenStore::Keyring { fallback } => match entry(profile).and_then(|e| e.get_password().map_err(kr)) {
                Ok(t) => Ok(Some(t)),
                // 钥匙串里没有(或不可用)时再看文件:之前可能因钥匙串不可用存到了文件
                Err(_) => file_get(fallback, profile),
            },
            TokenStore::File(dir) => file_get(dir, profile),
        }
    }

    pub fn set(&self, profile: &str, token: &str) -> io::Result<()> {
        match self {
            #[cfg(any(target_os = "macos", windows))]
            TokenStore::Keyring { fallback } => match entry(profile).and_then(|e| e.set_password(token).map_err(kr)) {
                Ok(()) => {
                    // 旧的文件副本作废,免得钥匙串里的被撤销后还读到它
                    let _ = file_delete(fallback, profile);
                    Ok(())
                }
                Err(_) => file_set(fallback, profile, token),
            },
            TokenStore::File(dir) => file_set(dir, profile, token),
        }
    }

    pub fn delete(&self, profile: &str) -> io::Result<()> {
        match self {
            #[cfg(any(target_os = "macos", windows))]
            TokenStore::Keyring { fallback } => {
                if let Ok(e) = entry(profile) {
                    let _ = e.delete_credential();
                }
                file_delete(fallback, profile)
            }
            TokenStore::File(dir) => file_delete(dir, profile),
        }
    }
}

#[cfg(any(target_os = "macos", windows))]
fn entry(profile: &str) -> io::Result<keyring::Entry> {
    keyring::Entry::new(KEYRING_SERVICE, profile).map_err(kr)
}

#[cfg(any(target_os = "macos", windows))]
fn kr(e: keyring::Error) -> io::Error {
    io::Error::new(io::ErrorKind::Other, e)
}

fn read_map(dir: &std::path::Path) -> io::Result<BTreeMap<String, String>> {
    match std::fs::read(dir.join("tokens.json")) {
        Ok(b) => serde_json::from_slice(&b)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("令牌文件已损坏: {e}"))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e),
    }
}

/// 先写同目录临时文件(0600)再改名,避免写一半的文件,也避免出现过宽权限的窗口
fn write_map(dir: &std::path::Path, map: &BTreeMap<String, String>) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(".tokens.json.tmp");
    let body = serde_json::to_vec_pretty(map).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(&body)?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    std::fs::write(&tmp, &body)?;
    std::fs::rename(&tmp, dir.join("tokens.json"))
}

fn file_get(dir: &std::path::Path, profile: &str) -> io::Result<Option<String>> {
    Ok(read_map(dir)?.remove(profile))
}

fn file_set(dir: &std::path::Path, profile: &str, token: &str) -> io::Result<()> {
    let mut m = read_map(dir)?;
    m.insert(profile.to_string(), token.to_string());
    write_map(dir, &m)
}

fn file_delete(dir: &std::path::Path, profile: &str) -> io::Result<()> {
    let mut m = read_map(dir)?;
    if m.remove(profile).is_some() {
        write_map(dir, &m)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kite-cli-store-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn 文件存储_按配置名读写删() {
        let s = TokenStore::file(dir("rw"));
        assert_eq!(s.get("default").unwrap(), None);
        s.set("default", "t1").unwrap();
        s.set("codex", "t2").unwrap();
        assert_eq!(s.get("default").unwrap().as_deref(), Some("t1"));
        assert_eq!(s.get("codex").unwrap().as_deref(), Some("t2"));
        s.set("default", "t3").unwrap();
        assert_eq!(s.get("default").unwrap().as_deref(), Some("t3"));
        s.delete("default").unwrap();
        assert_eq!(s.get("default").unwrap(), None);
        assert_eq!(s.get("codex").unwrap().as_deref(), Some("t2"), "删一个不影响别的");
        s.delete("nope").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn 文件存储_只有本人可读() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("perm");
        let s = TokenStore::file(d.clone());
        s.set("default", "t").unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&d.join("tokens.json")), 0o600);
        assert_eq!(mode(&d), 0o700);
        // 已有文件权限过宽时,写入后收紧
        std::fs::set_permissions(d.join("tokens.json"), std::fs::Permissions::from_mode(0o644)).unwrap();
        s.set("default", "t2").unwrap();
        assert_eq!(mode(&d.join("tokens.json")), 0o600);
    }

    #[test]
    fn 读不了的令牌文件报错而不是当成空() {
        let d = dir("unreadable");
        // tokens.json 是个目录:读取失败但不是「不存在」,不能当成没配对过、更不能覆盖
        std::fs::create_dir_all(d.join("tokens.json")).unwrap();
        let s = TokenStore::file(d);
        assert!(s.get("default").is_err());
        assert!(s.set("default", "t").is_err());
    }

    #[test]
    fn 损坏的令牌文件报错而不是当成空() {
        let d = dir("bad");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("tokens.json"), b"{not json").unwrap();
        let s = TokenStore::file(d);
        assert!(s.get("default").is_err());
        assert!(s.set("default", "t").is_err(), "不能覆盖掉别的配置的令牌");
    }
}
