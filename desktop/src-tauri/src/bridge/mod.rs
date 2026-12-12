//! 本机桥:让 `kite` 命令行与 MCP 客户端访问桌面端(设计见 docs/design/2026-12-11-local-cli-mcp-design.md)。
//!
//! 目前有传输、配对与令牌(#79),列主机、列会话与平台开关 `cliBridge`(#80),读屏(#81);执行命令在后续步骤加入。

pub mod activity;
pub mod cli;
pub mod pairing;
pub mod screen;
pub mod server;
pub mod store;

pub mod commands;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::db::Db;
use crate::error::Result;
use server::{Bridge, SessionSource, Ui};

/// kv 里的本机总开关;缺省为关,用户在「设置 → 外部工具」里主动打开才监听
pub const KV_ENABLED: &str = "bridge_enabled";

pub fn is_enabled(db: &Db) -> bool {
    db.kv_get(KV_ENABLED).ok().flatten().as_deref() == Some("1")
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BridgeStatus {
    pub enabled: bool,
    pub listening: bool,
    /// 管理平台关闭了 `cliBridge` 或 `ai`:此时即使打开也不监听
    pub blocked: bool,
    pub endpoint: String,
    /// 最近一次启动监听失败的原因(例如另一个 KiteTerm 正在使用端点)
    pub error: Option<String>,
    /// 读屏许可策略
    pub screen_policy: screen::ScreenPolicy,
}

struct Running {
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

/// 监听的生命周期:按总开关启动/停止
pub struct BridgeService {
    db: Arc<Db>,
    bridge: Arc<Bridge>,
    /// None = 平台默认端点(测试里传临时路径)
    endpoint: Option<PathBuf>,
    running: tokio::sync::Mutex<Option<Running>>,
    error: Mutex<Option<String>>,
}

impl BridgeService {
    pub fn new(
        db: Arc<Db>,
        ui: Arc<dyn Ui>,
        sessions: Arc<dyn SessionSource>,
        version: &str,
        endpoint: Option<PathBuf>,
    ) -> Arc<Self> {
        let bridge = Bridge::new(db.clone(), ui, sessions, version);
        Arc::new(Self { db, bridge, endpoint, running: tokio::sync::Mutex::new(None), error: Mutex::new(None) })
    }

    pub fn bridge(&self) -> &Arc<Bridge> {
        &self.bridge
    }

    /// 按本机总开关与平台开关对齐监听状态(启动时、开关变化、平台开关刷新后调用)
    pub async fn apply(&self) -> BridgeStatus {
        let enabled = is_enabled(&self.db);
        let want = enabled && !blocked(&self.db);
        let mut running = self.running.lock().await;
        if want && running.is_none() {
            match self.endpoint() {
                Ok(ep) => match kite_bridge_proto::endpoint::bind(&ep).await {
                    Ok(listener) => {
                        let stop = CancellationToken::new();
                        let task = tokio::spawn(self.bridge.clone().serve(listener, stop.clone()));
                        *running = Some(Running { stop, task });
                        *self.error.lock().unwrap() = None;
                    }
                    Err(e) => *self.error.lock().unwrap() = Some(bind_error(&e)),
                },
                Err(e) => *self.error.lock().unwrap() = Some(e.to_string()),
            }
        } else if !want {
            if let Some(r) = running.take() {
                r.stop.cancel();
                // 等监听任务退出,保证返回时端点已删除
                let _ = r.task.await;
            }
            *self.error.lock().unwrap() = None;
        }
        let listening = running.is_some();
        drop(running);
        self.snapshot(enabled, listening)
    }

    /// 关闭时正在进行的连接一起断开(serve 停止时取消全部连接)
    pub async fn set_enabled(&self, on: bool) -> Result<BridgeStatus> {
        self.db.kv_set(KV_ENABLED, if on { "1" } else { "0" })?;
        Ok(self.apply().await)
    }

    pub async fn status(&self) -> BridgeStatus {
        let listening = self.running.lock().await.is_some();
        self.snapshot(is_enabled(&self.db), listening)
    }

    fn endpoint(&self) -> std::io::Result<PathBuf> {
        match &self.endpoint {
            Some(p) => Ok(p.clone()),
            None => kite_bridge_proto::endpoint::default_endpoint(),
        }
    }

    fn snapshot(&self, enabled: bool, listening: bool) -> BridgeStatus {
        BridgeStatus {
            enabled,
            listening,
            blocked: blocked(&self.db),
            endpoint: self.endpoint().map(|p| p.display().to_string()).unwrap_or_default(),
            error: self.error.lock().unwrap().clone(),
            screen_policy: screen::policy(&self.db),
        }
    }
}

/// 管理平台关闭了 `cliBridge` 或 `ai`
fn blocked(db: &Db) -> bool {
    !crate::features::cached(db).bridge_allowed()
}

fn bind_error(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::AddrInUse {
        "另一个 KiteTerm 正在使用本机接口,请先关闭它".into()
    } else {
        format!("启动本机接口失败: {e}")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;

    struct NoUi;
    impl Ui for NoUi {
        fn pair_prompt(&self, _: &server::PairPrompt) {}
        fn pair_closed(&self, _: &str) {}
        fn clients_changed(&self) {}
    }

    struct NoSessions;
    impl SessionSource for NoSessions {
        fn sessions(&self) -> Vec<crate::models::SessionInfo> {
            Vec::new()
        }
        fn check_shell<'a>(&'a self, _: &'a str) -> server::BoxFut<'a, std::result::Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn exec<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str, _: bool) -> server::BoxFut<'a, crate::error::Result<crate::agent::AgentStepResult>> {
            Box::pin(async { Err(crate::error::AppError("没有会话".into())) })
        }
        fn cancel(&self, _: &str, _: &str) {}
    }

    fn svc(sock: &std::path::Path) -> (Arc<BridgeService>, Arc<Db>) {
        let db = Arc::new(Db::open(temp_dir("bridge-svc")).unwrap());
        (BridgeService::new(db.clone(), Arc::new(NoUi), Arc::new(NoSessions), "1", Some(sock.to_path_buf())), db)
    }

    #[tokio::test]
    async fn 默认关闭_不监听() {
        let sock = temp_dir("bridge-svc-sock").join("kite.sock");
        let (s, db) = svc(&sock);
        assert!(!is_enabled(&db));
        let st = s.apply().await;
        assert!(!st.enabled && !st.listening);
        assert!(!sock.exists());
        assert_eq!(st.endpoint, sock.display().to_string());
    }

    #[tokio::test]
    async fn 打开后监听_关闭后停止并删除端点_设置会持久化() {
        let sock = temp_dir("bridge-svc-sock").join("kite.sock");
        let (s, db) = svc(&sock);
        let st = s.set_enabled(true).await.unwrap();
        assert!(st.enabled && st.listening && st.error.is_none());
        assert!(sock.exists());
        assert!(is_enabled(&db));
        // 重复打开不会重复绑定
        assert!(s.set_enabled(true).await.unwrap().listening);
        let st = s.set_enabled(false).await.unwrap();
        assert!(!st.enabled && !st.listening);
        assert!(!sock.exists(), "停止后 socket 文件已删除");
        assert!(!is_enabled(&db));
    }

    #[tokio::test]
    async fn 启动时按已保存的开关恢复监听() {
        let sock = temp_dir("bridge-svc-sock").join("kite.sock");
        let (s, db) = svc(&sock);
        s.set_enabled(true).await.unwrap();
        s.set_enabled(false).await.unwrap();
        db.kv_set(KV_ENABLED, "1").unwrap();
        let s2 = BridgeService::new(db, Arc::new(NoUi), Arc::new(NoSessions), "1", Some(sock.clone()));
        assert!(s2.apply().await.listening);
    }

    #[tokio::test]
    async fn 端点被另一个实例占用时报告错误() {
        let sock = temp_dir("bridge-svc-sock").join("kite.sock");
        let (a, _) = svc(&sock);
        let (b, _) = svc(&sock);
        assert!(a.set_enabled(true).await.unwrap().listening);
        let st = b.set_enabled(true).await.unwrap();
        assert!(st.enabled && !st.listening);
        assert!(st.error.is_some());
        assert!(sock.exists(), "不影响第一个实例");
    }

    fn set_flags(db: &Db, f: impl FnOnce(&mut crate::features::Features)) {
        let mut x = crate::features::Features::unknown();
        f(&mut x);
        db.kv_set(crate::features::KV_CACHE, &serde_json::to_string(&x).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn 平台关闭开关时停止监听_重新打开后恢复() {
        let sock = temp_dir("bridge-svc-sock").join("kite.sock");
        let (s, db) = svc(&sock);
        assert!(s.set_enabled(true).await.unwrap().listening);
        assert!(!s.status().await.blocked);

        set_flags(&db, |f| f.cli_bridge = false);
        let st = s.apply().await;
        assert!(st.enabled && !st.listening && st.blocked, "{st:?}");
        assert!(!sock.exists(), "停止监听并删除端点");
        assert!(!s.set_enabled(true).await.unwrap().listening, "关闭期间用户打开也不监听");

        set_flags(&db, |f| f.ai = false);
        assert!(s.apply().await.blocked, "ai 关闭同样禁用");

        set_flags(&db, |_| {});
        let st = s.apply().await;
        assert!(st.listening && !st.blocked, "{st:?}");
    }
}
