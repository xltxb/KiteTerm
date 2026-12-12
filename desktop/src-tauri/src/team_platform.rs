//! 团队空间的平台接口(HTTP 实现)。接口约定见设计文档第七节(草案):
//! Bearer 令牌、camelCase 字段、错误体 `{error:{code,message}}`。
//!
//! 平台侧尚未实现这些接口;客户端只在平台下发 `team_vault` 开关后才会调用。

use reqwest::Method;
use serde::Deserialize;

use crate::account::{api_error, client, platform_url, token, PlatformCreds};
use crate::db::Db;
use crate::error::{AppError, Result};
use crate::team_crypto::Role;
use crate::team_sync::{PlatformIdentity, PlatformMember, TeamPlatform};
use crate::vault::Vault;

/// 平台团队列表的一行
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformTeam {
    pub tid: String,
    pub name: String,
    pub role: String,
    pub status: String,
}

pub struct HttpPlatform<'a> {
    db: &'a Db,
    vault: &'a Vault,
    base: String,
}

/// 路径里只放平台发的 id;防止拼进 `../` 之类改写请求
fn seg(s: &str) -> Result<&str> {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        Ok(s)
    } else {
        Err(AppError(format!("非法的 id: {s}")))
    }
}

fn role_str(r: Role) -> &'static str {
    match r {
        Role::Admin => "admin",
        Role::Member => "member",
        Role::Readonly => "readonly",
    }
}

impl<'a> HttpPlatform<'a> {
    pub fn new(db: &'a Db, vault: &'a Vault) -> Self {
        Self::with_base(db, vault, platform_url())
    }

    pub fn with_base(db: &'a Db, vault: &'a Vault, base: String) -> Self {
        HttpPlatform { db, vault, base }
    }

    async fn call(&self, method: Method, path: &str, body: Option<serde_json::Value>) -> Result<serde_json::Value> {
        let t = token(self.db, self.vault)?;
        let mut req = client().request(method, format!("{}{path}", self.base)).bearer_auth(t);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.map_err(|e| AppError(format!("无法连接管理平台: {e}")))?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(crate::account::unauthorized(self.db, resp).await);
        }
        if !resp.status().is_success() {
            return Err(api_error(resp).await);
        }
        let bytes = resp.bytes().await.map_err(|e| AppError(e.to_string()))?;
        if bytes.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|e| AppError(format!("平台响应格式不对: {e}")))
    }

    pub async fn list_teams(&self) -> Result<Vec<PlatformTeam>> {
        Ok(serde_json::from_value(self.call(Method::GET, "/api/teams", None).await?)?)
    }

    /// 发布本人身份公钥。已存在且不同时平台返回 409 IDENTITY_EXISTS(重置身份另走验证流程)
    pub async fn publish_identity(&self, id: &PlatformIdentity) -> Result<()> {
        self.call(
            Method::PUT,
            "/api/me/identity",
            Some(serde_json::json!({
                "x25519Pub": id.x25519_pub, "ed25519Pub": id.ed25519_pub, "fp": id.fp, "selfSig": id.self_sig,
            })),
        )
        .await?;
        Ok(())
    }

    /// 某个团队空间的存储凭据。校验前缀:平台给错前缀会把团队数据写到别人那里
    pub async fn credentials(&self, tid: &str) -> Result<PlatformCreds> {
        let v = self.call(Method::GET, &format!("/api/sync/credentials?space=team:{}", seg(tid)?), None).await?;
        let creds: PlatformCreds = serde_json::from_value(v)?;
        if creds.prefix.trim_end_matches('/') != format!("teams/{tid}") {
            return Err(AppError(format!("平台下发的团队前缀不对: {}", creds.prefix)));
        }
        Ok(creds)
    }
}

impl TeamPlatform for HttpPlatform<'_> {
    async fn create_team(&self, name: &str) -> Result<String> {
        let v = self.call(Method::POST, "/api/teams", Some(serde_json::json!({ "name": name }))).await?;
        let tid = v["tid"].as_str().ok_or_else(|| AppError("平台未返回团队 id".into()))?;
        Ok(seg(tid)?.to_string())
    }

    async fn create_invite(&self, tid: &str, role: Role) -> Result<String> {
        let v = self
            .call(
                Method::POST,
                &format!("/api/teams/{}/invites", seg(tid)?),
                Some(serde_json::json!({ "role": role_str(role), "expiresInHours": 168, "maxUses": 10 })),
            )
            .await?;
        v["code"].as_str().map(str::to_string).ok_or_else(|| AppError("平台未返回邀请码".into()))
    }

    async fn join(&self, code: &str, proof: &str) -> Result<(String, String)> {
        let v = self
            .call(Method::POST, "/api/teams/join", Some(serde_json::json!({ "code": code, "proof": proof })))
            .await?;
        let tid = v["tid"].as_str().ok_or_else(|| AppError("平台未返回团队 id".into()))?;
        Ok((seg(tid)?.to_string(), v["name"].as_str().unwrap_or_default().to_string()))
    }

    async fn members(&self, tid: &str) -> Result<Vec<PlatformMember>> {
        Ok(serde_json::from_value(self.call(Method::GET, &format!("/api/teams/{}/members", seg(tid)?), None).await?)?)
    }

    async fn identities(&self, tid: &str) -> Result<Vec<PlatformIdentity>> {
        Ok(serde_json::from_value(
            self.call(Method::GET, &format!("/api/teams/{}/identities", seg(tid)?), None).await?,
        )?)
    }

    async fn remove_member(&self, tid: &str, uid: &str) -> Result<()> {
        self.call(Method::DELETE, &format!("/api/teams/{}/members/{}", seg(tid)?, seg(uid)?), None).await?;
        Ok(())
    }

    async fn rotation_complete(&self, tid: &str, ver: u32) -> Result<()> {
        self.call(
            Method::POST,
            &format!("/api/teams/{}/rotation/complete", seg(tid)?),
            Some(serde_json::json!({ "keyVersion": ver })),
        )
        .await?;
        Ok(())
    }

    async fn activate(&self, tid: &str, uid: &str, ver: u32) -> Result<()> {
        self.call(
            Method::POST,
            &format!("/api/teams/{}/members/{}/activate", seg(tid)?, seg(uid)?),
            Some(serde_json::json!({ "keyVersion": ver })),
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::Engine;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Debug, Clone)]
    pub(crate) struct Req {
        pub(crate) method: String,
        pub(crate) path: String,
        pub(crate) auth: String,
        pub(crate) body: serde_json::Value,
    }

    pub(crate) type Handler = Arc<dyn Fn(&Req) -> (u16, String) + Send + Sync>;

    pub(crate) async fn serve(h: Handler) -> (String, Arc<Mutex<Vec<Req>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let log2 = log.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else { return };
                let (h, log) = (h.clone(), log2.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 8192];
                    let (head, body) = loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                            let len = head
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            while buf.len() < pos + 4 + len {
                                let n = sock.read(&mut tmp).await.unwrap_or(0);
                                if n == 0 {
                                    break;
                                }
                                buf.extend_from_slice(&tmp[..n]);
                            }
                            break (head, buf[pos + 4..].to_vec());
                        }
                    };
                    let mut lines = head.lines();
                    let first: Vec<&str> = lines.next().unwrap().split(' ').collect();
                    let auth = lines
                        .filter_map(|l| l.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                        .map(|(_, v)| v.trim().to_string())
                        .unwrap_or_default();
                    let req = Req {
                        method: first[0].into(),
                        path: first[1].into(),
                        auth,
                        body: serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
                    };
                    let (status, body) = h(&req);
                    log.lock().unwrap().push(req);
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), log)
    }

    pub(crate) fn logged_in(name: &str) -> (Db, Vault) {
        let dir = std::env::temp_dir().join(format!("kite-team-platform/{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::open(dir).unwrap();
        let v = Vault::with_device_key(&[3; 32], &db.data_dir);
        db.kv_set(
            "account_token_enc",
            &base64::engine::general_purpose::STANDARD.encode(v.encrypt(b"tok-123").unwrap()),
        )
        .unwrap();
        (db, v)
    }

    #[tokio::test]
    async fn 各接口的方法_路径_请求体_鉴权() {
        let (base, log) = serve(Arc::new(|r: &Req| match (r.method.as_str(), r.path.as_str()) {
            ("POST", "/api/teams") => (201, r#"{"tid":"t1","name":"运维","role":"admin"}"#.into()),
            ("POST", "/api/teams/t1/invites") => (201, r#"{"code":"c9","expiresAt":"x"}"#.into()),
            ("POST", "/api/teams/join") => (200, r#"{"tid":"t1","name":"运维","status":"pending_key"}"#.into()),
            ("GET", "/api/teams/t1/members") => {
                (200, r#"[{"uid":"u2","email":"b@x","role":"member","status":"pending_key","fp":"ab","proof":"pp"}]"#.into())
            }
            ("GET", "/api/teams/t1/identities") => (
                200,
                r#"[{"uid":"u2","email":"b@x","x25519Pub":"X","ed25519Pub":"E","fp":"ab","selfSig":"S","updatedAt":"x"}]"#.into(),
            ),
            ("POST", "/api/teams/t1/members/u2/activate") => (200, "{}".into()),
            ("PUT", "/api/me/identity") => (200, r#"{"fp":"ab"}"#.into()),
            ("GET", "/api/teams") => (200, r#"[{"tid":"t1","name":"运维","role":"admin","status":"active","keyVersion":1}]"#.into()),
            ("DELETE", "/api/teams/t1/members/u2") => (204, String::new()),
            ("POST", "/api/teams/t1/rotation/complete") => (200, "{}".into()),
            _ => (404, r#"{"error":{"code":"NOT_FOUND","message":"x"}}"#.into()),
        }))
        .await;
        let (db, v) = logged_in("calls");
        let p = HttpPlatform::with_base(&db, &v, base);
        assert_eq!(p.create_team("运维").await.unwrap(), "t1");
        assert_eq!(p.create_invite("t1", Role::Readonly).await.unwrap(), "c9");
        assert_eq!(p.join("c9", "pp").await.unwrap(), ("t1".to_string(), "运维".to_string()));
        let m = p.members("t1").await.unwrap();
        assert_eq!((m[0].uid.as_str(), m[0].status.as_str(), m[0].proof.as_deref()), ("u2", "pending_key", Some("pp")));
        let ids = p.identities("t1").await.unwrap();
        assert_eq!((ids[0].x25519_pub.as_str(), ids[0].self_sig.as_str()), ("X", "S"));
        p.activate("t1", "u2", 3).await.unwrap();
        p.publish_identity(&ids[0]).await.unwrap();
        assert_eq!(p.list_teams().await.unwrap()[0].role, "admin");
        p.remove_member("t1", "u2").await.unwrap();
        p.rotation_complete("t1", 4).await.unwrap();

        let log = log.lock().unwrap();
        assert!(log.iter().all(|r| r.auth == "Bearer tok-123"), "{log:?}");
        let body = |path: &str| log.iter().find(|r| r.path == path).unwrap().body.clone();
        assert_eq!(body("/api/teams")["name"], "运维");
        assert_eq!(body("/api/teams/t1/invites")["role"], "readonly");
        assert_eq!(body("/api/teams/join"), serde_json::json!({"code":"c9","proof":"pp"}));
        assert_eq!(body("/api/teams/t1/members/u2/activate")["keyVersion"], 3);
        assert_eq!(body("/api/me/identity")["selfSig"], "S");
        assert!(log.iter().any(|r| r.method == "DELETE" && r.path == "/api/teams/t1/members/u2"));
        assert_eq!(body("/api/teams/t1/rotation/complete")["keyVersion"], 4);
    }

    #[tokio::test]
    async fn 团队凭据要核对前缀() {
        let (base, log) = serve(Arc::new(|r: &Req| {
            let prefix = if r.path.contains("team:t1") { "teams/t1" } else { "teams/OTHER" };
            (
                200,
                format!(
                    r#"{{"endpoint":"e","bucket":"b","region":"r","accessKey":"a","secretKey":"s","prefix":"{prefix}"}}"#
                ),
            )
        }))
        .await;
        let (db, v) = logged_in("creds");
        let p = HttpPlatform::with_base(&db, &v, base);
        assert_eq!(p.credentials("t1").await.unwrap().prefix, "teams/t1");
        assert!(p.credentials("t2").await.is_err(), "前缀不是 teams/t2");
        assert!(log.lock().unwrap()[0].path.ends_with("/api/sync/credentials?space=team:t1"));
    }

    #[tokio::test]
    async fn 错误与鉴权失效() {
        let (base, _) = serve(Arc::new(|r: &Req| match r.path.as_str() {
            "/api/teams" => (401, "{}".into()),
            _ => (403, r#"{"error":{"code":"TEAM_NOT_MEMBER","message":"不是成员"}}"#.into()),
        }))
        .await;
        let (db, v) = logged_in("errors");
        let p = HttpPlatform::with_base(&db, &v, base);
        assert!(p.list_teams().await.unwrap_err().to_string().starts_with("LOGIN_REQUIRED"));
        assert!(p.members("t1").await.unwrap_err().to_string().contains("TEAM_NOT_MEMBER"));
    }

    #[tokio::test]
    async fn 平台给的_id_不能拼进路径() {
        // 服务端对任何路径都答成功:报错只能来自本地校验
        let (base, log) = serve(Arc::new(|_: &Req| (200, "[]".into()))).await;
        let (db, v) = logged_in("seg");
        let p = HttpPlatform::with_base(&db, &v, base);
        assert!(p.members("../admin").await.is_err());
        assert!(p.identities("t1?x=1").await.is_err());
        assert!(p.activate("t1", "u/2", 1).await.is_err());
        assert!(p.credentials("").await.is_err());
        assert!(log.lock().unwrap().is_empty(), "非法 id 不该发出请求");
        p.members("t-1_A").await.unwrap();
    }
}
