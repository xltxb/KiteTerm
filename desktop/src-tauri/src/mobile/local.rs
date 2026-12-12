//! 移动端没有本地终端 (#105):手机上没有可用的本机 shell,界面已隐藏入口。
//! 保留与桌面同签名的入口,被调用时报「移动端不支持」,免得交叉编译 portable-pty。

use std::sync::Arc;

use tauri::AppHandle;

use crate::error::{AppError, Result};
use crate::models::SessionInfo;
use crate::ssh::SessionManager;

pub const UNSUPPORTED: &str = "移动端不支持本地终端";

pub fn open_local_session(_app: AppHandle, _manager: Arc<SessionManager>) -> Result<SessionInfo> {
    Err(AppError(UNSUPPORTED.into()))
}
