//! 「设置 → 外部工具」与配对弹窗用到的 Tauri 命令与事件。

use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use super::server::{PairPrompt, Ui};
use super::{store, BridgeService, BridgeStatus};
use crate::error::Result;

pub const EV_PAIR_REQUEST: &str = "bridge://pair-request";
pub const EV_PAIR_CLOSED: &str = "bridge://pair-closed";
pub const EV_CLIENTS_CHANGED: &str = "bridge://clients-changed";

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

/// 前端切换标签时上报当前活动会话(`list_sessions` 的 `active`)
#[tauri::command]
pub fn bridge_set_active_session(svc: Svc<'_>, id: Option<String>) {
    svc.bridge().set_active(id);
}

#[tauri::command]
pub fn bridge_pair_respond(svc: Svc<'_>, id: String, approve: bool) -> bool {
    svc.bridge().respond_pair(&id, approve)
}
