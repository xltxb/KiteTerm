//! 移动端没有 ACME 证书签发 (#105):界面已隐藏证书页,这里只保留与桌面同名同签名的入口,
//! 万一被调用就报「移动端不支持」,免得为 iOS / Android 交叉编译 instant-acme / aws-lc。

use std::sync::Arc;

use tauri::AppHandle;

use crate::db::Db;
use crate::error::{AppError, Result};
use crate::models::{CertInfo, IssueRequest};
use crate::ssh::SessionManager;
use crate::vault::Vault;

pub const UNSUPPORTED: &str = "移动端不支持证书签发,请在桌面端操作";

#[derive(Default)]
pub struct CertManager;

pub fn confirm_dns(_manager: &CertManager, _cert_id: &str) {}

pub async fn issue(
    _app: AppHandle,
    _db: Arc<Db>,
    _vault: Arc<Vault>,
    _sessions: Arc<SessionManager>,
    _manager: Arc<CertManager>,
    _req: IssueRequest,
) -> Result<CertInfo> {
    Err(AppError(UNSUPPORTED.into()))
}

pub async fn renew(
    _app: AppHandle,
    _db: Arc<Db>,
    _vault: Arc<Vault>,
    _sessions: Arc<SessionManager>,
    _manager: Arc<CertManager>,
    _cert_id: &str,
) -> Result<CertInfo> {
    Err(AppError(UNSUPPORTED.into()))
}

pub async fn revoke(_db: Arc<Db>, _vault: Arc<Vault>, _cert_id: &str) -> Result<()> {
    Err(AppError(UNSUPPORTED.into()))
}

pub async fn deploy(
    _app: AppHandle,
    _db: Arc<Db>,
    _vault: Arc<Vault>,
    _sessions: Arc<SessionManager>,
    _cert_id: &str,
    _host_id: &str,
) -> Result<()> {
    Err(AppError(UNSUPPORTED.into()))
}

/// 移动端不跑自动续期:续期由桌面端负责(证书归属本就记在签发设备上)
pub fn spawn_renew_loop(
    _app: AppHandle,
    _db: Arc<Db>,
    _vault: Arc<Vault>,
    _sessions: Arc<SessionManager>,
    _manager: Arc<CertManager>,
) {
}
