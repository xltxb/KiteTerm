pub mod crypto;
pub mod client;
pub mod state;
pub mod commands;
pub mod errors;

pub use state::{handle, install, ConnectOrigin, Credential, ItemSummary, NodeWarden, Status, IDLE_LOCK};

#[cfg(test)]
mod tests {
    use super::client::*;
    use super::crypto::{self, tests::encrypt_type2, Kdf, SymKey};
    use super::*;
    use crate::db::Db;
    use crate::error::{AppError, Result};
    use crate::vault::Vault;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const EMAIL: &str = "a@b.c";
    const MASTER: &str = "master-pw";
    const RT: &str = "REFRESH-TOKEN-PLAIN";

    fn kdf() -> Kdf {
        Kdf::Pbkdf2 { iterations: 1000 }
    }

    fn user_key_bytes() -> [u8; 64] {
        let mut b = [0u8; 64];
        for (i, x) in b.iter_mut().enumerate() {
            *x = i as u8 + 1;
        }
        b
    }

    fn user_key() -> SymKey {
        SymKey::from_bytes(&user_key_bytes()).unwrap()
    }

    struct FakeApi {
        enc_user_key: String,
        expected_hash: String,
        ciphers: Mutex<Vec<CipherDto>>,
        refresh_fail: AtomicBool,
        refresh_calls: AtomicUsize,
        expires_in: u64,
        /// 开启后每次 Refresh 轮换 refresh token,旧值作废
        rotate: AtomicBool,
        current_rt: Mutex<String>,
        /// 设置后 Refresh 会挂起直到被 notify
        hold: Mutex<Option<Arc<tokio::sync::Notify>>>,
    }

    impl FakeApi {
        fn new(expires_in: u64) -> Self {
            let mk = crypto::master_key(MASTER, EMAIL, &kdf()).unwrap();
            let stretched = crypto::stretch(&mk);
            Self {
                enc_user_key: encrypt_type2(&user_key_bytes(), &stretched, [7; 16]),
                expected_hash: crypto::master_password_hash(&mk, MASTER),
                ciphers: Mutex::new(Vec::new()),
                refresh_fail: AtomicBool::new(false),
                refresh_calls: AtomicUsize::new(0),
                expires_in,
                rotate: AtomicBool::new(false),
                current_rt: Mutex::new(RT.into()),
                hold: Mutex::new(None),
            }
        }
        fn resp(&self) -> TokenResponse {
            TokenResponse {
                access_token: "AT".into(),
                expires_in: self.expires_in,
                refresh_token: Some(RT.into()),
                key: self.enc_user_key.clone(),
            }
        }
    }

    impl Api for FakeApi {
        fn prelogin<'a>(&'a self, _email: &'a str) -> BoxFut<'a, Kdf> {
            Box::pin(async { Ok(kdf()) })
        }
        fn token<'a>(&'a self, req: TokenRequest) -> BoxFut<'a, TokenResponse> {
            Box::pin(async move {
                match req {
                    TokenRequest::Password { password_hash, .. } => {
                        if password_hash != self.expected_hash {
                            return Err(AppError("NODEWARDEN_INVALID_GRANT: bad".into()));
                        }
                        *self.current_rt.lock().unwrap() = RT.into();
                    }
                    TokenRequest::Refresh { refresh_token, .. } => {
                        let n = self.refresh_calls.fetch_add(1, Ordering::SeqCst) + 1;
                        tokio::task::yield_now().await;
                        let hold = self.hold.lock().unwrap().clone();
                        if let Some(h) = hold {
                            h.notified().await;
                        }
                        let cur = self.current_rt.lock().unwrap().clone();
                        if self.refresh_fail.load(Ordering::SeqCst) || refresh_token != cur {
                            return Err(AppError("NODEWARDEN_INVALID_GRANT: expired".into()));
                        }
                        if self.rotate.load(Ordering::SeqCst) {
                            let new = format!("RT-{n}");
                            *self.current_rt.lock().unwrap() = new.clone();
                            let mut r = self.resp();
                            r.refresh_token = Some(new);
                            r.expires_in = 3600;
                            return Ok(r);
                        }
                    }
                }
                Ok(self.resp())
            })
        }
        fn cipher<'a>(&'a self, _t: &'a str, id: &'a str) -> BoxFut<'a, CipherDto> {
            Box::pin(async move {
                self.ciphers
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|c| c.id == id)
                    .cloned()
                    .ok_or_else(|| AppError("NodeWarden 中找不到该条目(可能已删除)".into()))
            })
        }
        fn ciphers<'a>(&'a self, _t: &'a str) -> BoxFut<'a, Vec<CipherDto>> {
            Box::pin(async move { Ok(self.ciphers.lock().unwrap().clone()) })
        }
    }

    fn login_cipher(id: &str, name: &str, user: &str, pw: Option<&str>) -> CipherDto {
        let k = user_key();
        CipherDto {
            id: id.into(),
            r#type: 1,
            name: encrypt_type2(name.as_bytes(), &k, [1; 16]),
            key: None,
            login: Some(LoginDto {
                username: Some(encrypt_type2(user.as_bytes(), &k, [2; 16])),
                password: pw.map(|p| encrypt_type2(p.as_bytes(), &k, [3; 16])),
            }),
            ssh_key: None,
        }
    }

    fn ssh_cipher(id: &str, name: &str, pem: &str) -> CipherDto {
        let k = user_key();
        CipherDto {
            id: id.into(),
            r#type: 5,
            name: encrypt_type2(name.as_bytes(), &k, [1; 16]),
            key: None,
            login: None,
            ssh_key: Some(SshKeyDto { private_key: encrypt_type2(pem.as_bytes(), &k, [4; 16]) }),
        }
    }

    struct Env {
        nw: Arc<NodeWarden>,
        api: Arc<FakeApi>,
        db: Arc<Db>,
        now: Arc<Mutex<Instant>>,
    }

    impl Env {
        fn advance(&self, d: Duration) {
            *self.now.lock().unwrap() += d;
        }
    }

    fn env(name: &str, expires_in: u64) -> Env {
        let dir = std::env::temp_dir().join("kite-nodewarden-tests").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Db::open(dir.clone()).unwrap());
        let vault = Arc::new(Vault::with_device_key(&[9u8; 32], &dir));
        let api = Arc::new(FakeApi::new(expires_in));
        let api2 = api.clone();
        let factory: Arc<dyn Fn(&str) -> Result<Arc<dyn Api>> + Send + Sync> =
            Arc::new(move |_url: &str| Ok(api2.clone() as Arc<dyn Api>));
        let now = Arc::new(Mutex::new(Instant::now()));
        let now2 = now.clone();
        let clock: Arc<dyn Fn() -> Instant + Send + Sync> = Arc::new(move || *now2.lock().unwrap());
        let nw = Arc::new(NodeWarden::new(db.clone(), vault, factory, clock));
        Env { nw, api, db, now }
    }

    async fn logged_in(name: &str) -> Env {
        let e = env(name, 3600);
        e.nw.login("https://nw.example", EMAIL, MASTER, None).await.unwrap();
        e
    }

    #[tokio::test]
    async fn login_then_credential_password() {
        let e = logged_in("login_pw").await;
        e.api.ciphers.lock().unwrap().push(login_cipher("c1", "web", "root", Some("pw")));
        let st = e.nw.status().await;
        assert!(st.configured && st.unlocked);
        assert_eq!(st.email.as_deref(), Some(EMAIL));
        match e.nw.credential_for("c1", ConnectOrigin::Interactive).await.unwrap() {
            Credential::Password { username, password } => {
                assert_eq!(username.as_deref(), Some("root"));
                assert_eq!(password.as_str(), "pw");
            }
            _ => panic!("expected password"),
        }
        assert!(e.db.kv_get("nodewarden.device_id").unwrap().is_some());
    }

    #[tokio::test]
    async fn credential_ssh_key() {
        let e = logged_in("ssh_key").await;
        e.api.ciphers.lock().unwrap().push(ssh_cipher("s1", "box", "-----BEGIN KEY-----"));
        match e.nw.credential_for("s1", ConnectOrigin::Interactive).await.unwrap() {
            Credential::PrivateKey { pem } => assert_eq!(pem.as_str(), "-----BEGIN KEY-----"),
            _ => panic!("expected key"),
        }
    }

    #[tokio::test]
    async fn per_item_key_is_used() {
        let e = logged_in("per_item").await;
        let mut ik = [0u8; 64];
        ik.iter_mut().enumerate().for_each(|(i, x)| *x = 200 - i as u8);
        let item_key = SymKey::from_bytes(&ik).unwrap();
        let c = CipherDto {
            id: "c2".into(),
            r#type: 1,
            name: encrypt_type2(b"n", &item_key, [1; 16]),
            key: Some(encrypt_type2(&ik, &user_key(), [5; 16])),
            login: Some(LoginDto {
                username: None,
                password: Some(encrypt_type2(b"itempw", &item_key, [6; 16])),
            }),
            ssh_key: None,
        };
        e.api.ciphers.lock().unwrap().push(c);
        match e.nw.credential_for("c2", ConnectOrigin::Interactive).await.unwrap() {
            Credential::Password { username, password } => {
                assert!(username.is_none());
                assert_eq!(password.as_str(), "itempw");
            }
            _ => panic!(),
        }
    }

    #[tokio::test]
    async fn unlock_wrong_password_is_reported() {
        let e = logged_in("wrong_pw").await;
        e.nw.lock().await;
        let err = e.nw.unlock("nope").await.unwrap_err();
        assert_eq!(err.0, "主密码错误");
        assert!(!e.nw.status().await.unlocked);
        let st = e.nw.unlock(MASTER).await.unwrap();
        assert!(st.unlocked);
    }

    #[tokio::test]
    async fn unlock_without_refresh_token_not_configured() {
        let e = env("unlock_unconf", 3600);
        let err = e.nw.unlock(MASTER).await.unwrap_err();
        assert!(err.0.starts_with("NODEWARDEN_NOT_CONFIGURED:"), "{}", err.0);
    }

    #[tokio::test]
    async fn locked_interactive_returns_marker_without_pending() {
        let e = logged_in("locked_inter").await;
        e.nw.lock().await;
        let err = e.nw.credential_for("c1", ConnectOrigin::Interactive).await.unwrap_err();
        assert_eq!(err.0, "NODEWARDEN_LOCKED: NodeWarden 已上锁,请先解锁");
        assert_eq!(e.nw.pending_count(), 0);
    }

    #[tokio::test]
    async fn locked_background_counts_pending_once_per_item() {
        let e = logged_in("locked_bg").await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        e.nw.set_on_pending(Box::new(move |n| s2.lock().unwrap().push(n)));
        e.nw.lock().await;
        for id in ["a", "a", "b"] {
            assert!(e.nw.credential_for(id, ConnectOrigin::Background).await.is_err());
        }
        assert_eq!(e.nw.pending_count(), 2);
        e.nw.unlock(MASTER).await.unwrap();
        assert_eq!(e.nw.pending_count(), 0);
        assert_eq!(*seen.lock().unwrap(), vec![1, 2, 0]);
    }

    #[tokio::test]
    async fn idle_check_on_access_locks() {
        let e = logged_in("idle").await;
        e.api.ciphers.lock().unwrap().push(login_cipher("c1", "web", "root", Some("pw")));
        e.advance(Duration::from_secs(30 * 60 + 1));
        let err = e.nw.credential_for("c1", ConnectOrigin::Interactive).await.unwrap_err();
        assert!(err.0.starts_with("NODEWARDEN_LOCKED:"));
        assert!(!e.nw.status().await.unlocked);
    }

    #[tokio::test]
    async fn background_use_does_not_refresh_idle() {
        let e = logged_in("bg_idle").await;
        e.api.ciphers.lock().unwrap().push(login_cipher("c1", "web", "root", Some("pw")));
        e.advance(Duration::from_secs(20 * 60));
        e.nw.credential_for("c1", ConnectOrigin::Background).await.unwrap();
        e.advance(Duration::from_secs(11 * 60));
        assert!(e.nw.credential_for("c1", ConnectOrigin::Background).await.is_err());

        // 对照:交互使用会续期
        let e = logged_in("inter_idle").await;
        e.api.ciphers.lock().unwrap().push(login_cipher("c1", "web", "root", Some("pw")));
        e.advance(Duration::from_secs(20 * 60));
        e.nw.credential_for("c1", ConnectOrigin::Interactive).await.unwrap();
        e.advance(Duration::from_secs(11 * 60));
        assert!(e.nw.credential_for("c1", ConnectOrigin::Interactive).await.is_ok());
    }

    #[tokio::test]
    async fn refresh_invalid_grant_clears_token() {
        let e = env("refresh_fail", 30); // < 60s,下次访问先 refresh
        e.nw.login("https://nw.example", EMAIL, MASTER, None).await.unwrap();
        e.api.ciphers.lock().unwrap().push(login_cipher("c1", "web", "root", Some("pw")));
        e.api.refresh_fail.store(true, Ordering::SeqCst);
        let err = e.nw.credential_for("c1", ConnectOrigin::Interactive).await.unwrap_err();
        assert_eq!(err.0, "NODEWARDEN_NOT_CONFIGURED: 登录已失效,请重新登录");
        assert!(e.api.refresh_calls.load(Ordering::SeqCst) >= 1);
        let st = e.nw.status().await;
        assert!(!st.configured && !st.unlocked);
        assert!(e.db.kv_get("nodewarden.refresh_token").unwrap().is_none());
    }

    #[tokio::test]
    async fn credential_missing_item() {
        let e = logged_in("missing").await;
        let err = e.nw.credential_for("nope", ConnectOrigin::Interactive).await.unwrap_err();
        assert_eq!(err.0, "NodeWarden 中找不到该条目(可能已删除)");
    }

    #[tokio::test]
    async fn credential_unsupported_type() {
        let e = logged_in("unsupported").await;
        let mut c = login_cipher("n1", "note", "u", None);
        c.r#type = 2;
        e.api.ciphers.lock().unwrap().push(c);
        e.api.ciphers.lock().unwrap().push(login_cipher("n2", "nopw", "u", None));
        let err = e.nw.credential_for("n1", ConnectOrigin::Interactive).await.unwrap_err();
        assert_eq!(err.0, "不支持的条目类型(仅支持登录与 SSH 密钥)");
        let err = e.nw.credential_for("n2", ConnectOrigin::Interactive).await.unwrap_err();
        assert_eq!(err.0, "该登录条目没有密码");
    }

    #[tokio::test]
    async fn refresh_token_stored_encrypted() {
        let e = logged_in("rt_enc").await;
        let v = e.db.kv_get("nodewarden.refresh_token").unwrap().unwrap();
        assert_ne!(v, RT);
        assert!(!v.contains(RT));
        assert_eq!(e.db.kv_get("nodewarden.server_url").unwrap().as_deref(), Some("https://nw.example"));
        e.nw.logout().await;
        for k in ["refresh_token", "server_url", "email", "device_id"] {
            assert!(e.db.kv_get(&format!("nodewarden.{k}")).unwrap().is_none(), "{k}");
        }
    }

    #[tokio::test]
    async fn list_items_filters_types_and_query() {
        let e = logged_in("list").await;
        {
            let mut v = e.api.ciphers.lock().unwrap();
            v.push(login_cipher("1", "Prod Web", "root", Some("p")));
            v.push(ssh_cipher("2", "prod-box", "K"));
            let mut note = login_cipher("3", "prod note", "x", None);
            note.r#type = 2;
            v.push(note);
            v.push(login_cipher("4", "staging", "u", Some("p")));
        }
        let items = e.nw.list_items("PROD").await.unwrap();
        let ids: Vec<_> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["1", "2"]);
        assert_eq!(items[0].kind, "login");
        assert_eq!(items[0].username.as_deref(), Some("root"));
        assert_eq!(items[1].kind, "sshKey");
        assert_eq!(items[1].name, "prod-box");
        assert_eq!(e.nw.list_items("").await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn concurrent_refresh_only_one_grant() {
        let e = env("concurrent_refresh", 30); // 登录令牌落在 60s margin 内
        e.nw.login("https://nw.example", EMAIL, MASTER, None).await.unwrap();
        e.api.ciphers.lock().unwrap().push(login_cipher("c1", "web", "root", Some("pw")));
        e.api.rotate.store(true, Ordering::SeqCst); // 轮换:旧 refresh token 作废,续期令牌有效 1h
        let (a, b) = tokio::join!(
            e.nw.credential_for("c1", ConnectOrigin::Interactive),
            e.nw.credential_for("c1", ConnectOrigin::Interactive),
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(e.api.refresh_calls.load(Ordering::SeqCst), 1);
        assert!(e.nw.status().await.configured);
    }

    #[tokio::test]
    async fn stale_refresh_does_not_clobber_new_session() {
        let e = env("stale_refresh", 30);
        e.nw.login("https://nw.example", EMAIL, MASTER, None).await.unwrap();
        e.api.ciphers.lock().unwrap().push(login_cipher("c1", "web", "root", Some("pw")));
        e.api.rotate.store(true, Ordering::SeqCst); // 旧流程的续期结果有效 1h
        let gate = Arc::new(tokio::sync::Notify::new());
        *e.api.hold.lock().unwrap() = Some(gate.clone());
        let api = e.api.clone();
        let (a, _) = tokio::join!(e.nw.credential_for("c1", ConnectOrigin::Interactive), async {
            while api.refresh_calls.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
            // 续期挂起期间上锁并重新登录(新会话令牌仅 30s)
            e.nw.lock().await;
            e.nw.login("https://nw.example", EMAIL, MASTER, None).await.unwrap();
            *api.hold.lock().unwrap() = None;
            gate.notify_one();
        });
        a.unwrap();
        assert_eq!(e.api.refresh_calls.load(Ordering::SeqCst), 1);
        // 新会话未被旧续期的 1h 令牌覆盖:下次访问仍需续期
        e.nw.credential_for("c1", ConnectOrigin::Interactive).await.unwrap();
        assert_eq!(e.api.refresh_calls.load(Ordering::SeqCst), 2);
        assert!(e.nw.status().await.configured);
    }

    #[tokio::test]
    async fn pending_event_fires_on_change() {
        let e = logged_in("pending_event").await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        // 与 setup 中接线一致:回调把计数转成 `nodewarden://pending` 的载荷
        e.nw.set_on_pending(Box::new(move |n| ev.lock().unwrap().push(commands::pending_payload(n))));
        e.nw.lock().await;
        assert!(e.nw.credential_for("a", ConnectOrigin::Background).await.is_err());
        assert_eq!(*events.lock().unwrap(), vec![serde_json::json!({ "count": 1 })]);
        e.nw.unlock(MASTER).await.unwrap();
        assert_eq!(events.lock().unwrap().last(), Some(&serde_json::json!({ "count": 0 })));
        // 重新登录同样清零
        e.nw.lock().await;
        assert!(e.nw.credential_for("b", ConnectOrigin::Background).await.is_err());
        e.nw.login("https://nw.example", EMAIL, MASTER, None).await.unwrap();
        assert_eq!(events.lock().unwrap().last(), Some(&serde_json::json!({ "count": 0 })));
        assert_eq!(events.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn invalid_grant_logout_notifies() {
        let e = env("logout_notify", 30);
        e.nw.login("https://nw.example", EMAIL, MASTER, None).await.unwrap();
        let fired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let f = fired.clone();
        e.nw.set_on_logout(Box::new(move || {
            f.fetch_add(1, Ordering::SeqCst);
        }));
        e.api.refresh_fail.store(true, Ordering::SeqCst);
        assert!(e.nw.credential_for("c1", ConnectOrigin::Interactive).await.is_err());
        assert_eq!(fired.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn logout_clears_pending_and_notifies() {
        let e = logged_in("logout_pending").await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        e.nw.set_on_pending(Box::new(move |n| ev.lock().unwrap().push(n)));
        e.nw.lock().await;
        assert!(e.nw.credential_for("a", ConnectOrigin::Background).await.is_err());
        e.nw.logout().await;
        assert_eq!(e.nw.pending_count(), 0);
        assert_eq!(*events.lock().unwrap(), vec![1, 0]);
    }

    #[tokio::test]
    async fn drop_pending_removes_item_and_notifies() {
        let e = logged_in("drop_pending").await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        e.nw.set_on_pending(Box::new(move |n| ev.lock().unwrap().push(n)));
        e.nw.lock().await;
        assert!(e.nw.credential_for("a", ConnectOrigin::Background).await.is_err());
        assert!(e.nw.credential_for("b", ConnectOrigin::Background).await.is_err());
        e.nw.drop_pending("a");
        e.nw.drop_pending("zzz"); // 不存在:不通知
        assert_eq!(e.nw.pending_count(), 1);
        assert_eq!(*events.lock().unwrap(), vec![1, 2, 1]);
    }
}
