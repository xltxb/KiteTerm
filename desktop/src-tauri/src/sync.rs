//! 云同步 v2:oplog 增量同步(文档 3.5)。
//!
//! 桶内布局(都在用户前缀 `users/{id}` 下):
//!   manifest.json                 设备清单(主密钥加密;If-Match / If-None-Match 乐观锁)
//!   oplog/{device_id}/{seq}.bin   逐条 XChaCha20-Poly1305 密文,AAD 绑定对象路径防重放/错位;
//!                                 seq 零填充保证 LIST 字典序 == 数值序;append-only
//!   snapshot/{lamport}.bin        压实快照:早于阈值且已应用的 oplog 并入后删除,只留最新一份
//!   recordings/{id}.cast|.meta    录制(独立推拉)
//!
//! 拉取:LIST 其他设备前缀,按本地游标(sync_cursors)增量下载;
//! 合并:实体级 LWW —— lamport 时钟决胜,持平比 device_id;删除为墓碑条目。
//! 存储经 `sync_store::ObjectStore` 抽象:线上是 S3,测试用 `MemStore`。

use std::sync::Arc;

use argon2::Argon2;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::XChaCha20Poly1305;
use s3::creds::Credentials;
use s3::{Bucket, Region};
use crate::sync_store::{ObjectStore, PutCond, StoreError};
#[cfg(not(mobile))]
use crate::sync_store::S3Store;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::db::{Db, OplogRow};
use crate::error::{AppError, Result};
use crate::models::*;
use crate::vault::Vault;

const KV_CONFIG: &str = "sync_config";
const KV_MK: &str = "sync_mk_enc";
const KV_LAST: &str = "sync_last_at";
const KV_PUSHED: &str = "sync_pushed_seq";
const KV_SNAP_SEEN: &str = "sync_snapshot_seen";
/// 上一次 sync_once 里平台 key_sync 开关的生效值("0"/"1");用于探测「关→开」翻转,
/// 好在开关重新放行时补发被跳过的密钥 oplog 条目。kv 为空视为「首次,不补发」。
const KV_FLAG_KEY_SYNC: &str = "sync_flag_key_sync";

/// 压实阈值:早于该秒数且已被本机应用的 oplog 对象并入快照后删除(默认 30 天;测试可用环境变量收窄)
pub(crate) fn compact_max_age_secs() -> i64 {
    std::env::var("KITE_COMPACT_MAX_AGE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30 * 86400)
}

fn b64() -> base64::engine::general_purpose::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

#[derive(Serialize, Deserialize, Default)]
struct Manifest {
    devices: Vec<SyncDevice>,
    updated_at: String,
}

/// 压实快照:全量实体终态(每实体一条 WireOp,保留原 lamport/device 供 LWW)
#[derive(Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub(crate) lamport: i64,
    pub(crate) entries: Vec<WireOp>,
}

/// 桶内 oplog 条目的明文结构(整体加密后落桶)
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireOp {
    pub(crate) entity: String,
    pub(crate) entity_id: String,
    pub(crate) op: String,
    pub(crate) payload: Option<serde_json::Value>,
    pub(crate) lamport: i64,
    pub(crate) device_id: String,
    pub(crate) created_at: String,
}

pub fn get_config(db: &Db) -> Result<SyncConfig> {
    let mut cfg: SyncConfig = match db.kv_get(KV_CONFIG)? {
        Some(json) => serde_json::from_str(&json)?,
        None => SyncConfig {
            endpoint: String::new(),
            bucket: String::new(),
            region: String::new(),
            access_key: String::new(),
            has_secret: false,
            has_master_key: false,
            scopes: SyncScopes {
                hosts: true,
                keys: true,
                snippets: true,
                settings: false,
                recordings: false,
                certs: true,
            },
            secret_key: None,
            master_password: None,
        },
    };
    cfg.has_master_key = db.kv_get(KV_MK)?.is_some();
    cfg.secret_key = None;
    cfg.master_password = None;
    Ok(cfg)
}

pub fn save_config(db: &Db, vault: &Vault, mut cfg: SyncConfig) -> Result<()> {
    let old = get_config(db)?;
    cfg.secret_key = None; // S3 凭据由平台下发,本地不再接受手工配置
    if let Some(pw) = cfg.master_password.take() {
        if !pw.is_empty() {
            // 盐绑定平台账户(users/{id}):同一账户各设备派生出同一主密钥,换账户即换密钥空间
            let account = crate::account::current(db)?
                .ok_or_else(|| AppError("LOGIN_REQUIRED: 设置主密码前请先登录账户".into()))?;
            let salt = format!("vela-sync:users/{}", account.id);
            let mut mk = [0u8; 32];
            Argon2::default()
                .hash_password_into(pw.as_bytes(), salt.as_bytes(), &mut mk)
                .map_err(|e| AppError(format!("派生主密钥失败: {e}")))?;
            db.kv_set(KV_MK, &b64().encode(vault.encrypt(&mk)?))?;
        }
    }
    db.kv_set(KV_CONFIG, &serde_json::to_string(&cfg)?)?;

    // 分项开关 关→开:为该类存量实体补发 put 条目,否则老数据进不了增量流
    if cfg.scopes.hosts && !old.scopes.hosts {
        for h in db.list_hosts()? {
            let p = db.host_payload(&h)?;
            db.oplog_append("host", &h.id.clone(), "put", Some(p))?;
        }
        for f in db.list_forwards()? {
            db.oplog_append("forward", &f.id.clone(), "put", Some(serde_json::to_string(&f)?))?;
        }
    }
    if cfg.scopes.snippets && !old.scopes.snippets {
        for s in db.list_snippets()? {
            db.oplog_append("snippet", &s.id.clone(), "put", Some(serde_json::to_string(&s)?))?;
        }
    }
    if cfg.scopes.keys && !old.scopes.keys {
        backfill_keys(db)?;
    }
    if cfg.scopes.certs && !old.scopes.certs {
        backfill_certs(db)?;
    }
    if cfg.scopes.settings && !old.scopes.settings {
        if let Some(s) = db.kv_get("settings")? {
            db.oplog_append("settings", "app", "put", Some(s))?;
        }
    }
    Ok(())
}

/// 遍历本地已启用同步的密钥,补发 oplog put 条目 —— scope 关→开(此函数)、
/// 平台 key_sync 开关关→开(sync_once)都要用同一份逻辑,否则老数据进不了增量流。
fn backfill_keys(db: &Db) -> Result<()> {
    for k in db.list_keys()? {
        if k.sync_enabled {
            let p = db.key_payload(&k.id)?;
            db.oplog_append("key", &k.id, "put", Some(p))?;
        }
    }
    Ok(())
}

/// 遍历本地证书,补发 oplog put 条目 —— 证书范围关→开(save_config)、
/// 平台 key_sync 关→开(sync_once)都要用同一份逻辑,否则老数据进不了增量流。
fn backfill_certs(db: &Db) -> Result<()> {
    for c in db.list_certs()? {
        let payload = db.cert_payload(&c.id)?;
        db.oplog_append("cert", &c.id, "put", Some(payload))?;
    }
    Ok(())
}

pub fn get_status(db: &Db) -> Result<SyncStatus> {
    let cfg = get_config(db)?;
    // 已登录 + 平台放开同步 + 已设主密码 → 可同步
    let account = crate::account::current(db)?;
    let configured =
        account.as_ref().map(|a| a.sync_enabled).unwrap_or(false) && cfg.has_master_key;
    let devices = db
        .kv_get("sync_manifest")?
        .and_then(|m| serde_json::from_str::<Manifest>(&m).ok())
        .map(|m| m.devices)
        .unwrap_or_default();
    let me = db.device_id();
    let (my_name, my_kind) = device_label(db);
    let devices = devices
        .into_iter()
        .map(|mut d| {
            d.current = d.id == me;
            if d.current {
                // 本机名字 / 类型以本地设置为准,不必等下次同步写回 manifest
                d.name = my_name.clone();
                d.kind = my_kind.clone();
            }
            d
        })
        .collect();
    Ok(SyncStatus {
        configured,
        syncing: false,
        last_sync_at: db.kv_get(KV_LAST)?,
        device_id: me,
        devices,
    })
}

/// 打开平台桶:凭据(含用户前缀)由管理平台按登录态与授权状态下发
async fn open_bucket(db: &Db, vault: &Vault) -> Result<(Box<Bucket>, SyncConfig, String)> {
    let cfg = get_config(db)?;
    let creds_info = crate::account::sync_credentials(db, vault).await?;
    let bucket = bucket_from(&creds_info)?;
    Ok((bucket, cfg, creds_info.prefix))
}

fn bucket_from(creds_info: &crate::account::PlatformCreds) -> Result<Box<Bucket>> {
    let region = Region::Custom {
        region: creds_info.region.clone(),
        endpoint: creds_info.endpoint.clone(),
    };
    let creds = Credentials::new(
        Some(&creds_info.access_key),
        Some(&creds_info.secret_key),
        creds_info.session_token.as_deref(),
        creds_info.session_token.as_deref(),
        None,
    )
    .map_err(|e| AppError(format!("凭据错误: {e}")))?;
    let bucket = Bucket::new(&creds_info.bucket, region, creds)
        .map_err(|e| AppError(format!("bucket 初始化失败: {e}")))?;
    Ok(if creds_info.path_style { bucket.with_path_style() } else { bucket })
}

/// 平台凭据 → 存储。移动端:rust-s3 自己的 TLS 读系统证书库,iOS / Android 上为空 —— 改走预签名 + reqwest
#[cfg(mobile)]
fn store_from(bucket: Box<Bucket>) -> Result<crate::sync_store::PresignedS3Store> {
    crate::sync_store::PresignedS3Store::new(bucket).map_err(|e| AppError(e.to_string()))
}
#[cfg(not(mobile))]
fn store_from(bucket: Box<Bucket>) -> Result<S3Store> {
    Ok(S3Store(bucket))
}

fn master_cipher(db: &Db, vault: &Vault) -> Result<XChaCha20Poly1305> {
    let mk_enc = db
        .kv_get(KV_MK)?
        .ok_or_else(|| AppError("尚未设置主密码 — 在同步配置中输入主密码".into()))?;
    let mk = vault.decrypt(&b64().decode(mk_enc).map_err(|e| AppError(e.to_string()))?)?;
    let mk: [u8; 32] = mk.try_into().map_err(|_| AppError("主密钥损坏".into()))?;
    Ok(XChaCha20Poly1305::new((&mk).into()))
}

pub(crate) fn seal(cipher: &XChaCha20Poly1305, plain: &[u8], aad: &str) -> Result<Vec<u8>> {
    use chacha20poly1305::aead::AeadCore;
    let nonce = XChaCha20Poly1305::generate_nonce(&mut chacha20poly1305::aead::OsRng);
    let ct = cipher
        .encrypt(&nonce, Payload { msg: plain, aad: aad.as_bytes() })
        .map_err(|e| AppError(format!("加密失败: {e}")))?;
    let mut out = nonce.to_vec();
    out.extend(ct);
    Ok(out)
}

pub(crate) fn unseal(cipher: &XChaCha20Poly1305, blob: &[u8], aad: &str) -> Result<Vec<u8>> {
    if blob.len() < 24 {
        return Err(AppError("密文格式错误".into()));
    }
    let (nonce, ct) = blob.split_at(24);
    cipher
        .decrypt(
            chacha20poly1305::XNonce::from_slice(nonce),
            Payload { msg: ct, aad: aad.as_bytes() },
        )
        .map_err(|_| AppError("解密失败 — 主密码不一致或对象被移动?".into()))
}

/// 恢复短语:主密钥(32B)↔ BIP39 24 词。无旧设备时凭短语重建主密钥;
/// 忘记主密码且无短语 = 数据不可恢复(产品内明确提示)。
pub fn recovery_phrase(db: &Db, vault: &Vault) -> Result<String> {
    let mk_enc = db
        .kv_get(KV_MK)?
        .ok_or_else(|| AppError("尚未设置主密码,无恢复短语可展示".into()))?;
    let mk = vault.decrypt(&b64().decode(mk_enc).map_err(|e| AppError(e.to_string()))?)?;
    let mnemonic = bip39::Mnemonic::from_entropy(&mk)
        .map_err(|e| AppError(format!("生成恢复短语失败: {e}")))?;
    Ok(mnemonic.to_string())
}

pub fn restore_master_from_phrase(db: &Db, vault: &Vault, phrase: &str) -> Result<()> {
    let mnemonic = bip39::Mnemonic::parse(phrase.trim().to_lowercase())
        .map_err(|e| AppError(format!("恢复短语无效: {e}")))?;
    let entropy = mnemonic.to_entropy();
    if entropy.len() != 32 {
        return Err(AppError("恢复短语应为 24 个单词(256 位)".into()));
    }
    db.kv_set(KV_MK, &b64().encode(vault.encrypt(&entropy)?))?;
    Ok(())
}

pub(crate) fn scope_allows(cfg: &SyncConfig, flags: &crate::features::Features, entity: &str) -> bool {
    match entity {
        "host" | "forward" | "group" => cfg.scopes.hosts,
        "key" => cfg.scopes.keys && flags.key_sync,
        "cert" => cfg.scopes.certs && flags.key_sync,
        "snippet" => cfg.scopes.snippets,
        "settings" => cfg.scopes.settings,
        _ => false,
    }
}

fn oplog_object_key(prefix: &str, device: &str, seq: i64) -> String {
    format!("{prefix}/oplog/{device}/{seq:010}.bin")
}

/// key 实体 payload:设备密钥层 → 明文(随后整条经主密钥加密出网)
fn key_payload_plaintext(vault: &Vault, p: &mut serde_json::Value) -> Result<()> {
    let dev_enc = p["privateDevEnc"]
        .as_str()
        .ok_or_else(|| AppError("key payload 缺少私钥".into()))?;
    let pem = vault.decrypt(&b64().decode(dev_enc).map_err(|e| AppError(e.to_string()))?)?;
    p["privatePem"] = serde_json::Value::String(
        String::from_utf8(pem).map_err(|_| AppError("私钥解码失败".into()))?,
    );
    p.as_object_mut().unwrap().remove("privateDevEnc");
    Ok(())
}

/// cert 实体 payload:设备密钥层 → 明文(随后整条经主密钥加密出网)。
/// 两列都可能为空(签发未完成的证书),空则原样跳过。
fn cert_payload_plaintext(vault: &Vault, p: &mut serde_json::Value) -> Result<()> {
    for (enc_field, plain_field) in
        [("accountKeyDevEnc", "accountKey"), ("keyPemDevEnc", "keyPem")]
    {
        let Some(enc) = p[enc_field].as_str().map(str::to_string) else {
            p.as_object_mut().unwrap().remove(enc_field);
            continue;
        };
        let raw = vault.decrypt(&b64().decode(&enc).map_err(|e| AppError(e.to_string()))?)?;
        p[plain_field] = serde_json::Value::String(
            String::from_utf8(raw).map_err(|_| AppError("证书密文解码失败".into()))?,
        );
        p.as_object_mut().unwrap().remove(enc_field);
    }
    Ok(())
}

/// 本地 oplog 条目 → 桶内明文结构(key/cert 实体把设备密钥层换成明文,随后整体主密钥加密)
pub(crate) fn to_wire(vault: &Vault, me: &str, row: &OplogRow) -> Result<WireOp> {
    let mut payload: Option<serde_json::Value> =
        row.payload.as_deref().map(serde_json::from_str).transpose()?;
    if row.op == "put" {
        if let Some(p) = payload.as_mut() {
            match row.entity.as_str() {
                "key" => key_payload_plaintext(vault, p)?,
                "cert" => cert_payload_plaintext(vault, p)?,
                _ => {}
            }
        }
    }
    // 所属空间由条目所在的流决定,不随 payload 出网,防止条目自称属于别的空间
    if let Some(m) = payload.as_mut().and_then(|p| p.as_object_mut()) {
        m.remove("space");
        for inner in ["host", "meta"] {
            if let Some(i) = m.get_mut(inner).and_then(|v| v.as_object_mut()) {
                i.remove("space");
            }
        }
    }
    Ok(WireOp {
        entity: row.entity.clone(),
        entity_id: row.entity_id.clone(),
        op: row.op.clone(),
        payload,
        lamport: row.lamport,
        device_id: me.to_string(),
        created_at: row.created_at.clone(),
    })
}

/// 桶内 cert 条目的 meta 结构。字段全部必填:缺一个就让 serde 报错,
/// 而不是静默回落到默认值(notAfter=0 会让续期判定恒真、ownerDeviceId 空串
/// 会被本机 claim_unowned_certs 认领走,都是看不见的坏账)。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CertWireMeta {
    domains: Vec<String>,
    challenge: String,
    ca: String,
    host_id: String,
    deploy_path: String,
    reload_cmd: String,
    not_after: i64,
    auto_renew: bool,
    state: String,
    owner_device_id: String,
    created_at: String,
}

/// 桶内 cert 条目的完整 payload。密钥两列是明文(出网前已由 cert_payload_plaintext 解层),
/// 签发未完成的证书可能为空,故用 Option。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CertWire {
    meta: CertWireMeta,
    cert_pem: Option<String>,
    chain_pem: Option<String>,
    account_key: Option<String>,
    key_pem: Option<String>,
}

/// cert payload 的形状校验 + 反序列化。
/// payload 仍带 *DevEnc,说明出网时解层没跑成:那是**源设备**的设备密钥密文,本机解不开,
/// 照着落库等于静默丢私钥,必须判为坏条目。
fn parse_cert_wire(payload: &serde_json::Value) -> Result<CertWire> {
    for field in ["accountKeyDevEnc", "keyPemDevEnc"] {
        if !payload.get(field).map(serde_json::Value::is_null).unwrap_or(true) {
            return Err(AppError(format!("cert payload 残留设备密钥层字段 {field}")));
        }
    }
    Ok(serde_json::from_value(payload.clone())?)
}

/// 远端条目落地前的形状校验(目前只有 cert 需要)。
/// 必须在 version_accept_remote **之前**调用:那个函数有副作用,一旦记了版本行,
/// 后面 apply_wire 再 Err 掉整轮同步,下一轮同一条目就会被 LWW 判定跳过、游标照推 ——
/// 从「静默丢私钥」变成「响一次然后照样丢」。校验不过就 continue:不记版本、不推游标,下轮重试。
pub(crate) fn precheck_wire(wire: &WireOp) -> Result<()> {
    if wire.entity != "cert" || wire.op != "put" {
        return Ok(());
    }
    let payload = wire
        .payload
        .as_ref()
        .ok_or_else(|| AppError("cert put 条目缺少 payload".into()))?;
    parse_cert_wire(payload).map(|_| ())
}

/// 应用一条远端条目(LWW 判定已通过)
fn apply_wire(db: &Db, vault: &Vault, wire: &WireOp) -> Result<()> {
    apply_wire_in(db, vault, wire, crate::db::PERSONAL)
}

/// 应用一条远端条目到指定空间:落库后标记所属空间
pub(crate) fn apply_wire_in(db: &Db, vault: &Vault, wire: &WireOp, space: &str) -> Result<()> {
    apply_wire_raw(db, vault, wire, space)?;
    if wire.op == "put" && space != crate::db::PERSONAL {
        db.assign_space(&wire.entity, &wire.entity_id, space)?;
    }
    Ok(())
}

fn apply_wire_raw(db: &Db, vault: &Vault, wire: &WireOp, space: &str) -> Result<()> {
    if wire.op == "del" {
        return db.delete_entity_raw(&wire.entity, &wire.entity_id);
    }
    let payload = wire
        .payload
        .as_ref()
        .ok_or_else(|| AppError("put 条目缺少 payload".into()))?;
    match wire.entity.as_str() {
        "host" => {
            let mut host: Host = serde_json::from_value(payload["host"].clone())?;
            let group_name = payload["groupName"].as_str().unwrap_or_default();
            host.group_id = db.group_by_name_or_create_in(space, group_name)?;
            // NodeWarden 绑定仅限个人空间(同 save_host):团队流来的条目一律剥掉
            if space != crate::db::PERSONAL {
                host.vault_item_id = None;
            }
            db.upsert_host_raw(&host)?;
        }
        "snippet" => {
            let s: Snippet = serde_json::from_value(payload.clone())?;
            db.upsert_snippet_raw(&s)?;
        }
        "forward" => {
            let f: ForwardRule = serde_json::from_value(payload.clone())?;
            db.upsert_forward_raw(&f)?;
        }
        "key" => {
            let meta: SshKeyMeta = serde_json::from_value(payload["meta"].clone())?;
            let pem = payload["privatePem"]
                .as_str()
                .ok_or_else(|| AppError("key 条目缺少私钥".into()))?;
            let dev_enc = vault.encrypt(pem.as_bytes())?;
            db.upsert_key_raw_in(space, &meta, &dev_enc)?;
        }
        "cert" => {
            let c = parse_cert_wire(payload)?;
            let enc = |s: Option<String>| -> Result<Option<Vec<u8>>> {
                s.map(|s| vault.encrypt(s.as_bytes())).transpose()
            };
            // 走 _raw:本函数是「应用远端条目」,再写 oplog 会把远端的改动当成本机的改动
            // 推回桶里,形成回环。
            db.upsert_cert_raw(&crate::db::CertRow {
                // 权威键取 wire.entity_id:LWW 判定与墓碑删除都认它,
                // 用 payload 里的 meta.id 一旦两者不一致就会留下删不掉的孤儿行。
                id: wire.entity_id.clone(),
                domains: c.meta.domains,
                challenge: c.meta.challenge,
                ca: c.meta.ca,
                host_id: c.meta.host_id,
                deploy_path: c.meta.deploy_path,
                reload_cmd: c.meta.reload_cmd,
                not_after: c.meta.not_after,
                auto_renew: c.meta.auto_renew,
                state: c.meta.state,
                account_key_enc: enc(c.account_key)?,
                cert_pem: c.cert_pem,
                chain_pem: c.chain_pem,
                key_pem_enc: enc(c.key_pem)?,
                // 归属照抄远端而不是填本机:自动续期只由归属设备负责,
                // 落地时改写成本机会让两台设备同时续期,烧掉 CA 的签发配额。
                owner_device_id: c.meta.owner_device_id,
                created_at: c.meta.created_at,
            })?;
        }
        "group" => {
            let name = payload["name"].as_str().unwrap_or_default();
            if !name.is_empty() {
                db.group_by_name_or_create(name)?;
            }
        }
        "settings" => {
            db.kv_set("settings", &payload.to_string())?;
        }
        other => return Err(AppError(format!("未知实体类型: {other}"))),
    }
    Ok(())
}

/// 本地全量终态 → 压实快照(每实体一条,保留原 lamport/device 供 LWW 幂等合并)
fn build_snapshot(
    db: &Db,
    vault: &Vault,
    cfg: &SyncConfig,
    flags: &crate::features::Features,
) -> Result<Snapshot> {
    build_snapshot_in(db, vault, cfg, flags, crate::db::PERSONAL)
}

pub(crate) fn build_snapshot_in(
    db: &Db,
    vault: &Vault,
    cfg: &SyncConfig,
    flags: &crate::features::Features,
    space: &str,
) -> Result<Snapshot> {
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
    let hosts = db.list_hosts()?;
    let snippets = db.list_snippets()?;
    let forwards = db.list_forwards()?;
    let groups = db.list_groups()?;
    let mut entries = Vec::new();
    for (entity, entity_id, lamport, device_id, op) in db.list_sync_versions_in(space)? {
        if !scope_allows(cfg, flags, &entity) {
            continue;
        }
        let payload = if op == "put" {
            let p: Option<serde_json::Value> = match entity.as_str() {
                "host" => match hosts.iter().find(|h| h.id == entity_id) {
                    Some(h) => Some(serde_json::from_str(&db.host_payload(h)?)?),
                    None => None,
                },
                "snippet" => snippets
                    .iter()
                    .find(|s| s.id == entity_id)
                    .map(serde_json::to_value)
                    .transpose()?,
                "forward" => forwards
                    .iter()
                    .find(|f| f.id == entity_id)
                    .map(serde_json::to_value)
                    .transpose()?,
                "key" => match db.key_payload(&entity_id) {
                    Ok(s) => {
                        let mut v: serde_json::Value = serde_json::from_str(&s)?;
                        key_payload_plaintext(vault, &mut v)?;
                        Some(v)
                    }
                    Err(_) => None,
                },
                "cert" => match db.cert_payload(&entity_id) {
                    Ok(s) => {
                        let mut v: serde_json::Value = serde_json::from_str(&s)?;
                        cert_payload_plaintext(vault, &mut v)?;
                        Some(v)
                    }
                    Err(_) => None,
                },
                // 分组的 entity_id 即分组名
                "group" => groups
                    .iter()
                    .find(|g| g.name == entity_id)
                    .map(|g| serde_json::json!({ "name": g.name })),
                "settings" => db.kv_get("settings")?.map(|s| serde_json::from_str(&s)).transpose()?,
                _ => None,
            };
            match p {
                Some(v) => Some(v),
                None => continue, // 版本表有记录但实体已不在(不一致),跳过
            }
        } else {
            None
        };
        entries.push(WireOp {
            entity,
            entity_id,
            op,
            payload,
            lamport,
            device_id,
            created_at: now.clone(),
        });
    }
    // 按 lamport 升序:快照重放必须保持因果序,否则「删分组」可能早于「主机迁出该组」
    // 被应用,导致删除被空组判定拦下而残留。
    entries.sort_by_key(|e| e.lamport);
    Ok(Snapshot { lamport: db.lamport_now()?, entries })
}

/// 拉取并应用最新快照(新设备快速引导;老设备补上被压实掉的历史)
async fn pull_snapshot(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    cipher: &XChaCha20Poly1305,
    cfg: &SyncConfig,
    flags: &crate::features::Features,
    prefix: &str,
) -> Result<()> {
    let snap_prefix = format!("{prefix}/snapshot/");
    let Ok(objs) = store.list(&snap_prefix).await else { return Ok(()) };
    let mut best: Option<(i64, String)> = None;
    for obj in objs {
        let Some(rest) = obj.key.strip_prefix(&snap_prefix) else { continue };
        let Ok(lamport) = rest.trim_end_matches(".bin").parse::<i64>() else { continue };
        if best.as_ref().map(|(l, _)| lamport > *l).unwrap_or(true) {
            best = Some((lamport, obj.key.clone()));
        }
    }
    let Some((lamport, key)) = best else { return Ok(()) };
    let seen: i64 = db.kv_get(KV_SNAP_SEEN)?.and_then(|v| v.parse().ok()).unwrap_or(0);
    if lamport <= seen {
        return Ok(());
    }
    let (bytes, _) = store
        .get(&key)
        .await
        .map_err(|e| AppError(format!("下载快照失败: {e}")))?
        .ok_or_else(|| AppError("下载快照失败: 对象已不存在".into()))?;
    let plain = unseal(cipher, &bytes, &key)?;
    let mut snap: Snapshot = serde_json::from_slice(&plain)?;
    snap.entries.sort_by_key(|e| e.lamport); // 兼容旧版未排序的快照
    for wire in &snap.entries {
        if !scope_allows(cfg, flags, &wire.entity) {
            continue;
        }
        if let Err(e) = precheck_wire(wire) {
            // 不记版本:这条下次(下个快照/重推的 oplog)还能重试
            eprintln!("[sync] 跳过快照里的损坏条目 {}/{}: {e}", wire.entity, wire.entity_id);
            continue;
        }
        if db.space_conflict(crate::db::PERSONAL, &wire.entity, &wire.entity_id)? {
            continue;
        }
        if db.version_accept_remote(
            &wire.entity,
            &wire.entity_id,
            wire.lamport,
            &wire.device_id,
            &wire.op,
        )? {
            apply_wire(db, vault, wire)?;
        }
    }
    db.kv_set(KV_SNAP_SEEN, &lamport.to_string())?;
    Ok(())
}

/// 压实:把「早于阈值且本机已应用」的 oplog 对象并入快照后删除;仅保留最新快照
async fn maybe_compact(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    cipher: &XChaCha20Poly1305,
    cfg: &SyncConfig,
    flags: &crate::features::Features,
    prefix: &str,
    me: &str,
    objects: Vec<(String, i64, String, String)>,
    max_age_secs: i64,
) -> Result<()> {
    let cutoff = chrono::Utc::now() - chrono::Duration::seconds(max_age_secs);
    let pushed: i64 = db.kv_get(KV_PUSHED)?.and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut candidates = Vec::new();
    for (dev, seq, key, last_modified) in objects {
        let covered = if dev == me { seq <= pushed } else { seq <= db.cursor_get(&dev)? };
        if !covered {
            continue;
        }
        let Ok(t) = chrono::DateTime::parse_from_rfc3339(&last_modified) else { continue };
        if t.with_timezone(&chrono::Utc) < cutoff {
            candidates.push(key);
        }
    }
    if candidates.is_empty() {
        return Ok(());
    }
    let snapshot = build_snapshot(db, vault, cfg, flags)?;
    let snap_key = format!("{prefix}/snapshot/{:020}.bin", snapshot.lamport);
    let blob = seal(cipher, &serde_json::to_vec(&snapshot)?, &snap_key)?;
    store
        .put(&snap_key, blob, PutCond::None)
        .await
        .map_err(|e| AppError(format!("上传快照失败: {e}")))?;
    for key in &candidates {
        let _ = store.delete(key).await;
    }
    // 只保留最新快照(按零填充文件名字典序比较)
    if let Ok(objs) = store.list(&format!("{prefix}/snapshot/")).await {
        for obj in objs {
            if obj.key.as_str() < snap_key.as_str() {
                let _ = store.delete(&obj.key).await;
            }
        }
    }
    db.kv_set(KV_SNAP_SEEN, &snapshot.lamport.to_string())?;
    Ok(())
}

pub async fn sync_now(app: AppHandle, db: Arc<Db>, vault: Arc<Vault>) -> Result<()> {
    let emit = |syncing: bool| {
        let mut status = get_status(&db).unwrap_or(SyncStatus {
            configured: true,
            syncing,
            last_sync_at: None,
            device_id: db.device_id(),
            devices: vec![],
        });
        status.syncing = syncing;
        let _ = app.emit("sync://state", status);
    };
    emit(true);
    let result = sync_once(&db, &vault).await;
    if result.is_ok() {
        db.kv_set(KV_LAST, &chrono::Local::now().format("%H:%M").to_string())?;
    }
    emit(false);
    result
}

const KV_DEVICE_NAME: &str = "sync_device_name";
const KV_DEVICE_KIND: &str = "sync_device_kind";
const DEVICE_KINDS: [&str; 4] = ["laptop", "desktop", "phone", "tablet"];
const DEVICE_NAME_MAX: usize = 40;

/// 设备清单里显示的名字与类型。名字:用户设置的优先,否则主机名(iOS 16+ 读不到用户起的
/// 设备名,只能让用户自己填);类型:用户设置的优先,否则按平台(移动端 phone,桌面 laptop)。
pub fn device_label(db: &Db) -> (String, String) {
    let name = db
        .kv_get(KV_DEVICE_NAME)
        .ok()
        .flatten()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| whoami::fallible::hostname().unwrap_or_else(|_| "此设备".into()));
    let kind = db
        .kv_get(KV_DEVICE_KIND)
        .ok()
        .flatten()
        .filter(|k| DEVICE_KINDS.contains(&k.as_str()))
        .unwrap_or_else(|| if cfg!(mobile) { "phone" } else { "laptop" }.into());
    (name, kind)
}

/// 设置设备名 / 类型;传 None 表示不改。名字去首尾空白、截到 40 字,空串表示恢复默认。
pub fn set_device_label(db: &Db, name: Option<&str>, kind: Option<&str>) -> Result<()> {
    if let Some(k) = kind {
        if !DEVICE_KINDS.contains(&k) {
            return Err(AppError(format!("不认识的设备类型: {k}")));
        }
    }
    if let Some(n) = name {
        let n: String = n.trim().chars().take(DEVICE_NAME_MAX).collect();
        db.kv_set(KV_DEVICE_NAME, &n)?;
    }
    if let Some(k) = kind {
        db.kv_set(KV_DEVICE_KIND, k)?;
    }
    Ok(())
}

/// 一次 `sync_space` 的可调参数
#[derive(Debug, Clone)]
pub struct SyncOpts {
    /// 压实阈值(秒):早于它且本机已应用的 oplog 并入快照
    pub compact_max_age_secs: i64,
    /// 存储不支持条件写时,manifest 是否允许降级为无条件覆盖。
    /// 个人空间允许(兼容老存储);团队空间必须禁止(设计文档「团队 manifest 禁止降级」)。
    pub allow_unconditional_manifest: bool,
    /// 是否确保并同步身份密钥(团队空间的前提;受平台 team_vault 开关控制)
    pub identity: bool,
}

impl SyncOpts {
    pub fn personal() -> Self {
        SyncOpts {
            compact_max_age_secs: compact_max_age_secs(),
            allow_unconditional_manifest: true,
            identity: false,
        }
    }
}

/// 无 UI 依赖的一次完整推拉(集成测试亦复用)
pub async fn sync_once(db: &Db, vault: &Vault) -> Result<()> {
    let (bucket, _cfg, prefix) = open_bucket(db, vault).await?;
    let store = store_from(bucket)?;
    let team_vault = crate::features::cached(db).team_vault;
    let opts = SyncOpts { identity: team_vault, ..SyncOpts::personal() };
    sync_space(db, vault, &store, &prefix, &opts).await?;
    if team_vault {
        // 团队同步失败不让个人同步失败:错误按团队记下,由团队页展示
        let errors = match sync_teams_once(db, vault).await {
            Ok(errs) => errs,
            Err(e) => vec![(String::new(), e.to_string())],
        };
        db.kv_set(KV_TEAM_ERRORS, &serde_json::to_string(&errors)?)?;
    }
    Ok(())
}

/// 上次团队同步的错误:`[(tid, 错误)]`,tid 为空表示整体失败(如平台不可达)
pub const KV_TEAM_ERRORS: &str = "team_sync_errors";
const KV_IDENTITY_PUBLISHED: &str = "team_identity_published";

// ---------------------------------------------------------------- 团队空间命令

fn team_me(db: &Db, vault: &Vault) -> Result<(String, crate::team_crypto::Identity)> {
    if !crate::features::cached(db).team_vault {
        return Err(AppError("管理员未开启团队空间".into()));
    }
    let account = crate::account::current(db)?.ok_or_else(|| AppError("LOGIN_REQUIRED: 请先登录账户".into()))?;
    let id = crate::identity::local(db, vault)?
        .ok_or_else(|| AppError("还没有身份密钥 —— 先完成一次云同步".into()))?;
    Ok((account.id, id))
}

async fn team_store(platform: &crate::team_platform::HttpPlatform<'_>, tid: &str) -> Result<impl ObjectStore> {
    store_from(bucket_from(&platform.credentials(tid).await?)?)
}

pub async fn team_create(db: &Db, vault: &Vault, name: &str) -> Result<crate::db::TeamRow> {
    use crate::team_sync::TeamPlatform;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 40 {
        return Err(AppError("团队名称需为 1–40 个字".into()));
    }
    let (uid, id) = team_me(db, vault)?;
    let platform = crate::team_platform::HttpPlatform::new(db, vault);
    let tid = platform.create_team(name).await?;
    let store = team_store(&platform, &tid).await?;
    let me = crate::team_sync::Me { uid: &uid, id: &id };
    crate::team_sync::init_team(db, vault, &store, &me, &tid, name).await?;
    db.get_team(&tid)?.ok_or_else(|| AppError("团队建好后本机读不到".into()))
}

fn parse_role(role: &str) -> Result<crate::team_crypto::Role> {
    use crate::team_crypto::Role;
    Ok(match role {
        "admin" => Role::Admin,
        "member" => Role::Member,
        "readonly" => Role::Readonly,
        _ => return Err(AppError(format!("未知角色: {role}"))),
    })
}

pub async fn team_roster(db: &Db, vault: &Vault, tid: &str) -> Result<Vec<crate::team_sync::RosterEntry>> {
    let (uid, id) = team_me(db, vault)?;
    let platform = crate::team_platform::HttpPlatform::new(db, vault);
    let store = team_store(&platform, tid).await?;
    let me = crate::team_sync::Me { uid: &uid, id: &id };
    crate::team_sync::roster(db, vault, &store, &platform, &me, tid).await
}

pub async fn team_confirm_member(db: &Db, vault: &Vault, tid: &str, uid: &str, role: &str) -> Result<()> {
    let role = parse_role(role)?;
    let (me_uid, id) = team_me(db, vault)?;
    let platform = crate::team_platform::HttpPlatform::new(db, vault);
    let store = team_store(&platform, tid).await?;
    let me = crate::team_sync::Me { uid: &me_uid, id: &id };
    crate::team_sync::confirm_member(db, vault, &store, &platform, &me, tid, uid, role).await
}

pub async fn team_invite(db: &Db, vault: &Vault, tid: &str, role: &str) -> Result<String> {
    let role = parse_role(role)?;
    let (uid, id) = team_me(db, vault)?;
    let platform = crate::team_platform::HttpPlatform::new(db, vault);
    let store = team_store(&platform, tid).await?;
    let me = crate::team_sync::Me { uid: &uid, id: &id };
    crate::team_sync::create_invite(db, vault, &store, &platform, &me, tid, role).await
}

pub async fn team_remove_member(db: &Db, vault: &Vault, tid: &str, uid: &str) -> Result<()> {
    let (me_uid, id) = team_me(db, vault)?;
    let platform = crate::team_platform::HttpPlatform::new(db, vault);
    let store = team_store(&platform, tid).await?;
    let me = crate::team_sync::Me { uid: &me_uid, id: &id };
    crate::team_sync::remove_member(db, vault, &store, &platform, &me, tid, uid, &Default::default()).await
}

pub async fn team_join(db: &Db, vault: &Vault, link: &str) -> Result<crate::db::TeamRow> {
    let (uid, id) = team_me(db, vault)?;
    let platform = crate::team_platform::HttpPlatform::new(db, vault);
    let me = crate::team_sync::Me { uid: &uid, id: &id };
    crate::team_sync::join_team(db, &platform, &me, link).await
}

async fn sync_teams_once(db: &Db, vault: &Vault) -> Result<Vec<(String, String)>> {
    use crate::team_platform::HttpPlatform;
    use crate::team_sync::{sync_teams, Me, PlatformIdentity, TeamOpts};
    let Some(account) = crate::account::current(db)? else { return Ok(vec![]) };
    // 身份密钥由刚才的个人同步确保;没有就是还没走到那一步
    let Some(id) = crate::identity::local(db, vault)? else { return Ok(vec![]) };
    let platform = HttpPlatform::new(db, vault);
    let published = PlatformIdentity::of(&account.id, &id);
    if db.kv_get(KV_IDENTITY_PUBLISHED)?.as_deref() != Some(published.fp.as_str()) {
        platform.publish_identity(&published).await?;
        db.kv_set(KV_IDENTITY_PUBLISHED, &published.fp)?;
    }
    let teams = platform.list_teams().await?;
    let me = Me { uid: &account.id, id: &id };
    let open = |tid: String| {
        let platform = &platform;
        async move { store_from(bucket_from(&platform.credentials(&tid).await?)?) }
    };
    Ok(sync_teams(db, vault, &platform, &me, &teams, open, &TeamOpts::default()).await)
}

/// 在一个空间(对象前缀)上做一次完整推拉。存储经 `ObjectStore` 抽象,测试可换成 `MemStore`。
pub async fn sync_space(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    prefix: &str,
    opts: &SyncOpts,
) -> Result<()> {
    let cfg = get_config(db)?;
    let cipher = master_cipher(db, vault)?;
    let me = db.device_id();
    let flags = crate::features::cached(db);

    // 平台 key_sync 开关重新放行(上次关→这次开)时,补发被跳过的密钥 put 条目 ——
    // 否则关闭期间 push 循环跳过的那些 oplog 条目,KV_PUSHED 已无条件前移,永远补不回来。
    // 首次(kv 为空)不补发;每次都把这次的生效值写回,供下次比对。
    let prev_key_sync = db.kv_get(KV_FLAG_KEY_SYNC)?;
    if prev_key_sync.as_deref() == Some("0") && flags.key_sync {
        if cfg.scopes.keys {
            backfill_keys(db)?;
        }
        if cfg.scopes.certs {
            backfill_certs(db)?;
        }
    }
    db.kv_set(KV_FLAG_KEY_SYNC, if flags.key_sync { "1" } else { "0" })?;

    db.bootstrap_oplog()?;

    // ---- push:未推送的本地条目,逐条加密上传(append-only,幂等)----
    let pushed: i64 = db
        .kv_get(KV_PUSHED)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    for row in db.oplog_after(pushed)? {
        if scope_allows(&cfg, &flags, &row.entity) {
            let wire = to_wire(vault, &me, &row)?;
            let key = oplog_object_key(prefix, &me, row.seq);
            let blob = seal(&cipher, &serde_json::to_vec(&wire)?, &key)?;
            store
                .put(&key, blob, PutCond::None)
                .await
                .map_err(|e| AppError(format!("上传 {key} 失败: {e}")))?;
        }
        db.kv_set(KV_PUSHED, &row.seq.to_string())?;
    }

    // ---- manifest:设备清单(主密钥加密;If-Match 乐观锁,冲突重读重算)----
    let manifest_key = format!("{prefix}/manifest.json");
    let (host_name, device_kind) = device_label(db);
    let mut manifest_saved = false;
    for attempt in 0..3 {
        let (mut manifest, etag): (Manifest, Option<String>) =
            match store.get(&manifest_key).await {
                Ok(Some((bytes, etag))) => {
                    let m = unseal(&cipher, &bytes, &manifest_key)
                        .ok()
                        .and_then(|p| serde_json::from_slice(&p).ok())
                        // 兼容旧版明文 manifest(首次升级后即改写为密文)
                        .or_else(|| serde_json::from_slice(&bytes).ok())
                        .unwrap_or_default();
                    (m, etag)
                }
                _ => (Manifest::default(), None),
            };
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        manifest.devices.retain(|d| d.id != me);
        manifest.devices.push(SyncDevice {
            id: me.clone(),
            name: host_name.clone(),
            kind: device_kind.clone(),
            last_seen_at: now.clone(),
            current: false,
        });
        manifest.updated_at = now;
        let blob = seal(&cipher, &serde_json::to_vec(&manifest)?, &manifest_key)?;
        // If-Match 已有版本 / If-None-Match 首建,防并发写相互覆盖
        let cond = match &etag {
            Some(tag) => PutCond::IfMatch(tag.clone()),
            None => PutCond::IfNoneMatch,
        };
        match store.put(&manifest_key, blob.clone(), cond).await {
            Ok(_) => {
                db.kv_set("sync_manifest", &serde_json::to_string(&manifest)?)?;
                manifest_saved = true;
                break;
            }
            Err(StoreError::Precondition) if attempt < 2 => {
                continue; // 并发写冲突:重读重算
            }
            Err(StoreError::Unsupported) if !opts.allow_unconditional_manifest => {
                return Err(AppError("存储不支持条件写,此空间不允许降级覆盖 manifest".into()));
            }
            Err(StoreError::Unsupported) => {
                // 存储不支持条件写:降级为无条件覆盖
                store
                    .put(&manifest_key, blob, PutCond::None)
                    .await
                    .map_err(|e| AppError(format!("上传 manifest 失败: {e}")))?;
                db.kv_set("sync_manifest", &serde_json::to_string(&manifest)?)?;
                manifest_saved = true;
                break;
            }
            Err(e) => return Err(AppError(format!("上传 manifest 失败: {e}"))),
        }
    }
    if !manifest_saved {
        return Err(AppError("manifest 并发冲突重试仍失败".into()));
    }

    // ---- 身份密钥:随个人空间同步(团队空间的前提)----
    if opts.identity {
        crate::identity::ensure(db, vault, store, prefix, &cipher).await?;
        // 团队信任锚点随个人空间走;失败只影响团队同步,不让个人同步失败
        if let Err(e) = crate::team_sync::sync_anchors(db, store, prefix, &cipher).await {
            eprintln!("[team] 同步信任锚点失败: {e}");
        }
    }

    // ---- 快照引导:先应用最新压实快照(新设备快速引导 / 补齐被压实历史)----
    pull_snapshot(db, vault, store, &cipher, &cfg, &flags, prefix).await?;

    // ---- pull:其他设备前缀,按游标增量下载并 LWW 合并 ----
    let list_prefix = format!("{prefix}/oplog/");
    let listing = store
        .list(&list_prefix)
        .await
        .map_err(|e| AppError(format!("列举 oplog 失败: {e}")))?;
    // pending:(device, seq, object_key) 游标之后待应用;seen:全部对象(压实判定用)
    let mut pending: Vec<(String, i64, String)> = Vec::new();
    let mut seen_objects: Vec<(String, i64, String, String)> = Vec::new();
    for obj in listing {
        let Some(rest) = obj.key.strip_prefix(&list_prefix) else { continue };
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() != 2 {
            continue;
        }
        let dev = parts[0].to_string();
        let Ok(seq) = parts[1].trim_end_matches(".bin").parse::<i64>() else { continue };
        seen_objects.push((dev.clone(), seq, obj.key.clone(), obj.last_modified.clone()));
        if dev == me {
            continue;
        }
        if seq > db.cursor_get(&dev)? {
            pending.push((dev, seq, obj.key.clone()));
        }
    }
    // 同设备内按 seq 升序应用
    pending.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    for (dev, seq, key) in pending {
        let Some((bytes, _)) = store
            .get(&key)
            .await
            .map_err(|e| AppError(format!("下载 {key} 失败: {e}")))?
        else {
            continue; // 列举后被压实删除:下轮从快照补
        };
        match unseal(&cipher, &bytes, &key)
            .and_then(|plain| serde_json::from_slice::<WireOp>(&plain).map_err(Into::into))
        {
            Ok(wire) => {
                // 形状校验放在 version_accept_remote 之前:不过就 continue,
                // 既不记版本也不推游标,这条下轮还会被重新拉下来处理。
                if let Err(e) = precheck_wire(&wire) {
                    eprintln!("[sync] 跳过损坏条目 {key}: {e}");
                    continue;
                }
                // 空间隔离:该 id 在本地属于团队空间,个人流不得覆盖(重试也不会变好,游标照推)
                if db.space_conflict(crate::db::PERSONAL, &wire.entity, &wire.entity_id)? {
                    eprintln!("[sync] 拒收越界条目 {key}");
                } else if scope_allows(&cfg, &flags, &wire.entity)
                    && db.version_accept_remote(
                        &wire.entity,
                        &wire.entity_id,
                        wire.lamport,
                        &wire.device_id,
                        &wire.op,
                    )?
                {
                    apply_wire(db, vault, &wire)?;
                }
            }
            Err(e) => eprintln!("[sync] 跳过损坏条目 {key}: {e}"),
        }
        db.cursor_set(&dev, seq)?;
    }

    // ---- 录制:与 oplog 无关的独立推拉(受同步范围与平台开关双重约束)----
    sync_recordings(db, store, &cipher, &cfg, &flags, prefix).await?;

    // ---- 压实:早于阈值且已应用的条目并入快照后删除(文档 3.5)----
    maybe_compact(
        db, vault, store, &cipher, &cfg, &flags, prefix, &me, seen_objects, opts.compact_max_age_secs,
    )
    .await?;
    Ok(())
}

/// 录制文件同步:与 oplog 无关的独立推拉。
/// 推:本地 sync_enabled 且未上传过(kv rec_pushed_{id})的 .cast + .meta;
/// 拉:桶里有 .meta 而本地没有该 id 的,下载 .cast 到 data_dir/recordings/ 并入库。
async fn sync_recordings(
    db: &Db, store: &impl ObjectStore, cipher: &XChaCha20Poly1305, cfg: &SyncConfig,
    flags: &crate::features::Features, prefix: &str,
) -> Result<()> {
    if !cfg.scopes.recordings || !flags.recording_sync {
        return Ok(());
    }
    let dir = db.data_dir.join("recordings");
    std::fs::create_dir_all(&dir)?;
    let metas: std::collections::HashMap<String, (String, String, u64, String)> = db
        .list_recordings()?
        .into_iter()
        .map(|r| (r.id, (r.session_host, r.name, r.duration_ms, r.started_at)))
        .collect();
    for (id, path, on) in db.recording_paths()? {
        let mark = format!("rec_pushed_{id}");
        if !on || db.kv_get(&mark)?.is_some() { continue; }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let cast_key = format!("{prefix}/recordings/{id}.cast");
        let meta_key = format!("{prefix}/recordings/{id}.meta");
        let (host, name, dur, started) = metas.get(&id).cloned().unwrap_or_default();
        let meta = serde_json::json!({ "id": id, "sessionHost": host, "name": name, "durationMs": dur, "startedAt": started });
        store.put(&cast_key, seal(cipher, &bytes, &cast_key)?, PutCond::None).await
            .map_err(|e| AppError(format!("上传录制 {id} 失败: {e}")))?;
        store.put(&meta_key, seal(cipher, &serde_json::to_vec(&meta)?, &meta_key)?, PutCond::None).await
            .map_err(|e| AppError(format!("上传录制元数据 {id} 失败: {e}")))?;
        db.kv_set(&mark, "1")?;
    }
    let list_prefix = format!("{prefix}/recordings/");
    let listing = store.list(&list_prefix).await
        .map_err(|e| AppError(format!("列举录制失败: {e}")))?;
    {
        for obj in listing {
            let Some(id) = obj.key.strip_prefix(&list_prefix).and_then(|k| k.strip_suffix(".meta")) else { continue };
            // 防御性校验:白名单放行(字母数字/-/_),避免路径分隔符/上跳等字符
            // 让下面的 dir.join 逃逸出 recordings 目录
            if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') { continue; }
            if db.recording_exists(id)? { continue; }
            // 单条对象缺失/网络错误不该把整轮同步 Err 掉(否则后面的 maybe_compact 永远跑不到)
            let Ok(Some((meta_bytes, _))) = store.get(&obj.key).await else { continue };
            let Ok(meta) = unseal(cipher, &meta_bytes, &obj.key)
                .and_then(|p| serde_json::from_slice::<serde_json::Value>(&p).map_err(Into::into)) else { continue };
            let cast_key = format!("{list_prefix}{id}.cast");
            let Ok(Some((cast_bytes, _))) = store.get(&cast_key).await else { continue };
            let Ok(plain) = unseal(cipher, &cast_bytes, &cast_key) else { continue };
            let local = dir.join(format!("{id}.cast"));
            std::fs::write(&local, plain)?;
            db.insert_recording_with_id(
                id,
                meta["sessionHost"].as_str().unwrap_or("远端"),
                meta["name"].as_str().unwrap_or("云端录制"),
                &local.to_string_lossy(),
                meta["durationMs"].as_u64().unwrap_or(0),
                meta["startedAt"].as_str().unwrap_or(""),
            )?;
            db.kv_set(&format!("rec_pushed_{id}"), "1")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes(certs: bool, keys: bool) -> SyncScopes {
        SyncScopes { hosts: true, keys, snippets: true, settings: false, recordings: false, certs }
    }

    fn cfg_with(scopes: SyncScopes) -> SyncConfig {
        SyncConfig {
            endpoint: String::new(),
            bucket: String::new(),
            region: String::new(),
            access_key: String::new(),
            has_secret: false,
            has_master_key: true,
            scopes,
            secret_key: None,
            master_password: None,
        }
    }

    fn flags_with(key_sync: bool) -> crate::features::Features {
        let mut f = crate::features::Features::unknown();
        f.key_sync = key_sync;
        f
    }

    #[test]
    fn cert_scope_requires_both_local_toggle_and_platform_key_sync() {
        assert!(scope_allows(&cfg_with(scopes(true, true)), &flags_with(true), "cert"));
        assert!(!scope_allows(&cfg_with(scopes(false, true)), &flags_with(true), "cert"),
            "本地证书范围关闭时不应放行");
        assert!(!scope_allows(&cfg_with(scopes(true, true)), &flags_with(false), "cert"),
            "平台 key_sync 关闭时不应放行");
    }

    #[test]
    fn cert_scope_defaults_on_for_existing_configs() {
        // 存量配置的 JSON 里没有 certs 字段,反序列化后必须是 true
        let json = r#"{"hosts":true,"keys":true,"snippets":true,"settings":false,"recordings":false}"#;
        let s: SyncScopes = serde_json::from_str(json).unwrap();
        assert!(s.certs, "存量配置升级后证书范围应默认开,不能静默关闭");
    }

    #[test]
    fn cert_survives_device_key_round_trip() {
        use crate::db::CertRow;

        let dir_a = std::env::temp_dir().join("kite-sync-test/cert-a");
        let dir_b = std::env::temp_dir().join("kite-sync-test/cert-b");
        for d in [&dir_a, &dir_b] {
            let _ = std::fs::remove_dir_all(d);
            std::fs::create_dir_all(d).unwrap();
        }
        let db_a = Db::open(dir_a).unwrap();
        let db_b = Db::open(dir_b).unwrap();
        let v_a = Vault::with_device_key(&[7u8; 32], &db_a.data_dir);
        let v_b = Vault::with_device_key(&[9u8; 32], &db_b.data_dir);

        let acct = b"{\"kid\":\"acct-1\"}";
        let key_pem = "-----BEGIN PRIVATE KEY-----\nSECRET\n-----END-----\n";
        db_a.upsert_cert_raw(&CertRow {
            id: "c1".into(),
            domains: vec!["a.example.com".into()],
            challenge: "http-01".into(),
            ca: "letsencrypt".into(),
            host_id: "h1".into(),
            deploy_path: "/etc/ssl".into(),
            reload_cmd: "nginx -s reload".into(),
            not_after: 123,
            auto_renew: true,
            state: "active".into(),
            account_key_enc: Some(v_a.encrypt(acct).unwrap()),
            cert_pem: Some("LEAF".into()),
            chain_pem: Some("CHAIN".into()),
            key_pem_enc: Some(v_a.encrypt(key_pem.as_bytes()).unwrap()),
            owner_device_id: "dev-a".into(),
            created_at: "2026-09-20".into(),
        })
        .unwrap();

        // 出网:解 A 的设备密钥层
        let mut payload: serde_json::Value =
            serde_json::from_str(&db_a.cert_payload("c1").unwrap()).unwrap();
        cert_payload_plaintext(&v_a, &mut payload).unwrap();
        assert!(payload.get("keyPemDevEnc").is_none(), "出网后不应残留设备密钥层字段");
        assert_eq!(payload["keyPem"].as_str().unwrap(), key_pem);

        // 入网:B 用自己的设备密钥重新加密落库
        let wire = WireOp {
            entity: "cert".into(),
            entity_id: "c1".into(),
            op: "put".into(),
            payload: Some(payload),
            lamport: 1,
            device_id: "dev-a".into(),
            created_at: "2026-09-20".into(),
        };
        apply_wire(&db_b, &v_b, &wire).unwrap();

        let got = db_b.get_cert_full("c1").unwrap();
        assert_eq!(got.owner_device_id, "dev-a", "归属应跨设备保持");
        assert_eq!(got.cert_pem.as_deref(), Some("LEAF"));
        assert_eq!(v_b.decrypt_current(&got.key_pem_enc.unwrap()).unwrap(), key_pem.as_bytes(),
            "B 应能用自己的设备密钥解开私钥");
        assert_eq!(v_b.decrypt_current(&got.account_key_enc.unwrap()).unwrap(), acct,
            "B 应能用自己的设备密钥解开账户密钥");
    }

    /// 覆盖真实增量 push 路径:必须经过 to_wire,而不是手工构造 WireOp ——
    /// 这正是 cert_survives_device_key_round_trip 漏掉、导致 to_wire 缺口没暴露的那一环。
    #[test]
    fn cert_push_path_unwraps_device_key_layer() {
        use crate::db::CertRow;

        let dir_a = std::env::temp_dir().join("kite-sync-test/cert-push-a");
        let dir_b = std::env::temp_dir().join("kite-sync-test/cert-push-b");
        for d in [&dir_a, &dir_b] {
            let _ = std::fs::remove_dir_all(d);
            std::fs::create_dir_all(d).unwrap();
        }
        let db_a = Db::open(dir_a).unwrap();
        let db_b = Db::open(dir_b).unwrap();
        let v_a = Vault::with_device_key(&[11u8; 32], &db_a.data_dir);
        let v_b = Vault::with_device_key(&[13u8; 32], &db_b.data_dir);

        let acct = b"{\"kid\":\"acct-2\"}";
        let key_pem = "-----BEGIN PRIVATE KEY-----\nSECRET2\n-----END-----\n";
        // upsert_cert(非 _raw):真实业务写入路径,会顺带写一条 oplog put 条目
        db_a.upsert_cert(&CertRow {
            id: "c2".into(),
            domains: vec!["b.example.com".into()],
            challenge: "http-01".into(),
            ca: "letsencrypt".into(),
            host_id: "h1".into(),
            deploy_path: "/etc/ssl".into(),
            reload_cmd: "nginx -s reload".into(),
            not_after: 456,
            auto_renew: true,
            state: "active".into(),
            account_key_enc: Some(v_a.encrypt(acct).unwrap()),
            cert_pem: Some("LEAF2".into()),
            chain_pem: Some("CHAIN2".into()),
            key_pem_enc: Some(v_a.encrypt(key_pem.as_bytes()).unwrap()),
            owner_device_id: "dev-a".into(),
            created_at: "2026-09-20".into(),
        })
        .unwrap();

        let rows = db_a.oplog_after(0).unwrap();
        let row = rows.iter().find(|r| r.entity == "cert" && r.entity_id == "c2").unwrap();

        // 出网:真正走 to_wire,而不是手工构造 WireOp
        let wire = to_wire(&v_a, "dev-a", row).unwrap();
        let payload = wire.payload.as_ref().unwrap();
        assert!(payload.get("accountKeyDevEnc").is_none(), "push 出去的 payload 不应残留设备密钥层字段");
        assert!(payload.get("keyPemDevEnc").is_none(), "push 出去的 payload 不应残留设备密钥层字段");
        assert_eq!(payload["accountKey"].as_str().unwrap(), std::str::from_utf8(acct).unwrap());
        assert_eq!(payload["keyPem"].as_str().unwrap(), key_pem);

        // 入网:B 用自己的设备密钥重新加密落库
        apply_wire(&db_b, &v_b, &wire).unwrap();

        let got = db_b.get_cert_full("c2").unwrap();
        assert_eq!(got.owner_device_id, "dev-a", "归属应跨设备保持");
        assert_eq!(v_b.decrypt_current(&got.key_pem_enc.unwrap()).unwrap(), key_pem.as_bytes(),
            "B 应能用自己的设备密钥解开经 to_wire 推送的私钥");
        assert_eq!(v_b.decrypt_current(&got.account_key_enc.unwrap()).unwrap(), acct,
            "B 应能用自己的设备密钥解开经 to_wire 推送的账户密钥");
    }

    fn cert_wire_payload() -> serde_json::Value {
        serde_json::json!({
            "meta": {
                "id": "c9",
                "domains": ["c.example.com"],
                "challenge": "http-01",
                "ca": "letsencrypt",
                "hostId": "h1",
                "deployPath": "/etc/ssl",
                "reloadCmd": "nginx -s reload",
                "notAfter": 789,
                "autoRenew": false,
                "state": "pending",
                "ownerDeviceId": "dev-remote",
                "createdAt": "2026-09-20",
            },
            "certPem": "LEAF9",
            "chainPem": "CHAIN9",
            "accountKey": "ACCT9",
            "keyPem": "KEY9",
        })
    }

    fn cert_wire(payload: serde_json::Value) -> WireOp {
        WireOp {
            entity: "cert".into(),
            entity_id: "c9".into(),
            op: "put".into(),
            payload: Some(payload),
            lamport: 5,
            device_id: "dev-remote".into(),
            created_at: "2026-09-20".into(),
        }
    }

    /// payload 仍带 *DevEnc(源设备解层失败)时:跳过、**不写 sync_versions**,
    /// 这样下一轮同一条目还能被重新处理 —— 而不是记了版本后永久落不了地。
    #[test]
    fn cert_wire_with_residual_dev_enc_is_skipped_without_recording_version() {
        let dir = std::env::temp_dir().join("kite-sync-test/cert-guard");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(dir).unwrap();

        let mut payload = cert_wire_payload();
        payload.as_object_mut().unwrap().remove("accountKey");
        payload["accountKeyDevEnc"] = serde_json::Value::String("YWJj".into());
        let wire = cert_wire(payload);

        // 两处 pull 都是这个形状:precheck 不过 → continue,version_accept_remote 根本不调
        let err = precheck_wire(&wire).unwrap_err();
        assert!(err.to_string().contains("accountKeyDevEnc"), "错误应点名残留字段: {err}");
        if precheck_wire(&wire).is_ok() {
            db.version_accept_remote("cert", "c9", 5, "dev-remote", "put").unwrap();
        }

        assert!(
            !db.list_sync_versions().unwrap().iter().any(|(e, id, ..)| e == "cert" && id == "c9"),
            "被跳过的条目不得写入 sync_versions"
        );
        assert!(
            db.version_accept_remote("cert", "c9", 5, "dev-remote", "put").unwrap(),
            "没记版本 → 下一轮同一条目仍会被接受处理"
        );
    }

    /// meta 字段缺失不能静默回落默认值(notAfter=0 会让续期判定恒真、
    /// ownerDeviceId 空串会被本机认领走),必须由 serde 报错并让守卫拦下。
    #[test]
    fn cert_wire_with_missing_meta_field_is_rejected() {
        for field in ["notAfter", "ownerDeviceId", "state", "autoRenew", "domains"] {
            let mut payload = cert_wire_payload();
            payload["meta"].as_object_mut().unwrap().remove(field);
            assert!(
                precheck_wire(&cert_wire(payload)).is_err(),
                "meta 缺 {field} 时必须判为坏条目"
            );
        }
    }

    /// 权威键是 wire.entity_id:payload 里的 meta.id 与之不一致时以 entity_id 为准,
    /// 否则落下的行对后续针对 entity_id 的墓碑免疫,成为删不掉的孤儿。
    #[test]
    fn cert_row_id_comes_from_entity_id_not_payload_meta() {
        let dir = std::env::temp_dir().join("kite-sync-test/cert-id");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(dir).unwrap();
        let vault = Vault::with_device_key(&[17u8; 32], &db.data_dir);

        let mut payload = cert_wire_payload();
        payload["meta"]["id"] = serde_json::Value::String("骗人的-id".into());
        apply_wire(&db, &vault, &cert_wire(payload)).unwrap();

        let got = db.get_cert_full("c9").unwrap();
        assert_eq!(got.id, "c9", "落库主键应取 wire.entity_id");
        assert_eq!(got.owner_device_id, "dev-remote", "归属应照抄远端");
        assert_eq!(got.not_after, 789);
        assert!(!got.auto_renew);
        assert_eq!(got.state, "pending");
        assert!(db.get_cert_full("骗人的-id").is_err(), "不应按 payload 里的 id 另起一行");

        // 墓碑按 entity_id 删得掉
        db.delete_entity_raw("cert", "c9").unwrap();
        assert!(db.get_cert_full("c9").is_err());
    }
}

/// #94:同步存储抽象 —— MemStore 上跑真实的 sync_space,不需要 MinIO / 平台。
#[cfg(test)]
mod store_tests {
    use super::*;
    use crate::models::SnippetInput;
    use crate::sync_store::{MemStore, ObjectStore, PutCond, StoreError};

    const MK: [u8; 32] = [5u8; 32];

    fn device(name: &str, dev_key: u8) -> (Db, Vault) {
        let dir = std::env::temp_dir().join(format!("kite-store-test/{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(dir).unwrap();
        let v = Vault::with_device_key(&[dev_key; 32], &db.data_dir);
        db.kv_set(KV_MK, &b64().encode(v.encrypt(&MK).unwrap())).unwrap();
        (db, v)
    }

    #[test]
    fn team_apply_strips_vault_item() {
        let (db, v) = device("nw-team-apply", 7);
        let host = crate::models::Host {
            id: "h-team".into(), name: "web".into(), addr: "10.0.0.1".into(), port: 22, user: "root".into(),
            group_id: String::new(), tags: vec![], key_id: None, vault_item_id: Some("item-1".into()),
            last_connected_at: None, latency_ms: None, space: crate::db::PERSONAL.into(),
        };
        let wire = WireOp {
            entity: "host".into(), entity_id: host.id.clone(), op: "put".into(),
            payload: Some(serde_json::json!({ "host": host, "groupName": "g" })),
            lamport: 1, device_id: "other".into(), created_at: String::new(),
        };
        apply_wire_in(&db, &v, &wire, "team:t1").unwrap();
        let got = db.get_host("h-team").unwrap();
        assert_eq!(got.space, "team:t1");
        assert_eq!(got.vault_item_id, None);
        // 个人空间照常保留
        apply_wire_in(&db, &v, &WireOp { entity_id: "h-me".into(), payload: Some(serde_json::json!({ "host": crate::models::Host { id: "h-me".into(), ..host }, "groupName": "g" })), ..wire }, crate::db::PERSONAL).unwrap();
        assert_eq!(db.get_host("h-me").unwrap().vault_item_id.as_deref(), Some("item-1"));
    }

    fn snip(db: &Db, name: &str, cmd: &str) -> String {
        db.save_snippet(SnippetInput { id: None, name: name.into(), command: cmd.into(), tags: None })
            .unwrap()
            .id
    }

    fn names(db: &Db) -> Vec<String> {
        let mut v: Vec<String> = db.list_snippets().unwrap().into_iter().map(|s| s.command).collect();
        v.sort();
        v
    }

    fn opts() -> SyncOpts {
        SyncOpts::personal()
    }

    #[tokio::test]
    async fn 个人流不能覆盖团队实体() {
        let store = MemStore::new();
        let (a, va) = device("iso-p-a", 1);
        let (b, vb) = device("iso-p-b", 2);
        b.upsert_team(&crate::db::TeamRow {
            tid: "t1".into(), name: "x".into(), role: "member".into(), ver: 1,
            status: "active".into(), export_policy: "allow".into(),
        })
        .unwrap();
        let tid_snip = snip(&b, "团队", "团队命令");
        let team_id = b.move_entity("snippet", &tid_snip, "team:t1").unwrap();
        // A 的个人流里出现同 id 的条目(另一台设备被改过 / 撞 id)
        a.oplog_append("snippet", &team_id, "put",
            Some(format!(r#"{{"id":"{team_id}","name":"x","command":"覆盖","tags":[],"useCount":0,"updatedAt":"x"}}"#)))
            .unwrap();
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        sync_space(&b, &vb, &store, "users/u1", &opts()).await.unwrap();
        let s = b.list_snippets().unwrap().into_iter().find(|s| s.id == team_id).unwrap();
        assert_eq!((s.command.as_str(), s.space.as_str()), ("团队命令", "team:t1"));
    }

    #[test]
    fn 所属空间不随_payload_出网() {
        let (db, v) = device("strip", 1);
        db.upsert_team(&crate::db::TeamRow {
            tid: "t1".into(), name: "x".into(), role: "member".into(), ver: 1,
            status: "active".into(), export_policy: "allow".into(),
        })
        .unwrap();
        let h = db
            .save_host(crate::models::HostInput {
                id: None, name: "web".into(), addr: Some("h".into()), port: None, user: None,
                group_id: None, tags: None, key_id: None, vault_item_id: None,
            })
            .unwrap();
        let new = db.move_entity("host", &h.id, "team:t1").unwrap();
        let row = db.oplog_after_in("team:t1", 0).unwrap().into_iter().find(|r| r.entity_id == new).unwrap();
        assert!(row.payload.as_deref().unwrap().contains("team:t1"), "本地 payload 带 space(前提)");
        let wire = to_wire(&v, "dev", &row).unwrap();
        assert!(!serde_json::to_string(&wire).unwrap().contains("team:t1"));
        let s = snip(&db, "x", "x");
        let srow = db.oplog_after(0).unwrap().into_iter().find(|r| r.entity_id == s).unwrap();
        assert!(serde_json::to_value(to_wire(&v, "dev", &srow).unwrap().payload).unwrap().get("space").is_none());
    }

    #[tokio::test]
    async fn 团队空间的变更不进个人同步() {
        let store = MemStore::new();
        let (a, va) = device("space-a", 1);
        let (b, vb) = device("space-b", 2);
        snip(&a, "查磁盘", "df -h");
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        let before = store.keys();
        a.oplog_append_in("team:t1", "snippet", "ts1", "put",
            Some(r#"{"id":"ts1","name":"团队","command":"uptime","tags":[],"useCount":0,"updatedAt":"x"}"#.into()))
            .unwrap();
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        let after: Vec<String> = store.keys().into_iter().filter(|k| !k.ends_with("manifest.json")).collect();
        let before: Vec<String> = before.into_iter().filter(|k| !k.ends_with("manifest.json")).collect();
        assert_eq!(after, before, "团队条目不得作为个人 oplog 推送");
        sync_space(&b, &vb, &store, "users/u1", &opts()).await.unwrap();
        assert_eq!(names(&b), vec!["df -h"]);
    }

    #[tokio::test]
    async fn memstore_两台设备互相同步() {
        let store = MemStore::new();
        let (a, va) = device("two-a", 1);
        let (b, vb) = device("two-b", 2);
        let id = snip(&a, "查磁盘", "df -h");
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        sync_space(&b, &vb, &store, "users/u1", &opts()).await.unwrap();
        assert_eq!(names(&b), vec!["df -h"]);

        // B 改,A 拉到
        b.save_snippet(SnippetInput { id: Some(id.clone()), name: "查磁盘".into(), command: "df -hT".into(), tags: None })
            .unwrap();
        snip(&b, "负载", "uptime");
        sync_space(&b, &vb, &store, "users/u1", &opts()).await.unwrap();
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        assert_eq!(names(&a), vec!["df -hT", "uptime"]);

        // 删除也同步
        a.delete_snippet(&id).unwrap();
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        sync_space(&b, &vb, &store, "users/u1", &opts()).await.unwrap();
        assert_eq!(names(&b), vec!["uptime"]);

        // 桶里的对象都在前缀下,且是密文
        for k in store.keys() {
            assert!(k.starts_with("users/u1/"), "{k}");
            assert!(!String::from_utf8_lossy(&store.raw(&k).unwrap()).contains("uptime"), "{k} 不应是明文");
        }
        // manifest 里两台设备
        let m: Manifest = serde_json::from_str(&a.kv_get("sync_manifest").unwrap().unwrap()).unwrap();
        assert_eq!(m.devices.len(), 2);
    }

    #[tokio::test]
    async fn memstore_前缀隔离() {
        let store = MemStore::new();
        let (a, va) = device("iso-a", 1);
        let (b, vb) = device("iso-b", 2);
        snip(&a, "x", "whoami");
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        sync_space(&b, &vb, &store, "users/u2", &opts()).await.unwrap();
        assert!(names(&b).is_empty(), "别的前缀的数据不应被拉到");
    }

    #[tokio::test]
    async fn memstore_压实后新设备从快照引导() {
        let store = MemStore::new();
        let (a, va) = device("snap-a", 1);
        snip(&a, "x", "free -m");
        snip(&a, "y", "ss -lnt");
        let compact_now = SyncOpts { compact_max_age_secs: -1, ..SyncOpts::personal() };
        // 第一轮 push,第二轮把已推送的对象并入快照并删除
        sync_space(&a, &va, &store, "users/u1", &compact_now).await.unwrap();
        sync_space(&a, &va, &store, "users/u1", &compact_now).await.unwrap();
        let keys = store.keys();
        assert!(keys.iter().any(|k| k.starts_with("users/u1/snapshot/")), "{keys:?}");
        assert!(!keys.iter().any(|k| k.starts_with("users/u1/oplog/")), "oplog 应已压实删除:{keys:?}");

        let (c, vc) = device("snap-c", 3);
        sync_space(&c, &vc, &store, "users/u1", &opts()).await.unwrap();
        assert_eq!(names(&c), vec!["free -m", "ss -lnt"]);
    }

    #[tokio::test]
    async fn memstore_条件写语义() {
        let s = MemStore::new();
        s.put("k", b"1".to_vec(), PutCond::IfNoneMatch).await.unwrap();
        assert!(matches!(s.put("k", b"2".to_vec(), PutCond::IfNoneMatch).await, Err(StoreError::Precondition)));
        let (_, etag) = s.get("k").await.unwrap().unwrap();
        let etag = etag.unwrap();
        assert!(matches!(s.put("k", b"2".to_vec(), PutCond::IfMatch("\"nope\"".into())).await, Err(StoreError::Precondition)));
        s.put("k", b"2".to_vec(), PutCond::IfMatch(etag.clone())).await.unwrap();
        assert!(matches!(s.put("k", b"3".to_vec(), PutCond::IfMatch(etag)).await, Err(StoreError::Precondition)), "旧 etag 应失效");
        assert_eq!(s.get("k").await.unwrap().unwrap().0, b"2");
        assert!(s.get("missing").await.unwrap().is_none());
        s.delete("k").await.unwrap();
        assert!(s.get("k").await.unwrap().is_none());
        assert_eq!(s.list("").await.unwrap().len(), 0);
        s.put("a/x", b"1".to_vec(), PutCond::None).await.unwrap();
        s.put("b/y", b"1".to_vec(), PutCond::None).await.unwrap();
        let l = s.list("a/").await.unwrap();
        assert_eq!(l.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(), vec!["a/x"]);
    }

    #[tokio::test]
    async fn 存储不支持条件写时个人空间降级为覆盖() {
        let store = MemStore::new();
        store.set_conditional_unsupported(true);
        let (a, va) = device("nocond-a", 1);
        snip(&a, "x", "id");
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        assert!(store.raw("users/u1/manifest.json").is_some());
    }

    #[tokio::test]
    async fn 禁止降级时不支持条件写直接报错() {
        let store = MemStore::new();
        store.set_conditional_unsupported(true);
        let (a, va) = device("strict-a", 1);
        let strict = SyncOpts { allow_unconditional_manifest: false, ..SyncOpts::personal() };
        let err = sync_space(&a, &va, &store, "teams/t1", &strict).await.unwrap_err();
        assert!(err.to_string().contains("条件写"), "{err}");
        assert!(store.raw("teams/t1/manifest.json").is_none());
    }

    #[tokio::test]
    async fn manifest_并发冲突时重读重算() {
        let store = MemStore::new();
        let (a, va) = device("race-a", 1);
        let (b, vb) = device("race-b", 2);
        sync_space(&b, &vb, &store, "users/u1", &opts()).await.unwrap();
        // A 读到 manifest 之后、写回之前,B 又写了一次:A 的 If-Match 失败,重读后两台设备都在
        store.fail_next_conditional_put();
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        let blob = store.raw("users/u1/manifest.json").unwrap();
        let m: Manifest = serde_json::from_slice(
            &unseal(&master_cipher(&a, &va).unwrap(), &blob, "users/u1/manifest.json").unwrap(),
        )
        .unwrap();
        assert_eq!(m.devices.len(), 2);
    }

    fn my_device(db: &Db) -> SyncDevice {
        let m: Manifest = serde_json::from_str(&db.kv_get("sync_manifest").unwrap().unwrap()).unwrap();
        m.devices.into_iter().find(|d| d.id == db.device_id()).unwrap()
    }

    #[tokio::test]
    async fn manifest_用用户设置的设备名与类型() {
        let store = MemStore::new();
        let (a, va) = device("label-a", 1);
        set_device_label(&a, Some("  我的 iPad  "), Some("tablet")).unwrap();
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        let d = my_device(&a);
        assert_eq!((d.name.as_str(), d.kind.as_str()), ("我的 iPad", "tablet"));

        // 清空名字回到主机名;不认识的类型被拒
        set_device_label(&a, Some(""), None).unwrap();
        assert!(set_device_label(&a, None, Some("toaster")).is_err());
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        let d = my_device(&a);
        assert_eq!(d.kind, "tablet", "没传类型时保留原值");
        assert_eq!(d.name, whoami::fallible::hostname().unwrap_or_else(|_| "此设备".into()));
    }

    #[tokio::test]
    async fn 默认设备类型按平台() {
        let store = MemStore::new();
        let (a, va) = device("label-default", 1);
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        assert_eq!(my_device(&a).kind, if cfg!(mobile) { "phone" } else { "laptop" });
        // 库里存了不认识的值(旧版本 / 手改)时也回到默认
        a.kv_set(KV_DEVICE_KIND, "toaster").unwrap();
        assert_eq!(device_label(&a).1, if cfg!(mobile) { "phone" } else { "laptop" });
    }

    #[tokio::test]
    async fn 改名后状态里本机立即显示新名字() {
        let store = MemStore::new();
        let (a, va) = device("label-status", 1);
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        set_device_label(&a, Some("值班手机"), Some("phone")).unwrap();
        let st = get_status(&a).unwrap();
        let me = st.devices.iter().find(|d| d.current).unwrap();
        assert_eq!((me.name.as_str(), me.kind.as_str()), ("值班手机", "phone"), "不必等下次同步");
    }

    #[test]
    fn 设备名过长截断() {
        let (a, _) = device("label-long", 1);
        set_device_label(&a, Some(&"名".repeat(100)), None).unwrap();
        assert_eq!(device_label(&a).0.chars().count(), 40);
    }

    // ---- #97 身份密钥 ----

    fn with_identity() -> SyncOpts {
        SyncOpts { identity: true, ..SyncOpts::personal() }
    }

    fn fp_of(db: &Db, v: &Vault) -> String {
        let id = crate::identity::local(db, v).unwrap().expect("应已有身份");
        crate::team_crypto::hex(&crate::team_crypto::fingerprint(&id.public()))
    }

    #[tokio::test]
    async fn 团队信任锚点随个人同步到同账户的其他设备() {
        let store = MemStore::new();
        let (a, va) = device("anchor-a", 1);
        let (b, vb) = device("anchor-b", 2);
        a.kv_set("team_admin_hint_t9", "0123456789abcdef0123").unwrap();
        sync_space(&a, &va, &store, "users/u1", &with_identity()).await.unwrap();
        sync_space(&b, &vb, &store, "users/u1", &with_identity()).await.unwrap();
        assert_eq!(b.kv_get("team_admin_hint_t9").unwrap().as_deref(), Some("0123456789abcdef0123"));
        // 关闭团队空间时不碰锚点
        let (c, vc) = device("anchor-c", 3);
        sync_space(&c, &vc, &store, "users/u1", &SyncOpts::personal()).await.unwrap();
        assert!(c.kv_get("team_admin_hint_t9").unwrap().is_none());
    }

    #[tokio::test]
    async fn 身份_同账户两台设备同一指纹() {
        let store = MemStore::new();
        let (a, va) = device("id-a", 1);
        let (b, vb) = device("id-b", 2);
        sync_space(&a, &va, &store, "users/u1", &with_identity()).await.unwrap();
        sync_space(&b, &vb, &store, "users/u1", &with_identity()).await.unwrap();
        assert_eq!(fp_of(&a, &va), fp_of(&b, &vb));
        // 再同步不会换身份
        let before = fp_of(&a, &va);
        sync_space(&a, &va, &store, "users/u1", &with_identity()).await.unwrap();
        assert_eq!(fp_of(&a, &va), before);
        // 远端是主密钥密文,种子不以明文出现
        let blob = store.raw("users/u1/identity.bin").unwrap();
        assert!(unseal(&master_cipher(&a, &va).unwrap(), &blob, "users/u1/identity.bin").is_ok());
        assert!(unseal(&master_cipher(&a, &va).unwrap(), &blob, "users/u2/identity.bin").is_err(), "AAD 绑定路径");
        // 本地是设备密钥密文
        let enc = a.kv_get(crate::identity::KV_IDENTITY).unwrap().unwrap();
        assert!(va.decrypt(&b64().decode(enc).unwrap()).is_ok());
    }

    #[tokio::test]
    async fn 身份_凭恢复短语在新设备恢复出同一指纹() {
        let store = MemStore::new();
        let (a, va) = device("id-phrase-a", 1);
        sync_space(&a, &va, &store, "users/u1", &with_identity()).await.unwrap();
        let phrase = recovery_phrase(&a, &va).unwrap();

        let dir = std::env::temp_dir().join(format!("kite-store-test/id-phrase-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let n = Db::open(dir).unwrap();
        let vn = Vault::with_device_key(&[33u8; 32], &n.data_dir);
        restore_master_from_phrase(&n, &vn, &phrase).unwrap();
        sync_space(&n, &vn, &store, "users/u1", &with_identity()).await.unwrap();
        assert_eq!(fp_of(&n, &vn), fp_of(&a, &va));
    }

    #[tokio::test]
    async fn 身份_本地已有不同种子时采用远端赢家() {
        let store = MemStore::new();
        let (a, va) = device("id-race-a", 1);
        let (b, vb) = device("id-race-b", 2);
        // B 离线时先生成了自己的身份(还没上传)
        crate::identity::generate_local(&b, &vb).unwrap();
        let b_local = fp_of(&b, &vb);
        sync_space(&a, &va, &store, "users/u1", &with_identity()).await.unwrap();
        sync_space(&b, &vb, &store, "users/u1", &with_identity()).await.unwrap();
        assert_ne!(fp_of(&a, &va), b_local);
        assert_eq!(fp_of(&b, &vb), fp_of(&a, &va), "远端已有身份时以远端为准");
    }

    #[tokio::test]
    async fn 身份_首建冲突时重读并采用对方() {
        let store = MemStore::new();
        let (a, va) = device("id-cond-a", 1);
        let (b, vb) = device("id-cond-b", 2);
        sync_space(&a, &va, &store, "users/u1", &with_identity()).await.unwrap();
        // B 读时还看不到 A 的(模拟:B 的 If-None-Match 写入失败)
        let a_fp = fp_of(&a, &va);
        let blob = store.raw("users/u1/identity.bin").unwrap();
        store.delete("users/u1/identity.bin").await.unwrap();
        crate::identity::ensure_with_hook(&b, &vb, &store, "users/u1", &master_cipher(&b, &vb).unwrap(), || {
            // B 读完「不存在」之后、写入之前,A 的对象出现
            futures_put(&store, "users/u1/identity.bin", blob.clone());
        })
        .await
        .unwrap();
        assert_eq!(fp_of(&b, &vb), a_fp);
    }

    fn futures_put(store: &MemStore, key: &str, data: Vec<u8>) {
        store.insert_raw(key, data);
    }

    #[tokio::test]
    async fn 身份_远端还没有时上传本机已有的() {
        let store = MemStore::new();
        let (a, va) = device("id-local-first", 1);
        crate::identity::generate_local(&a, &va).unwrap();
        let before = fp_of(&a, &va);
        sync_space(&a, &va, &store, "users/u1", &with_identity()).await.unwrap();
        assert_eq!(fp_of(&a, &va), before, "不应另起一份");
    }

    #[tokio::test]
    async fn 身份_开关关闭时不生成() {
        let store = MemStore::new();
        let (a, va) = device("id-off", 1);
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        assert!(store.raw("users/u1/identity.bin").is_none());
        assert!(crate::identity::local(&a, &va).unwrap().is_none());
    }

    #[tokio::test]
    async fn 损坏对象被跳过且不阻断() {
        let store = MemStore::new();
        let (a, va) = device("bad-a", 1);
        let (b, vb) = device("bad-b", 2);
        snip(&a, "x", "date");
        sync_space(&a, &va, &store, "users/u1", &opts()).await.unwrap();
        store.put("users/u1/oplog/evil/0000000001.bin", b"garbage".to_vec(), PutCond::None).await.unwrap();
        sync_space(&b, &vb, &store, "users/u1", &opts()).await.unwrap();
        assert_eq!(names(&b), vec!["date"]);
    }
}
