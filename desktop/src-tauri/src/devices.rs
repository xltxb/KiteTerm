//! 远程吊销设备 (#112):列出登录过本账户的设备、吊销丢失的那台。
//!
//! 平台接口约定见设计文档 `docs/design/2026-12-11-mobile-design.md`「设备丢失与远程吊销」:
//! - 登录 / 注册请求体带 `deviceId`、`deviceName`、`deviceKind`,平台据此记录「令牌 ↔ 设备」
//! - `GET /api/devices` → `[{deviceId, name, kind, lastSeenAt, current}]`
//! - `POST /api/devices/{deviceId}/revoke` → 204
//! - 被吊销设备的任何鉴权请求 → 401 `{"error":{"code":"DEVICE_REVOKED"}}`,客户端随即清空本地数据

use reqwest::Method;
use serde::{Deserialize, Serialize};

use crate::account::{api_error, client, platform_url, token, unauthorized};
use crate::db::Db;
use crate::error::{AppError, Result};
use crate::vault::Vault;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformDevice {
    pub device_id: String,
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub last_seen_at: Option<String>,
    /// 是否就是发起请求的这台
    #[serde(default)]
    pub current: bool,
}

pub struct DevicesApi<'a> {
    db: &'a Db,
    vault: &'a Vault,
    base: String,
}

/// 路径里只放平台发的设备 id,防止拼进 `../` 之类改写请求
fn seg(s: &str) -> Result<&str> {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        Ok(s)
    } else {
        Err(AppError(format!("非法的设备 id: {s}")))
    }
}

impl<'a> DevicesApi<'a> {
    pub fn new(db: &'a Db, vault: &'a Vault) -> Self {
        Self::with_base(db, vault, platform_url())
    }

    pub fn with_base(db: &'a Db, vault: &'a Vault, base: String) -> Self {
        DevicesApi { db, vault, base }
    }

    async fn call(&self, method: Method, path: &str) -> Result<serde_json::Value> {
        let t = token(self.db, self.vault)?;
        let resp = client()
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(t)
            .send()
            .await
            .map_err(|e| AppError(format!("无法连接管理平台: {e}")))?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(unauthorized(self.db, resp).await);
        }
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError("UNSUPPORTED: 管理平台尚不支持设备管理".into()));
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

    pub async fn list(&self) -> Result<Vec<PlatformDevice>> {
        Ok(serde_json::from_value(self.call(Method::GET, "/api/devices").await?)?)
    }

    /// 吊销另一台设备。本机不能吊销自己 —— 那是「退出登录」
    pub async fn revoke(&self, device_id: &str) -> Result<()> {
        let id = seg(device_id)?;
        if id == self.db.device_id() {
            return Err(AppError("不能吊销本机;要在本机下线请用「退出登录」".into()));
        }
        self.call(Method::POST, &format!("/api/devices/{id}/revoke")).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account;
    use crate::team_platform::tests::{logged_in, serve, Req};
    use std::sync::Arc;

    #[tokio::test]
    async fn 列出与吊销设备() {
        let (base, log) = serve(Arc::new(|r: &Req| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/api/devices") => (
                200,
                r#"[{"deviceId":"d-me","name":"我的 Mac","kind":"laptop","lastSeenAt":"2026-12-12T10:00:00Z","current":true},
                    {"deviceId":"d-phone","name":"iPhone","kind":"phone","lastSeenAt":null,"current":false}]"#
                    .into(),
            ),
            ("POST", "/api/devices/d-phone/revoke") => (204, String::new()),
            _ => (404, "{}".into()),
        }))
        .await;
        let (db, v) = logged_in("devices-list");
        let api = DevicesApi::with_base(&db, &v, base);
        let ds = api.list().await.unwrap();
        assert_eq!(ds.len(), 2);
        assert_eq!((ds[0].device_id.as_str(), ds[0].current), ("d-me", true));
        assert_eq!((ds[1].kind.as_str(), ds[1].last_seen_at.as_deref()), ("phone", None));
        api.revoke("d-phone").await.unwrap();
        let log = log.lock().unwrap();
        assert!(log.iter().all(|r| r.auth == "Bearer tok-123"));
        assert!(log.iter().any(|r| r.method == "POST" && r.path == "/api/devices/d-phone/revoke"));
    }

    #[tokio::test]
    async fn 不能吊销本机_也不发请求() {
        let (base, log) = serve(Arc::new(|_: &Req| (204, String::new()))).await;
        let (db, v) = logged_in("devices-self");
        let me = db.device_id();
        let api = DevicesApi::with_base(&db, &v, base);
        let e = api.revoke(&me).await.unwrap_err().to_string();
        assert!(e.contains("本机"), "{e}");
        assert!(api.revoke("../x").await.is_err(), "非法 id");
        assert!(api.revoke("").await.is_err());
        assert!(log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn 旧平台没有设备接口() {
        let (base, _) = serve(Arc::new(|_: &Req| (404, r#"{"error":{"code":"NOT_FOUND","message":"x"}}"#.into()))).await;
        let (db, v) = logged_in("devices-old");
        let e = DevicesApi::with_base(&db, &v, base).list().await.unwrap_err().to_string();
        assert!(e.starts_with("UNSUPPORTED"), "{e}");
    }

    fn seed(db: &crate::db::Db) {
        db.create_group("用户自建分组").unwrap();
        db.kv_set("sync_mk_enc", "secret").unwrap();
        std::fs::create_dir_all(db.data_dir.join("recordings")).unwrap();
        std::fs::write(db.data_dir.join("recordings/a.cast"), "screen").unwrap();
    }

    #[tokio::test]
    async fn 被吊销时清空本地数据() {
        let (base, _) = serve(Arc::new(|_: &Req| {
            (401, r#"{"error":{"code":"DEVICE_REVOKED","message":"设备已被吊销"}}"#.into())
        }))
        .await;
        let (db, v) = logged_in("devices-revoked");
        seed(&db);
        let old_id = db.device_id();
        let e = DevicesApi::with_base(&db, &v, base).list().await.unwrap_err().to_string();
        assert!(e.starts_with("DEVICE_REVOKED"), "{e}");
        let gs = db.list_groups().unwrap();
        assert!(gs.iter().all(|g| g.name != "用户自建分组"), "用户的分组应清空");
        assert_eq!(gs.len(), 3, "默认分组立即补回,不必等重启");
        assert!(db.kv_get("sync_mk_enc").unwrap().is_none(), "主密钥应清除");
        assert!(account::token(&db, &v).is_err(), "令牌应清除");
        assert!(!db.data_dir.join("recordings").exists(), "录制文件应删除");
        let new_id = db.device_id();
        assert!(!new_id.is_empty() && new_id != old_id, "换新设备 id,免得再登录时撞上已吊销的 id");
    }

    #[tokio::test]
    async fn 普通登录失效不清数据() {
        let (base, _) = serve(Arc::new(|_: &Req| (401, "{}".into()))).await;
        let (db, v) = logged_in("devices-401");
        seed(&db);
        let groups = db.list_groups().unwrap().len();
        let e = DevicesApi::with_base(&db, &v, base).list().await.unwrap_err().to_string();
        assert!(e.starts_with("LOGIN_REQUIRED"), "{e}");
        assert_eq!(db.list_groups().unwrap().len(), groups, "令牌过期 / 被挤下线不能删用户数据");
        assert!(db.kv_get("sync_mk_enc").unwrap().is_some());
        assert!(db.data_dir.join("recordings/a.cast").exists());
    }

    #[tokio::test]
    async fn 其他接口遇到吊销也清空() {
        let (base, _) = serve(Arc::new(|_: &Req| {
            (401, r#"{"error":{"code":"DEVICE_REVOKED","message":"x"}}"#.into())
        }))
        .await;
        let (db, v) = logged_in("devices-team");
        seed(&db);
        let p = crate::team_platform::HttpPlatform::with_base(&db, &v, base.clone());
        assert!(p.list_teams().await.unwrap_err().to_string().starts_with("DEVICE_REVOKED"));
        assert!(db.kv_get("sync_mk_enc").unwrap().is_none());

        let (db2, v2) = logged_in("devices-creds");
        seed(&db2);
        let e = account::sync_credentials_at(&db2, &v2, &base).await.unwrap_err().to_string();
        assert!(e.starts_with("DEVICE_REVOKED"), "{e}");
        assert!(db2.kv_get("sync_mk_enc").unwrap().is_none());

        let (db3, v3) = logged_in("devices-me");
        seed(&db3);
        assert!(account::refresh_at(&db3, &v3, &base).await.unwrap_err().to_string().starts_with("DEVICE_REVOKED"));
        assert!(db3.kv_get("sync_mk_enc").unwrap().is_none());
    }

    #[tokio::test]
    async fn 登录时上报设备() {
        let (base, log) = serve(Arc::new(|_: &Req| {
            (200, r#"{"token":"t","user":{"id":"u1","email":"a@b"}}"#.into())
        }))
        .await;
        let (db, v) = logged_in("devices-login");
        crate::sync::set_device_label(&db, Some("工作本"), Some("laptop")).unwrap();
        account::login_at(&db, &v, &base, "a@b", "pw", None).await.unwrap();
        account::register_at(&db, &v, &base, "a@b", "pw", None).await.unwrap();
        let log = log.lock().unwrap();
        for r in log.iter() {
            assert_eq!(r.body["deviceId"], db.device_id(), "{}", r.path);
            assert_eq!(r.body["deviceName"], "工作本");
            assert_eq!(r.body["deviceKind"], "laptop");
        }
        assert_eq!(log.len(), 2);
    }
}
