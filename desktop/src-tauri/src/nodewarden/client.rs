//! Bitwarden 兼容 HTTP 客户端(对接 NodeWarden)。
//! 错误信息一律不包含请求体(密码哈希 / token)。

use std::future::Future;
use std::pin::Pin;

use reqwest::{StatusCode, Url};
use serde::Deserialize;

use super::crypto::Kdf;
use crate::error::{AppError, Result};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

pub enum TokenRequest {
    Password {
        email: String,
        password_hash: String,
        device_id: String,
        device_name: String,
        client_id: String,
        totp: Option<String>,
    },
    Refresh {
        refresh_token: String,
        client_id: String,
    },
}

#[derive(Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub expires_in: u64,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(rename = "Key", alias = "key")]
    pub key: String,
}

#[derive(Clone, Deserialize)]
pub struct LoginDto {
    #[serde(default, alias = "Username")]
    pub username: Option<String>,
    #[serde(default, alias = "Password")]
    pub password: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct SshKeyDto {
    #[serde(rename = "privateKey", alias = "PrivateKey")]
    pub private_key: String,
}

#[derive(Clone, Deserialize)]
pub struct CipherDto {
    #[serde(alias = "Id")]
    pub id: String,
    #[serde(rename = "type", alias = "Type")]
    pub r#type: u8,
    #[serde(alias = "Name")]
    pub name: String,
    #[serde(default, alias = "Key")]
    pub key: Option<String>,
    #[serde(default, alias = "Login")]
    pub login: Option<LoginDto>,
    #[serde(default, rename = "sshKey", alias = "SshKey")]
    pub ssh_key: Option<SshKeyDto>,
}

// Debug 手写:不输出 token / 密文内容
impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse")
            .field("access_token", &"<redacted>")
            .field("expires_in", &self.expires_in)
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "<redacted>"))
            .field("key", &"<redacted>")
            .finish()
    }
}

impl std::fmt::Debug for LoginDto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LoginDto(<redacted>)")
    }
}

impl std::fmt::Debug for SshKeyDto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SshKeyDto(<redacted>)")
    }
}

impl std::fmt::Debug for CipherDto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CipherDto").field("id", &self.id).field("type", &self.r#type).finish_non_exhaustive()
    }
}

/// 服务端 API 抽象(对象安全,便于上层 `Arc<dyn Api>` 与测试替身)。
pub trait Api: Send + Sync {
    fn prelogin<'a>(&'a self, email: &'a str) -> BoxFut<'a, Kdf>;
    fn token<'a>(&'a self, req: TokenRequest) -> BoxFut<'a, TokenResponse>;
    fn cipher<'a>(&'a self, access_token: &'a str, id: &'a str) -> BoxFut<'a, CipherDto>;
    fn ciphers<'a>(&'a self, access_token: &'a str) -> BoxFut<'a, Vec<CipherDto>>;
}

pub struct HttpApi {
    base: Url,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct PreloginResp {
    #[serde(default, alias = "Kdf")]
    kdf: u8,
    #[serde(default, rename = "kdfIterations", alias = "KdfIterations")]
    iterations: Option<u32>,
    #[serde(default, rename = "kdfMemory", alias = "KdfMemory")]
    memory: Option<u32>,
    #[serde(default, rename = "kdfParallelism", alias = "KdfParallelism")]
    parallelism: Option<u32>,
}

#[derive(Deserialize)]
struct SyncResp {
    #[serde(default, alias = "Ciphers")]
    ciphers: Vec<CipherDto>,
}

#[derive(Deserialize)]
struct ErrBody {
    #[serde(default)]
    error: Option<String>,
    // NodeWarden 同时返回 error_description 与 ErrorDescription,用 alias 会报重复字段
    #[serde(default)]
    error_description: Option<String>,
    #[serde(default, rename = "ErrorDescription")]
    error_description_pascal: Option<String>,
    #[serde(default, rename = "TwoFactorProviders")]
    two_factor_providers: Option<serde_json::Value>,
    #[serde(default, rename = "TwoFactorProviders2")]
    two_factor_providers2: Option<serde_json::Value>,
}

fn net_err(e: reqwest::Error) -> AppError {
    // 只保留错误类别,不带 URL/请求体
    let kind = if e.is_timeout() {
        "请求超时"
    } else if e.is_connect() {
        "无法建立连接"
    } else if e.is_decode() {
        "响应解析失败"
    } else {
        "网络错误"
    };
    AppError(format!("连接 NodeWarden 失败: {kind}"))
}

fn device_type() -> &'static str {
    if cfg!(target_os = "macos") {
        "7"
    } else if cfg!(target_os = "windows") {
        "6"
    } else if cfg!(target_os = "android") {
        "0"
    } else if cfg!(target_os = "ios") {
        "1"
    } else {
        "8"
    }
}

impl HttpApi {
    pub fn new(server_url: &str) -> Result<Self> {
        let mut base = Url::parse(server_url.trim())
            .map_err(|_| AppError("NodeWarden 服务器地址无效".into()))?;
        match base.scheme() {
            "https" => {}
            "http" => {
                let local = matches!(base.host_str(), Some("localhost") | Some("127.0.0.1"));
                if !local {
                    return Err(AppError("NodeWarden 服务器必须使用 https".into()));
                }
            }
            _ => return Err(AppError("NodeWarden 服务器地址无效".into())),
        }
        // 保证 join 时保留路径前缀
        if !base.path().ends_with('/') {
            let p = format!("{}/", base.path());
            base.set_path(&p);
        }
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            // 不跟随重定向:避免把凭据请求转送到别的主机
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| AppError("初始化 HTTP 客户端失败".into()))?;
        Ok(Self { base, http })
    }

    fn url(&self, path: &str) -> Result<Url> {
        self.base
            .join(path.trim_start_matches('/'))
            .map_err(|_| AppError("NodeWarden 服务器地址无效".into()))
    }

    fn status_err(status: StatusCode) -> AppError {
        if status.is_redirection() {
            return AppError("NodeWarden 返回重定向,已拒绝".into());
        }
        AppError(format!("NodeWarden 返回错误: HTTP {}", status.as_u16()))
    }
}

impl Api for HttpApi {
    fn prelogin<'a>(&'a self, email: &'a str) -> BoxFut<'a, Kdf> {
        Box::pin(async move {
            let resp = self
                .http
                .post(self.url("identity/accounts/prelogin")?)
                .json(&serde_json::json!({ "email": email }))
                .send()
                .await
                .map_err(net_err)?;
            if !resp.status().is_success() {
                return Err(Self::status_err(resp.status()));
            }
            let p: PreloginResp = resp.json().await.map_err(net_err)?;
            match p.kdf {
                0 => Ok(Kdf::Pbkdf2 { iterations: p.iterations.unwrap_or(600_000) }),
                1 => Ok(Kdf::Argon2id {
                    iterations: p.iterations.unwrap_or(3),
                    memory_mib: p.memory.unwrap_or(64),
                    parallelism: p.parallelism.unwrap_or(4),
                }),
                n => Err(AppError(format!("不支持的 KDF 类型 {n}"))),
            }
        })
    }

    fn token<'a>(&'a self, req: TokenRequest) -> BoxFut<'a, TokenResponse> {
        Box::pin(async move {
            let mut form: Vec<(&str, String)> = Vec::new();
            match req {
                TokenRequest::Password { email, password_hash, device_id, device_name, client_id, totp } => {
                    form.push(("grant_type", "password".into()));
                    form.push(("username", email));
                    form.push(("password", password_hash));
                    form.push(("scope", "api offline_access".into()));
                    form.push(("client_id", client_id));
                    form.push(("deviceType", device_type().into()));
                    form.push(("deviceIdentifier", device_id));
                    form.push(("deviceName", device_name));
                    if let Some(t) = totp {
                        form.push(("twoFactorProvider", "0".into()));
                        form.push(("twoFactorToken", t));
                        form.push(("twoFactorRemember", "0".into()));
                    }
                }
                TokenRequest::Refresh { refresh_token, client_id } => {
                    form.push(("grant_type", "refresh_token".into()));
                    form.push(("refresh_token", refresh_token));
                    form.push(("client_id", client_id));
                }
            }
            let resp = self
                .http
                .post(self.url("identity/connect/token")?)
                .form(&form)
                .send()
                .await
                .map_err(net_err)?;
            let status = resp.status();
            if status.is_success() {
                return resp.json().await.map_err(net_err);
            }
            if status == StatusCode::BAD_REQUEST {
                let body: Option<ErrBody> = resp.json().await.ok();
                if let Some(b) = body {
                    if b.error.as_deref() == Some("invalid_grant") {
                        if b.two_factor_providers.is_some() || b.two_factor_providers2.is_some() {
                            return Err(AppError(super::errors::msg(super::errors::TWO_FACTOR_REQUIRED, "需要两步验证码")));
                        }
                        let detail = b.error_description.or(b.error_description_pascal).filter(|s| !s.is_empty()).unwrap_or_else(|| "凭据无效或已过期".into());
                        return Err(AppError(super::errors::msg(super::errors::INVALID_GRANT, &detail)));
                    }
                    // 其他 400:带上服务端的错误码与说明，便于排查(不含请求内容)
                    if let Some(code) = b.error.filter(|s| !s.is_empty()) {
                        let desc = b.error_description.or(b.error_description_pascal).unwrap_or_default();
                        return Err(AppError(format!("NodeWarden 返回错误: HTTP 400 ({code}: {desc})")));
                    }
                }
            }
            Err(Self::status_err(status))
        })
    }

    fn cipher<'a>(&'a self, access_token: &'a str, id: &'a str) -> BoxFut<'a, CipherDto> {
        Box::pin(async move {
            let mut url = self.url("api/ciphers/")?;
            url.path_segments_mut()
                .map_err(|_| AppError("NodeWarden 服务器地址无效".into()))?
                .pop_if_empty()
                .push(id);
            let resp = self.http.get(url).bearer_auth(access_token).send().await.map_err(net_err)?;
            let status = resp.status();
            if status == StatusCode::NOT_FOUND {
                return Err(AppError("NodeWarden 中找不到该条目(可能已删除)".into()));
            }
            if !status.is_success() {
                return Err(Self::status_err(status));
            }
            resp.json().await.map_err(net_err)
        })
    }

    fn ciphers<'a>(&'a self, access_token: &'a str) -> BoxFut<'a, Vec<CipherDto>> {
        Box::pin(async move {
            let mut url = self.url("api/sync")?;
            url.set_query(Some("excludeDomains=true"));
            let resp = self.http.get(url).bearer_auth(access_token).send().await.map_err(net_err)?;
            if !resp.status().is_success() {
                return Err(Self::status_err(resp.status()));
            }
            let s: SyncResp = resp.json().await.map_err(net_err)?;
            Ok(s.ciphers)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// 一次性假 HTTP 服务:返回固定响应,并把收到的原始请求通过 JoinHandle 交还。
    async fn serve_once(status: &str, body: &str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let h = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = s.read(&mut tmp).await.unwrap();
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(pos) = text.find("\r\n\r\n") {
                    let cl = text[..pos]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + cl { break; }
                }
                if n == 0 { break; }
            }
            s.write_all(resp.as_bytes()).await.unwrap();
            let _ = s.shutdown().await;
            String::from_utf8_lossy(&buf).to_string()
        });
        (format!("http://{addr}"), h)
    }

    fn pw_req(totp: Option<&str>) -> TokenRequest {
        TokenRequest::Password {
            email: "a@b.c".into(),
            password_hash: "HASH".into(),
            device_id: "dev-1".into(),
            device_name: "KiteTerm".into(),
            client_id: "desktop".into(),
            totp: totp.map(String::from),
        }
    }

    #[tokio::test]
    async fn token_parses_key_and_refresh() {
        let body = r#"{"access_token":"AT","expires_in":3600,"refresh_token":"RT","Key":"2.k|i|m"}"#;
        let (url, h) = serve_once("200 OK", body).await;
        let api = HttpApi::new(&url).unwrap();
        let r = api.token(pw_req(Some("123456"))).await.unwrap();
        assert_eq!(r.access_token, "AT");
        assert_eq!(r.expires_in, 3600);
        assert_eq!(r.refresh_token.as_deref(), Some("RT"));
        assert_eq!(r.key, "2.k|i|m");
        let req = h.await.unwrap();
        assert!(req.starts_with("POST /identity/connect/token"));
        assert!(req.contains("grant_type=password"));
        assert!(req.contains("client_id=desktop"));
        assert!(req.contains("twoFactorToken=123456"));
        assert!(req.contains("twoFactorProvider=0"));
        assert!(req.contains("deviceType="));
    }

    #[tokio::test]
    async fn token_refresh_grant() {
        let body = r#"{"access_token":"AT","expires_in":60,"Key":"2.k|i|m"}"#;
        let (url, h) = serve_once("200 OK", body).await;
        let api = HttpApi::new(&url).unwrap();
        let r = api.token(TokenRequest::Refresh { refresh_token: "RT0".into(), client_id: "desktop".into() }).await.unwrap();
        assert!(r.refresh_token.is_none());
        let req = h.await.unwrap();
        assert!(req.contains("grant_type=refresh_token"));
        assert!(req.contains("refresh_token=RT0"));
    }

    #[tokio::test]
    async fn two_factor_required_maps_to_marker() {
        let (url, _h) = serve_once("400 Bad Request", r#"{"error":"invalid_grant","TwoFactorProviders":["0"]}"#).await;
        let e = HttpApi::new(&url).unwrap().token(pw_req(None)).await.unwrap_err();
        assert!(e.0.starts_with("TWO_FACTOR_REQUIRED:"), "{}", e.0);
    }

    #[tokio::test]
    async fn two_factor_with_duplicate_casing_fields() {
        // NodeWarden 真实响应:同一字段的 snake/Pascal 两种写法同时出现
        let body = r#"{"error":"invalid_grant","error_description":"Two factor required.","Error":"invalid_grant","ErrorDescription":"Two factor required.","ErrorMessage":"Two factor required.","TwoFactorProviders":["0"],"TwoFactorProviders2":{"0":null},"SsoEmail2faSessionToken":null,"ErrorModel":{"Message":"Two factor required.","Object":"error"}}"#;
        let (url, _h) = serve_once("400 Bad Request", body).await;
        let api = HttpApi::new(&url).unwrap();
        let e = api.token(pw_req(None)).await.err().unwrap();
        assert!(e.0.starts_with("TWO_FACTOR_REQUIRED:"), "{}", e.0);
    }

    #[tokio::test]
    async fn invalid_grant_with_duplicate_casing_fields() {
        let body = r#"{"error":"invalid_grant","error_description":"Username or password is incorrect. Try again","ErrorModel":{"Message":"x","Object":"error"}}"#;
        let (url, _h) = serve_once("400 Bad Request", body).await;
        let api = HttpApi::new(&url).unwrap();
        let e = api.token(pw_req(None)).await.err().unwrap();
        assert!(e.0.starts_with("NODEWARDEN_INVALID_GRANT:"), "{}", e.0);
    }

    #[tokio::test]
    async fn invalid_grant_maps_to_marker() {
        let (url, _h) = serve_once("400 Bad Request", r#"{"error":"invalid_grant","error_description":"bad"}"#).await;
        let e = HttpApi::new(&url).unwrap().token(pw_req(None)).await.unwrap_err();
        assert!(e.0.starts_with("NODEWARDEN_INVALID_GRANT:"), "{}", e.0);
        assert!(!e.0.contains("HASH"));
    }

    #[tokio::test]
    async fn cipher_404_message() {
        let (url, h) = serve_once("404 Not Found", r#"{"error":"nf"}"#).await;
        let e = HttpApi::new(&url).unwrap().cipher("TOK", "cid").await.unwrap_err();
        assert_eq!(e.0, "NodeWarden 中找不到该条目(可能已删除)");
        let req = h.await.unwrap();
        assert!(req.starts_with("GET /api/ciphers/cid"));
        assert!(req.to_ascii_lowercase().contains("authorization: bearer tok"));
    }

    #[tokio::test]
    async fn cipher_parses_ssh_key_and_pascal_case() {
        let body = r#"{"Id":"x","Type":5,"Name":"n","Key":null,"SshKey":{"PrivateKey":"2.a|b|c"}}"#;
        let (url, _h) = serve_once("200 OK", body).await;
        let c = HttpApi::new(&url).unwrap().cipher("T", "x").await.unwrap();
        assert_eq!(c.id, "x");
        assert_eq!(c.r#type, 5);
        assert_eq!(c.ssh_key.unwrap().private_key, "2.a|b|c");
    }

    #[tokio::test]
    async fn ciphers_lists_from_sync() {
        let body = r#"{"ciphers":[{"id":"1","type":1,"name":"n","login":{"username":"u","password":"p"}}]}"#;
        let (url, h) = serve_once("200 OK", body).await;
        let v = HttpApi::new(&url).unwrap().ciphers("T").await.unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].login.as_ref().unwrap().username.as_deref(), Some("u"));
        assert!(h.await.unwrap().starts_with("GET /api/sync?excludeDomains=true"));
    }

    #[tokio::test]
    async fn prelogin_parses_kdf() {
        let (url, h) = serve_once("200 OK", r#"{"kdf":1,"kdfIterations":3,"kdfMemory":64,"kdfParallelism":4}"#).await;
        let k = HttpApi::new(&url).unwrap().prelogin("a@b.c").await.unwrap();
        assert_eq!(k, Kdf::Argon2id { iterations: 3, memory_mib: 64, parallelism: 4 });
        assert!(h.await.unwrap().starts_with("POST /identity/accounts/prelogin"));
        let (url, _h) = serve_once("200 OK", r#"{"Kdf":0,"KdfIterations":600000}"#).await;
        let k = HttpApi::new(&url).unwrap().prelogin("a@b.c").await.unwrap();
        assert_eq!(k, Kdf::Pbkdf2 { iterations: 600000 });
    }

    #[tokio::test]
    async fn redirect_is_rejected() {
        let (url, _h) = serve_once("307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/x", "").await;
        let e = HttpApi::new(&url).unwrap().prelogin("a@b.c").await.unwrap_err();
        assert_eq!(e.0, "NodeWarden 返回重定向,已拒绝");
        let (url, _h) = serve_once("307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/x", "").await;
        let e = HttpApi::new(&url).unwrap().token(pw_req(None)).await.unwrap_err();
        assert_eq!(e.0, "NodeWarden 返回重定向,已拒绝");
    }

    #[tokio::test]
    async fn prelogin_unknown_kdf_rejected() {
        let (url, _h) = serve_once("200 OK", r#"{"kdf":7,"kdfIterations":3}"#).await;
        let e = HttpApi::new(&url).unwrap().prelogin("a@b.c").await.unwrap_err();
        assert_eq!(e.0, "不支持的 KDF 类型 7");
    }

    #[test]
    fn debug_is_redacted() {
        let t = TokenResponse { access_token: "AT-SECRET".into(), expires_in: 1, refresh_token: Some("RT-SECRET".into()), key: "KEY-SECRET".into() };
        let c = CipherDto {
            id: "id1".into(), r#type: 1, name: "NAME-CT".into(), key: Some("IK-CT".into()),
            login: Some(LoginDto { username: Some("U-CT".into()), password: Some("P-CT".into()) }),
            ssh_key: Some(SshKeyDto { private_key: "PK-CT".into() }),
        };
        let out = format!("{t:?} {c:?} {:?} {:?}", c.login, c.ssh_key);
        for secret in ["AT-SECRET", "RT-SECRET", "KEY-SECRET", "NAME-CT", "IK-CT", "U-CT", "P-CT", "PK-CT"] {
            assert!(!out.contains(secret), "{secret} 泄露: {out}");
        }
    }

    #[test]
    fn api_is_object_safe() {
        let _: std::sync::Arc<dyn Api> = std::sync::Arc::new(HttpApi::new("https://example.com").unwrap());
    }

    #[test]
    fn rejects_plain_http_remote() {
        assert!(HttpApi::new("http://example.com").is_err());
        assert!(HttpApi::new("http://127.0.0.1:8787").is_ok());
        assert!(HttpApi::new("http://localhost:8787").is_ok());
        assert!(HttpApi::new("https://example.com").is_ok());
    }
}
