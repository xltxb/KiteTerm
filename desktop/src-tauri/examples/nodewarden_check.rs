//! NodeWarden 自检:真实服务器登录并列出条目、取一次凭据(只报类型与长度)。
//!
//! 环境变量:NW_URL、NW_EMAIL、NW_PASSWORD,可选 NW_TOTP、NW_ITEM(条目 id)。
//! 运行:`KITE_NO_KEYCHAIN=1 NW_URL=... NW_EMAIL=... NW_PASSWORD=... cargo run --example nodewarden_check`
//! 期望输出 NODEWARDEN_CHECK_PASS。绝不打印任何凭据内容。

use std::sync::Arc;
use std::time::Instant;

use kite_term_lib::db::Db;
use kite_term_lib::nodewarden::client::{Api, HttpApi};
use kite_term_lib::nodewarden::{ConnectOrigin, Credential, NodeWarden};
use kite_term_lib::vault::Vault;

fn need(k: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| panic!("缺少环境变量 {k}"))
}

#[tokio::main]
async fn main() {
    std::env::set_var("KITE_NO_KEYCHAIN", "1");
    let url = need("NW_URL");
    let email = need("NW_EMAIL");
    let password = need("NW_PASSWORD");
    let totp = std::env::var("NW_TOTP").ok();

    let dir = std::env::temp_dir().join("kite-nodewarden-check").join(std::process::id().to_string());
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = Arc::new(Db::open(dir.clone()).unwrap());
    let vault = Arc::new(Vault::open(&dir).unwrap());
    let factory: Arc<dyn Fn(&str) -> kite_term_lib::error::Result<Arc<dyn Api>> + Send + Sync> =
        Arc::new(|u: &str| Ok(Arc::new(HttpApi::new(u)?) as Arc<dyn Api>));
    let clock: Arc<dyn Fn() -> Instant + Send + Sync> = Arc::new(Instant::now);
    let nw = NodeWarden::new(db, vault, factory, clock);

    let st = nw.login(&url, &email, &password, totp.as_deref()).await.expect("登录失败");
    assert!(st.configured && st.unlocked);
    println!("step1 登录 OK");

    let items = nw.list_items("").await.expect("列出条目失败");
    println!("step2 条目 {} 个", items.len());
    for i in &items {
        println!("  - [{}] {}", i.kind, i.name);
    }

    if let Ok(id) = std::env::var("NW_ITEM") {
        match nw.credential_for(&id, ConnectOrigin::Interactive).await.expect("取凭据失败") {
            Credential::Password { password, .. } => println!("step3 凭据 kind=password len={}", password.len()),
            Credential::PrivateKey { pem } => println!("step3 凭据 kind=privateKey len={}", pem.len()),
        }
    }

    nw.lock().await;
    assert!(!nw.status().await.unlocked);
    println!("step4 上锁 OK");
    let _ = std::fs::remove_dir_all(&dir);
    println!("NODEWARDEN_CHECK_PASS");
}
