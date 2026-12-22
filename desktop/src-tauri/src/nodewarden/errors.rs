//! NodeWarden 错误标记前缀:后端构造与匹配都只引用这里。
//! 前端对应的唯一识别点:desktop/src/lib/nodewarden.ts `nodewardenErrorKind`。

pub const LOCKED: &str = "NODEWARDEN_LOCKED:";
pub const NOT_CONFIGURED: &str = "NODEWARDEN_NOT_CONFIGURED:";
pub const TWO_FACTOR_REQUIRED: &str = "TWO_FACTOR_REQUIRED:";
pub const INVALID_GRANT: &str = "NODEWARDEN_INVALID_GRANT:";
pub const MAC: &str = "NODEWARDEN_MAC:";

/// 带标记的错误类别
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Locked,
    NotConfigured,
    TwoFactorRequired,
    InvalidGrant,
    Mac,
}

/// 按前缀识别错误类别;非 NodeWarden 错误返回 None
pub fn classify(err: &str) -> Option<ErrorKind> {
    [
        (LOCKED, ErrorKind::Locked),
        (NOT_CONFIGURED, ErrorKind::NotConfigured),
        (TWO_FACTOR_REQUIRED, ErrorKind::TwoFactorRequired),
        (INVALID_GRANT, ErrorKind::InvalidGrant),
        (MAC, ErrorKind::Mac),
    ]
    .into_iter()
    .find(|(p, _)| err.starts_with(p))
    .map(|(_, k)| k)
}

/// 用标记前缀拼出完整错误文本
pub fn msg(prefix: &str, detail: &str) -> String {
    format!("{prefix} {detail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_by_prefix() {
        assert_eq!(classify("NODEWARDEN_LOCKED: x"), Some(ErrorKind::Locked));
        assert_eq!(classify("NODEWARDEN_NOT_CONFIGURED: x"), Some(ErrorKind::NotConfigured));
        assert_eq!(classify("TWO_FACTOR_REQUIRED: x"), Some(ErrorKind::TwoFactorRequired));
        assert_eq!(classify("NODEWARDEN_INVALID_GRANT: x"), Some(ErrorKind::InvalidGrant));
        assert_eq!(classify("NODEWARDEN_MAC: x"), Some(ErrorKind::Mac));
        assert_eq!(classify("连接失败: NODEWARDEN_LOCKED: x"), None);
        assert_eq!(msg(LOCKED, "a"), "NODEWARDEN_LOCKED: a");
    }
}
