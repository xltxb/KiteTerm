//! 密钥库:生成/导入 SSH 密钥,私钥以设备密钥加密后落库(XChaCha20-Poly1305)。
//! 设备密钥优先存系统钥匙串;钥匙串不可用、或写入后读不回(keyring 在 Android 和未开后端的
//! Linux 上落到内存 mock)时,回退应用数据目录下的 0600 文件。

use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit, OsRng as AeadOsRng};
use chacha20poly1305::{AeadCore, XChaCha20Poly1305, XNonce};
use russh::keys::ssh_key::getrandom::SysRng;
use russh::keys::ssh_key::rand_core::UnwrapErr;
use russh::keys::ssh_key::{Algorithm, HashAlg, LineEnding, PrivateKey};

use crate::error::{AppError, Result};

const DEVICE_KEY_FILE: &str = "device.key";

pub struct Vault {
    cipher: XChaCha20Poly1305,
    /// 历史遗留的 device.key。
    ///
    /// 钥匙串里已经有设备密钥、磁盘上却还留着 device.key 时,说明这台机器曾用
    /// 文件密钥加密过数据(典型来源:带 `KITE_NO_KEYCHAIN=1` 跑过开发/自检版本,
    /// 之后又用正常版本启动)。两批密文混在同一个库里,只认钥匙串那把会解不开
    /// 其中一半。这里把旧密钥留作兜底,解密时按「先新后旧」依次尝试。
    legacy: Option<XChaCha20Poly1305>,
    legacy_path: Option<PathBuf>,
}

impl Vault {
    /// 设备密钥优先存系统 Keychain(macOS 钥匙串 / Windows 凭据管理器);
    /// 旧版 device.key 文件自动迁移后删除;Keychain 不可用时回退 0600 文件存储。
    ///
    /// `KITE_NO_KEYCHAIN=1` 强制走文件回退 —— 用于 CI / 集成测试:每次重新编译都会
    /// 产生新二进制,系统钥匙串会视其为新程序而弹出授权框并阻塞无人值守的进程。
    pub fn open(data_dir: &Path) -> Result<Self> {
        if std::env::var("KITE_NO_KEYCHAIN").is_err() {
            Self::resolve(Some(&KeyringStore), data_dir)
        } else {
            Self::resolve(None, data_dir)
        }
    }

    /// 设备密钥的取用顺序。`store` 为 None 表示不用钥匙串(被显式跳过)。
    pub(crate) fn resolve(store: Option<&dyn KeyStore>, data_dir: &Path) -> Result<Self> {
        let path = data_dir.join(DEVICE_KEY_FILE);
        if let Some(entry) = store {
            // 1) Keychain 已有 —— 若 device.key 仍在,说明存在用旧密钥加密的存量数据,
            //    留作解密兜底(见 Vault::legacy),等 rewrap 迁移完再删文件
            if let Some(hex) = entry.get() {
                if let Some(key) = decode_key_hex(&hex) {
                    return Ok(Self::with_device_key(&key, data_dir));
                }
            }
            // 2) 旧版 device.key 文件迁移进 Keychain(同一把密钥,无需兜底)
            if path.exists() {
                let raw = std::fs::read(&path)?;
                let key: [u8; 32] =
                    raw.try_into().map_err(|_| AppError("device.key 已损坏".into()))?;
                if store_persists(entry, &encode_key_hex(&key)) {
                    let _ = std::fs::remove_file(&path);
                    return Ok(Self::with_device_key(&key, data_dir));
                }
                // 钥匙串不能真正保存:文件仍是唯一可靠的副本,继续走下面的文件分支
            } else {
                // 3) 全新生成并写入 Keychain;写不进(或写进去读不回)就走文件
                let key = XChaCha20Poly1305::generate_key(&mut AeadOsRng);
                let key_bytes: [u8; 32] = key.into();
                if store_persists(entry, &encode_key_hex(&key_bytes)) {
                    return Ok(Self::with_device_key(&key_bytes, data_dir));
                }
            }
        }
        // Keychain 不可用或被显式跳过:回退 0600 文件
        let key_bytes: [u8; 32] = if path.exists() {
            let raw = std::fs::read(&path)?;
            raw.try_into().map_err(|_| AppError("device.key 已损坏".into()))?
        } else {
            let key = XChaCha20Poly1305::generate_key(&mut AeadOsRng);
            std::fs::write(&path, key.as_slice())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            }
            key.into()
        };
        // 这条路径的 device.key 就是当前设备密钥本身,不是需要迁移的历史密钥
        Ok(Self {
            cipher: XChaCha20Poly1305::new((&key_bytes).into()),
            legacy: None,
            legacy_path: None,
        })
    }

    /// 用给定的设备密钥构造。数据目录里若还留着 device.key,自动收作历史密钥兜底
    /// —— 走 Keychain 的三个分支都经由这里,自检也用它构造两把密钥并存的场景。
    pub fn with_device_key(key: &[u8; 32], data_dir: &Path) -> Self {
        let (legacy, legacy_path) = read_legacy_key(&data_dir.join(DEVICE_KEY_FILE));
        Self { cipher: XChaCha20Poly1305::new(key.into()), legacy, legacy_path }
    }

    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut AeadOsRng);
        let ct = self
            .cipher
            .encrypt(&nonce, plaintext)
            .map_err(|e| AppError(format!("加密失败: {e}")))?;
        let mut out = nonce.to_vec();
        out.extend(ct);
        Ok(out)
    }

    /// 只用当前设备密钥解密 —— 迁移时用它判断某条密文是否已经是新密钥加密的。
    pub fn decrypt_current(&self, blob: &[u8]) -> Result<Vec<u8>> {
        let (nonce, ct) = split_blob(blob)?;
        self.cipher
            .decrypt(XNonce::from_slice(nonce), ct)
            .map_err(|e| AppError(format!("解密失败(设备密钥不匹配?): {e}")))
    }

    /// 先用当前设备密钥解,失败再试历史 device.key(见 Vault::legacy)。
    pub fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>> {
        let (nonce, ct) = split_blob(blob)?;
        if let Ok(plain) = self.cipher.decrypt(XNonce::from_slice(nonce), ct) {
            return Ok(plain);
        }
        if let Some(legacy) = &self.legacy {
            if let Ok(plain) = legacy.decrypt(XNonce::from_slice(nonce), ct) {
                return Ok(plain);
            }
        }
        Err(AppError("解密失败(设备密钥不匹配?)".into()))
    }

    /// 磁盘上是否还留着需要迁移的历史 device.key
    pub fn has_legacy(&self) -> bool {
        self.legacy.is_some()
    }

    /// 存量密文都改用当前设备密钥之后,删掉历史 device.key。
    /// 只有迁移全部成功才调用 —— 删早了就再也解不开了。
    pub fn retire_legacy(&self) -> Result<()> {
        if let Some(path) = &self.legacy_path {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
}

/// 设备密钥的存放处(系统钥匙串)。抽出来是为了能测试「写入成功但不持久」的后端。
pub(crate) trait KeyStore {
    fn get(&self) -> Option<String>;
    /// 写入是否报告成功(不代表真的持久)
    fn set(&self, value: &str) -> bool;
}

/// 系统钥匙串。每次调用都新建 Entry —— 这样内存 mock 后端「读不回刚写的值」能被看出来。
pub(crate) struct KeyringStore;

impl KeyStore for KeyringStore {
    fn get(&self) -> Option<String> {
        keyring::Entry::new("com.kiteterm.app", "device-key").ok()?.get_password().ok()
    }
    fn set(&self, value: &str) -> bool {
        keyring::Entry::new("com.kiteterm.app", "device-key")
            .and_then(|e| e.set_password(value))
            .is_ok()
    }
}

/// 写入并读回核对。keyring 的内存 mock(Android、未开后端的 Linux)写入总是「成功」,
/// 但新建的 Entry 读不到 —— 只信读得回来的写入。
fn store_persists(store: &dyn KeyStore, value: &str) -> bool {
    store.set(value) && store.get().as_deref() == Some(value)
}

fn split_blob(blob: &[u8]) -> Result<(&[u8], &[u8])> {
    if blob.len() < 24 {
        return Err(AppError("密文格式错误".into()));
    }
    Ok(blob.split_at(24))
}

/// device.key 存在就读出来当兜底密钥;读不出(损坏/权限)按没有处理,
/// 不能让它挡住应用启动。
fn read_legacy_key(path: &Path) -> (Option<XChaCha20Poly1305>, Option<PathBuf>) {
    if !path.exists() {
        return (None, None);
    }
    let Ok(raw) = std::fs::read(path) else { return (None, None) };
    let Ok(key) = <[u8; 32]>::try_from(raw) else { return (None, None) };
    (Some(XChaCha20Poly1305::new((&key).into())), Some(path.to_path_buf()))
}

fn encode_key_hex(key: &[u8; 32]) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode_key_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

pub struct GeneratedKey {
    pub algo: String,
    pub fingerprint: String,
    pub public_openssh: String,
    pub private_pem: String,
}

pub fn generate(algo: &str, comment: &str) -> Result<GeneratedKey> {
    let algorithm = match algo {
        "ed25519" => Algorithm::Ed25519,
        "rsa4096" => Algorithm::Rsa { hash: None },
        other => return Err(AppError(format!("不支持的算法: {other}"))),
    };
    let mut rng = UnwrapErr(SysRng);
    let mut key = PrivateKey::random(&mut rng, algorithm)
        .map_err(|e| AppError(format!("生成密钥失败: {e}")))?;
    key.set_comment(comment);
    key_to_generated(algo, &key)
}

pub fn import(pem: &str) -> Result<GeneratedKey> {
    let key = PrivateKey::from_openssh(pem)
        .map_err(|e| AppError(format!("解析私钥失败(需 OpenSSH 格式,且不带口令): {e}")))?;
    if key.is_encrypted() {
        return Err(AppError("暂不支持带口令的私钥,请先用 ssh-keygen -p -N '' 去除口令".into()));
    }
    let algo = match key.algorithm() {
        Algorithm::Ed25519 => "ed25519",
        Algorithm::Rsa { .. } => "rsa4096",
        other => return Err(AppError(format!("暂不支持的密钥类型: {other}"))),
    };
    key_to_generated(algo, &key)
}

fn key_to_generated(algo: &str, key: &PrivateKey) -> Result<GeneratedKey> {
    let public = key.public_key();
    let fingerprint = public.fingerprint(HashAlg::Sha256).to_string();
    let public_openssh = public
        .to_openssh()
        .map_err(|e| AppError(format!("导出公钥失败: {e}")))?;
    let private_pem = key
        .to_openssh(LineEnding::LF)
        .map_err(|e| AppError(format!("导出私钥失败: {e}")))?
        .to_string();
    Ok(GeneratedKey {
        algo: algo.to_string(),
        fingerprint,
        public_openssh,
        private_pem,
    })
}

pub fn parse_private(pem: &str) -> Result<PrivateKey> {
    PrivateKey::from_openssh(pem).map_err(|e| AppError(format!("私钥解析失败: {e}")))
}

/// #106:设备密钥存储必须真能持久化。keyring 在 Android(以及没开 Linux 后端的 Linux)上
/// 落到内存 mock:写入「成功」,进程一退就没了。以前这会让每次启动都换一把新设备密钥,
/// 上次加密的私钥、主密钥全部解不开。
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kite-vault-test/{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 真能持久化的存储(模拟 macOS 钥匙串 / Windows 凭据管理器)
    #[derive(Default)]
    struct Persistent(RefCell<Option<String>>);
    impl KeyStore for Persistent {
        fn get(&self) -> Option<String> { self.0.borrow().clone() }
        fn set(&self, v: &str) -> bool { *self.0.borrow_mut() = Some(v.into()); true }
    }

    /// keyring mock 的行为:写入报成功,但再读读不到(每次都是新的内存凭据)
    struct Forgetful;
    impl KeyStore for Forgetful {
        fn get(&self) -> Option<String> { None }
        fn set(&self, _: &str) -> bool { true }
    }

    #[test]
    fn 不持久的存储上重开两次仍能解密() {
        let d = dir("forgetful");
        let blob = Vault::resolve(Some(&Forgetful), &d).unwrap().encrypt(b"secret").unwrap();
        let v2 = Vault::resolve(Some(&Forgetful), &d).unwrap();
        assert_eq!(v2.decrypt(&blob).unwrap(), b"secret", "第二次启动必须拿到同一把设备密钥");
        assert!(d.join(DEVICE_KEY_FILE).exists(), "应回退到 0600 文件");
    }

    #[test]
    fn 不持久的存储上不删旧文件() {
        let d = dir("forgetful-migrate");
        let blob = Vault::resolve(None, &d).unwrap().encrypt(b"old").unwrap();
        let v = Vault::resolve(Some(&Forgetful), &d).unwrap();
        assert!(d.join(DEVICE_KEY_FILE).exists(), "迁移没真正落进钥匙串时不能删 device.key");
        assert_eq!(v.decrypt(&blob).unwrap(), b"old");
        assert_eq!(Vault::resolve(Some(&Forgetful), &d).unwrap().decrypt(&blob).unwrap(), b"old");
    }

    #[test]
    fn 持久存储照旧用钥匙串() {
        let d = dir("persistent");
        let ks = Persistent::default();
        let blob = Vault::resolve(Some(&ks), &d).unwrap().encrypt(b"k").unwrap();
        assert!(ks.get().is_some());
        assert!(!d.join(DEVICE_KEY_FILE).exists(), "钥匙串可用时不写文件");
        assert_eq!(Vault::resolve(Some(&ks), &d).unwrap().decrypt_current(&blob).unwrap(), b"k");
    }

    #[test]
    fn 持久存储迁移旧文件后删除() {
        let d = dir("persistent-migrate");
        let blob = Vault::resolve(None, &d).unwrap().encrypt(b"old").unwrap();
        let ks = Persistent::default();
        let v = Vault::resolve(Some(&ks), &d).unwrap();
        assert!(!d.join(DEVICE_KEY_FILE).exists(), "已真正写进钥匙串,旧文件应删除");
        assert_eq!(v.decrypt_current(&blob).unwrap(), b"old");
    }

    /// 本机真实的 keyring:Linux 构建没有开任何 Linux 后端,keyring 落到 mock。
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_真实_keyring_下重开仍能解密() {
        let d = dir("real-linux");
        let blob = Vault::resolve(Some(&KeyringStore), &d).unwrap().encrypt(b"x").unwrap();
        assert_eq!(Vault::resolve(Some(&KeyringStore), &d).unwrap().decrypt(&blob).unwrap(), b"x");
    }
}
