//! 身份密钥的保存与同步(#97)。
//!
//! 一个用户一份 32 字节种子(派生见 team_crypto::Identity):
//! - 远端:`{个人前缀}/identity.bin` = 主密钥密文(AAD = 对象路径)。主密码或恢复短语能恢复主密钥,
//!   就能恢复身份,不引入第二份恢复短语
//! - 本地:kv `identity_sk_enc` = 设备密钥密文(已登记进 rewrap)
//! - 首建竞态:`If-None-Match: *` 写入,失败方重读并采用赢家;远端已有时一律以远端为准

use base64::Engine;
use chacha20poly1305::XChaCha20Poly1305;
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::error::{AppError, Result};
use crate::sync_store::{ObjectStore, PutCond, StoreError};
use crate::team_crypto::{fingerprint, hex, safety_code, Identity, IdentityPub};
use crate::vault::Vault;

pub const KV_IDENTITY: &str = "identity_sk_enc";
const OBJECT: &str = "identity.bin";

fn b64() -> base64::engine::general_purpose::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

#[derive(Serialize, Deserialize)]
struct SeedFile {
    v: u32,
    seed: String,
}

fn local_seed(db: &Db, vault: &Vault) -> Result<Option<[u8; 32]>> {
    let Some(enc) = db.kv_get(KV_IDENTITY)? else { return Ok(None) };
    let raw = vault.decrypt(&b64().decode(enc).map_err(|e| AppError(e.to_string()))?)?;
    let seed: [u8; 32] = raw.try_into().map_err(|_| AppError("本地身份密钥损坏".into()))?;
    Ok(Some(seed))
}

fn save_local(db: &Db, vault: &Vault, seed: &[u8; 32]) -> Result<()> {
    db.kv_set(KV_IDENTITY, &b64().encode(vault.encrypt(seed)?))
}

/// 本机已有的身份
pub fn local(db: &Db, vault: &Vault) -> Result<Option<Identity>> {
    Ok(local_seed(db, vault)?.map(|s| Identity::from_seed(&s)))
}

/// 只在本机生成(尚未上传);下次同步时若远端已有别的身份,以远端为准
pub fn generate_local(db: &Db, vault: &Vault) -> Result<Identity> {
    let seed: [u8; 32] = rand::random();
    save_local(db, vault, &seed)?;
    Ok(Identity::from_seed(&seed))
}

/// 界面上的身份卡:指纹与安全码
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityInfo {
    pub fingerprint: String,
    pub safety_code: String,
}

pub fn info(db: &Db, vault: &Vault) -> Result<Option<IdentityInfo>> {
    Ok(local(db, vault)?.map(|id| {
        let fp = fingerprint(&id.public());
        IdentityInfo { fingerprint: hex(&fp), safety_code: safety_code(&fp) }
    }))
}

fn decode_remote(cipher: &XChaCha20Poly1305, bytes: &[u8], path: &str) -> Result<[u8; 32]> {
    // 解不开就报错,绝不当成「不存在」去覆盖 —— 那会把别的设备的身份换掉
    let plain = crate::sync::unseal(cipher, bytes, path)?;
    let f: SeedFile = serde_json::from_slice(&plain)?;
    b64()
        .decode(f.seed)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| AppError("远端身份密钥损坏".into()))
}

async fn get_remote(store: &impl ObjectStore, path: &str) -> Result<Option<(Vec<u8>, Option<String>)>> {
    store.get(path).await.map_err(|e| AppError(format!("读取身份密钥失败: {e}")))
}

/// 确保本账户有身份密钥,并让本机与远端一致。返回公钥。
pub async fn ensure(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    prefix: &str,
    cipher: &XChaCha20Poly1305,
) -> Result<IdentityPub> {
    ensure_with_hook(db, vault, store, prefix, cipher, || {}).await
}

/// `before_put` 只供测试在「读到不存在」与「写入」之间插入别的设备的写入
pub async fn ensure_with_hook(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    prefix: &str,
    cipher: &XChaCha20Poly1305,
    before_put: impl FnOnce(),
) -> Result<IdentityPub> {
    let path = format!("{prefix}/{OBJECT}");
    if let Some((bytes, _)) = get_remote(store, &path).await? {
        let seed = decode_remote(cipher, &bytes, &path)?;
        if local_seed(db, vault)? != Some(seed) {
            save_local(db, vault, &seed)?;
        }
        return Ok(Identity::from_seed(&seed).public());
    }
    // 远端没有:用本机已有的,或新生成一份,然后抢先写入
    let seed = match local_seed(db, vault)? {
        Some(s) => s,
        None => rand::random(),
    };
    let blob = crate::sync::seal(
        cipher,
        &serde_json::to_vec(&SeedFile { v: 1, seed: b64().encode(seed) })?,
        &path,
    )?;
    before_put();
    let seed = match store.put(&path, blob.clone(), PutCond::IfNoneMatch).await {
        Ok(()) => seed,
        Err(StoreError::Precondition) => {
            // 别的设备抢先写入了:采用对方的
            let (bytes, _) = get_remote(store, &path)
                .await?
                .ok_or_else(|| AppError("身份密钥写入冲突后读不到对方的版本".into()))?;
            decode_remote(cipher, &bytes, &path)?
        }
        Err(StoreError::Unsupported) => {
            // 存储不支持条件写:与个人 manifest 同样降级为直接写
            store
                .put(&path, blob, PutCond::None)
                .await
                .map_err(|e| AppError(format!("上传身份密钥失败: {e}")))?;
            seed
        }
        Err(e) => return Err(AppError(format!("上传身份密钥失败: {e}"))),
    };
    save_local(db, vault, &seed)?;
    Ok(Identity::from_seed(&seed).public())
}
