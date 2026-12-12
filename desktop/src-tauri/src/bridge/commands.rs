//! 「设置 → 外部工具」与配对弹窗用到的 Tauri 命令与事件。

use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};
#[cfg(desktop)]
use tauri::Manager;

use super::activity::{self, Activity};
use super::screen::{self, ConsentPrompt, ScreenPolicy, ScreenRequest, Snapshot};
use super::server::{ApprovalPrompt, IdleRequest, PairPrompt, Ui};
use super::{store, BridgeService, BridgeStatus};
use crate::error::Result;

pub const EV_PAIR_REQUEST: &str = "bridge://pair-request";
pub const EV_PAIR_CLOSED: &str = "bridge://pair-closed";
pub const EV_CLIENTS_CHANGED: &str = "bridge://clients-changed";
pub const EV_SCREEN_REQUEST: &str = "bridge://screen-request";
pub const EV_SCREEN_CONSENT: &str = "bridge://screen-consent";
pub const EV_SCREEN_CONSENT_CLOSED: &str = "bridge://screen-consent-closed";
pub const EV_ACTIVITY_CHANGED: &str = "bridge://activity-changed";
pub const EV_IDLE_CHECK: &str = "bridge://idle-check";
pub const EV_APPROVAL_REQUEST: &str = "bridge://approval-request";
pub const EV_APPROVAL_CLOSED: &str = "bridge://approval-closed";
pub const EV_TERMINAL_STALE: &str = "bridge://terminal-stale";

pub struct TauriUi(pub AppHandle);

impl Ui for TauriUi {
    fn pair_prompt(&self, p: &PairPrompt) {
        let _ = self.0.emit(EV_PAIR_REQUEST, p);
    }
    fn pair_closed(&self, id: &str) {
        let _ = self.0.emit(EV_PAIR_CLOSED, id);
    }
    fn clients_changed(&self) {
        let _ = self.0.emit(EV_CLIENTS_CHANGED, ());
    }
    fn screen_request(&self, r: &ScreenRequest) {
        let _ = self.0.emit(EV_SCREEN_REQUEST, r);
    }
    fn screen_consent(&self, p: &ConsentPrompt) {
        let _ = self.0.emit(EV_SCREEN_CONSENT, p);
    }
    fn screen_consent_closed(&self, id: &str) {
        let _ = self.0.emit(EV_SCREEN_CONSENT_CLOSED, id);
    }
    fn activity_changed(&self) {
        let _ = self.0.emit(EV_ACTIVITY_CHANGED, ());
    }
    fn idle_check(&self, r: &IdleRequest) {
        let _ = self.0.emit(EV_IDLE_CHECK, r);
    }
    fn approval_request(&self, p: &ApprovalPrompt) {
        let _ = self.0.emit(EV_APPROVAL_REQUEST, p);
        // 用户的注意力多半在另一个终端里:窗口在后台时请求注意(不做通知里直接批准 —— 看不到完整命令)
        // 移动端没有「请求注意」(本机桥本就只在桌面运行)
        #[cfg(desktop)]
        if let Some(w) = self.0.webview_windows().values().next() {
            let _ = w.request_user_attention(Some(tauri::UserAttentionType::Critical));
        }
    }
    fn approval_closed(&self, id: &str) {
        let _ = self.0.emit(EV_APPROVAL_CLOSED, id);
    }
    fn terminal_stale(&self, session_id: &str) {
        let _ = self.0.emit(EV_TERMINAL_STALE, session_id);
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeClientView {
    #[serde(flatten)]
    pub client: store::BridgeClient,
    pub online: bool,
}

type Svc<'a> = State<'a, Arc<BridgeService>>;

#[tauri::command]
pub async fn bridge_status(svc: Svc<'_>) -> Result<BridgeStatus> {
    Ok(svc.status().await)
}

#[tauri::command]
pub async fn bridge_set_enabled(svc: Svc<'_>, enabled: bool) -> Result<BridgeStatus> {
    svc.set_enabled(enabled).await
}

#[tauri::command]
pub fn bridge_clients(svc: Svc<'_>) -> Result<Vec<BridgeClientView>> {
    let b = svc.bridge();
    Ok(store::list(&svc.db)?
        .into_iter()
        .map(|c| BridgeClientView { online: b.is_online(&c.id), client: c })
        .collect())
}

#[tauri::command]
pub fn bridge_revoke(svc: Svc<'_>, id: String) -> Result<bool> {
    svc.bridge().revoke(&id)
}

#[tauri::command]
pub fn bridge_revoke_all(svc: Svc<'_>) -> Result<()> {
    svc.bridge().revoke_all()
}

/// 前端回传屏幕(`snapshot` 与 `error` 二选一)。请求已超时返回 false。
#[tauri::command]
pub fn bridge_screen_reply(svc: Svc<'_>, req_id: String, snapshot: Option<Snapshot>, error: Option<String>) -> bool {
    let r = match snapshot {
        Some(s) => Ok(s),
        None => Err(error.unwrap_or_else(|| "未知错误".into())),
    };
    svc.bridge().screen_reply(&req_id, r)
}

#[tauri::command]
pub fn bridge_screen_consent_respond(svc: Svc<'_>, id: String, allow: bool) -> bool {
    svc.bridge().respond_screen_consent(&id, allow)
}

#[tauri::command]
pub async fn bridge_set_screen_policy(svc: Svc<'_>, policy: ScreenPolicy) -> Result<BridgeStatus> {
    screen::set_policy(&svc.db, policy)?;
    Ok(svc.status().await)
}

/// 随包分发的 `kite`:路径、是否存在、软链状态(设置页「复制 MCP 配置」「安装命令行工具」用)
#[tauri::command]
pub fn bridge_cli_info() -> Result<super::cli::CliInfo> {
    super::cli::current()
}

/// macOS / Linux:在 `~/.local/bin/kite` 建指向当前 `kite` 的软链
#[tauri::command]
pub fn bridge_install_cli() -> Result<super::cli::CliInfo> {
    super::cli::install_current()
}

#[tauri::command]
pub fn bridge_activity(svc: Svc<'_>) -> Result<Vec<Activity>> {
    activity::list(&svc.db)
}

/// 前端切换标签时上报当前活动会话(`list_sessions` 的 `active`)
/// 前端回答终端是否空闲;`error` 为不空闲的原因,为空表示空闲
#[tauri::command]
pub fn bridge_idle_reply(svc: Svc<'_>, req_id: String, error: Option<String>) -> bool {
    svc.bridge().idle_reply(&req_id, error.map_or(Ok(()), Err))
}

/// 用户在审批弹窗里点了批准 / 拒绝。入参只有审批 id:执行的是后端登记时的命令原文
#[tauri::command]
pub fn bridge_approval_respond(svc: Svc<'_>, id: String, approve: bool) -> bool {
    svc.bridge().respond_approval(&id, approve)
}

/// AI 分步任务开始 / 结束占用某会话:占用期间外部命令一律 `SESSION_BUSY`
#[tauri::command]
pub fn bridge_set_lease(svc: Svc<'_>, session_id: String, on: bool) {
    svc.bridge().set_agent_lease(&session_id, on);
}

#[tauri::command]
pub fn bridge_set_active_session(svc: Svc<'_>, id: Option<String>) {
    svc.bridge().set_active(id);
}

#[tauri::command]
pub fn bridge_pair_respond(svc: Svc<'_>, id: String, approve: bool) -> bool {
    svc.bridge().respond_pair(&id, approve)
}
