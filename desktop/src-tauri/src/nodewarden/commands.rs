//! NodeWarden 的 Tauri 命令薄封装与事件接线。
//! 事件:`nodewarden://pending { count }`、`nodewarden://unlocked`、`nodewarden://locked`。

use std::sync::Arc;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, State};
use zeroize::Zeroizing;

use super::client::{Api, HttpApi};
use super::state::ApiFactory;
use super::{ItemSummary, NodeWarden, Status};
use crate::commands::AppState;
use crate::error::{AppError, Result};
use crate::ssh;

pub const EV_PENDING: &str = "nodewarden://pending";
pub const EV_UNLOCKED: &str = "nodewarden://unlocked";
pub const EV_LOCKED: &str = "nodewarden://locked";

/// `nodewarden://pending` 的载荷
pub fn pending_payload(count: usize) -> serde_json::Value {
    serde_json::json!({ "count": count })
}

fn require() -> Result<Arc<NodeWarden>> {
    super::handle().ok_or_else(|| AppError("NodeWarden 未初始化".into()))
}

/// 在 `setup` 中调用:安装全局实例、接线 pending 事件、启动 60s 空闲上锁检查。
pub fn init(app: &AppHandle, db: Arc<crate::db::Db>, vault: Arc<crate::vault::Vault>) {
    let factory: ApiFactory =
        Arc::new(|url: &str| Ok(Arc::new(HttpApi::new(url)?) as Arc<dyn Api>));
    let clock: Arc<dyn Fn() -> Instant + Send + Sync> = Arc::new(Instant::now);
    let nw = Arc::new(NodeWarden::new(db, vault, factory, clock));
    let a = app.clone();
    nw.set_on_pending(Box::new(move |n| {
        let _ = a.emit(EV_PENDING, pending_payload(n));
    }));
    // refresh token 失效被动登出:告知前端刷新状态(configured=false)
    let a = app.clone();
    nw.set_on_logout(Box::new(move || {
        let _ = a.emit(EV_LOCKED, ());
    }));
    super::install(nw.clone());
    let a = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            if nw.check_idle() {
                let _ = a.emit(EV_LOCKED, ());
            }
        }
    });
}

/// 解锁后让处于重连等待的 SSH 会话立即重试(其余状态忽略),
/// 并恢复启动时因上锁暂缓的转发规则。
/// 注意:已在运行的 forward 的重连没有打断机制,会在下一次自然重试时成功。
fn kick_reconnecting(app: &AppHandle, state: &AppState) {
    crate::forward::spawn_restore_deferred(
        app.clone(),
        state.db.clone(),
        state.vault.clone(),
        state.sessions.clone(),
        state.forwards.clone(),
    );
    for s in state.sessions.list() {
        if s.kind == "ssh" && s.state == "connecting" {
            let _ = ssh::send_ctl(&state.sessions, &s.id, ssh::Ctl::ReconnectNow);
        }
    }
}

#[tauri::command]
pub async fn nodewarden_status() -> Result<Status> {
    Ok(require()?.status().await)
}

#[tauri::command]
pub async fn nodewarden_login(
    app: AppHandle,
    state: State<'_, AppState>,
    server_url: String,
    email: String,
    password: String,
    totp: Option<String>,
) -> Result<Status> {
    let password = Zeroizing::new(password);
    let st = require()?.login(&server_url, &email, &password, totp.as_deref()).await?;
    let _ = app.emit(EV_UNLOCKED, ());
    kick_reconnecting(&app, &state);
    Ok(st)
}

#[tauri::command]
pub async fn nodewarden_unlock(app: AppHandle, state: State<'_, AppState>, password: String) -> Result<Status> {
    let password = Zeroizing::new(password);
    let st = require()?.unlock(&password).await?;
    let _ = app.emit(EV_UNLOCKED, ());
    kick_reconnecting(&app, &state);
    Ok(st)
}

#[tauri::command]
pub async fn nodewarden_lock(app: AppHandle) -> Result<()> {
    require()?.lock().await;
    let _ = app.emit(EV_LOCKED, ());
    Ok(())
}

#[tauri::command]
pub async fn nodewarden_logout(app: AppHandle) -> Result<()> {
    require()?.logout().await;
    let _ = app.emit(EV_LOCKED, ());
    Ok(())
}

#[tauri::command]
pub async fn nodewarden_list_items(query: String) -> Result<Vec<ItemSummary>> {
    require()?.list_items(&query).await
}
