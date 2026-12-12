//! 团队空间的加密原语(#98)。纯函数,不碰数据库、网络和界面。
//!
//! 设计见 docs/design/2026-12-11-team-vault-design.md 第二、三节:
//! - 身份密钥:32 字节种子经 HKDF 派生 X25519(收信封)与 Ed25519(签名);指纹与安全码
//! - 团队密钥信封:X25519 临时密钥 + HKDF → KEK,XChaCha20-Poly1305 封装 32 字节团队密钥,
//!   管理员 Ed25519 签名;HKDF info 与 AAD 都绑定对象路径
//! - 团队密文:"T" ‖ ver(u32 BE) ‖ nonce ‖ ct,AAD = 路径 ‖ "|kv=" ‖ ver
//! - 团队 manifest:管理员签名,拒绝版本回退
//! - 邀请 proof:HMAC-SHA256(invite_secret, "kt-join|{tid}|{uid}|{fp}")


use base64::Engine;
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::error::{AppError, Result};

fn b64() -> base64::engine::general_purpose::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn err(m: &str) -> AppError {
    AppError(m.to_string())
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn hkdf32(salt: Option<&[u8]>, ikm: &[u8], info: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    Hkdf::<Sha256>::new(salt, ikm)
        .expand(info, &mut out)
        .expect("32 字节在 HKDF-SHA256 输出上限内");
    out
}

// ---------------------------------------------------------------- 身份密钥

/// 一个用户的长期身份:由 32 字节种子确定性派生
pub struct Identity {
    x: StaticSecret,
    ed: SigningKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityPub {
    pub x25519: [u8; 32],
    pub ed25519: [u8; 32],
}

impl Identity {
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let x = hkdf32(None, seed, b"kiteterm/id/x25519");
        let ed = hkdf32(None, seed, b"kiteterm/id/ed25519");
        Identity { x: StaticSecret::from(x), ed: SigningKey::from_bytes(&ed) }
    }

    pub fn public(&self) -> IdentityPub {
        IdentityPub {
            x25519: PublicKey::from(&self.x).to_bytes(),
            ed25519: self.ed.verifying_key().to_bytes(),
        }
    }

    /// 对两把公钥的自签名:只证明两把公钥属于同一持有者,不证明属于某个人
    pub fn self_sign(&self) -> String {
        b64().encode(self.ed.sign(&self_sig_msg(&self.public())).to_bytes())
    }

    fn sign(&self, msg: &[u8]) -> String {
        b64().encode(self.ed.sign(msg).to_bytes())
    }
}

fn self_sig_msg(p: &IdentityPub) -> Vec<u8> {
    [b"kt-id-self|".as_slice(), &p.x25519, &p.ed25519].concat()
}

fn verify_sig(ed_pub: &[u8; 32], msg: &[u8], sig_b64: &str) -> bool {
    let Ok(vk) = VerifyingKey::from_bytes(ed_pub) else { return false };
    let Ok(raw) = b64().decode(sig_b64) else { return false };
    let Ok(sig) = Signature::from_slice(&raw) else { return false };
    vk.verify(msg, &sig).is_ok()
}

pub fn verify_self_sig(p: &IdentityPub, sig_b64: &str) -> bool {
    verify_sig(&p.ed25519, &self_sig_msg(p), sig_b64)
}

/// 指纹 = SHA-256("kt-id-v1" ‖ x25519_pub ‖ ed25519_pub)
pub fn fingerprint(p: &IdentityPub) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"kt-id-v1");
    h.update(p.x25519);
    h.update(p.ed25519);
    h.finalize().into()
}

/// 安全码:指纹前 200 bit 看作大端整数,取 12 组 5 位十进制(10^60 < 2^200),便于当面或电话核对
pub fn safety_code(fp: &[u8; 32]) -> String {
    let mut n: Vec<u8> = fp[..25].to_vec();
    let mut groups = Vec::with_capacity(12);
    for _ in 0..12 {
        // n /= 100000,余数即这一组
        let mut rem: u64 = 0;
        for b in n.iter_mut() {
            let cur = (rem << 8) | *b as u64;
            *b = (cur / 100_000) as u8;
            rem = cur % 100_000;
        }
        groups.push(format!("{rem:05}"));
    }
    groups.reverse();
    groups.join(" ")
}

// ---------------------------------------------------------------- 团队密钥信封

pub const ENVELOPE_ALG: &str = "x25519-hkdf-sha256-xchacha20poly1305";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Envelope {
    pub v: u32,
    pub alg: String,
    pub ver: u32,
    pub kid: String,
    pub recipient: String,
    pub recipient_fp: String,
    /// 临时公钥(b64)
    pub epk: String,
    /// nonce ‖ 密文(b64)
    pub ct: String,
    pub wrapped_by: String,
    /// 管理员 Ed25519 对其余全部字段(sig 置空后的 JSON)的签名
    pub sig: String,
}

fn envelope_body(e: &Envelope) -> Vec<u8> {
    let mut body = e.clone();
    body.sig = String::new();
    serde_json::to_vec(&body).expect("信封可序列化")
}

fn kek(shared: &[u8; 32], epk: &[u8; 32], rpub: &[u8; 32], path: &str) -> [u8; 32] {
    let salt = [epk.as_slice(), rpub.as_slice()].concat();
    hkdf32(Some(&salt), shared, format!("kt-team-key|{path}").as_bytes())
}

/// 管理员把团队密钥封装给一个成员。`path` 是信封的对象路径,同时进 HKDF info 与 AAD。
#[allow(clippy::too_many_arguments)]
pub fn seal_envelope(
    team_key: &[u8; 32],
    ver: u32,
    kid: &str,
    recipient_uid: &str,
    recipient: &IdentityPub,
    path: &str,
    admin: &Identity,
    admin_uid: &str,
) -> Result<Envelope> {
    let esk = StaticSecret::random_from_rng(OsRng);
    let epk = PublicKey::from(&esk).to_bytes();
    let shared = esk.diffie_hellman(&PublicKey::from(recipient.x25519));
    if !shared.was_contributory() {
        return Err(err("收件人公钥无效"));
    }
    let key = kek(shared.as_bytes(), &epk, &recipient.x25519, path);
    let cipher = XChaCha20Poly1305::new((&key).into());
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let ct = cipher
        .encrypt(&nonce, Payload { msg: team_key, aad: path.as_bytes() })
        .map_err(|_| err("封装失败"))?;
    let mut env = Envelope {
        v: 1,
        alg: ENVELOPE_ALG.into(),
        ver,
        kid: kid.into(),
        recipient: recipient_uid.into(),
        recipient_fp: hex(&fingerprint(recipient)),
        epk: b64().encode(epk),
        ct: b64().encode([nonce.as_slice(), &ct].concat()),
        wrapped_by: admin_uid.into(),
        sig: String::new(),
    };
    env.sig = admin.sign(&envelope_body(&env));
    Ok(env)
}

/// 成员打开发给自己的信封。`admins` 是本地固定的管理员 (uid, 公钥) 集合;
/// `min_ver` 是本地已见的最大密钥版本,低于它的信封视为回退。
pub fn open_envelope(
    env: &Envelope,
    me: &Identity,
    my_uid: &str,
    path: &str,
    admins: &[(String, IdentityPub)],
    min_ver: u32,
) -> Result<[u8; 32]> {
    if env.v != 1 || env.alg != ENVELOPE_ALG {
        return Err(err("不认识的信封格式"));
    }
    let mine = me.public();
    if env.recipient != my_uid || env.recipient_fp != hex(&fingerprint(&mine)) {
        return Err(err("信封不是发给本人的"));
    }
    let admin = admins
        .iter()
        .find(|(uid, _)| *uid == env.wrapped_by)
        .ok_or_else(|| err("信封签名者不是已知管理员"))?;
    if !verify_sig(&admin.1.ed25519, &envelope_body(env), &env.sig) {
        return Err(err("信封签名无效"));
    }
    if env.ver < min_ver {
        return Err(err("信封密钥版本回退"));
    }
    let epk: [u8; 32] = b64()
        .decode(&env.epk)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| err("信封临时公钥损坏"))?;
    let blob = b64().decode(&env.ct).map_err(|_| err("信封密文损坏"))?;
    if blob.len() < 24 {
        return Err(err("信封密文损坏"));
    }
    let shared = me.x.diffie_hellman(&PublicKey::from(epk));
    if !shared.was_contributory() {
        return Err(err("信封临时公钥无效"));
    }
    let key = kek(shared.as_bytes(), &epk, &mine.x25519, path);
    let (nonce, ct) = blob.split_at(24);
    let plain = XChaCha20Poly1305::new((&key).into())
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: path.as_bytes() })
        .map_err(|_| err("信封解密失败"))?;
    plain.try_into().map_err(|_| err("团队密钥长度错误"))
}

// ---------------------------------------------------------------- 团队密文

fn team_aad(path: &str, ver: u32) -> Vec<u8> {
    format!("{path}|kv={ver}").into_bytes()
}

/// "T" ‖ ver(u32 BE) ‖ nonce(24) ‖ ct;AAD 绑定对象路径与密钥版本
pub fn team_seal(key: &[u8; 32], ver: u32, plain: &[u8], path: &str) -> Result<Vec<u8>> {
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let ct = XChaCha20Poly1305::new(key.into())
        .encrypt(&nonce, Payload { msg: plain, aad: &team_aad(path, ver) })
        .map_err(|_| err("加密失败"))?;
    let mut out = Vec::with_capacity(5 + 24 + ct.len());
    out.push(b'T');
    out.extend_from_slice(&ver.to_be_bytes());
    out.extend_from_slice(&nonce);
    out.extend(ct);
    Ok(out)
}

/// 团队密文的密钥版本;不是团队格式返回 None
pub fn team_version(blob: &[u8]) -> Option<u32> {
    if blob.len() < 5 || blob[0] != b'T' {
        return None;
    }
    Some(u32::from_be_bytes(blob[1..5].try_into().ok()?))
}

/// 按版本头取密钥解密。`keys(ver)` 返回该版本的团队密钥。
pub fn team_unseal(keys: impl Fn(u32) -> Option<[u8; 32]>, blob: &[u8], path: &str) -> Result<Vec<u8>> {
    let ver = team_version(blob).ok_or_else(|| err("不是团队密文"))?;
    if blob.len() < 5 + 24 {
        return Err(err("团队密文损坏"));
    }
    let key = keys(ver).ok_or_else(|| err("没有该版本的团队密钥"))?;
    let (nonce, ct) = blob[5..].split_at(24);
    XChaCha20Poly1305::new((&key).into())
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: &team_aad(path, ver) })
        .map_err(|_| err("团队密文解密失败 — 对象被移动或版本被改?"))
}

// ---------------------------------------------------------------- 团队 manifest

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    Member,
    Readonly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub uid: String,
    pub role: Role,
    pub fp: String,
    pub verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Invite {
    pub code: String,
    pub secret: String,
    pub role: Role,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamManifest {
    pub tid: String,
    pub ver: u32,
    pub kid: String,
    pub live_versions: Vec<u32>,
    pub members: Vec<Member>,
    pub invites: Vec<Invite>,
    pub export_policy: String,
    pub updated_at: String,
    pub signed_by: String,
    pub sig: String,
}

fn manifest_body(m: &TeamManifest) -> Vec<u8> {
    let mut body = m.clone();
    body.sig = String::new();
    serde_json::to_vec(&body).expect("manifest 可序列化")
}

pub fn sign_manifest(m: &mut TeamManifest, admin: &Identity, admin_uid: &str) -> Result<()> {
    m.signed_by = admin_uid.into();
    m.sig = String::new();
    m.sig = admin.sign(&manifest_body(m));
    Ok(())
}

/// 校验签名者是已知管理员、签名有效、版本不低于本地已见的最大版本
pub fn verify_manifest(m: &TeamManifest, admins: &[(String, IdentityPub)], min_ver: u32) -> Result<()> {
    let admin = admins
        .iter()
        .find(|(uid, _)| *uid == m.signed_by)
        .ok_or_else(|| err("manifest 签名者不是已知管理员"))?;
    if !verify_sig(&admin.1.ed25519, &manifest_body(m), &m.sig) {
        return Err(err("manifest 签名无效"));
    }
    if m.ver < min_ver {
        return Err(err("manifest 版本回退"));
    }
    Ok(())
}

// ---------------------------------------------------------------- 邀请

fn join_msg(tid: &str, uid: &str, fp: &str) -> String {
    format!("kt-join|{tid}|{uid}|{fp}")
}

/// 被邀请者提交给平台、由管理员客户端校验的绑定证明(invite_secret 从不发给平台)
pub fn join_proof(invite_secret: &[u8; 32], tid: &str, uid: &str, fp: &str) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(invite_secret).expect("HMAC 接受任意长度密钥");
    mac.update(join_msg(tid, uid, fp).as_bytes());
    b64().encode(mac.finalize().into_bytes())
}

pub fn verify_join_proof(invite_secret: &[u8; 32], tid: &str, uid: &str, fp: &str, proof: &str) -> bool {
    let Ok(raw) = b64().decode(proof) else { return false };
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(invite_secret).expect("HMAC 接受任意长度密钥");
    mac.update(join_msg(tid, uid, fp).as_bytes());
    mac.verify_slice(&raw).is_ok() // 常数时间比较
}

/// 种子全为 0x01 时的指纹。由 Python `cryptography` 库按同样的 HKDF / X25519 / Ed25519 /
/// SHA-256 步骤独立算出,用来锁定派生方式与标准实现一致。
#[cfg(test)]
const FP_VECTOR: &str = "94113f961642e4df423389afe68ae5bf8e841528d1bd76a1883fe0816003efb0";

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> Identity {
        Identity::from_seed(&[n; 32])
    }

    const PATH: &str = "teams/t1/keyring/3-aabbccdd/u2.bin";

    fn env_for(recipient: &Identity) -> Envelope {
        seal_envelope(&[9u8; 32], 3, "aabbccdd", "u2", &recipient.public(), PATH, &id(1), "u1").unwrap()
    }

    fn admins() -> Vec<(String, IdentityPub)> {
        vec![("u1".into(), id(1).public())]
    }

    #[test]
    fn 身份派生确定_两把密钥不同() {
        let a = id(7);
        let b = Identity::from_seed(&[7; 32]);
        assert_eq!(a.public(), b.public());
        assert_eq!(fingerprint(&a.public()), fingerprint(&b.public()));
        assert_ne!(a.public().x25519, a.public().ed25519, "两把密钥要按不同 info 派生");
        assert_ne!(fingerprint(&a.public()), fingerprint(&id(8).public()));
    }

    #[test]
    fn 固定种子的指纹向量() {
        // 锁定派生方式:改了 HKDF info、指纹前缀或拼接顺序,已有用户的安全码都会变
        let fp = fingerprint(&id(1).public());
        assert_eq!(hex(&fp), FP_VECTOR, "派生方式变了");
    }

    #[test]
    fn 安全码格式() {
        let code = safety_code(&fingerprint(&id(1).public()));
        let groups: Vec<&str> = code.split(' ').collect();
        assert_eq!(groups.len(), 12, "{code}");
        assert!(groups.iter().all(|g| g.len() == 5 && g.bytes().all(|b| b.is_ascii_digit())), "{code}");
        assert_ne!(code, safety_code(&fingerprint(&id(2).public())));
        // Python 按同一规则(前 25 字节大端整数,逐次除以 100000)独立算出
        assert_eq!(code, "92943 39859 79734 24119 18485 57169 65195 37521 38042 01491 18914 15432");
        // 只取前 200 bit:改后面的字节不影响
        let mut fp = fingerprint(&id(1).public());
        fp[31] ^= 0xff;
        fp[26] ^= 0xff;
        assert_eq!(safety_code(&fp), code);
        fp[24] ^= 0x01;
        assert_ne!(safety_code(&fp), code, "第 200 bit 以内的变化必须反映出来");
    }

    #[test]
    fn 自签名校验() {
        let p = id(3).public();
        let sig = id(3).self_sign();
        assert!(verify_self_sig(&p, &sig));
        assert!(!verify_self_sig(&id(4).public(), &sig));
        let mut mixed = id(3).public();
        mixed.x25519 = id(4).public().x25519;
        assert!(!verify_self_sig(&mixed, &sig), "换掉加密公钥自签名应失效");
    }

    #[test]
    fn 信封往返() {
        let me = id(2);
        let k = open_envelope(&env_for(&me), &me, "u2", PATH, &admins(), 3).unwrap();
        assert_eq!(k, [9u8; 32]);
        // JSON 往返后也能打开(实际是经桶传输的)
        let json = serde_json::to_string(&env_for(&me)).unwrap();
        let env: Envelope = serde_json::from_str(&json).unwrap();
        assert_eq!(open_envelope(&env, &me, "u2", PATH, &admins(), 0).unwrap(), [9u8; 32]);
    }

    #[test]
    fn 信封_错收件人失败() {
        let env = env_for(&id(2));
        assert!(open_envelope(&env, &id(5), "u2", PATH, &admins(), 0).is_err(), "别人的私钥打不开");
        assert!(open_envelope(&env, &id(2), "u9", PATH, &admins(), 0).is_err(), "uid 不符");
    }

    #[test]
    fn 信封_改字段或换路径失败() {
        let me = id(2);
        let mut e = env_for(&me);
        e.ver = 4;
        assert!(open_envelope(&e, &me, "u2", PATH, &admins(), 0).is_err(), "改 ver");
        let mut e = env_for(&me);
        e.kid = "00000000".into();
        assert!(open_envelope(&e, &me, "u2", PATH, &admins(), 0).is_err(), "换 kid");
        let e = env_for(&me);
        assert!(open_envelope(&e, &me, "u2", "teams/t2/keyring/3-aabbccdd/u2.bin", &admins(), 0).is_err(), "换路径");
        let mut e = env_for(&me);
        e.ct = env_for(&me).ct; // 另一次封装的密文(nonce、临时公钥都不同)
        assert!(open_envelope(&e, &me, "u2", PATH, &admins(), 0).is_err(), "拼接两次封装");
    }

    #[test]
    fn 信封_伪造签名或非管理员失败() {
        let me = id(2);
        // 非管理员(u6)签的
        let e = seal_envelope(&[9u8; 32], 3, "aabbccdd", "u2", &me.public(), PATH, &id(6), "u6").unwrap();
        assert!(open_envelope(&e, &me, "u2", PATH, &admins(), 0).is_err());
        // 冒用 u1 的名义、用自己的私钥签
        let e = seal_envelope(&[9u8; 32], 3, "aabbccdd", "u2", &me.public(), PATH, &id(6), "u1").unwrap();
        assert!(open_envelope(&e, &me, "u2", PATH, &admins(), 0).is_err());
        // 篡改签名
        let mut e = env_for(&me);
        e.sig = env_for(&id(5)).sig;
        assert!(open_envelope(&e, &me, "u2", PATH, &admins(), 0).is_err());
    }

    #[test]
    fn 收件人公钥为低阶点时拒绝封装() {
        let bad = IdentityPub { x25519: [0u8; 32], ed25519: id(2).public().ed25519 };
        assert!(seal_envelope(&[9u8; 32], 3, "k", "u2", &bad, PATH, &id(1), "u1").is_err());
    }

    #[test]
    fn 信封_版本回退被拒() {
        let me = id(2);
        assert!(open_envelope(&env_for(&me), &me, "u2", PATH, &admins(), 4).is_err());
        assert!(open_envelope(&env_for(&me), &me, "u2", PATH, &admins(), 3).is_ok());
    }

    #[test]
    fn 团队密文往返_换路径或版本失败() {
        let key = [3u8; 32];
        let keys = |v: u32| (v == 2).then_some(key);
        let p = "teams/t1/oplog/u1/d1/0000000001.bin";
        let blob = team_seal(&key, 2, b"hello", p).unwrap();
        assert_eq!(blob[0], b'T');
        assert_eq!(&blob[1..5], &2u32.to_be_bytes());
        assert_eq!(team_version(&blob), Some(2));
        assert_eq!(team_unseal(keys, &blob, p).unwrap(), b"hello");
        assert!(team_unseal(keys, &blob, "teams/t2/oplog/u1/d1/0000000001.bin").is_err(), "挪到别的团队");
        assert!(team_unseal(keys, &blob, "teams/t1/oplog/u9/d1/0000000001.bin").is_err(), "冒充别的作者");
        // 改版本头冒充别的版本(即使拿得到那个版本的同一把密钥)
        let mut forged = blob.clone();
        forged[1..5].copy_from_slice(&3u32.to_be_bytes());
        assert!(team_unseal(|_| Some(key), &forged, p).is_err());
        assert!(team_unseal(|_| None, &blob, p).is_err(), "没有该版本的密钥");
        assert!(team_unseal(keys, b"Tabc", p).is_err());
        assert!(team_unseal(keys, &blob[..10], p).is_err());
        let mut personal = blob.clone();
        personal[0] = b'X';
        assert!(team_unseal(keys, &personal, p).is_err(), "不是团队格式");
    }

    fn manifest() -> TeamManifest {
        TeamManifest {
            tid: "t1".into(),
            ver: 3,
            kid: "aabbccdd".into(),
            live_versions: vec![3],
            members: vec![
                Member { uid: "u1".into(), role: Role::Admin, fp: hex(&fingerprint(&id(1).public())), verified: true },
                Member { uid: "u2".into(), role: Role::Member, fp: hex(&fingerprint(&id(2).public())), verified: true },
            ],
            invites: vec![],
            export_policy: "deny".into(),
            updated_at: "2026-12-12 10:00".into(),
            signed_by: String::new(),
            sig: String::new(),
        }
    }

    #[test]
    fn manifest_签名往返与版本回退() {
        let mut m = manifest();
        sign_manifest(&mut m, &id(1), "u1").unwrap();
        assert_eq!(m.signed_by, "u1");
        verify_manifest(&m, &admins(), 3).unwrap();
        verify_manifest(&m, &admins(), 0).unwrap();
        assert!(verify_manifest(&m, &admins(), 4).is_err(), "本地见过 ver 4,不接受 ver 3");
    }

    #[test]
    fn manifest_篡改或非管理员签名失败() {
        let mut m = manifest();
        sign_manifest(&mut m, &id(1), "u1").unwrap();
        let mut t = m.clone();
        t.members[1].role = Role::Admin;
        assert!(verify_manifest(&t, &admins(), 0).is_err(), "改角色");
        let mut t = m.clone();
        t.members.pop();
        assert!(verify_manifest(&t, &admins(), 0).is_err(), "删成员");
        let mut t = m.clone();
        t.ver = 9;
        assert!(verify_manifest(&t, &admins(), 0).is_err(), "改版本");
        let mut f = manifest();
        sign_manifest(&mut f, &id(6), "u1").unwrap();
        assert!(verify_manifest(&f, &admins(), 0).is_err(), "冒用管理员名义");
        let mut f = manifest();
        sign_manifest(&mut f, &id(2), "u2").unwrap();
        assert!(verify_manifest(&f, &admins(), 0).is_err(), "非管理员签");
    }

    #[test]
    fn 邀请_proof() {
        let secret = [4u8; 32];
        let p = join_proof(&secret, "t1", "u2", "fp2");
        assert!(verify_join_proof(&secret, "t1", "u2", "fp2", &p));
        assert!(!verify_join_proof(&secret, "t1", "u2", "fp-evil", &p), "平台换了公钥");
        assert!(!verify_join_proof(&secret, "t2", "u2", "fp2", &p));
        assert!(!verify_join_proof(&secret, "t1", "u3", "fp2", &p));
        assert!(!verify_join_proof(&[5u8; 32], "t1", "u2", "fp2", &p));
        assert!(!verify_join_proof(&secret, "t1", "u2", "fp2", "not-base64!"));
    }
}
