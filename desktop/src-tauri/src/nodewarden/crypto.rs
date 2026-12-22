//! NodeWarden(Bitwarden 兼容)凭据源的加解密原语:KDF 派生主密钥、HKDF 拉伸、EncString type 2 解密。

use crate::error::{AppError, Result};
use aes::Aes256;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// 服务器下发的 KDF 参数
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kdf {
    Pbkdf2 { iterations: u32 },
    Argon2id { iterations: u32, memory_mib: u32, parallelism: u32 },
}

/// 对称密钥:AES-256 加密密钥 + HMAC-SHA256 校验密钥
pub struct SymKey {
    pub enc: Zeroizing<[u8; 32]>,
    pub mac: Zeroizing<[u8; 32]>,
}

impl SymKey {
    /// 由 64 字节(enc ‖ mac)构造
    pub fn from_bytes(b: &[u8]) -> Result<SymKey> {
        if b.len() != 64 {
            return Err(AppError(format!("对称密钥长度应为 64 字节,实际 {}", b.len())));
        }
        let mut enc = Zeroizing::new([0u8; 32]);
        let mut mac = Zeroizing::new([0u8; 32]);
        enc.copy_from_slice(&b[..32]);
        mac.copy_from_slice(&b[32..]);
        Ok(SymKey { enc, mac })
    }
}

/// 派生主密钥。email 先 trim + 小写;PBKDF2 的 salt 为 email,Argon2id 的 salt 为 SHA256(email)。
pub fn master_key(password: &str, email: &str, kdf: &Kdf) -> Result<Zeroizing<[u8; 32]>> {
    let email = email.trim().to_lowercase();
    let mut out = Zeroizing::new([0u8; 32]);
    match kdf {
        Kdf::Pbkdf2 { iterations } => {
            if *iterations == 0 {
                return Err(AppError::from("PBKDF2 迭代次数不能为 0"));
            }
            pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), email.as_bytes(), *iterations, &mut *out);
        }
        Kdf::Argon2id { iterations, memory_mib, parallelism } => {
            let salt = Sha256::digest(email.as_bytes());
            let params = argon2::Params::new(
                memory_mib.saturating_mul(1024),
                *iterations,
                *parallelism,
                Some(32),
            )
            .map_err(|e| AppError(format!("Argon2 参数无效: {e}")))?;
            argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
                .hash_password_into(password.as_bytes(), &salt, &mut *out)
                .map_err(|e| AppError(format!("Argon2 派生失败: {e}")))?;
        }
    }
    Ok(out)
}

/// 登录用的主密码哈希:PBKDF2-SHA256(master_key, password, 1 次),base64
pub fn master_password_hash(master_key: &[u8; 32], password: &str) -> String {
    let mut out = Zeroizing::new([0u8; 32]);
    pbkdf2::pbkdf2_hmac::<Sha256>(master_key, password.as_bytes(), 1, &mut *out);
    B64.encode(*out)
}

/// 主密钥拉伸为 enc/mac 两把密钥(HKDF-Expand,PRK = master_key)
pub fn stretch(master_key: &[u8; 32]) -> SymKey {
    let hk = hkdf::Hkdf::<Sha256>::from_prk(master_key).expect("32 字节 PRK 长度合法");
    let mut enc = Zeroizing::new([0u8; 32]);
    let mut mac = Zeroizing::new([0u8; 32]);
    hk.expand(b"enc", &mut *enc).expect("32 字节输出长度合法");
    hk.expand(b"mac", &mut *mac).expect("32 字节输出长度合法");
    SymKey { enc, mac }
}

/// 解密 EncString(仅支持 type 2:`2.iv|ct|mac`,AES-256-CBC + HMAC-SHA256)
pub fn decrypt(enc: &str, key: &SymKey) -> Result<Zeroizing<Vec<u8>>> {
    let (ty, rest) = enc
        .split_once('.')
        .ok_or_else(|| AppError::from("EncString 格式无效:缺少类型前缀"))?;
    if ty != "2" {
        return Err(AppError(format!("不支持的加密类型 {ty}")));
    }
    let parts: Vec<&str> = rest.split('|').collect();
    if parts.len() != 3 {
        return Err(AppError::from("EncString 格式无效:应为 iv|ct|mac"));
    }
    let dec = |s: &str| B64.decode(s).map_err(|e| AppError(format!("EncString base64 无效: {e}")));
    let iv = dec(parts[0])?;
    let ct = dec(parts[1])?;
    let mac = dec(parts[2])?;
    if iv.len() != 16 {
        return Err(AppError::from("EncString 格式无效:iv 长度应为 16"));
    }

    let mut hm = <Hmac<Sha256> as Mac>::new_from_slice(&key.mac[..]).expect("HMAC 接受任意长度密钥");
    hm.update(&iv);
    hm.update(&ct);
    hm.verify_slice(&mac)
        .map_err(|_| AppError(super::errors::msg(super::errors::MAC, "消息认证码校验失败,密钥错误或数据被篡改")))?;

    let mut buf = Zeroizing::new(ct);
    let n = cbc::Decryptor::<Aes256>::new(key.enc.as_slice().into(), iv.as_slice().into())
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|_| AppError::from("EncString 解密失败:填充无效"))?
        .len();
    buf.truncate(n);
    Ok(buf)
}

/// 解密为 UTF-8 字符串
pub fn decrypt_str(enc: &str, key: &SymKey) -> Result<Zeroizing<String>> {
    let bytes = decrypt(enc, key)?;
    let s = String::from_utf8(bytes.to_vec()).map_err(|_| AppError::from("解密结果不是有效的 UTF-8"))?;
    Ok(Zeroizing::new(s))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use cbc::cipher::BlockEncryptMut;

    // 向量取自 bitwarden/sdk-internal crates/bitwarden-crypto/src/keys/master_key.rs
    // (SDK 未公开原始主密钥字节,只公开了其服务器认证哈希,故以哈希间接校验 KDF)
    const PBKDF2_HASH: &str = "wmyadRMyBZOH7P/a/ucTCbSghKgdzDpPqUnu/DAVtSw=";
    const ARGON2_HASH: &str = "PR6UjYmjmppTYcdyTiNbAhPJuQQOmynKbdEl1oyi/iQ=";

    pub(crate) fn encrypt_type2(plain: &[u8], key: &SymKey, iv: [u8; 16]) -> String {
        let mut buf = vec![0u8; plain.len() + 16];
        buf[..plain.len()].copy_from_slice(plain);
        let ct = cbc::Encryptor::<Aes256>::new(key.enc.as_slice().into(), (&iv).into())
            .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
            .unwrap()
            .to_vec();
        let mut hm = <Hmac<Sha256> as Mac>::new_from_slice(&key.mac[..]).unwrap();
        hm.update(&iv);
        hm.update(&ct);
        let mac = hm.finalize().into_bytes();
        format!("2.{}|{}|{}", B64.encode(iv), B64.encode(ct), B64.encode(mac))
    }

    fn pbkdf2_kdf() -> Kdf {
        Kdf::Pbkdf2 { iterations: 100_000 }
    }

    #[test]
    fn pbkdf2_master_key_matches_vector() {
        let mk = master_key("asdfasdf", "test@bitwarden.com", &pbkdf2_kdf()).unwrap();
        assert_eq!(master_password_hash(&mk, "asdfasdf"), PBKDF2_HASH);
    }

    #[test]
    fn argon2_master_key_matches_vector() {
        // SDK 向量的 salt 为 "test_salt"(同样经 SHA256 作为 Argon2 salt)
        let kdf = Kdf::Argon2id { iterations: 4, memory_mib: 32, parallelism: 2 };
        let mk = master_key("asdfasdf", "test_salt", &kdf).unwrap();
        assert_eq!(master_password_hash(&mk, "asdfasdf"), ARGON2_HASH);
    }

    #[test]
    fn master_password_hash_matches_vector() {
        // 与 SDK 一致:大小写/空白不同的 email 得到同一哈希
        for email in ["test@bitwarden.com", "TEST@bitwarden.com", " test@bitwarden.com"] {
            let mk = master_key("asdfasdf", email, &pbkdf2_kdf()).unwrap();
            assert_eq!(master_password_hash(&mk, "asdfasdf"), PBKDF2_HASH);
        }
    }

    #[test]
    fn stretch_then_decrypt_roundtrip() {
        let mk = master_key("pw", "a@b.c", &Kdf::Pbkdf2 { iterations: 10 }).unwrap();
        let key = stretch(&mk);
        let enc = encrypt_type2(b"hunter2", &key, [7u8; 16]);
        assert_eq!(decrypt_str(&enc, &key).unwrap().as_str(), "hunter2");
    }

    #[test]
    fn tampered_mac_rejected() {
        let key = stretch(&[1u8; 32]);
        let enc = encrypt_type2(b"hunter2", &key, [7u8; 16]);
        let (head, mac_b64) = enc.rsplit_once('|').unwrap();
        let mut mac = B64.decode(mac_b64).unwrap();
        mac[0] ^= 1;
        let bad = format!("{head}|{}", B64.encode(mac));
        let err = decrypt(&bad, &key).unwrap_err();
        assert!(err.0.contains("NODEWARDEN_MAC"), "{}", err.0);
    }

    #[test]
    fn non_type2_rejected() {
        let key = stretch(&[1u8; 32]);
        let err = decrypt("0.abc|def", &key).unwrap_err();
        assert!(err.0.contains("不支持的加密类型"), "{}", err.0);
    }

    #[test]
    fn email_is_normalized() {
        let a = master_key("pw", " Test@BitWarden.com ", &pbkdf2_kdf()).unwrap();
        let b = master_key("pw", "test@bitwarden.com", &pbkdf2_kdf()).unwrap();
        assert_eq!(*a, *b);
    }

    #[test]
    fn sym_key_from_bytes_requires_64() {
        assert!(SymKey::from_bytes(&[0u8; 63]).is_err());
        assert!(SymKey::from_bytes(&[0u8; 64]).is_ok());
    }
}
