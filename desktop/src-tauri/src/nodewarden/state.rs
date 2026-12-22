//! NodeWarden 会话状态:登录 / 解锁 / 空闲上锁,以及按条目实时解析凭据。
//! 密钥材料只存在内存(`Zeroizing`),上锁即丢弃;refresh token 经 Vault 加密后落 kv。

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::Serialize;
use zeroize::Zeroizing;

use super::client::{Api, CipherDto, TokenRequest, TokenResponse};
use super::crypto::{self, SymKey};
use super::errors;
use crate::db::Db;
use crate::error::{AppError, Result};
use crate::vault::Vault;

pub const IDLE_LOCK: Duration = Duration::from_secs(30 * 60);
/// access token 剩余不足此值时先刷新
const TOKEN_MARGIN: Duration = Duration::from_secs(60);

const KV_REFRESH: &str = "nodewarden.refresh_token";
const KV_URL: &str = "nodewarden.server_url";
const KV_EMAIL: &str = "nodewarden.email";
const KV_DEVICE: &str = "nodewarden.device_id";

fn locked_err() -> AppError {
    AppError(errors::msg(errors::LOCKED, "NodeWarden 已上锁,请先解锁"))
}
pub(crate) fn not_configured_err() -> AppError {
    AppError(errors::msg(errors::NOT_CONFIGURED, "尚未登录 NodeWarden"))
}
fn expired_err() -> AppError {
    AppError(errors::msg(errors::NOT_CONFIGURED, "登录已失效,请重新登录"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectOrigin {
    Interactive,
    Background,
}

pub enum Credential {
    Password { username: Option<String>, password: Zeroizing<String> },
    PrivateKey { pem: Zeroizing<String> },
}

/// Debug 不输出任何秘密内容
impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Credential::Password { .. } => f.write_str("Credential::Password(<redacted>)"),
            Credential::PrivateKey { .. } => f.write_str("Credential::PrivateKey(<redacted>)"),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemSummary {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub username: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub configured: bool,
    pub unlocked: bool,
    pub server_url: Option<String>,
    pub email: Option<String>,
}

struct Session {
    user_key: Arc<SymKey>,
    access_token: Zeroizing<String>,
    expires_at: Instant,
}

struct Inner {
    session: Option<Session>,
    /// 会话代数:每次装入/上锁 +1,续期写回前比对,防止旧续期覆盖新会话
    gen: u64,
    last_used: Instant,
    pending: HashSet<String>,
}

type PendingCb = Arc<dyn Fn(usize) + Send + Sync>;
type LogoutCb = Arc<dyn Fn() + Send + Sync>;
pub type ApiFactory = Arc<dyn Fn(&str) -> Result<Arc<dyn Api>> + Send + Sync>;
type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

pub struct NodeWarden {
    db: Arc<Db>,
    vault: Arc<Vault>,
    api_factory: ApiFactory,
    clock: Clock,
    inner: Mutex<Inner>,
    on_pending: Mutex<Option<PendingCb>>,
    /// 登录失效被动登出(refresh token 作废)时通知 UI
    on_logout: Mutex<Option<LogoutCb>>,
    /// 串行化 Refresh grant(refresh token 可能轮换,并发续期会互相作废)
    refresh_gate: tokio::sync::Mutex<()>,
}

fn client_id() -> &'static str {
    if cfg!(any(mobile, target_os = "android", target_os = "ios")) {
        "mobile"
    } else {
        "desktop"
    }
}

fn is_mac_err(e: &AppError) -> bool {
    e.0.contains(errors::MAC)
}

impl NodeWarden {
    pub fn new(db: Arc<Db>, vault: Arc<Vault>, api_factory: ApiFactory, clock: Clock) -> Self {
        let now = clock();
        Self {
            db,
            vault,
            api_factory,
            clock,
            inner: Mutex::new(Inner { session: None, gen: 0, last_used: now, pending: HashSet::new() }),
            on_pending: Mutex::new(None),
            on_logout: Mutex::new(None),
            refresh_gate: tokio::sync::Mutex::new(()),
        }
    }

    pub fn set_on_pending(&self, f: Box<dyn Fn(usize) + Send + Sync>) {
        *self.on_pending.lock().unwrap() = Some(Arc::from(f));
    }

    pub fn set_on_logout(&self, f: Box<dyn Fn() + Send + Sync>) {
        *self.on_logout.lock().unwrap() = Some(Arc::from(f));
    }

    fn notify_logout(&self) {
        let cb = self.on_logout.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    /// 某后台等待者已放弃(例如会话被关闭):移出 pending 并通知新计数
    pub fn drop_pending(&self, item_id: &str) {
        let n = {
            let mut g = self.inner.lock().unwrap();
            g.pending.remove(item_id).then(|| g.pending.len())
        };
        if let Some(n) = n {
            self.notify_pending(n);
        }
    }

    fn notify_pending(&self, n: usize) {
        let cb = self.on_pending.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb(n);
        }
    }

    fn now(&self) -> Instant {
        (self.clock)()
    }

    fn kv(&self, k: &str) -> Option<String> {
        self.db.kv_get(k).ok().flatten().filter(|s| !s.is_empty())
    }

    fn api(&self) -> Result<Arc<dyn Api>> {
        let url = self.kv(KV_URL).ok_or_else(|| not_configured_err())?;
        (self.api_factory)(&url)
    }

    fn store_refresh_token(&self, rt: &str) -> Result<()> {
        let blob = self.vault.encrypt(rt.as_bytes())?;
        self.db.kv_set(KV_REFRESH, &B64.encode(blob))
    }

    fn load_refresh_token(&self) -> Result<Option<Zeroizing<String>>> {
        let Some(v) = self.kv(KV_REFRESH) else { return Ok(None) };
        let corrupt = || AppError("NodeWarden 登录信息已损坏,请重新登录".into());
        let blob = B64.decode(v.as_bytes()).map_err(|_| corrupt())?;
        let plain = Zeroizing::new(self.vault.decrypt(&blob)?);
        let s = std::str::from_utf8(&plain).map_err(|_| corrupt())?;
        Ok(Some(Zeroizing::new(s.to_string())))
    }

    /// 用 refresh token 换新的 access token;失效时 logout 并返回 NOT_CONFIGURED。
    /// 调用方须持有 `refresh_gate`。若失败期间 kv 中的 refresh token 已被换过,则用新值重试一次而不登出。
    async fn refresh_grant(&self, api: &dyn Api) -> Result<TokenResponse> {
        let mut rt = self.load_refresh_token()?.ok_or_else(|| not_configured_err())?;
        let mut retried = false;
        loop {
            let res = api
                .token(TokenRequest::Refresh { refresh_token: rt.to_string(), client_id: client_id().into() })
                .await;
            match res {
                Ok(r) => {
                    if let Some(new_rt) = r.refresh_token.as_deref() {
                        self.store_refresh_token(new_rt)?;
                    }
                    return Ok(r);
                }
                Err(e) if errors::classify(&e.0) == Some(errors::ErrorKind::InvalidGrant) => {
                    let current = self.load_refresh_token()?;
                    match current {
                        Some(cur) if !retried && cur.as_str() != rt.as_str() => {
                            rt = cur;
                            retried = true;
                        }
                        _ => {
                            self.logout().await;
                            self.notify_logout();
                            return Err(expired_err());
                        }
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// 解锁成功:装入会话,续期空闲计时,清零 pending。
    fn install_session(&self, user_key: SymKey, tok: &TokenResponse) {
        let now = self.now();
        let had_pending;
        {
            let mut g = self.inner.lock().unwrap();
            g.gen += 1;
            g.session = Some(Session {
                user_key: Arc::new(user_key),
                access_token: Zeroizing::new(tok.access_token.clone()),
                expires_at: now + Duration::from_secs(tok.expires_in),
            });
            g.last_used = now;
            had_pending = !g.pending.is_empty();
            g.pending.clear();
        }
        if had_pending {
            self.notify_pending(0);
        }
    }

    fn decrypt_user_key(enc_key: &str, master: &[u8; 32]) -> Result<SymKey> {
        let stretched = crypto::stretch(master);
        let raw = crypto::decrypt(enc_key, &stretched).map_err(|e| {
            if is_mac_err(&e) {
                AppError("主密码错误".into())
            } else {
                AppError("解开 NodeWarden 用户密钥失败".into())
            }
        })?;
        SymKey::from_bytes(&raw)
    }

    pub async fn status(&self) -> Status {
        let unlocked = self.inner.lock().unwrap().session.is_some();
        Status {
            configured: self.kv(KV_REFRESH).is_some(),
            unlocked,
            server_url: self.kv(KV_URL),
            email: self.kv(KV_EMAIL),
        }
    }

    pub async fn login(&self, server_url: &str, email: &str, password: &str, totp: Option<&str>) -> Result<Status> {
        let server_url = server_url.trim();
        let email = email.trim();
        let api = (self.api_factory)(server_url)?;
        let kdf = api.prelogin(email).await?;
        let mk = crypto::master_key(password, email, &kdf)?;
        let hash = crypto::master_password_hash(&mk, password);
        let device_id = self.kv(KV_DEVICE).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let tok = api
            .token(TokenRequest::Password {
                email: email.into(),
                password_hash: hash,
                device_id: device_id.clone(),
                device_name: "KiteTerm".into(),
                client_id: client_id().into(),
                totp: totp.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()),
            })
            .await?;
        let rt = tok.refresh_token.as_deref().ok_or_else(|| AppError("NodeWarden 未返回 refresh token".into()))?;
        let user_key = Self::decrypt_user_key(&tok.key, &mk)?;
        self.store_refresh_token(rt)?;
        self.db.kv_set(KV_URL, server_url)?;
        self.db.kv_set(KV_EMAIL, email)?;
        self.db.kv_set(KV_DEVICE, &device_id)?;
        self.install_session(user_key, &tok);
        Ok(self.status().await)
    }

    pub async fn unlock(&self, password: &str) -> Result<Status> {
        if self.kv(KV_REFRESH).is_none() {
            return Err(not_configured_err());
        }
        let email = self.kv(KV_EMAIL).ok_or_else(|| not_configured_err())?;
        let api = self.api()?;
        let tok = {
            let _gate = self.refresh_gate.lock().await;
            self.refresh_grant(api.as_ref()).await?
        };
        let kdf = api.prelogin(&email).await?;
        let mk = crypto::master_key(password, &email, &kdf)?;
        let user_key = Self::decrypt_user_key(&tok.key, &mk)?;
        self.install_session(user_key, &tok);
        Ok(self.status().await)
    }

    pub async fn lock(&self) {
        // Session 内均为 Zeroizing(SymKey 字段亦然),丢弃即清零
        let mut g = self.inner.lock().unwrap();
        g.session = None;
        g.gen += 1;
    }

    pub async fn logout(&self) {
        self.lock().await;
        for k in [KV_REFRESH, KV_URL, KV_EMAIL, KV_DEVICE] {
            let _ = self.db.kv_del(k);
        }
        let had_pending = {
            let mut g = self.inner.lock().unwrap();
            let had = !g.pending.is_empty();
            g.pending.clear();
            had
        };
        if had_pending {
            self.notify_pending(0);
        }
    }

    pub fn pending_count(&self) -> usize {
        self.inner.lock().unwrap().pending.len()
    }

    /// 空闲超时则上锁;返回是否本次刚上锁。
    pub fn check_idle(&self) -> bool {
        let now = self.now();
        let mut g = self.inner.lock().unwrap();
        if g.session.is_some() && now.saturating_duration_since(g.last_used) > IDLE_LOCK {
            g.session = None;
            g.gen += 1;
            return true;
        }
        false
    }

    fn touch(&self) {
        let now = self.now();
        self.inner.lock().unwrap().last_used = now;
    }

    fn snapshot(&self) -> Option<(u64, Arc<SymKey>, Zeroizing<String>, Instant)> {
        let g = self.inner.lock().unwrap();
        g.session.as_ref().map(|s| (g.gen, s.user_key.clone(), s.access_token.clone(), s.expires_at))
    }

    /// 取会话快照(必要时先刷新 access token)。未解锁返回 None。
    async fn session(&self) -> Result<Option<(Arc<dyn Api>, Arc<SymKey>, Zeroizing<String>)>> {
        let Some((_, key, token, expires_at)) = self.snapshot() else { return Ok(None) };
        let api = self.api()?;
        if expires_at.saturating_duration_since(self.now()) >= TOKEN_MARGIN {
            return Ok(Some((api, key, token)));
        }
        let _gate = self.refresh_gate.lock().await;
        // 拿到闸门后重新检查:可能别的任务已续期,或会话已被上锁/替换
        let Some((gen, key, token, expires_at)) = self.snapshot() else { return Ok(None) };
        if expires_at.saturating_duration_since(self.now()) >= TOKEN_MARGIN {
            return Ok(Some((api, key, token)));
        }
        let tok = self.refresh_grant(api.as_ref()).await?;
        let now = self.now();
        let token = Zeroizing::new(tok.access_token.clone());
        {
            let mut g = self.inner.lock().unwrap();
            if g.gen != gen {
                // 续期期间会话已被上锁或替换:丢弃本次结果,改用当前会话(若有)
                return Ok(g.session.as_ref().map(|s| (api.clone(), s.user_key.clone(), s.access_token.clone())));
            }
            match g.session.as_mut() {
                Some(s) => {
                    s.access_token = token.clone();
                    s.expires_at = now + Duration::from_secs(tok.expires_in);
                }
                None => return Ok(None),
            }
        }
        Ok(Some((api, key, token)))
    }

    fn item_key(c: &CipherDto, user_key: &SymKey) -> Result<Option<SymKey>> {
        match c.key.as_deref().filter(|k| !k.is_empty()) {
            Some(k) => {
                let raw = crypto::decrypt(k, user_key).map_err(|_| AppError("解开条目密钥失败".into()))?;
                Ok(Some(SymKey::from_bytes(&raw)?))
            }
            None => Ok(None),
        }
    }

    pub async fn list_items(&self, query: &str) -> Result<Vec<ItemSummary>> {
        self.check_idle();
        let (api, user_key, token) = self.session().await?.ok_or_else(|| locked_err())?;
        let ciphers = api.ciphers(&token).await?;
        let q = query.trim().to_lowercase();
        let mut out = Vec::new();
        for c in ciphers {
            let kind = match c.r#type {
                1 => "login",
                5 => "sshKey",
                _ => continue,
            };
            // 单条解不开就跳过,不影响整个列表
            let Ok(ik) = Self::item_key(&c, &user_key) else { continue };
            let k = ik.as_ref().unwrap_or(&user_key);
            let Ok(name) = crypto::decrypt_str(&c.name, k) else { continue };
            if !q.is_empty() && !name.to_lowercase().contains(&q) {
                continue;
            }
            let username = c
                .login
                .as_ref()
                .and_then(|l| l.username.as_deref())
                .filter(|u| !u.is_empty())
                .and_then(|u| crypto::decrypt_str(u, k).ok())
                .map(|u| u.to_string());
            out.push(ItemSummary { id: c.id, name: name.to_string(), kind, username });
        }
        self.touch();
        Ok(out)
    }

    pub async fn credential_for(&self, item_id: &str, origin: ConnectOrigin) -> Result<Credential> {
        self.check_idle();
        let Some((api, user_key, token)) = self.session().await? else {
            if origin == ConnectOrigin::Background {
                let n = {
                    let mut g = self.inner.lock().unwrap();
                    g.pending.insert(item_id.to_string()).then(|| g.pending.len())
                };
                if let Some(n) = n {
                    self.notify_pending(n);
                }
            }
            return Err(locked_err());
        };
        let c = api.cipher(&token, item_id).await?;
        let ik = Self::item_key(&c, &user_key)?;
        let k = ik.as_ref().unwrap_or(&user_key);
        let dec = |s: &str| crypto::decrypt_str(s, k).map_err(|_| AppError("解密 NodeWarden 条目失败".into()));
        let cred = match c.r#type {
            1 => {
                let login = c.login.as_ref();
                let pw = login
                    .and_then(|l| l.password.as_deref())
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| AppError("该登录条目没有密码".into()))?;
                let password = dec(pw)?;
                let username = match login.and_then(|l| l.username.as_deref()).filter(|u| !u.is_empty()) {
                    Some(u) => Some(dec(u)?.to_string()),
                    None => None,
                };
                Credential::Password { username, password }
            }
            5 => {
                let pk = c
                    .ssh_key
                    .as_ref()
                    .map(|s| s.private_key.as_str())
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| AppError("该 SSH 密钥条目没有私钥".into()))?;
                Credential::PrivateKey { pem: dec(pk)? }
            }
            _ => return Err(AppError("不支持的条目类型(仅支持登录与 SSH 密钥)".into())),
        };
        if origin == ConnectOrigin::Interactive {
            self.touch();
        }
        Ok(cred)
    }
}

static HANDLE: OnceLock<Arc<NodeWarden>> = OnceLock::new();

pub fn install(nw: Arc<NodeWarden>) {
    let _ = HANDLE.set(nw);
}

pub fn handle() -> Option<Arc<NodeWarden>> {
    HANDLE.get().cloned()
}
