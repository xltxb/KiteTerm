//! 账户:对接管理平台(注册/登录/令牌/同步凭据)。
//! 令牌经设备密钥加密落 kv;主密码不经过平台(E2E 保持零知识)。

use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::db::Db;
use crate::error::{AppError, Result};
use crate::vault::Vault;

const KV_TOKEN: &str = "account_token_enc";
const KV_ACCOUNT: &str = "account_info";
/// 管理平台地址固定为正式域名,应用内不提供修改入口。
/// 本地联调用环境变量 `KITE_PLATFORM_URL` 覆盖(如 `KITE_PLATFORM_URL=http://127.0.0.1:8787 pnpm tauri dev`)。
const DEFAULT_PLATFORM: &str = "https://m.kiteterm.com";
/// 单次平台请求的总超时;reqwest 默认不设超时,网络黑洞时登录按钮会永远转圈
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub id: String,
    pub email: String,
    pub sync_enabled: bool,
    #[serde(default = "default_true")]
    pub email_verified: bool,
    #[serde(default)]
    pub totp_enabled: bool,
    /// 平台强制 2FA 且本账户尚未绑定 —— 同步会被拒,界面要引导绑定
    #[serde(default)]
    pub totp_setup_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformCreds {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
    /// STS 临时凭据的会话令牌(平台开启 STS 时下发)
    #[serde(default)]
    pub session_token: Option<String>,
    pub prefix: String,
    /// MinIO / 自建网关需开启;AWS S3 / R2 关闭(旧版平台未下发该字段时按开启处理)
    #[serde(default = "default_true")]
    pub path_style: bool,
}

/// 所有平台请求共用的 HTTP 客户端(连接池 + 超时)
pub fn client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .expect("reqwest client")
        })
        .clone()
}

/// 平台地址:固定域名,仅 `KITE_PLATFORM_URL` 可覆盖(每次读取,便于自检程序在进程内切换)。
/// 环境变量不合法时打日志并回退到正式域名。
pub fn platform_url() -> String {
    match std::env::var("KITE_PLATFORM_URL") {
        Ok(v) if !v.trim().is_empty() => match normalize_platform_url(&v) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("KITE_PLATFORM_URL 无效({e}),改用 {DEFAULT_PLATFORM}");
                DEFAULT_PLATFORM.into()
            }
        },
        _ => DEFAULT_PLATFORM.into(),
    }
}

fn is_loopback_host(url: &reqwest::Url) -> bool {
    use url::Host;
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost") || d.to_ascii_lowercase().ends_with(".localhost"),
        None => false,
    }
}

/// 规范化 `KITE_PLATFORM_URL` 覆盖值。规则:
/// - 去首尾空白与尾部 `/`;
/// - 没写协议按 https 补全(本机地址补 http,方便本地开发);
/// - 只接受 http/https;http 仅允许本机(127.0.0.1 / localhost / ::1);
/// - 丢弃 query 与 fragment。
pub fn normalize_platform_url(raw: &str) -> Result<String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(AppError("平台地址不能为空".into()));
    }
    let with_scheme = if s.contains("://") {
        s.to_string()
    } else {
        // 先按 https 解析出 host,再决定本机走 http
        let probe = reqwest::Url::parse(&format!("https://{s}"))
            .map_err(|_| AppError(format!("平台地址无法解析: {s}")))?;
        let scheme = if is_loopback_host(&probe) { "http" } else { "https" };
        format!("{scheme}://{s}")
    };
    let mut url = reqwest::Url::parse(&with_scheme)
        .map_err(|_| AppError(format!("平台地址无法解析: {s}")))?;
    if url.host_str().is_none() {
        return Err(AppError(format!("平台地址缺少主机名: {s}")));
    }
    match url.scheme() {
        "https" => {}
        "http" if is_loopback_host(&url) => {}
        "http" => {
            return Err(AppError(
                "非本机地址必须使用 https://,否则密码与登录令牌会明文传输".into(),
            ))
        }
        other => {
            return Err(AppError(format!(
                "不支持的协议 {other}://,平台地址需以 https:// 开头"
            )))
        }
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.as_str().trim_end_matches('/').to_string())
}

pub fn current(db: &Db) -> Result<Option<AccountInfo>> {
    Ok(db
        .kv_get(KV_ACCOUNT)?
        .and_then(|j| serde_json::from_str(&j).ok()))
}

pub(crate) fn token(db: &Db, vault: &Vault) -> Result<String> {
    let enc = db
        .kv_get(KV_TOKEN)?
        .ok_or_else(|| AppError("LOGIN_REQUIRED: 请先登录账户".into()))?;
    let raw = vault.decrypt(
        &base64::engine::general_purpose::STANDARD
            .decode(enc)
            .map_err(|e| AppError(e.to_string()))?,
    )?;
    String::from_utf8(raw).map_err(|_| AppError("令牌解码失败".into()))
}

pub(crate) async fn api_error(resp: reqwest::Response) -> AppError {
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    let code = body["error"]["code"].as_str().unwrap_or("");
    let msg = body["error"]["message"].as_str().unwrap_or("请求失败");
    AppError(format!("{code}{}{msg}(HTTP {status})", if code.is_empty() { "" } else { ": " }))
}

/// 平台说「此设备已被吊销」时的错误码 (#112)
pub const DEVICE_REVOKED: &str = "DEVICE_REVOKED";

/// 鉴权请求收到 401 时统一处理:平台标明设备被吊销 → 清空本地数据;
/// 其余 401(令牌过期、被挤下线)只要求重新登录,绝不动用户数据。
pub(crate) async fn unauthorized(db: &Db, resp: reqwest::Response) -> AppError {
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    if body["error"]["code"].as_str() == Some(DEVICE_REVOKED) {
        if let Err(e) = wipe_local(db) {
            eprintln!("[devices] 清空本地数据未完成: {e}");
        }
        return AppError(format!("{DEVICE_REVOKED}: 此设备已在其他设备上被吊销,本地数据已清除"));
    }
    AppError("LOGIN_REQUIRED: 登录已失效(可能在其它设备登录或被管理员下线),请重新登录".into())
}

/// 清空本地数据:库里所有表的行(主机、密钥、片段、证书、团队、主密钥、令牌……)和录制文件,
/// 并换一个新的设备 id。设备密钥留在钥匙串里 —— 它加密的东西已经全没了。尽力而为。
pub fn wipe_local(db: &Db) -> Result<()> {
    {
        let conn = db.conn.lock().unwrap();
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        for t in tables {
            conn.execute(&format!("DELETE FROM \"{}\"", t.replace('"', "\"\"")), [])?;
        }
    }
    db.kv_set("device_id", &uuid::Uuid::new_v4().to_string())?;
    // 默认分组是首次建库时种下的,清空后立即补回,界面重载后不必等重启
    db.seed_groups()?;
    let rec = db.data_dir.join("recordings");
    if rec.exists() {
        std::fs::remove_dir_all(rec)?;
    }
    Ok(())
}

/// 登录 / 注册时上报本设备,平台据此记录「令牌 ↔ 设备」,供远程吊销 (#112)
fn device_fields(db: &Db) -> (String, String, String) {
    let (name, kind) = crate::sync::device_label(db);
    (db.device_id(), name, kind)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterPolicy {
    /// open | invite | closed
    pub mode: String,
    pub password_min_length: usize,
    pub password_rule: String,
}

/// 从注册/登录响应体的 `user`(及顶层 `totpSetupRequired`)解析账户信息
fn info_from(body: &serde_json::Value) -> AccountInfo {
    let u = &body["user"];
    AccountInfo {
        id: u["id"].as_str().unwrap_or_default().to_string(),
        email: u["email"].as_str().unwrap_or_default().to_string(),
        sync_enabled: u["syncEnabled"].as_bool().unwrap_or(false),
        email_verified: u["emailVerified"].as_bool().unwrap_or(true),
        totp_enabled: u["totpEnabled"].as_bool().unwrap_or(false),
        totp_setup_required: body["totpSetupRequired"].as_bool().unwrap_or(false),
    }
}

fn store_login(db: &Db, vault: &Vault, token: &str, info: &AccountInfo) -> Result<()> {
    db.kv_set(
        KV_TOKEN,
        &base64::engine::general_purpose::STANDARD.encode(vault.encrypt(token.as_bytes())?),
    )?;
    db.kv_set(KV_ACCOUNT, &serde_json::to_string(info)?)
}

pub async fn register_policy() -> Result<RegisterPolicy> {
    let url = format!("{}/api/register/policy", platform_url());
    let resp = client()
        .get(&url)
        .send()
        .await
        .map_err(|e| AppError(format!("无法连接管理平台: {e}")))?;
    if !resp.status().is_success() {
        return Err(api_error(resp).await);
    }
    resp.json().await.map_err(|e| AppError(e.to_string()))
}

/// 注册成功后平台直接签发令牌,这里顺带完成登录(免二次往返)
pub async fn register(
    db: &Db,
    vault: &Vault,
    email: &str,
    password: &str,
    invite_code: Option<&str>,
) -> Result<AccountInfo> {
    register_at(db, vault, &platform_url(), email, password, invite_code).await
}

pub(crate) async fn register_at(
    db: &Db,
    vault: &Vault,
    base: &str,
    email: &str,
    password: &str,
    invite_code: Option<&str>,
) -> Result<AccountInfo> {
    let url = format!("{base}/api/register");
    let (device_id, device_name, device_kind) = device_fields(db);
    let resp = client()
        .post(&url)
        .json(&json!({
            "email": email,
            "password": password,
            "invite_code": invite_code.unwrap_or_default(),
            "deviceId": device_id,
            "deviceName": device_name,
            "deviceKind": device_kind,
        }))
        .send()
        .await
        .map_err(|e| AppError(format!("无法连接管理平台: {e}")))?;
    if !resp.status().is_success() {
        return Err(api_error(resp).await);
    }
    let body: serde_json::Value = resp.json().await.map_err(|e| AppError(e.to_string()))?;
    let token = body["token"]
        .as_str()
        .ok_or_else(|| AppError("平台响应缺少令牌".into()))?;
    let info = info_from(&body);
    store_login(db, vault, token, &info)?;
    Ok(info)
}

pub async fn login(
    db: &Db,
    vault: &Vault,
    email: &str,
    password: &str,
    totp: Option<&str>,
) -> Result<AccountInfo> {
    login_at(db, vault, &platform_url(), email, password, totp).await
}

pub(crate) async fn login_at(
    db: &Db,
    vault: &Vault,
    base: &str,
    email: &str,
    password: &str,
    totp: Option<&str>,
) -> Result<AccountInfo> {
    let url = format!("{base}/api/login");
    let (device_id, device_name, device_kind) = device_fields(db);
    let resp = client()
        .post(&url)
        .json(&json!({
            "email": email, "password": password, "totp": totp.unwrap_or_default(),
            "deviceId": device_id, "deviceName": device_name, "deviceKind": device_kind,
        }))
        .send()
        .await
        .map_err(|e| AppError(format!("无法连接管理平台: {e}")))?;
    if !resp.status().is_success() {
        return Err(api_error(resp).await);
    }
    let body: serde_json::Value = resp.json().await.map_err(|e| AppError(e.to_string()))?;
    let token = body["token"]
        .as_str()
        .ok_or_else(|| AppError("平台响应缺少令牌".into()))?;
    let info = info_from(&body);
    store_login(db, vault, token, &info)?;
    Ok(info)
}

pub async fn logout(db: &Db, vault: &Vault) -> Result<()> {
    if let Ok(t) = token(db, vault) {
        let url = format!("{}/api/logout", platform_url());
        let _ = client().post(&url).bearer_auth(t).send().await;
    }
    let conn = db.conn.lock().unwrap();
    conn.execute("DELETE FROM kv WHERE key IN (?1, ?2)", [KV_TOKEN, KV_ACCOUNT])?;
    Ok(())
}

/// 统一的带鉴权 POST 助手:令牌失效时清出 `LOGIN_REQUIRED` 错误串,交界面判断
async fn authed_post(db: &Db, vault: &Vault, path: &str, body: serde_json::Value) -> Result<serde_json::Value> {
    let t = token(db, vault)?;
    let resp = client()
        .post(format!("{}{path}", platform_url()))
        .bearer_auth(t)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError(format!("无法连接管理平台: {e}")))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(unauthorized(db, resp).await);
    }
    if !resp.status().is_success() {
        return Err(api_error(resp).await);
    }
    resp.json().await.map_err(|e| AppError(e.to_string()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TotpSetup {
    pub secret: String,
    pub otpauth_url: String,
}

pub async fn verify_email(db: &Db, vault: &Vault, code: &str) -> Result<AccountInfo> {
    authed_post(db, vault, "/api/verify-email", json!({ "code": code })).await?;
    refresh(db, vault).await
}

pub async fn resend_verification(db: &Db, vault: &Vault) -> Result<()> {
    authed_post(db, vault, "/api/verify-email/resend", json!({}))
        .await
        .map(|_| ())
}

pub async fn totp_setup(db: &Db, vault: &Vault) -> Result<TotpSetup> {
    let v = authed_post(db, vault, "/api/2fa/setup", json!({})).await?;
    serde_json::from_value(v).map_err(|e| AppError(e.to_string()))
}

pub async fn totp_enable(db: &Db, vault: &Vault, code: &str) -> Result<AccountInfo> {
    authed_post(db, vault, "/api/2fa/enable", json!({ "code": code })).await?;
    refresh(db, vault).await
}

pub async fn totp_disable(db: &Db, vault: &Vault, code: &str) -> Result<AccountInfo> {
    authed_post(db, vault, "/api/2fa/disable", json!({ "code": code })).await?;
    refresh(db, vault).await
}

/// GET /api/me 刷新账户状态缓存;令牌失效则清掉本地登录态
pub async fn refresh(db: &Db, vault: &Vault) -> Result<AccountInfo> {
    refresh_at(db, vault, &platform_url()).await
}

pub(crate) async fn refresh_at(db: &Db, vault: &Vault, base: &str) -> Result<AccountInfo> {
    let t = token(db, vault)?;
    let resp = client()
        .get(format!("{base}/api/me"))
        .bearer_auth(t)
        .send()
        .await
        .map_err(|e| AppError(format!("无法连接管理平台: {e}")))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        let err = unauthorized(db, resp).await;
        let conn = db.conn.lock().unwrap();
        conn.execute("DELETE FROM kv WHERE key IN (?1, ?2)", [KV_TOKEN, KV_ACCOUNT])?;
        return Err(err);
    }
    if !resp.status().is_success() {
        return Err(api_error(resp).await);
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| AppError(e.to_string()))?;
    let info = AccountInfo {
        id: v["id"].as_str().unwrap_or_default().to_string(),
        email: v["email"].as_str().unwrap_or_default().to_string(),
        sync_enabled: v["syncEnabled"].as_bool().unwrap_or(false),
        email_verified: v["emailVerified"].as_bool().unwrap_or(true),
        totp_enabled: v["totpEnabled"].as_bool().unwrap_or(false),
        totp_setup_required: v["requirements"]["totpRequired"].as_bool().unwrap_or(false)
            && !v["totpEnabled"].as_bool().unwrap_or(false),
    };
    db.kv_set(KV_ACCOUNT, &serde_json::to_string(&info)?)?;
    Ok(info)
}

/// 向平台索取同步凭据(登录 + 平台放开同步时才会成功)
pub async fn sync_credentials(db: &Db, vault: &Vault) -> Result<PlatformCreds> {
    sync_credentials_at(db, vault, &platform_url()).await
}

pub(crate) async fn sync_credentials_at(db: &Db, vault: &Vault, base: &str) -> Result<PlatformCreds> {
    let t = token(db, vault)?;
    let url = format!("{base}/api/sync/credentials");
    let resp = client()
        .get(&url)
        .bearer_auth(t)
        .send()
        .await
        .map_err(|e| AppError(format!("无法连接管理平台: {e}")))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(unauthorized(db, resp).await);
    }
    if !resp.status().is_success() {
        return Err(api_error(resp).await);
    }
    let creds: PlatformCreds = resp.json().await.map_err(|e| AppError(e.to_string()))?;
    // 同步账户状态缓存
    if let Ok(Some(mut info)) = current(db) {
        info.sync_enabled = true;
        let _ = db.kv_set(KV_ACCOUNT, &serde_json::to_string(&info)?);
    }
    Ok(creds)
}

#[cfg(test)]
mod tests {
    use super::normalize_platform_url as n;

    #[test]
    fn adds_https_and_strips_slash() {
        assert_eq!(n("m.kiteterm.com").unwrap(), "https://m.kiteterm.com");
        assert_eq!(n("  https://m.kiteterm.com/  ").unwrap(), "https://m.kiteterm.com");
        assert_eq!(n("https://m.kiteterm.com/kite/").unwrap(), "https://m.kiteterm.com/kite");
        assert_eq!(n("https://m.kiteterm.com/?x=1#f").unwrap(), "https://m.kiteterm.com");
    }

    #[test]
    fn loopback_may_use_http() {
        assert_eq!(n("http://127.0.0.1:8787").unwrap(), "http://127.0.0.1:8787");
        assert_eq!(n("127.0.0.1:8787").unwrap(), "http://127.0.0.1:8787");
        assert_eq!(n("localhost:8787").unwrap(), "http://localhost:8787");
        assert_eq!(n("http://[::1]:8787").unwrap(), "http://[::1]:8787");
    }

    #[test]
    fn rejects_plain_http_on_public_host() {
        let e = n("http://m.kiteterm.com").unwrap_err().0;
        assert!(e.contains("https"), "{e}");
        assert!(n("http://192.168.1.10:8787").is_err());
    }

    #[test]
    fn rejects_garbage() {
        assert!(n("").is_err());
        assert!(n("   ").is_err());
        assert!(n("ftp://m.kiteterm.com").is_err());
        assert!(n("https://").is_err());
        assert!(n("not a url").is_err());
    }
}
