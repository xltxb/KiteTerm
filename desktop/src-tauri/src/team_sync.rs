//! 团队空间同步(#100)。设计见 `docs/design/2026-12-11-team-vault-design.md` 第三、四节。
//!
//! 桶内布局:
//! ```text
//! teams/{tid}/manifest.json                     名册 + 密钥版本(团队密钥加密 + 管理员签名;条件写,禁止降级)
//! teams/{tid}/keyring/{ver}-{kid}/{uid}.bin     团队密钥信封,一成员一份
//! teams/{tid}/oplog/{uid}/{device}/{seq}.bin    逐条密文(带密钥版本头)
//! teams/{tid}/snapshot/{lamport:020}.bin        压实快照(仅管理员写)
//! ```
//!
//! 平台只做访问控制(谁能拿到哪个前缀的 STS),团队名册的密码学真相源是 manifest。
//! 平台接口经 [`TeamPlatform`] 抽象,测试用假实现,线上实现见 `team_platform.rs`。

use std::future::Future;

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::db::{Db, TeamRow};
use crate::error::{AppError, Result};
use crate::sync::{apply_wire_in, build_snapshot_in, get_config, precheck_wire, scope_allows, to_wire, Snapshot, WireOp};
use crate::sync_store::{ObjectStore, PutCond, StoreError};
use crate::team_crypto::{
    fingerprint, hex, join_proof, open_envelope, seal_envelope, sign_manifest, team_seal, team_unseal,
    team_version, verify_join_proof, verify_manifest, verify_self_sig, Envelope, Identity, IdentityPub, Invite,
    Member, Role, TeamManifest,
};
use crate::vault::Vault;

/// 团队密钥在 kv 里的前缀(`team_key_{tid}_{ver}`,设备密钥加密;已登记进 rewrap)
pub const KV_TEAM_KEY_PREFIX: &str = "team_key_";

/// 能进团队空间的实体(转发、证书、设置、录制按设计只留个人)
const TEAM_ENTITIES: [&str; 3] = ["host", "key", "snippet"];

fn b64() -> base64::engine::general_purpose::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn b64url() -> base64::engine::general_purpose::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

fn err(msg: impl Into<String>) -> AppError {
    AppError(msg.into())
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// 仅个人空间有意义的字段(NodeWarden 绑定)不进团队流,出入两端都剥掉
fn strip_team_only(wire: &mut WireOp) {
    if wire.entity != "host" {
        return;
    }
    if let Some(h) = wire.payload.as_mut().and_then(|p| p.get_mut("host")).and_then(|v| v.as_object_mut()) {
        h.remove("vaultItemId");
    }
}

pub fn space_id(tid: &str) -> String {
    format!("team:{tid}")
}

fn manifest_path(tid: &str) -> String {
    format!("teams/{tid}/manifest.json")
}

fn keyring_prefix(tid: &str) -> String {
    format!("teams/{tid}/keyring/")
}

fn envelope_path(tid: &str, ver: u32, kid: &str, uid: &str) -> String {
    format!("teams/{tid}/keyring/{ver}-{kid}/{uid}.bin")
}

fn oplog_prefix(tid: &str) -> String {
    format!("teams/{tid}/oplog/")
}

fn oplog_path(tid: &str, uid: &str, device: &str, seq: i64) -> String {
    format!("teams/{tid}/oplog/{uid}/{device}/{seq:010}.bin")
}

fn snapshot_prefix(tid: &str) -> String {
    format!("teams/{tid}/snapshot/")
}

fn role_str(r: Role) -> &'static str {
    match r {
        Role::Admin => "admin",
        Role::Member => "member",
        Role::Readonly => "readonly",
    }
}

// ---------------------------------------------------------------- 平台接口

/// 平台成员表的一行(访问控制真相源;是否已封装以 manifest 为准)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformMember {
    pub uid: String,
    /// pending_key | active
    pub status: String,
    pub fp: String,
    /// 被邀请者提交的绑定证明(经邀请链接加入时才有)
    #[serde(default)]
    pub proof: Option<String>,
}

/// 平台保存的成员身份公钥。平台可能替换它 —— 所以要验自签、对指纹、查固定值、核邀请证明。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformIdentity {
    pub uid: String,
    pub x25519_pub: String,
    pub ed25519_pub: String,
    pub fp: String,
    pub self_sig: String,
}

impl PlatformIdentity {
    pub fn of(uid: &str, id: &Identity) -> Self {
        let p = id.public();
        PlatformIdentity {
            uid: uid.into(),
            x25519_pub: b64().encode(p.x25519),
            ed25519_pub: b64().encode(p.ed25519),
            fp: hex(&fingerprint(&p)),
            self_sig: id.self_sign(),
        }
    }

    /// 解码并做自洽校验:自签有效、指纹与公钥一致
    fn decode(&self) -> Option<IdentityPub> {
        let k = |s: &str| -> Option<[u8; 32]> { b64().decode(s).ok()?.try_into().ok() };
        let p = IdentityPub { x25519: k(&self.x25519_pub)?, ed25519: k(&self.ed25519_pub)? };
        (verify_self_sig(&p, &self.self_sig) && hex(&fingerprint(&p)) == self.fp).then_some(p)
    }
}

pub trait TeamPlatform: Sync {
    /// 建团队,返回 tid;调用者成为管理员
    fn create_team(&self, name: &str) -> impl Future<Output = Result<String>> + Send;
    /// 建邀请,返回邀请码(invite_secret 不上送)
    fn create_invite(&self, tid: &str, role: Role) -> impl Future<Output = Result<String>> + Send;
    /// 凭邀请码加入,返回 (tid, 团队名);平台记为 pending_key
    fn join(&self, code: &str, proof: &str) -> impl Future<Output = Result<(String, String)>> + Send;
    fn members(&self, tid: &str) -> impl Future<Output = Result<Vec<PlatformMember>>> + Send;
    fn identities(&self, tid: &str) -> impl Future<Output = Result<Vec<PlatformIdentity>>> + Send;
    /// 管理员封装完成后调用:平台开始给该成员签发团队凭据
    fn activate(&self, tid: &str, uid: &str, ver: u32) -> impl Future<Output = Result<()>> + Send;
    /// 先平台撤权(停止签发团队凭据,团队标记 rotationPending),再由客户端轮换
    fn remove_member(&self, tid: &str, uid: &str) -> impl Future<Output = Result<()>> + Send;
    /// 轮换并强制压实完成:平台清掉 rotationPending
    fn rotation_complete(&self, tid: &str, ver: u32) -> impl Future<Output = Result<()>> + Send;
}

/// 本人:平台账号 uid + 身份密钥
pub struct Me<'a> {
    pub uid: &'a str,
    pub id: &'a Identity,
}

impl Me<'_> {
    fn fp(&self) -> String {
        hex(&fingerprint(&self.id.public()))
    }
}

/// 一次团队同步的参数
#[derive(Debug, Clone)]
pub struct TeamOpts {
    pub compact_max_age_secs: i64,
}

impl Default for TeamOpts {
    fn default() -> Self {
        TeamOpts { compact_max_age_secs: crate::sync::compact_max_age_secs() }
    }
}

// ---------------------------------------------------------------- 本地状态

fn key_kv(tid: &str, ver: u32) -> String {
    format!("{KV_TEAM_KEY_PREFIX}{tid}_{ver}")
}

fn save_team_key(db: &Db, vault: &Vault, tid: &str, ver: u32, key: &[u8; 32]) -> Result<()> {
    db.kv_set(&key_kv(tid, ver), &b64().encode(vault.encrypt(key)?))
}

fn load_team_key(db: &Db, vault: &Vault, tid: &str, ver: u32) -> Option<[u8; 32]> {
    let enc = db.kv_get(&key_kv(tid, ver)).ok()??;
    vault.decrypt(&b64().decode(enc).ok()?).ok()?.try_into().ok()
}

fn admins_kv(tid: &str) -> String {
    format!("team_admins_{tid}")
}

fn fp_alerts_kv(tid: &str) -> String {
    format!("team_fp_alerts_{tid}")
}

/// 平台上身份指纹与本机固定值不一致的成员(团队页红色告警;这些成员不会收到新的团队密钥)
pub fn fp_alerts(db: &Db, tid: &str) -> Result<Vec<String>> {
    Ok(db.kv_get(&fp_alerts_kv(tid))?.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default())
}

fn hint_kv(tid: &str) -> String {
    format!("team_admin_hint_{tid}")
}

fn pushed_kv(tid: &str) -> String {
    format!("sync_pushed_seq:team:{tid}")
}

fn snap_seen_kv(tid: &str) -> String {
    format!("sync_snapshot_seen:team:{tid}")
}

fn admin_uids(db: &Db, tid: &str) -> Result<Vec<String>> {
    Ok(db.kv_get(&admins_kv(tid))?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}

fn set_admin_uids(db: &Db, tid: &str, uids: &[String]) -> Result<()> {
    db.kv_set(&admins_kv(tid), &serde_json::to_string(uids)?)
}

/// 平台给的公钥能否用:自洽,且与本地固定的指纹一致(不一致 = 被替换或成员重置了身份,
/// 都要停下来等人工核对,见 #101 的指纹变更告警)
fn trusted(db: &Db, tid: &str, pi: &PlatformIdentity) -> Result<Option<IdentityPub>> {
    let Some(p) = pi.decode() else { return Ok(None) };
    match db.pin_get(tid, &pi.uid)? {
        Some((fp, _)) if fp != pi.fp => Ok(None),
        _ => Ok(Some(p)),
    }
}

/// 已知管理员 (uid, 公钥)。首个管理员来自邀请链接里的 `a=`(带外渠道),之后来自已验证的 manifest。
fn known_admins(db: &Db, tid: &str, ids: &[PlatformIdentity]) -> Result<Vec<(String, IdentityPub)>> {
    let mut uids = admin_uids(db, tid)?;
    if uids.is_empty() {
        if let Some(hint) = db.kv_get(&hint_kv(tid))? {
            let hits: Vec<&PlatformIdentity> =
                ids.iter().filter(|i| !hint.is_empty() && i.fp.starts_with(&hint)).collect();
            if let [only] = hits.as_slice() {
                if only.decode().is_some() {
                    db.pin_set(tid, &only.uid, &only.fp, true)?;
                    uids = vec![only.uid.clone()];
                    set_admin_uids(db, tid, &uids)?;
                }
            }
        }
    }
    let mut out = Vec::new();
    for uid in uids {
        let Some(pi) = ids.iter().find(|i| i.uid == uid) else { continue };
        // 管理员必须已固定:不接受「平台说他是管理员」
        if db.pin_get(tid, &uid)?.is_none() {
            continue;
        }
        if let Some(p) = trusted(db, tid, pi)? {
            out.push((uid, p));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- manifest

struct Loaded {
    m: TeamManifest,
    etag: Option<String>,
    key: [u8; 32],
}

/// 找到发给自己的、该版本的信封并解出团队密钥
async fn fetch_key(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    me: &Me<'_>,
    tid: &str,
    ver: u32,
    admins: &[(String, IdentityPub)],
) -> Result<Vec<[u8; 32]>> {
    let _ = (db, vault);
    let mut out = Vec::new();
    let prefix = keyring_prefix(tid);
    let listing = store.list(&prefix).await.map_err(|e| err(format!("列举团队信封失败: {e}")))?;
    let suffix = format!("/{}.bin", me.uid);
    for obj in listing {
        let Some(rest) = obj.key.strip_prefix(&prefix) else { continue };
        if !rest.starts_with(&format!("{ver}-")) || !rest.ends_with(&suffix) {
            continue;
        }
        let Ok(Some((bytes, _))) = store.get(&obj.key).await else { continue };
        let Ok(env) = serde_json::from_slice::<Envelope>(&bytes) else { continue };
        if env.ver != ver {
            continue;
        }
        // 并发轮换的输家也会留下同版本的信封(不同 kid):全部交给调用方,以能解开 manifest 的为准
        if let Ok(key) = open_envelope(&env, me.id, me.uid, &obj.key, admins, ver) {
            out.push(key);
        }
    }
    Ok(out)
}

/// 读并验证 manifest。还没有发给自己的信封时返回 None(等待管理员确认)。
/// 解不开、签名不对、版本回退一律报错 —— 绝不能当成空名册(会让管理员覆盖掉别人的名册)。
async fn read_manifest(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    tid: &str,
) -> Result<Option<Loaded>> {
    let path = manifest_path(tid);
    let Some((blob, etag)) = store.get(&path).await.map_err(|e| err(format!("读取团队 manifest 失败: {e}")))?
    else {
        return Ok(None);
    };
    let ver = team_version(&blob).ok_or_else(|| err("团队 manifest 格式不对"))?;
    let ids = platform.identities(tid).await?;
    // 指纹与本机固定值不一致的成员:每次重算,核对后告警自然消失
    let mut changed = Vec::new();
    for pi in &ids {
        if matches!(db.pin_get(tid, &pi.uid)?, Some((fp, _)) if fp != pi.fp) {
            changed.push(pi.uid.clone());
        }
    }
    changed.sort();
    db.kv_set(&fp_alerts_kv(tid), &serde_json::to_string(&changed)?)?;
    let admins = known_admins(db, tid, &ids)?;
    let unseal_with = |key: [u8; 32]| {
        team_unseal(|v| if v == ver { Some(key) } else { load_team_key(db, vault, tid, v) }, &blob, &path)
    };
    let mut opened = load_team_key(db, vault, tid, ver).and_then(|k| unseal_with(k).ok().map(|p| (k, p)));
    if opened.is_none() {
        for k in fetch_key(db, vault, store, me, tid, ver, &admins).await? {
            if let Ok(p) = unseal_with(k) {
                save_team_key(db, vault, tid, ver, &k)?;
                opened = Some((k, p));
                break;
            }
        }
    }
    let Some((key, plain)) = opened else {
        // 有这个版本的密钥却解不开 manifest:不能当成「还没信封」
        if load_team_key(db, vault, tid, ver).is_some() {
            return Err(err("团队 manifest 解不开"));
        }
        return Ok(None);
    };
    let m: TeamManifest = serde_json::from_slice(&plain).map_err(|e| err(format!("团队 manifest 损坏: {e}")))?;
    if m.tid != tid || m.ver != ver {
        return Err(err("团队 manifest 与对象不符"));
    }
    let min_ver = db.get_team(tid)?.map(|t| t.ver).unwrap_or(0);
    verify_manifest(&m, &admins, min_ver)?;
    // 已验证的名册:固定成员指纹(TOFU),更新管理员集合
    let mut admin_set = Vec::new();
    for mem in &m.members {
        if db.pin_get(tid, &mem.uid)?.is_none() {
            db.pin_set(tid, &mem.uid, &mem.fp, mem.verified)?;
        }
        if mem.role == Role::Admin && db.pin_get(tid, &mem.uid)?.map(|(fp, _)| fp == mem.fp).unwrap_or(false) {
            admin_set.push(mem.uid.clone());
        }
    }
    if !admin_set.is_empty() {
        set_admin_uids(db, tid, &admin_set)?;
    }
    Ok(Some(Loaded { m, etag, key }))
}

enum WriteErr {
    Conflict,
    Fatal(AppError),
}

async fn write_manifest(
    store: &impl ObjectStore,
    tid: &str,
    key: &[u8; 32],
    m: &TeamManifest,
    etag: Option<String>,
) -> std::result::Result<(), WriteErr> {
    let path = manifest_path(tid);
    let plain = serde_json::to_vec(m).map_err(|e| WriteErr::Fatal(e.into()))?;
    let blob = team_seal(key, m.ver, &plain, &path).map_err(WriteErr::Fatal)?;
    let cond = match etag {
        Some(t) => PutCond::IfMatch(t),
        None => PutCond::IfNoneMatch,
    };
    match store.put(&path, blob, cond).await {
        Ok(()) => Ok(()),
        Err(StoreError::Precondition) => Err(WriteErr::Conflict),
        // 团队名册禁止降级为无条件覆盖:两个管理员会互相抹掉对方的改动
        Err(StoreError::Unsupported) => Err(WriteErr::Fatal(err("存储不支持条件写,团队空间不可用"))),
        Err(e) => Err(WriteErr::Fatal(err(format!("写入团队 manifest 失败: {e}")))),
    }
}

/// 改 manifest:每次重试都在**重新读到的**名册上重算(`change` 返回 false 表示无需改)
async fn update_manifest(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    tid: &str,
    mut change: impl FnMut(&mut TeamManifest) -> bool,
) -> Result<TeamManifest> {
    for _ in 0..3 {
        let l = read_manifest(db, vault, store, platform, me, tid)
            .await?
            .ok_or_else(|| err("读不到团队 manifest"))?;
        let mut m = l.m;
        if !change(&mut m) {
            return Ok(m);
        }
        m.updated_at = now();
        sign_manifest(&mut m, me.id, me.uid)?;
        match write_manifest(store, tid, &l.key, &m, l.etag).await {
            Ok(()) => return Ok(m),
            Err(WriteErr::Conflict) => continue,
            Err(WriteErr::Fatal(e)) => return Err(e),
        }
    }
    Err(err("团队 manifest 并发冲突重试仍失败"))
}

// ---------------------------------------------------------------- 建团队 / 邀请 / 加入

pub async fn create_team(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    name: &str,
) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(err("团队名不能为空"));
    }
    let tid = platform.create_team(name).await?;
    init_team(db, vault, store, me, &tid, name).await?;
    Ok(tid)
}

/// 平台已建好团队后,在桶里写首个信封与 manifest(线上要先拿到 tid 才能申请该团队的存储凭据)
pub async fn init_team(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    me: &Me<'_>,
    tid: &str,
    name: &str,
) -> Result<()> {
    let tid = tid.to_string();
    let key: [u8; 32] = rand::random();
    let kid = hex(&rand::random::<[u8; 8]>());
    let env_path = envelope_path(&tid, 1, &kid, me.uid);
    let env = seal_envelope(&key, 1, &kid, me.uid, &me.id.public(), &env_path, me.id, me.uid)?;
    store
        .put(&env_path, serde_json::to_vec(&env)?, PutCond::None)
        .await
        .map_err(|e| err(format!("写入团队信封失败: {e}")))?;
    let mut m = TeamManifest {
        tid: tid.clone(),
        ver: 1,
        kid,
        live_versions: vec![1],
        members: vec![Member { uid: me.uid.into(), role: Role::Admin, fp: me.fp(), verified: true }],
        invites: vec![],
        export_policy: "allow".into(),
        updated_at: now(),
        signed_by: String::new(),
        sig: String::new(),
    };
    sign_manifest(&mut m, me.id, me.uid)?;
    match write_manifest(store, &tid, &key, &m, None).await {
        Ok(()) => {}
        Err(WriteErr::Conflict) => return Err(err("团队 manifest 已存在")),
        Err(WriteErr::Fatal(e)) => return Err(e),
    }
    save_team_key(db, vault, &tid, 1, &key)?;
    db.pin_set(&tid, me.uid, &me.fp(), true)?;
    set_admin_uids(db, &tid, &[me.uid.to_string()])?;
    // 本账户其他设备经个人空间同步这条锚点(`sync_anchors`),据此认出管理员
    db.kv_set(&hint_kv(&tid), &me.fp()[..20])?;
    db.upsert_team(&TeamRow {
        tid: tid.clone(),
        name: name.into(),
        role: "admin".into(),
        ver: 1,
        status: "active".into(),
        export_policy: "allow".into(),
    })?;
    Ok(())
}

/// 生成邀请链接。`#` 之后(邀请秘密、邀请人指纹前段)从不经过平台,须经聊天工具等带外渠道发送。
pub async fn create_invite(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    tid: &str,
    role: Role,
) -> Result<String> {
    if db.get_team(tid)?.map(|t| t.role) != Some("admin".into()) {
        return Err(err("只有管理员能邀请成员"));
    }
    let secret: [u8; 32] = rand::random();
    let code = platform.create_invite(tid, role).await?;
    let invite = Invite { code: code.clone(), secret: b64().encode(secret), role, expires_at: String::new() };
    update_manifest(db, vault, store, platform, me, tid, |m| {
        m.invites.retain(|i| i.code != invite.code);
        m.invites.push(invite.clone());
        true
    })
    .await?;
    Ok(format!(
        "kiteterm://join?team={tid}&code={code}#s={}&a={}",
        b64url().encode(secret),
        &me.fp()[..20]
    ))
}

/// 邀请链接:(tid, 邀请码, 邀请秘密, 邀请人指纹前段)
pub fn parse_invite_link(link: &str) -> Result<(String, String, [u8; 32], String)> {
    let bad = || err("邀请链接格式不对");
    let rest = link.trim().strip_prefix("kiteterm://join?").ok_or_else(bad)?;
    let (query, frag) = rest.split_once('#').ok_or_else(bad)?;
    let get = |s: &str, k: &str| -> Option<String> {
        s.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}=")).map(str::to_string))
    };
    let tid = get(query, "team").filter(|s| !s.is_empty()).ok_or_else(bad)?;
    let code = get(query, "code").filter(|s| !s.is_empty()).ok_or_else(bad)?;
    let secret: [u8; 32] = get(frag, "s")
        .and_then(|s| b64url().decode(s).ok())
        .and_then(|v| v.try_into().ok())
        .ok_or_else(bad)?;
    let hint = get(frag, "a").filter(|s| s.len() >= 20).ok_or_else(bad)?;
    Ok((tid, code, secret, hint))
}

pub async fn join_team(db: &Db, platform: &impl TeamPlatform, me: &Me<'_>, link: &str) -> Result<TeamRow> {
    let (tid, code, secret, hint) = parse_invite_link(link)?;
    let proof = join_proof(&secret, &tid, me.uid, &me.fp());
    let (joined, name) = platform.join(&code, &proof).await?;
    if joined != tid {
        return Err(err("平台返回的团队与邀请链接不符"));
    }
    db.kv_set(&hint_kv(&tid), &hint)?;
    let row = TeamRow {
        tid: tid.clone(),
        name,
        role: "member".into(),
        ver: 0,
        status: "pending_key".into(),
        export_policy: "allow".into(),
    };
    db.upsert_team(&row)?;
    Ok(row)
}

/// 管理员:为平台上「待封装」且证明有效的成员写信封、记入名册、通知平台激活
async fn admit_pending(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    tid: &str,
    l: &Loaded,
) -> Result<()> {
    let pending: Vec<PlatformMember> =
        platform.members(tid).await?.into_iter().filter(|p| p.status == "pending_key").collect();
    if pending.is_empty() {
        return Ok(());
    }
    let ids = platform.identities(tid).await?;
    for p in pending {
        let Some(pi) = ids.iter().find(|i| i.uid == p.uid && i.fp == p.fp) else { continue };
        let Some(pubk) = trusted(db, tid, pi)? else { continue };
        let Some(proof) = p.proof.as_deref() else { continue }; // 未核对成员须人工核对安全码(#102)
        let Some(invite) = l.m.invites.iter().find(|i| {
            b64()
                .decode(&i.secret)
                .ok()
                .and_then(|s| <[u8; 32]>::try_from(s).ok())
                .map(|s| verify_join_proof(&s, tid, &p.uid, &pi.fp, proof))
                .unwrap_or(false)
        }) else {
            continue;
        };
        seal_and_add(db, vault, store, platform, me, tid, l, &p.uid, &pi.fp, &pubk, invite.role).await?;
    }
    Ok(())
}

/// 给成员写当前版本信封、加进名册、固定指纹,再通知平台激活
#[allow(clippy::too_many_arguments)]
async fn seal_and_add(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    tid: &str,
    l: &Loaded,
    uid: &str,
    fp: &str,
    pubk: &IdentityPub,
    role: Role,
) -> Result<()> {
    let path = envelope_path(tid, l.m.ver, &l.m.kid, uid);
    let env = seal_envelope(&l.key, l.m.ver, &l.m.kid, uid, pubk, &path, me.id, me.uid)?;
    store
        .put(&path, serde_json::to_vec(&env)?, PutCond::None)
        .await
        .map_err(|e| err(format!("写入团队信封失败: {e}")))?;
    let member = Member { uid: uid.into(), role, fp: fp.into(), verified: true };
    let m = update_manifest(db, vault, store, platform, me, tid, |m| {
        if m.members.iter().any(|x| *x == member) {
            return false;
        }
        m.members.retain(|x| x.uid != member.uid);
        m.members.push(member.clone());
        true
    })
    .await?;
    db.pin_set(tid, uid, fp, true)?;
    platform.activate(tid, uid, m.ver).await?;
    Ok(())
}

/// 管理员当面 / 电话核对过安全码后,确认一位没有邀请证明的待确认成员
#[allow(clippy::too_many_arguments)]
pub async fn confirm_member(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    tid: &str,
    uid: &str,
    role: Role,
) -> Result<()> {
    let l = read_manifest(db, vault, store, platform, me, tid).await?.ok_or_else(|| err("读不到团队 manifest"))?;
    if !l.m.members.iter().any(|m| m.uid == me.uid && m.role == Role::Admin) {
        return Err(err("只有管理员能确认成员"));
    }
    let p = platform
        .members(tid)
        .await?
        .into_iter()
        .find(|p| p.uid == uid && p.status == "pending_key")
        .ok_or_else(|| err("该用户不在待确认列表里"))?;
    let ids = platform.identities(tid).await?;
    let pi = ids.iter().find(|i| i.uid == uid && i.fp == p.fp).ok_or_else(|| err("平台上的身份与加入申请不符"))?;
    let pubk = trusted(db, tid, pi)?.ok_or_else(|| err("该用户的身份指纹已变化"))?;
    seal_and_add(db, vault, store, platform, me, tid, &l, uid, &pi.fp, &pubk, role).await
}

// ---------------------------------------------------------------- 移除与轮换

/// 移除成员:先平台撤权,再轮换团队密钥并强制压实(由随后的 `sync_team` 完成)。
#[allow(clippy::too_many_arguments)]
pub async fn remove_member(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    tid: &str,
    uid: &str,
    opts: &TeamOpts,
) -> Result<()> {
    let l = read_manifest(db, vault, store, platform, me, tid).await?.ok_or_else(|| err("读不到团队 manifest"))?;
    if !l.m.members.iter().any(|m| m.uid == me.uid && m.role == Role::Admin) {
        return Err(err("只有管理员能移除成员"));
    }
    let target = l.m.members.iter().find(|m| m.uid == uid).ok_or_else(|| err("该用户不在团队名册中"))?;
    if target.role == Role::Admin && l.m.members.iter().filter(|m| m.role == Role::Admin).count() == 1 {
        return Err(err("不能移除最后一个管理员"));
    }
    platform.remove_member(tid, uid).await?;
    sync_team(db, vault, store, platform, me, tid, opts).await
}

/// 名册里有平台已撤权的成员时轮换:新密钥 + 新 kid,只为剩下的成员写信封,条件写新 manifest
/// (`liveVersions` 追加新版本)。条件写冲突则重读:别人已轮换完就采用对方的结果。
async fn rotate_if_needed(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    tid: &str,
) -> Result<()> {
    for _ in 0..3 {
        let l = read_manifest(db, vault, store, platform, me, tid).await?.ok_or_else(|| err("读不到团队 manifest"))?;
        let on_platform: Vec<String> = platform.members(tid).await?.into_iter().map(|m| m.uid).collect();
        let remaining: Vec<Member> = l.m.members.iter().filter(|m| on_platform.contains(&m.uid)).cloned().collect();
        if remaining.len() == l.m.members.len() {
            return Ok(());
        }
        let ids = platform.identities(tid).await?;
        let ver = l.m.ver + 1;
        let key: [u8; 32] = rand::random();
        let kid = hex(&rand::random::<[u8; 8]>());
        for mem in &remaining {
            let changed = || err(format!("成员 {} 的身份指纹已变化,核对前不能轮换团队密钥", mem.uid));
            let pi = ids.iter().find(|i| i.uid == mem.uid && i.fp == mem.fp).ok_or_else(changed)?;
            let pubk = trusted(db, tid, pi)?.ok_or_else(changed)?;
            let path = envelope_path(tid, ver, &kid, &mem.uid);
            let env = seal_envelope(&key, ver, &kid, &mem.uid, &pubk, &path, me.id, me.uid)?;
            store
                .put(&path, serde_json::to_vec(&env)?, PutCond::None)
                .await
                .map_err(|e| err(format!("写入团队信封失败: {e}")))?;
        }
        let mut m = l.m.clone();
        m.ver = ver;
        m.kid = kid;
        m.members = remaining;
        if !m.live_versions.contains(&ver) {
            m.live_versions.push(ver);
        }
        m.updated_at = now();
        sign_manifest(&mut m, me.id, me.uid)?;
        match write_manifest(store, tid, &key, &m, l.etag).await {
            Ok(()) => {
                save_team_key(db, vault, tid, ver, &key)?;
                return Ok(());
            }
            Err(WriteErr::Conflict) => continue,
            Err(WriteErr::Fatal(e)) => return Err(e),
        }
    }
    Err(err("团队轮换并发冲突重试仍失败"))
}

/// 团队页的一行成员
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RosterEntry {
    pub uid: String,
    /// admin | member | readonly | pending(已向平台申请加入、还没封装)
    pub role: String,
    pub fp: String,
    /// 由平台公钥算出的安全码(当面 / 电话核对用);公钥解不开时为空
    pub safety_code: String,
    pub pending: bool,
    /// 待确认成员是否带了邀请链接证明;没有的须人工核对安全码
    pub has_proof: bool,
    /// 平台上的身份指纹与本机固定值不一致
    pub fp_changed: bool,
}

/// 成员列表:manifest 名册(密码学真相源)+ 平台上待确认的成员
pub async fn roster(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    tid: &str,
) -> Result<Vec<RosterEntry>> {
    let l = read_manifest(db, vault, store, platform, me, tid).await?.ok_or_else(|| err("读不到团队 manifest"))?;
    let alerts = fp_alerts(db, tid)?;
    let ids = platform.identities(tid).await?;
    let code = |uid: &str| {
        ids.iter()
            .find(|i| i.uid == uid)
            .and_then(|i| i.decode())
            .map(|p| crate::team_crypto::safety_code(&fingerprint(&p)))
            .unwrap_or_default()
    };
    let mut out: Vec<RosterEntry> = l
        .m
        .members
        .iter()
        .map(|m| RosterEntry {
            uid: m.uid.clone(),
            role: role_str(m.role).into(),
            fp: m.fp.clone(),
            safety_code: code(&m.uid),
            pending: false,
            has_proof: false,
            fp_changed: alerts.contains(&m.uid),
        })
        .collect();
    for p in platform.members(tid).await? {
        if p.status == "pending_key" && !out.iter().any(|e| e.uid == p.uid) {
            out.push(RosterEntry {
                safety_code: code(&p.uid),
                uid: p.uid,
                role: "pending".into(),
                fp: p.fp,
                pending: true,
                has_proof: p.proof.is_some(),
                fp_changed: false,
            });
        }
    }
    Ok(out)
}

/// 被移出团队后的本机清理(配合性,不是安全保证)
fn purge_team(db: &Db, tid: &str) -> Result<()> {
    db.purge_space(&space_id(tid))?;
    for key in db.kv_keys_with_prefix(&format!("{KV_TEAM_KEY_PREFIX}{tid}_"))? {
        db.kv_delete(&key)?;
    }
    for key in [admins_kv(tid), pushed_kv(tid), snap_seen_kv(tid), fp_alerts_kv(tid)] {
        db.kv_delete(&key)?;
    }
    db.pins_clear(tid)?;
    if let Some(mut t) = db.get_team(tid)? {
        t.status = "removed".into();
        db.upsert_team(&t)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- 同步

/// 一个团队空间的一次完整推拉
pub async fn sync_team(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    tid: &str,
    opts: &TeamOpts,
) -> Result<()> {
    let team = db.get_team(tid)?.ok_or_else(|| err("本机没有这个团队"))?;
    let Some(l) = read_manifest(db, vault, store, platform, me, tid).await? else {
        if team.status == "pending_key" {
            return Ok(()); // 等待管理员确认
        }
        return Err(err("团队 manifest 不存在"));
    };
    let Some(mine) = l.m.members.iter().find(|m| m.uid == me.uid).cloned() else {
        if team.status == "pending_key" {
            return Ok(()); // 信封已到、名册还没写成:下轮再看
        }
        return Err(err("你已不在该团队名册中"));
    };
    db.upsert_team(&TeamRow {
        tid: tid.into(),
        name: team.name.clone(),
        role: role_str(mine.role).into(),
        ver: l.m.ver,
        status: "active".into(),
        export_policy: l.m.export_policy.clone(),
    })?;
    if mine.role == Role::Admin {
        admit_pending(db, vault, store, platform, me, tid, &l).await?;
        rotate_if_needed(db, vault, store, platform, me, tid).await?;
    }
    let l = read_manifest(db, vault, store, platform, me, tid).await?.ok_or_else(|| err("读不到团队 manifest"))?;
    if let Some(mut t) = db.get_team(tid)? {
        if t.ver != l.m.ver {
            t.ver = l.m.ver; // 刚轮换过
            db.upsert_team(&t)?;
        }
    }

    let space = space_id(tid);
    let device = db.device_id();
    let cfg = get_config(db)?;
    let flags = crate::features::cached(db);
    let ver = l.m.ver;
    let key = l.key;
    let keys = |v: u32| if v == ver { Some(key) } else { load_team_key(db, vault, tid, v) };
    let allowed = |entity: &str| TEAM_ENTITIES.contains(&entity) && scope_allows(&cfg, &flags, entity);

    // ---- push:只读成员不写(平台 STS 也只给它读权限)----
    let pushed: i64 = db.kv_get(&pushed_kv(tid))?.and_then(|v| v.parse().ok()).unwrap_or(0);
    if mine.role != Role::Readonly {
        for row in db.oplog_after_in(&space, pushed)? {
            if allowed(&row.entity) {
                let mut wire = to_wire(vault, &device, &row)?;
                strip_team_only(&mut wire);
                let path = oplog_path(tid, me.uid, &device, row.seq);
                let blob = team_seal(&key, ver, &serde_json::to_vec(&wire)?, &path)?;
                store
                    .put(&path, blob, PutCond::None)
                    .await
                    .map_err(|e| err(format!("上传 {path} 失败: {e}")))?;
            }
            db.kv_set(&pushed_kv(tid), &row.seq.to_string())?;
        }
    }

    // 只应用当前名册成员前缀下的条目:已移除成员在凭据残余窗口里写的东西不认
    let roster: Vec<&str> = l.m.members.iter().map(|m| m.uid.as_str()).collect();
    let apply = |wire: &WireOp| -> Result<()> {
        if !allowed(&wire.entity) {
            return Ok(());
        }
        if precheck_wire(wire).is_err() || db.space_conflict(&space, &wire.entity, &wire.entity_id)? {
            eprintln!("[team] 拒收 {}/{}", wire.entity, wire.entity_id);
            return Ok(());
        }
        if db.version_accept_remote_in(&space, &wire.entity, &wire.entity_id, wire.lamport, &wire.device_id, &wire.op)? {
            let mut wire = wire.clone();
            strip_team_only(&mut wire);
            apply_wire_in(db, vault, &wire, &space)?;
        }
        Ok(())
    };

    // ---- 快照引导 ----
    let snap_prefix = snapshot_prefix(tid);
    if let Ok(objs) = store.list(&snap_prefix).await {
        let best = objs
            .iter()
            .filter_map(|o| {
                let l: i64 = o.key.strip_prefix(&snap_prefix)?.trim_end_matches(".bin").parse().ok()?;
                Some((l, o.key.clone()))
            })
            .max();
        let seen: i64 = db.kv_get(&snap_seen_kv(tid))?.and_then(|v| v.parse().ok()).unwrap_or(0);
        if let Some((lamport, path)) = best.filter(|(l, _)| *l > seen) {
            if let Ok(Some((bytes, _))) = store.get(&path).await {
                let plain = team_unseal(keys, &bytes, &path)?;
                let mut snap: Snapshot = serde_json::from_slice(&plain)?;
                snap.entries.sort_by_key(|e| e.lamport);
                for wire in &snap.entries {
                    apply(wire)?;
                }
                db.kv_set(&snap_seen_kv(tid), &lamport.to_string())?;
            }
        }
    }

    // ---- pull:成员前缀,按 (uid/device) 游标增量 ----
    let prefix = oplog_prefix(tid);
    let listing = store.list(&prefix).await.map_err(|e| err(format!("列举团队 oplog 失败: {e}")))?;
    let mut pending: Vec<(String, i64, String)> = Vec::new();
    let mut seen_objects: Vec<(String, i64, String, String)> = Vec::new();
    for obj in listing {
        let Some(rest) = obj.key.strip_prefix(&prefix) else { continue };
        let parts: Vec<&str> = rest.split('/').collect();
        let [uid, dev, file] = parts.as_slice() else { continue };
        let Ok(seq) = file.trim_end_matches(".bin").parse::<i64>() else { continue };
        let author = format!("{uid}/{dev}");
        seen_objects.push((author.clone(), seq, obj.key.clone(), obj.last_modified.clone()));
        if !roster.contains(uid) || (*uid == me.uid && *dev == device) {
            continue;
        }
        if seq > db.cursor_get_in(&space, &author)? {
            pending.push((author, seq, obj.key.clone()));
        }
    }
    pending.sort();
    for (author, seq, path) in pending {
        let Some((bytes, _)) = store.get(&path).await.map_err(|e| err(format!("下载 {path} 失败: {e}")))? else {
            continue;
        };
        match team_unseal(keys, &bytes, &path)
            .and_then(|p| serde_json::from_slice::<WireOp>(&p).map_err(Into::into))
        {
            Ok(wire) => apply(&wire)?,
            Err(e) => eprintln!("[team] 跳过损坏条目 {path}: {e}"),
        }
        db.cursor_set_in(&space, &author, seq)?;
    }

    // ---- 压实:只有管理员(只有它能删别人前缀下的对象)----
    if mine.role == Role::Admin {
        // 轮换后还有旧版本在用:强制压实,用新密钥重写全部状态、删掉旧对象,再收口 liveVersions
        let rotating = l.m.live_versions.iter().any(|v| *v != ver);
        compact(db, vault, store, me, tid, &key, ver, &device, seen_objects, opts.compact_max_age_secs, rotating).await?;
        if rotating {
            update_manifest(db, vault, store, platform, me, tid, |m| {
                if m.ver != ver || m.live_versions == [ver] {
                    return false;
                }
                m.live_versions = vec![ver];
                true
            })
            .await?;
            platform.rotation_complete(tid, ver).await?;
        }
    }
    Ok(())
}

/// 团队压实:把已应用、早于阈值的 oplog 并入快照后删除。`force` 时不看阈值、全部收口(轮换用)。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn compact(
    db: &Db,
    vault: &Vault,
    store: &impl ObjectStore,
    me: &Me<'_>,
    tid: &str,
    key: &[u8; 32],
    ver: u32,
    device: &str,
    objects: Vec<(String, i64, String, String)>,
    max_age_secs: i64,
    force: bool,
) -> Result<()> {
    let space = space_id(tid);
    let cutoff = chrono::Utc::now() - chrono::Duration::seconds(max_age_secs);
    let pushed: i64 = db.kv_get(&pushed_kv(tid))?.and_then(|v| v.parse().ok()).unwrap_or(0);
    let own = format!("{}/{device}", me.uid);
    let mut candidates = Vec::new();
    for (author, seq, path, last_modified) in objects {
        let covered = if author == own { seq <= pushed } else { seq <= db.cursor_get_in(&space, &author)? };
        if !covered && !force {
            continue;
        }
        let old = chrono::DateTime::parse_from_rfc3339(&last_modified)
            .map(|t| t.with_timezone(&chrono::Utc) < cutoff)
            .unwrap_or(false);
        if force || old {
            candidates.push(path);
        }
    }
    if candidates.is_empty() && !force {
        return Ok(());
    }
    let cfg = get_config(db)?;
    let flags = crate::features::cached(db);
    let mut snapshot = build_snapshot_in(db, vault, &cfg, &flags, &space)?;
    snapshot.entries.retain(|e| TEAM_ENTITIES.contains(&e.entity.as_str()));
    let path = format!("{}{:020}.bin", snapshot_prefix(tid), snapshot.lamport);
    let blob = team_seal(key, ver, &serde_json::to_vec(&snapshot)?, &path)?;
    store
        .put(&path, blob, PutCond::None)
        .await
        .map_err(|e| err(format!("上传团队快照失败: {e}")))?;
    for p in &candidates {
        let _ = store.delete(p).await;
    }
    if let Ok(objs) = store.list(&snapshot_prefix(tid)).await {
        for o in objs {
            if o.key.as_str() < path.as_str() {
                let _ = store.delete(&o.key).await;
            }
        }
    }
    db.kv_set(&snap_seen_kv(tid), &snapshot.lamport.to_string())?;
    Ok(())
}

const ANCHORS_OBJECT: &str = "team-anchors.bin";

/// 团队信任锚点(每个团队一个管理员指纹前缀)随个人空间同步,主密钥加密。
///
/// 锚点只在加入(邀请链接)或建团队的那台设备上产生;同账户的其他设备没有它就没法
/// 判断 manifest 是不是管理员签的。平台不能代为提供 —— 平台可能作恶。
/// 合并规则:并集;本机已有的锚点不被远端改写。
pub async fn sync_anchors(
    db: &Db,
    store: &impl ObjectStore,
    prefix: &str,
    cipher: &chacha20poly1305::XChaCha20Poly1305,
) -> Result<()> {
    use std::collections::BTreeMap;
    let path = format!("{prefix}/{ANCHORS_OBJECT}");
    let kv_prefix = hint_kv("");
    for _ in 0..3 {
        let (remote, etag): (BTreeMap<String, String>, Option<String>) =
            match store.get(&path).await.map_err(|e| err(format!("读取团队锚点失败: {e}")))? {
                Some((bytes, etag)) => {
                    (serde_json::from_slice(&crate::sync::unseal(cipher, &bytes, &path)?)?, etag)
                }
                None => (BTreeMap::new(), None),
            };
        let mut merged = remote.clone();
        for key in db.kv_keys_with_prefix(&kv_prefix)? {
            let tid = &key[kv_prefix.len()..];
            if let Some(v) = db.kv_get(&key)? {
                merged.insert(tid.to_string(), v);
            }
        }
        for (tid, v) in &remote {
            if db.kv_get(&hint_kv(tid))?.is_none() {
                db.kv_set(&hint_kv(tid), v)?;
            }
        }
        if merged == remote {
            return Ok(());
        }
        let blob = crate::sync::seal(cipher, &serde_json::to_vec(&merged)?, &path)?;
        let cond = match etag {
            Some(e) => PutCond::IfMatch(e),
            None => PutCond::IfNoneMatch,
        };
        match store.put(&path, blob.clone(), cond).await {
            Ok(()) => return Ok(()),
            Err(StoreError::Precondition) => continue,
            // 个人空间兼容不支持条件写的老存储
            Err(StoreError::Unsupported) => {
                return store.put(&path, blob, PutCond::None).await.map_err(|e| err(format!("写入团队锚点失败: {e}")))
            }
            Err(e) => return Err(err(format!("写入团队锚点失败: {e}"))),
        }
    }
    Err(err("团队锚点写入冲突过多,下次同步再试"))
}

/// 平台列出的全部团队逐个同步。本机还没有的团队(在另一台设备上加入的)先建一行
/// `pending_key`,由 `sync_team` 读到名册后转为 active。单个团队失败不影响其他团队,
/// 失败的团队以 `(tid, 错误)` 返回,由调用方展示 —— 个人同步不因此失败。
pub async fn sync_teams<S, F, Fut>(
    db: &Db,
    vault: &Vault,
    platform: &impl TeamPlatform,
    me: &Me<'_>,
    listed: &[crate::team_platform::PlatformTeam],
    open: F,
    opts: &TeamOpts,
) -> Vec<(String, String)>
where
    S: ObjectStore,
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<S>>,
{
    let mut errors = Vec::new();
    for local in db.list_teams().unwrap_or_default() {
        if local.status != "removed" && !listed.iter().any(|t| t.tid == local.tid) {
            if let Err(e) = purge_team(db, &local.tid) {
                errors.push((local.tid.clone(), e.to_string()));
            }
        }
    }
    for t in listed {
        let r: Result<()> = async {
            if db.get_team(&t.tid)?.map_or(true, |l| l.status == "removed") {
                db.upsert_team(&TeamRow {
                    tid: t.tid.clone(),
                    name: t.name.clone(),
                    role: t.role.clone(),
                    ver: 0,
                    status: "pending_key".into(),
                    export_policy: "allow".into(),
                })?;
            }
            let store = open(t.tid.clone()).await?;
            sync_team(db, vault, &store, platform, me, &t.tid, opts).await
        }
        .await;
        if let Err(e) = r {
            eprintln!("[team] {} 同步失败: {e}", t.tid);
            errors.push((t.tid.clone(), e.to_string()));
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SnippetInput;
    use crate::sync_store::MemStore;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[test]
    fn team_payload_strips_vault_item_id() {
        let mut wire = WireOp {
            entity: "host".into(),
            entity_id: "h1".into(),
            op: "put".into(),
            payload: Some(serde_json::json!({"host":{"id":"h1","vaultItemId":"item-1","keyId":null},"groupName":"g"})),
            lamport: 1,
            device_id: "d".into(),
            created_at: "x".into(),
        };
        strip_team_only(&mut wire);
        let host = &wire.payload.as_ref().unwrap()["host"];
        assert!(host.get("vaultItemId").is_none(), "团队 payload 不能带 NodeWarden 绑定");
        assert_eq!(host["id"], "h1");
    }

    // ---- 假平台:内存成员表,按调用者区分 ----

    #[derive(Default)]
    struct State {
        next: u32,
        teams: HashMap<String, String>,
        invites: HashMap<String, (String, Role)>,
        members: HashMap<String, Vec<PlatformMember>>,
        identities: HashMap<String, PlatformIdentity>,
        /// 模拟平台在 join 时谎报团队
        join_tid_override: Option<String>,
        /// rotation/complete 调用记录
        completed: Vec<(String, u32)>,
    }

    #[derive(Clone)]
    struct Fake {
        st: Arc<Mutex<State>>,
        uid: String,
    }

    impl TeamPlatform for Fake {
        async fn create_team(&self, name: &str) -> Result<String> {
            let mut st = self.st.lock().unwrap();
            st.next += 1;
            let tid = format!("t{}", st.next);
            st.teams.insert(tid.clone(), name.into());
            let fp = st.identities[&self.uid].fp.clone();
            st.members.insert(tid.clone(), vec![PlatformMember { uid: self.uid.clone(), status: "active".into(), fp, proof: None }]);
            Ok(tid)
        }
        async fn create_invite(&self, tid: &str, role: Role) -> Result<String> {
            let mut st = self.st.lock().unwrap();
            st.next += 1;
            let code = format!("c{}", st.next);
            st.invites.insert(code.clone(), (tid.into(), role));
            Ok(code)
        }
        async fn join(&self, code: &str, proof: &str) -> Result<(String, String)> {
            let mut st = self.st.lock().unwrap();
            let (tid, _) = st.invites.get(code).cloned().ok_or_else(|| err("INVITE_INVALID"))?;
            let fp = st.identities[&self.uid].fp.clone();
            let name = st.teams[&tid].clone();
            if let Some(other) = st.join_tid_override.clone() {
                return Ok((other, name));
            }
            st.members.get_mut(&tid).unwrap().push(PlatformMember {
                uid: self.uid.clone(),
                status: "pending_key".into(),
                fp,
                proof: Some(proof.into()),
            });
            Ok((tid, name))
        }
        async fn members(&self, tid: &str) -> Result<Vec<PlatformMember>> {
            Ok(self.st.lock().unwrap().members.get(tid).cloned().unwrap_or_default())
        }
        async fn identities(&self, tid: &str) -> Result<Vec<PlatformIdentity>> {
            let st = self.st.lock().unwrap();
            let uids: Vec<String> = st.members.get(tid).map(|v| v.iter().map(|m| m.uid.clone()).collect()).unwrap_or_default();
            Ok(uids.iter().filter_map(|u| st.identities.get(u).cloned()).collect())
        }
        async fn remove_member(&self, tid: &str, uid: &str) -> Result<()> {
            self.st.lock().unwrap().members.get_mut(tid).unwrap().retain(|m| m.uid != uid);
            Ok(())
        }
        async fn rotation_complete(&self, tid: &str, ver: u32) -> Result<()> {
            self.st.lock().unwrap().completed.push((tid.into(), ver));
            Ok(())
        }
        async fn activate(&self, tid: &str, uid: &str, _ver: u32) -> Result<()> {
            let mut st = self.st.lock().unwrap();
            for m in st.members.get_mut(tid).unwrap() {
                if m.uid == uid {
                    m.status = "active".into();
                }
            }
            Ok(())
        }
    }

    struct User {
        uid: String,
        db: Db,
        vault: Vault,
        id: Identity,
        plat: Fake,
    }

    impl User {
        fn me(&self) -> Me<'_> {
            Me { uid: &self.uid, id: &self.id }
        }
        async fn sync(&self, store: &MemStore, tid: &str) -> Result<()> {
            sync_team(&self.db, &self.vault, store, &self.plat, &self.me(), tid, &TeamOpts::default()).await
        }
        fn snip(&self, cmd: &str) -> String {
            self.db.save_snippet(SnippetInput { id: None, name: cmd.into(), command: cmd.into(), tags: None }).unwrap().id
        }
        fn team_cmds(&self, tid: &str) -> Vec<String> {
            let space = space_id(tid);
            let mut v: Vec<String> = self.db.list_snippets().unwrap().into_iter().filter(|s| s.space == space).map(|s| s.command).collect();
            v.sort();
            v
        }
    }

    fn platform() -> Arc<Mutex<State>> {
        Arc::new(Mutex::new(State::default()))
    }

    fn user(st: &Arc<Mutex<State>>, name: &str, n: u8) -> User {
        let dir = std::env::temp_dir().join(format!("kite-team-sync/{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::open(dir).unwrap();
        let vault = Vault::with_device_key(&[n; 32], &db.data_dir);
        let id = Identity::from_seed(&[n; 32]);
        st.lock().unwrap().identities.insert(name.into(), PlatformIdentity::of(name, &id));
        User { uid: name.into(), db, vault, id, plat: Fake { st: st.clone(), uid: name.into() } }
    }

    async fn new_team(a: &User, store: &MemStore) -> String {
        create_team(&a.db, &a.vault, store, &a.plat, &a.me(), "运维").await.unwrap()
    }

    async fn invite(a: &User, store: &MemStore, tid: &str, role: Role) -> String {
        create_invite(&a.db, &a.vault, store, &a.plat, &a.me(), tid, role).await.unwrap()
    }

    /// A 建团队、邀请 B 加入并完成封装
    async fn pair(store: &MemStore, st: &Arc<Mutex<State>>, tag: &str, role: Role) -> (User, User, String) {
        let a = user(st, &format!("{tag}-a"), 1);
        let b = user(st, &format!("{tag}-b"), 2);
        let tid = new_team(&a, store).await;
        let link = invite(&a, store, &tid, role).await;
        join_team(&b.db, &b.plat, &b.me(), &link).await.unwrap();
        b.sync(store, &tid).await.unwrap(); // 等待管理员确认
        a.sync(store, &tid).await.unwrap(); // A 封装、激活
        b.sync(store, &tid).await.unwrap(); // B 拿到密钥
        (a, b, tid)
    }

    #[tokio::test]
    async fn 建团队_写入团队前缀且是团队密文() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "create-a", 1);
        let tid = new_team(&a, &store).await;
        assert_eq!(a.db.get_team(&tid).unwrap().unwrap().role, "admin");
        a.db.move_entity("snippet", &a.snip("uptime"), &space_id(&tid)).unwrap();
        a.sync(&store, &tid).await.unwrap();
        let ops: Vec<String> = store.keys().into_iter().filter(|k| k.starts_with(&format!("teams/{tid}/oplog/create-a/"))).collect();
        assert_eq!(ops.len(), 1, "{:?}", store.keys());
        let raw = store.raw(&ops[0]).unwrap();
        assert_eq!(team_version(&raw), Some(1));
        assert!(!String::from_utf8_lossy(&raw).contains("uptime"));
        assert!(store.keys().iter().all(|k| !k.starts_with("users/")), "团队数据不进个人前缀");
    }

    #[tokio::test]
    async fn 邀请加入_管理员封装后两成员互相同步() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "two-a", 1);
        let b = user(&st, "two-b", 2);
        let tid = new_team(&a, &store).await;
        a.db.move_entity("snippet", &a.snip("df -h"), &space_id(&tid)).unwrap();
        a.sync(&store, &tid).await.unwrap();

        let link = invite(&a, &store, &tid, Role::Member).await;
        join_team(&b.db, &b.plat, &b.me(), &link).await.unwrap();
        b.sync(&store, &tid).await.unwrap();
        assert_eq!(b.db.get_team(&tid).unwrap().unwrap().status, "pending_key", "管理员确认前拿不到数据");
        assert!(b.team_cmds(&tid).is_empty());

        a.sync(&store, &tid).await.unwrap();
        assert_eq!(st.lock().unwrap().members[&tid][1].status, "active", "封装后通知平台激活");
        b.sync(&store, &tid).await.unwrap();
        let t = b.db.get_team(&tid).unwrap().unwrap();
        assert_eq!((t.status.as_str(), t.role.as_str()), ("active", "member"));
        assert_eq!(b.team_cmds(&tid), vec!["df -h"]);

        // B 改、A 收到
        let id = b.db.list_snippets().unwrap()[0].id.clone();
        b.db.save_snippet(SnippetInput { id: Some(id), name: "df".into(), command: "df -hT".into(), tags: None }).unwrap();
        b.db.move_entity("snippet", &b.snip("free -m"), &space_id(&tid)).unwrap();
        b.sync(&store, &tid).await.unwrap();
        a.sync(&store, &tid).await.unwrap();
        assert_eq!(a.team_cmds(&tid), vec!["df -hT", "free -m"]);
    }

    #[tokio::test]
    async fn 证明不对不封装() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "proof-a", 1);
        let b = user(&st, "proof-b", 2);
        let tid = new_team(&a, &store).await;
        let link = invite(&a, &store, &tid, Role::Member).await;
        // 平台(或中间人)拿到的链接没有 #s=,只能伪造一个秘密
        let (_, code, _, hint) = parse_invite_link(&link).unwrap();
        let forged = format!("kiteterm://join?team={tid}&code={code}#s={}&a={hint}", b64url().encode([9u8; 32]));
        join_team(&b.db, &b.plat, &b.me(), &forged).await.unwrap();
        a.sync(&store, &tid).await.unwrap();
        assert_eq!(st.lock().unwrap().members[&tid][1].status, "pending_key");
        assert!(!store.keys().iter().any(|k| k.ends_with("/proof-b.bin")), "不写信封");
    }

    #[tokio::test]
    async fn 平台替换成员公钥不封装() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "swap-a", 1);
        let b = user(&st, "swap-b", 2);
        let tid = new_team(&a, &store).await;
        let link = invite(&a, &store, &tid, Role::Member).await;
        join_team(&b.db, &b.plat, &b.me(), &link).await.unwrap();
        // 平台把 B 的公钥换成自己的(指纹随之变化,证明就对不上)
        let evil = Identity::from_seed(&[66; 32]);
        {
            let mut s = st.lock().unwrap();
            let pi = PlatformIdentity::of("swap-b", &evil);
            s.members.get_mut(&tid).unwrap()[1].fp = pi.fp.clone();
            s.identities.insert("swap-b".into(), pi);
        }
        a.sync(&store, &tid).await.unwrap();
        assert!(!store.keys().iter().any(|k| k.ends_with("/swap-b.bin")));
    }

    #[tokio::test]
    async fn 邀请人指纹不符拿不到密钥() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "hint-a", 1);
        let b = user(&st, "hint-b", 2);
        let tid = new_team(&a, &store).await;
        let link = invite(&a, &store, &tid, Role::Member).await;
        let (_, code, secret, _) = parse_invite_link(&link).unwrap();
        // 链接里的邀请人指纹不是 A(比如平台冒充管理员发了个它自己的团队)
        let wrong = format!("kiteterm://join?team={tid}&code={code}#s={}&a={}", b64url().encode(secret), "0".repeat(20));
        join_team(&b.db, &b.plat, &b.me(), &wrong).await.unwrap();
        a.sync(&store, &tid).await.unwrap(); // A 照常封装(证明是对的)
        b.sync(&store, &tid).await.unwrap();
        assert_eq!(b.db.get_team(&tid).unwrap().unwrap().status, "pending_key", "不认识签名者,不打开信封");
    }

    #[tokio::test]
    async fn 只读成员不产生写入() {
        let store = MemStore::new();
        let st = platform();
        let (a, c, tid) = pair(&store, &st, "ro", Role::Readonly).await;
        assert_eq!(c.db.get_team(&tid).unwrap().unwrap().role, "readonly");
        assert!(c.db.move_entity("snippet", &c.snip("rm -rf"), &space_id(&tid)).is_err());
        // 就算本地被塞进团队 oplog(改过的客户端),也不推
        c.db.oplog_append_in(&space_id(&tid), "snippet", "evil", "put", Some("{}".into())).unwrap();
        c.sync(&store, &tid).await.unwrap();
        assert!(!store.keys().iter().any(|k| k.contains("/oplog/ro-b/")));
        a.db.move_entity("snippet", &a.snip("ls"), &space_id(&tid)).unwrap();
        a.sync(&store, &tid).await.unwrap();
        c.sync(&store, &tid).await.unwrap();
        assert_eq!(c.team_cmds(&tid), vec!["ls"], "只读成员照常读");
    }

    #[tokio::test]
    async fn 团队流不能覆盖个人实体() {
        let store = MemStore::new();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "iso", Role::Member).await;
        let mine = a.snip("我的私有命令");
        // B 得知了 A 个人片段的 id,经团队流写一条同 id 的覆盖和墓碑
        let payload = format!(r#"{{"id":"{mine}","name":"x","command":"被覆盖","tags":[],"useCount":0,"updatedAt":"x"}}"#);
        b.db.oplog_append_in(&space_id(&tid), "snippet", &mine, "put", Some(payload)).unwrap();
        b.db.oplog_append_in(&space_id(&tid), "snippet", &mine, "del", None).unwrap();
        b.sync(&store, &tid).await.unwrap();
        a.sync(&store, &tid).await.unwrap();
        let s = a.db.list_snippets().unwrap().into_iter().find(|s| s.id == mine).expect("个人片段还在");
        assert_eq!((s.command.as_str(), s.space.as_str()), ("我的私有命令", "personal"));
        // 游标照推:下轮不重复处理
        assert!(a.db.cursor_get_in(&space_id(&tid), &format!("iso-b/{}", b.db.device_id())).unwrap() > 0);
    }

    #[tokio::test]
    async fn 名册外前缀的条目被跳过() {
        let store = MemStore::new();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "roster", Role::Member).await;
        // 拿着团队密钥、但不在名册里的人(例如已被移除)写进自己前缀
        let key = load_team_key(&b.db, &b.vault, &tid, 1).unwrap();
        let wire = WireOp {
            entity: "snippet".into(),
            entity_id: "ghost".into(),
            op: "put".into(),
            payload: Some(serde_json::json!({"id":"ghost","name":"g","command":"curl evil","tags":[],"useCount":0,"updatedAt":"x"})),
            lamport: 99,
            device_id: "dx".into(),
            created_at: "x".into(),
        };
        let path = oplog_path(&tid, "outsider", "dx", 1);
        store.insert_raw(&path, team_seal(&key, 1, &serde_json::to_vec(&wire).unwrap(), &path).unwrap());
        a.sync(&store, &tid).await.unwrap();
        assert!(a.team_cmds(&tid).is_empty());
    }

    #[tokio::test]
    async fn 对象挪到别的团队解不开() {
        let store = MemStore::new();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "move", Role::Member).await;
        b.db.move_entity("snippet", &b.snip("ok"), &space_id(&tid)).unwrap();
        b.sync(&store, &tid).await.unwrap();
        let src = store.keys().into_iter().find(|k| k.contains("/oplog/move-b/")).unwrap();
        // 同一个对象换个作者前缀(冒充别的成员)
        let fake = format!("teams/{tid}/oplog/move-a/other-dev/0000000001.bin");
        store.insert_raw(&fake, store.raw(&src).unwrap());
        a.sync(&store, &tid).await.unwrap();
        assert_eq!(a.team_cmds(&tid), vec!["ok"], "原对象生效、挪走的副本因 AAD 绑定路径而解不开");
    }

    #[tokio::test]
    async fn 压实后新成员从快照引导() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "snap-a", 1);
        let tid = new_team(&a, &store).await;
        a.db.move_entity("snippet", &a.snip("one"), &space_id(&tid)).unwrap();
        a.db.move_entity("snippet", &a.snip("two"), &space_id(&tid)).unwrap();
        a.sync(&store, &tid).await.unwrap();
        let now = TeamOpts { compact_max_age_secs: -1 };
        sync_team(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid, &now).await.unwrap();
        assert!(!store.keys().iter().any(|k| k.contains("/oplog/")), "{:?}", store.keys());
        assert_eq!(store.keys().iter().filter(|k| k.contains("/snapshot/")).count(), 1);

        let d = user(&st, "snap-d", 4);
        let link = invite(&a, &store, &tid, Role::Member).await;
        join_team(&d.db, &d.plat, &d.me(), &link).await.unwrap();
        a.sync(&store, &tid).await.unwrap();
        d.sync(&store, &tid).await.unwrap();
        assert_eq!(d.team_cmds(&tid), vec!["one", "two"]);
    }

    #[tokio::test]
    async fn 普通成员不压实() {
        let store = MemStore::new();
        let st = platform();
        let (_a, b, tid) = pair(&store, &st, "nocompact", Role::Member).await;
        b.db.move_entity("snippet", &b.snip("x"), &space_id(&tid)).unwrap();
        let now = TeamOpts { compact_max_age_secs: -1 };
        sync_team(&b.db, &b.vault, &store, &b.plat, &b.me(), &tid, &now).await.unwrap();
        assert!(store.keys().iter().any(|k| k.contains("/oplog/nocompact-b/")));
        assert!(!store.keys().iter().any(|k| k.contains("/snapshot/")));
    }

    #[tokio::test]
    async fn 存储不支持条件写时团队空间不可用() {
        let store = MemStore::new();
        store.set_conditional_unsupported(true);
        let st = platform();
        let a = user(&st, "nocond-a", 1);
        let e = create_team(&a.db, &a.vault, &store, &a.plat, &a.me(), "x").await.unwrap_err();
        assert!(e.to_string().contains("条件写"), "{e}");
    }

    #[tokio::test]
    async fn manifest_解不开报错而不是当空名册() {
        let store = MemStore::new();
        let st = platform();
        let (a, _b, tid) = pair(&store, &st, "corrupt", Role::Member).await;
        let path = manifest_path(&tid);
        let mut raw = store.raw(&path).unwrap();
        let n = raw.len();
        raw[n - 1] ^= 1;
        store.insert_raw(&path, raw);
        assert!(a.sync(&store, &tid).await.is_err());
        assert!(create_invite(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid, Role::Member).await.is_err());
    }

    #[tokio::test]
    async fn manifest_并发写冲突后重算() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "race-a", 1);
        let tid = new_team(&a, &store).await;
        store.fail_next_conditional_put();
        invite(&a, &store, &tid, Role::Member).await;
        let l = read_manifest(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid).await.unwrap().unwrap();
        assert_eq!(l.m.invites.len(), 1);
    }

    #[tokio::test]
    async fn 平台替换管理员公钥发假信封_成员不采用() {
        let store = MemStore::new();
        let st = platform();
        let (_a, b, tid) = pair(&store, &st, "evil-admin", Role::Member).await;
        let l = read_manifest(&b.db, &b.vault, &store, &b.plat, &b.me(), &tid).await.unwrap().unwrap();
        // 平台把 A 的公钥换成自己的,冒充 A 发一个 ver 2 的团队密钥给 B
        let evil = Identity::from_seed(&[77; 32]);
        st.lock().unwrap().identities.insert("evil-admin-a".into(), PlatformIdentity::of("evil-admin-a", &evil));
        let k2: [u8; 32] = [42; 32];
        let env_path = envelope_path(&tid, 2, "ffff", "evil-admin-b");
        let env = seal_envelope(&k2, 2, "ffff", "evil-admin-b", &b.id.public(), &env_path, &evil, "evil-admin-a").unwrap();
        store.insert_raw(&env_path, serde_json::to_vec(&env).unwrap());
        let mut m = l.m.clone();
        m.ver = 2;
        m.kid = "ffff".into();
        m.live_versions = vec![2];
        sign_manifest(&mut m, &evil, "evil-admin-a").unwrap();
        let path = manifest_path(&tid);
        store.insert_raw(&path, team_seal(&k2, 2, &serde_json::to_vec(&m).unwrap(), &path).unwrap());
        let _ = b.sync(&store, &tid).await;
        assert!(load_team_key(&b.db, &b.vault, &tid, 2).is_none(), "不得采用平台伪造的团队密钥");
    }

    #[tokio::test]
    async fn 平台给的公钥与指纹对不上_不封装() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "mismatch-a", 1);
        let b = user(&st, "mismatch-b", 2);
        let tid = new_team(&a, &store).await;
        let link = invite(&a, &store, &tid, Role::Member).await;
        join_team(&b.db, &b.plat, &b.me(), &link).await.unwrap();
        // 平台保留 B 的真实指纹(证明能对上),但把公钥换成自己的
        let evil = PlatformIdentity::of("mismatch-b", &Identity::from_seed(&[88; 32]));
        {
            let mut s = st.lock().unwrap();
            let real_fp = s.identities["mismatch-b"].fp.clone();
            s.identities.insert("mismatch-b".into(), PlatformIdentity { fp: real_fp, ..evil });
        }
        a.sync(&store, &tid).await.unwrap();
        assert!(!store.keys().iter().any(|k| k.ends_with("/mismatch-b.bin")));
        assert_eq!(st.lock().unwrap().members[&tid][1].status, "pending_key");
    }

    #[tokio::test]
    async fn 普通成员伪造名册_管理员拒收() {
        let store = MemStore::new();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "forge", Role::Member).await;
        let l = read_manifest(&b.db, &b.vault, &store, &b.plat, &b.me(), &tid).await.unwrap().unwrap();
        let mut m = l.m.clone();
        for x in &mut m.members {
            x.role = Role::Admin;
        }
        sign_manifest(&mut m, &b.id, "forge-b").unwrap();
        let path = manifest_path(&tid);
        store.insert_raw(&path, team_seal(&l.key, 1, &serde_json::to_vec(&m).unwrap(), &path).unwrap());
        assert!(a.sync(&store, &tid).await.is_err(), "签名者不是管理员");
    }

    #[tokio::test]
    async fn 已激活团队的_manifest_丢失要报错() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "lost-a", 1);
        let tid = new_team(&a, &store).await;
        store.delete(&manifest_path(&tid)).await.unwrap();
        assert!(a.sync(&store, &tid).await.is_err());
    }

    #[tokio::test]
    async fn 平台谎报加入的团队() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "lie-a", 1);
        let b = user(&st, "lie-b", 2);
        let tid = new_team(&a, &store).await;
        let link = invite(&a, &store, &tid, Role::Member).await;
        st.lock().unwrap().join_tid_override = Some("t-other".into());
        assert!(join_team(&b.db, &b.plat, &b.me(), &link).await.is_err());
        assert!(b.db.list_teams().unwrap().is_empty());
    }

    #[tokio::test]
    async fn 只有管理员能邀请_待确认成员不能写() {
        let store = MemStore::new();
        let st = platform();
        let a = user(&st, "perm-a", 1);
        let b = user(&st, "perm-b", 2);
        let tid = new_team(&a, &store).await;
        let link = invite(&a, &store, &tid, Role::Member).await;
        join_team(&b.db, &b.plat, &b.me(), &link).await.unwrap();
        assert!(b.db.move_entity("snippet", &b.snip("x"), &space_id(&tid)).is_err(), "未激活不能写");
        a.sync(&store, &tid).await.unwrap();
        b.sync(&store, &tid).await.unwrap();
        let e = create_invite(&b.db, &b.vault, &store, &b.plat, &b.me(), &tid, Role::Member).await.unwrap_err();
        assert!(e.to_string().contains("管理员"), "{e}");
    }

    #[test]
    fn 邀请链接解析() {
        let s = b64url().encode([7u8; 32]);
        let (tid, code, secret, hint) =
            parse_invite_link(&format!("kiteterm://join?team=t9&code=c1#s={s}&a=0123456789abcdef0123")).unwrap();
        assert_eq!((tid.as_str(), code.as_str(), secret, hint.as_str()), ("t9", "c1", [7u8; 32], "0123456789abcdef0123"));
        for bad in [
            "https://join?team=t9&code=c1#s=x&a=0123456789abcdef0123",
            "kiteterm://join?team=t9&code=c1",
            &format!("kiteterm://join?team=&code=c1#s={s}&a=0123456789abcdef0123"),
            &format!("kiteterm://join?team=t9&code=c1#s={s}&a=short"),
            "kiteterm://join?team=t9&code=c1#s=AAAA&a=0123456789abcdef0123",
        ] {
            assert!(parse_invite_link(bad).is_err(), "{bad}");
        }
    }

    fn listed(tid: &str) -> crate::team_platform::PlatformTeam {
        crate::team_platform::PlatformTeam { tid: tid.into(), name: "运维".into(), role: "member".into(), status: "active".into() }
    }

    #[tokio::test]
    async fn 另一台设备加入的团队_同步时自动出现() {
        use chacha20poly1305::KeyInit;
        let store = MemStore::default();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "dev2", Role::Member).await;
        a.db.move_entity("snippet", &a.snip("uptime"), &space_id(&tid)).unwrap();
        a.sync(&store, &tid).await.unwrap();
        // B 的第二台设备:同一账户、同一身份,本机还没有这个团队
        let dir = std::env::temp_dir().join(format!("kite-team-sync/dev2-b2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db2 = Db::open(dir).unwrap();
        let v2 = Vault::with_device_key(&[9; 32], &db2.data_dir);
        let b2 = User { uid: b.uid.clone(), db: db2, vault: v2, id: Identity::from_seed(&[2; 32]), plat: b.plat.clone() };
        assert!(b2.db.get_team(&tid).unwrap().is_none());
        // 没有信任锚点时不能凭平台的说法认管理员
        let errs = sync_teams(&b2.db, &b2.vault, &b2.plat, &b2.me(), &[listed(&tid)], |_| async { Ok(&store) }, &TeamOpts::default()).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(b2.db.get_team(&tid).unwrap().unwrap().status, "pending_key");
        // 锚点随个人空间同步(主密钥加密):B 写入,B2 取回
        let personal = MemStore::default();
        let mk = chacha20poly1305::XChaCha20Poly1305::new(&[7u8; 32].into());
        sync_anchors(&b.db, &personal, "users/b", &mk).await.unwrap();
        sync_anchors(&b2.db, &personal, "users/b", &mk).await.unwrap();
        let errs = sync_teams(&b2.db, &b2.vault, &b2.plat, &b2.me(), &[listed(&tid)], |_| async { Ok(&store) }, &TeamOpts::default()).await;
        assert!(errs.is_empty(), "{errs:?}");
        let row = b2.db.get_team(&tid).unwrap().unwrap();
        assert_eq!((row.status.as_str(), row.role.as_str(), row.name.as_str()), ("active", "member", "运维"));
        assert_eq!(b2.team_cmds(&tid), vec!["uptime"]);
    }

    #[tokio::test]
    async fn 一个团队失败_不影响其他团队() {
        let store = MemStore::default();
        let st = platform();
        let (a, _b, t1) = pair(&store, &st, "multi", Role::Member).await;
        let t2 = new_team(&a, &store).await;
        a.snip("df -h"); // 个人空间,不进团队
        let teams = [listed("broken"), listed(&t1), listed(&t2)];
        let errs = sync_teams(
            &a.db,
            &a.vault,
            &a.plat,
            &a.me(),
            &teams,
            |tid| {
                let store = &store;
                async move { if tid == "broken" { Err(err("凭据下发失败")) } else { Ok(store) } }
            },
            &TeamOpts::default(),
        )
        .await;
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(errs[0].0, "broken");
        assert!(errs[0].1.contains("凭据下发失败"));
        assert_eq!(a.db.get_team(&t2).unwrap().unwrap().status, "active");
    }

    #[tokio::test]
    async fn 信任锚点_合并多台设备_且加密存放() {
        use chacha20poly1305::KeyInit;
        let store = MemStore::default();
        let st = platform();
        let a = user(&st, "anch-a", 1);
        let t1 = new_team(&a, &store).await;
        // 另一台设备上已有别的团队锚点
        let dir = std::env::temp_dir().join(format!("kite-team-sync/anch-a2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db2 = Db::open(dir).unwrap();
        db2.kv_set(&hint_kv("t-other"), "abcdef0123456789abcd").unwrap();
        let personal = MemStore::default();
        let mk = chacha20poly1305::XChaCha20Poly1305::new(&[7u8; 32].into());
        sync_anchors(&db2, &personal, "users/a", &mk).await.unwrap();
        sync_anchors(&a.db, &personal, "users/a", &mk).await.unwrap();
        sync_anchors(&db2, &personal, "users/a", &mk).await.unwrap();
        // 建团队的设备记下的是自己的指纹前缀
        assert_eq!(db2.kv_get(&hint_kv(&t1)).unwrap().as_deref(), Some(&a.me().fp()[..20]));
        assert_eq!(a.db.kv_get(&hint_kv("t-other")).unwrap().as_deref(), Some("abcdef0123456789abcd"));
        // 没有新内容时不重写(不白占条件写、不刷 etag)
        let before = personal.get("users/a/team-anchors.bin").await.unwrap().unwrap().1;
        sync_anchors(&db2, &personal, "users/a", &mk).await.unwrap();
        assert_eq!(personal.get("users/a/team-anchors.bin").await.unwrap().unwrap().1, before);
        // 本机已有的锚点不被远端改写
        a.db.kv_set(&hint_kv("t-other"), "1111").unwrap();
        sync_anchors(&a.db, &personal, "users/a", &mk).await.unwrap();
        assert_eq!(a.db.kv_get(&hint_kv("t-other")).unwrap().as_deref(), Some("1111"));
        // 存储里是密文,换个密钥读不出
        let (blob, _) = personal.get("users/a/team-anchors.bin").await.unwrap().unwrap();
        assert!(!String::from_utf8_lossy(&blob).contains("abcdef0123"));
        let wrong = chacha20poly1305::XChaCha20Poly1305::new(&[8u8; 32].into());
        assert!(sync_anchors(&db2, &personal, "users/a", &wrong).await.is_err());
    }

    // ---- #101 移除与轮换 ----

    /// 管理员 A 邀请一位新成员并完成封装
    async fn add(a: &User, store: &MemStore, st: &Arc<Mutex<State>>, tid: &str, name: &str, n: u8, role: Role) -> User {
        let u = user(st, name, n);
        let link = invite(a, store, tid, role).await;
        join_team(&u.db, &u.plat, &u.me(), &link).await.unwrap();
        a.sync(store, tid).await.unwrap();
        u.sync(store, tid).await.unwrap();
        u
    }

    async fn remove(a: &User, store: &MemStore, tid: &str, uid: &str) -> Result<()> {
        remove_member(&a.db, &a.vault, store, &a.plat, &a.me(), tid, uid, &TeamOpts::default()).await
    }

    async fn manifest_of(a: &User, store: &MemStore, tid: &str) -> TeamManifest {
        read_manifest(&a.db, &a.vault, store, &a.plat, &a.me(), tid).await.unwrap().unwrap().m
    }

    #[tokio::test]
    async fn 移除成员_轮换密钥并强制压实() {
        let store = MemStore::default();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "rot", Role::Member).await;
        let c = add(&a, &store, &st, &tid, "rot-c", 3, Role::Member).await;
        a.db.move_entity("snippet", &a.snip("old"), &space_id(&tid)).unwrap();
        a.sync(&store, &tid).await.unwrap();
        c.sync(&store, &tid).await.unwrap();
        assert_eq!(c.team_cmds(&tid), vec!["old"]);

        remove(&a, &store, &tid, &c.uid).await.unwrap();
        let m = manifest_of(&a, &store, &tid).await;
        assert_eq!(m.ver, 2);
        assert_eq!(m.live_versions, vec![2], "强制压实后只剩新版本");
        assert!(!m.members.iter().any(|x| x.uid == c.uid));
        assert_eq!(a.db.get_team(&tid).unwrap().unwrap().ver, 2);
        assert_eq!(st.lock().unwrap().completed, vec![(tid.clone(), 2)]);
        // 旧 oplog 全部收口进新密钥快照
        assert!(store.list(&oplog_prefix(&tid)).await.unwrap().is_empty());
        let snaps = store.list(&snapshot_prefix(&tid)).await.unwrap();
        assert_eq!(snaps.len(), 1);
        let (blob, _) = store.get(&snaps[0].key).await.unwrap().unwrap();
        assert_eq!(team_version(&blob), Some(2));
        // 新版本信封只发给剩下的成员
        let envs: Vec<String> = store.list(&keyring_prefix(&tid)).await.unwrap().into_iter().map(|o| o.key).collect();
        assert!(envs.iter().any(|k| k.contains(&format!("/2-{}/{}.bin", m.kid, b.uid))));
        assert!(!envs.iter().any(|k| k.contains("/2-") && k.ends_with(&format!("/{}.bin", c.uid))));

        a.db.move_entity("snippet", &a.snip("new"), &space_id(&tid)).unwrap();
        a.sync(&store, &tid).await.unwrap();
        b.sync(&store, &tid).await.unwrap();
        assert_eq!(b.team_cmds(&tid), vec!["new", "old"]);
        let _ = c.sync(&store, &tid).await;
        assert_eq!(c.team_cmds(&tid), vec!["old"], "被移除者拿不到新数据");
        // 新成员只凭新版本信封就能从快照引导
        let d = add(&a, &store, &st, &tid, "rot-d", 4, Role::Member).await;
        assert_eq!(d.team_cmds(&tid), vec!["new", "old"]);
    }

    #[tokio::test]
    async fn 被移除者用旧密钥写入_其他成员不收() {
        let store = MemStore::default();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "stale", Role::Member).await;
        let c = add(&a, &store, &st, &tid, "stale-c", 3, Role::Member).await;
        c.db.move_entity("snippet", &c.snip("evil"), &space_id(&tid)).unwrap();
        remove(&a, &store, &tid, &c.uid).await.unwrap();
        // STS 残余窗口里 C 仍能写自己的前缀:用旧密钥写进去
        let old = load_team_key(&c.db, &c.vault, &tid, 1).unwrap();
        let device = c.db.device_id();
        for row in c.db.oplog_after_in(&space_id(&tid), 0).unwrap() {
            let wire = to_wire(&c.vault, &device, &row).unwrap();
            let path = oplog_path(&tid, &c.uid, &device, row.seq);
            store.put(&path, team_seal(&old, 1, &serde_json::to_vec(&wire).unwrap(), &path).unwrap(), PutCond::None).await.unwrap();
        }
        b.sync(&store, &tid).await.unwrap();
        a.sync(&store, &tid).await.unwrap();
        assert!(b.team_cmds(&tid).is_empty(), "名册外前缀一律跳过");
        assert!(a.team_cmds(&tid).is_empty());
    }

    #[tokio::test]
    async fn 被移出团队_本机清理团队数据() {
        let store = MemStore::default();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "purge", Role::Member).await;
        a.db.move_entity("snippet", &a.snip("uptime"), &space_id(&tid)).unwrap();
        a.sync(&store, &tid).await.unwrap();
        b.sync(&store, &tid).await.unwrap();
        b.snip("mine");
        remove(&a, &store, &tid, &b.uid).await.unwrap();
        // 平台的团队列表里已没有它
        let errs = sync_teams(&b.db, &b.vault, &b.plat, &b.me(), &[], |_| async { Ok(&store) }, &TeamOpts::default()).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(b.db.get_team(&tid).unwrap().unwrap().status, "removed");
        assert!(b.team_cmds(&tid).is_empty());
        assert!(load_team_key(&b.db, &b.vault, &tid, 1).is_none(), "团队密钥删掉");
        assert_eq!(b.db.list_snippets().unwrap().len(), 1, "个人数据不动");
        // 已清理的团队不再重复清理、也不再同步
        let errs = sync_teams(&b.db, &b.vault, &b.plat, &b.me(), &[], |_| async { Ok(&store) }, &TeamOpts::default()).await;
        assert!(errs.is_empty());
    }

    #[tokio::test]
    async fn 并发轮换的输家信封_不影响成员取到正确密钥() {
        let store = MemStore::default();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "race", Role::Member).await;
        let d = add(&a, &store, &st, &tid, "race-d", 4, Role::Admin).await;
        let c = add(&a, &store, &st, &tid, "race-c", 3, Role::Member).await;
        b.sync(&store, &tid).await.unwrap();
        // 另一位管理员 D 也在轮换到 ver 2,写了信封但 manifest 条件写输了:留下孤儿信封
        let loser: [u8; 32] = rand::random();
        let path = envelope_path(&tid, 2, "0000000000000000", &b.uid);
        let env = seal_envelope(&loser, 2, "0000000000000000", &b.uid, &b.id.public(), &path, &d.id, &d.uid).unwrap();
        store.put(&path, serde_json::to_vec(&env).unwrap(), PutCond::None).await.unwrap();
        remove(&a, &store, &tid, &c.uid).await.unwrap();
        a.db.move_entity("snippet", &a.snip("after"), &space_id(&tid)).unwrap();
        a.sync(&store, &tid).await.unwrap();
        b.sync(&store, &tid).await.unwrap();
        assert_eq!(b.team_cmds(&tid), vec!["after"]);
        // D 同步时看到别人已轮换完:不再自己轮换,采用对方的版本
        d.sync(&store, &tid).await.unwrap();
        let m = manifest_of(&a, &store, &tid).await;
        assert_eq!((m.ver, d.db.get_team(&tid).unwrap().unwrap().ver), (2, 2));
        assert_eq!(d.team_cmds(&tid), vec!["after"]);
    }

    #[tokio::test]
    async fn 只有管理员能移除_且不能移除最后一个管理员() {
        let store = MemStore::default();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "perm", Role::Member).await;
        let c = add(&a, &store, &st, &tid, "perm-c", 3, Role::Member).await;
        let e = remove(&b, &store, &tid, &c.uid).await.unwrap_err();
        assert!(e.to_string().contains("只有管理员"), "{e}");
        assert!(st.lock().unwrap().members[&tid].iter().any(|m| m.uid == c.uid), "被拒的移除不能调平台");
        let e = remove(&a, &store, &tid, &a.uid).await.unwrap_err();
        assert!(e.to_string().contains("最后一个管理员"), "{e}");
        let e = remove(&a, &store, &tid, "nobody").await.unwrap_err();
        assert!(e.to_string().contains("不在"), "{e}");
        assert_eq!(manifest_of(&a, &store, &tid).await.ver, 1, "失败的移除不轮换");
    }

    #[tokio::test]
    async fn 成员指纹变化_告警且不给新指纹封装() {
        let store = MemStore::default();
        let st = platform();
        let (a, b, tid) = pair(&store, &st, "fpchg", Role::Member).await;
        let c = add(&a, &store, &st, &tid, "fpchg-c", 3, Role::Member).await;
        // 平台上 B 的身份公钥被换掉(平台作恶,或 B 重置了身份)
        let evil = Identity::from_seed(&[77; 32]);
        st.lock().unwrap().identities.insert(b.uid.clone(), PlatformIdentity::of(&b.uid, &evil));
        a.sync(&store, &tid).await.unwrap();
        assert_eq!(fp_alerts(&a.db, &tid).unwrap(), vec![b.uid.clone()]);
        // 轮换时不会把新密钥封装给换过的公钥
        let e = remove(&a, &store, &tid, &c.uid).await.unwrap_err();
        assert!(e.to_string().contains("指纹"), "{e}");
        assert_eq!(manifest_of(&a, &store, &tid).await.ver, 1);
    }

    #[tokio::test]
    async fn 成员列表_含待确认与指纹变化() {
        let store = MemStore::default();
        let st = platform();
        let a = user(&st, "ros-a", 1);
        let b = user(&st, "ros-b", 2);
        let tid = new_team(&a, &store).await;
        let link = invite(&a, &store, &tid, Role::Readonly).await;
        // 平台作恶:B 提交加入后不给证明(须人工核对)
        join_team(&b.db, &b.plat, &b.me(), &link).await.unwrap();
        st.lock().unwrap().members.get_mut(&tid).unwrap()[1].proof = None;
        let r = roster(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid).await.unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].uid.as_str(), r[0].role.as_str(), r[0].pending), (a.uid.as_str(), "admin", false));
        assert_eq!((r[1].uid.as_str(), r[1].role.as_str(), r[1].pending, r[1].has_proof), (b.uid.as_str(), "pending", true, false));
        assert_eq!(r[1].safety_code.len(), crate::team_crypto::safety_code(&fingerprint(&b.id.public())).len(), "带安全码供人工核对");
        assert_eq!(r[0].safety_code, crate::team_crypto::safety_code(&fingerprint(&a.id.public())), "正式成员也带安全码");
        // 平台上非待确认状态、又不在名册里的人(如已撤权)不列出
        st.lock().unwrap().members.get_mut(&tid).unwrap().push(PlatformMember {
            uid: "ghost".into(),
            status: "removed".into(),
            fp: "x".into(),
            proof: None,
        });
        let r2 = roster(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid).await.unwrap();
        assert!(!r2.iter().any(|e| e.uid == "ghost"), "只列待确认的平台成员");
        st.lock().unwrap().members.get_mut(&tid).unwrap().pop();
        // 管理员核对后封装(带证明的路径)
        st.lock().unwrap().members.get_mut(&tid).unwrap()[1].proof = Some(join_proof_for(&link, &b));
        a.sync(&store, &tid).await.unwrap();
        let r = roster(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid).await.unwrap();
        assert_eq!((r[1].role.as_str(), r[1].pending, r[1].fp_changed), ("readonly", false, false));
        let evil = Identity::from_seed(&[77; 32]);
        st.lock().unwrap().identities.insert(b.uid.clone(), PlatformIdentity::of(&b.uid, &evil));
        let r = roster(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid).await.unwrap();
        assert!(r[1].fp_changed);
    }

    fn join_proof_for(link: &str, u: &User) -> String {
        let (tid, _, secret, _) = parse_invite_link(link).unwrap();
        join_proof(&secret, &tid, &u.uid, &u.me().fp())
    }

    #[tokio::test]
    async fn 无证明的加入者_管理员核对安全码后确认() {
        let store = MemStore::default();
        let st = platform();
        let a = user(&st, "conf-a", 1);
        let b = user(&st, "conf-b", 2);
        let c = user(&st, "conf-c", 3);
        let tid = new_team(&a, &store).await;
        let link = invite(&a, &store, &tid, Role::Member).await;
        join_team(&b.db, &b.plat, &b.me(), &link).await.unwrap();
        st.lock().unwrap().members.get_mut(&tid).unwrap()[1].proof = None;
        a.sync(&store, &tid).await.unwrap();
        b.sync(&store, &tid).await.unwrap();
        assert_eq!(b.db.get_team(&tid).unwrap().unwrap().status, "pending_key", "没有证明不自动封装");
        let e = confirm_member(&b.db, &b.vault, &store, &b.plat, &b.me(), &tid, &a.uid, Role::Member).await.unwrap_err();
        assert!(e.to_string().contains("管理员") || e.to_string().contains("manifest"), "{e}");
        let e = confirm_member(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid, &c.uid, Role::Member).await.unwrap_err();
        assert!(e.to_string().contains("待确认"), "不在待确认列表里的人不能确认: {e}");
        // 已是正式成员的 D:不是管理员,不能确认别人;自己也不在待确认列表里
        let d = user(&st, "conf-d", 4);
        join_team(&d.db, &d.plat, &d.me(), &link).await.unwrap();
        a.sync(&store, &tid).await.unwrap();
        d.sync(&store, &tid).await.unwrap();
        assert_eq!(d.db.get_team(&tid).unwrap().unwrap().status, "active");
        let e = confirm_member(&d.db, &d.vault, &store, &d.plat, &d.me(), &tid, &b.uid, Role::Member).await.unwrap_err();
        assert!(e.to_string().contains("管理员"), "普通成员不能确认: {e}");
        let e = confirm_member(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid, &d.uid, Role::Admin).await.unwrap_err();
        assert!(e.to_string().contains("待确认"), "正式成员不能借确认改角色: {e}");
        // 平台把 B 的身份换掉,与加入申请里的指纹不符时拒绝
        let real = st.lock().unwrap().identities.get(&b.uid).cloned().unwrap();
        let evil = Identity::from_seed(&[78; 32]);
        st.lock().unwrap().identities.insert(b.uid.clone(), PlatformIdentity::of(&b.uid, &evil));
        let e = confirm_member(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid, &b.uid, Role::Readonly).await.unwrap_err();
        assert!(e.to_string().contains("不符"), "身份与申请不符: {e}");
        st.lock().unwrap().identities.insert(b.uid.clone(), real);
        confirm_member(&a.db, &a.vault, &store, &a.plat, &a.me(), &tid, &b.uid, Role::Readonly).await.unwrap();
        b.sync(&store, &tid).await.unwrap();
        let row = b.db.get_team(&tid).unwrap().unwrap();
        assert_eq!((row.status.as_str(), row.role.as_str()), ("active", "readonly"));
        assert_eq!(a.db.pin_get(&tid, &b.uid).unwrap(), Some((b.me().fp(), true)), "人工核对过的记为已验证");
    }
}
