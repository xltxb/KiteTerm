//! 读屏 (#81):读屏许可、向前端要屏幕的挂起表、尽力脱敏。
//!
//! 屏幕内容来自前端的 xterm buffer(与用户看到的一致,见设计文档第五节方案 B):
//! 桥发 `bridge://screen-request` 事件,前端抽取后调 `bridge_screen_reply` 回传。
//!
//! 脱敏只是**尽力而为,不是安全边界**:只替换整段 PEM 私钥块与几种常见令牌格式。

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use kite_bridge_proto::msg::ScreenCursor;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::db::Db;

/// 读屏许可策略(kv)
pub const KV_SCREEN_POLICY: &str = "bridge_screen_policy";
/// 回滚上限
pub const MAX_SCROLLBACK: u32 = 2000;
/// 替换文本
pub const HIDDEN: &str = "[已隐藏]";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenPolicy {
    /// 每个会话第一次读屏时在桌面端确认,会话关闭前有效(默认)
    Ask,
    /// 已配对的工具读屏不再询问
    Always,
}

pub fn policy(db: &Db) -> ScreenPolicy {
    match db.kv_get(KV_SCREEN_POLICY).ok().flatten().as_deref() {
        Some("always") => ScreenPolicy::Always,
        // 没设过或认不出的值:按最严处理
        _ => ScreenPolicy::Ask,
    }
}

pub fn set_policy(db: &Db, p: ScreenPolicy) -> crate::error::Result<()> {
    db.kv_set(KV_SCREEN_POLICY, if p == ScreenPolicy::Always { "always" } else { "ask" })
}

/// 前端回传的屏幕快照
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub cols: u16,
    pub rows: u16,
    pub alternate: bool,
    pub cursor: ScreenCursor,
    pub lines: Vec<String>,
}

/// 发给前端的读屏请求
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScreenRequest {
    pub req_id: String,
    pub session_id: String,
    pub scrollback: u32,
}

/// 发给前端的读屏许可弹窗
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConsentPrompt {
    pub id: String,
    pub client_name: String,
    pub session_id: String,
    pub host_name: String,
}

/// 挂起中的读屏请求、读屏许可
#[derive(Default)]
pub struct Screens {
    pub(crate) pending: Mutex<HashMap<String, oneshot::Sender<std::result::Result<Snapshot, String>>>>,
    /// 已允许的 (客户端 id, 会话 id)
    pub(crate) grants: Mutex<HashSet<(String, String)>>,
    /// 同时只有一个许可弹窗
    pub(crate) consent: Mutex<Option<(String, oneshot::Sender<bool>)>>,
}

/// 尽力脱敏:返回处理后的行与被改动的行数。行数不变,与屏幕逐行对应。
pub fn redact(mut lines: Vec<String>) -> (Vec<String>, u32) {
    let mut hidden = vec![false; lines.len()];
    // 1) 私钥块:BEGIN…END 整段隐藏;缺 BEGIN(已滚出顶端)从上一个块之后算起,缺 END 隐藏到底
    let mut open = false;
    let mut from = 0;
    for i in 0..lines.len() {
        if pem_marker(&lines[i], "BEGIN") {
            open = true;
            hidden[i] = true;
        } else if open {
            hidden[i] = true;
            if pem_marker(&lines[i], "END") {
                open = false;
                from = i + 1;
            }
        } else if pem_marker(&lines[i], "END") {
            hidden[from..=i].iter_mut().for_each(|h| *h = true);
            from = i + 1;
        }
    }
    let mut n = 0;
    for (line, h) in lines.iter_mut().zip(&hidden) {
        if *h {
            *line = HIDDEN.to_string();
            n += 1;
        } else if let Some(r) = redact_tokens(line) {
            *line = r;
            n += 1;
        }
    }
    (lines, n)
}

/// `-----BEGIN … PRIVATE KEY-----` / `-----END … PRIVATE KEY BLOCK-----` 之类(允许缩进)
fn pem_marker(line: &str, tag: &str) -> bool {
    let t = line.trim();
    t.starts_with("-----")
        && t[5..].starts_with(tag)
        && t[5 + tag.len()..].starts_with(' ')
        && (t.ends_with("PRIVATE KEY-----") || t.ends_with("PRIVATE KEY BLOCK-----"))
}

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// 从 `i` 起连续满足 `ok` 的字节数
fn run_len(b: &[u8], i: usize, ok: impl Fn(u8) -> bool) -> usize {
    b[i.min(b.len())..].iter().take_while(|&&c| ok(c)).count()
}

/// 在词首 `i` 处匹配令牌,返回长度
fn token_at(b: &[u8], i: usize) -> Option<usize> {
    let rest = &b[i..];
    let upper_digit = |c: u8| c.is_ascii_uppercase() || c.is_ascii_digit();
    // AWS 访问密钥:AKIA / ASIA + 16 位大写字母数字
    if rest.starts_with(b"AKIA") || rest.starts_with(b"ASIA") {
        let n = run_len(b, i + 4, upper_digit);
        if n == 16 && !b.get(i + 20).is_some_and(|&c| word_byte(c)) {
            return Some(20);
        }
    }
    // GitHub 经典令牌:ghp_ / gho_ / ghu_ / ghs_ / ghr_ + 36 位
    if rest.len() >= 4 && rest.starts_with(b"gh") && b"pousr".contains(&rest[2]) && rest[3] == b'_' {
        let n = run_len(b, i + 4, |c| c.is_ascii_alphanumeric());
        if n == 36 && !b.get(i + 40).is_some_and(|&c| word_byte(c)) {
            return Some(40);
        }
    }
    // GitHub 细粒度令牌
    if rest.starts_with(b"github_pat_") {
        let n = run_len(b, i + 11, word_byte);
        if n >= 22 {
            return Some(11 + n);
        }
    }
    // Slack:xoxb- / xoxp- 等
    if rest.len() >= 5 && rest.starts_with(b"xox") && b"abposr".contains(&rest[3]) && rest[4] == b'-' {
        let n = run_len(b, i + 5, |c| c.is_ascii_alphanumeric() || c == b'-');
        if n >= 10 {
            return Some(5 + n);
        }
    }
    None
}

/// 就地替换一行里的令牌;没有令牌返回 None
fn redact_tokens(line: &str) -> Option<String> {
    let b = line.as_bytes();
    let mut out = String::new();
    let (mut last, mut i, mut hit) = (0, 0, false);
    while i < b.len() {
        // 词首:前一个字节不是 ASCII 字母数字或下划线(多字节字符算边界)
        if (i == 0 || !word_byte(b[i - 1])) && b[i].is_ascii_alphabetic() {
            if let Some(n) = token_at(b, i) {
                out.push_str(&line[last..i]);
                out.push_str(HIDDEN);
                i += n;
                last = i;
                hit = true;
                continue;
            }
        }
        i += 1;
    }
    hit.then(|| {
        out.push_str(&line[last..]);
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn 读屏许可默认每会话确认_可改为始终允许() {
        let db = Db::open(temp_dir("screen-policy")).unwrap();
        assert_eq!(policy(&db), ScreenPolicy::Ask);
        set_policy(&db, ScreenPolicy::Always).unwrap();
        assert_eq!(policy(&db), ScreenPolicy::Always);
        set_policy(&db, ScreenPolicy::Ask).unwrap();
        assert_eq!(policy(&db), ScreenPolicy::Ask);
        db.kv_set(KV_SCREEN_POLICY, "bogus").unwrap();
        assert_eq!(policy(&db), ScreenPolicy::Ask, "认不出的值按最严处理");
    }

    #[test]
    fn 整段_pem_私钥块逐行替换_行数不变() {
        let (out, n) = redact(v(&[
            "$ cat id_rsa",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW",
            "QyNTUxOQAAACBVhY0aN1E8J1zt8pQhZbHkO9k6qUuQWl0p7xL5W6CjvAAAAJgAAAAAAAAA",
            "-----END OPENSSH PRIVATE KEY-----",
            "$ ",
        ]));
        assert_eq!(out, v(&["$ cat id_rsa", HIDDEN, HIDDEN, HIDDEN, HIDDEN, "$ "]));
        assert_eq!(n, 4);
    }

    #[test]
    fn 各种私钥块_缩进的也算() {
        for begin in [
            "-----BEGIN RSA PRIVATE KEY-----",
            "-----BEGIN EC PRIVATE KEY-----",
            "-----BEGIN PRIVATE KEY-----",
            "-----BEGIN ENCRYPTED PRIVATE KEY-----",
            "    -----BEGIN RSA PRIVATE KEY-----",
        ] {
            let end = begin.trim().replace("BEGIN", "END");
            let (out, n) = redact(v(&[begin, "MIIEowIBAAKCAQEA", &end]));
            assert_eq!((out, n), (v(&[HIDDEN, HIDDEN, HIDDEN]), 3), "{begin}");
        }
        let (out, n) = redact(v(&["-----BEGIN PGP PRIVATE KEY BLOCK-----", "lQOYBF", "-----END PGP PRIVATE KEY BLOCK-----"]));
        assert_eq!((out, n), (v(&[HIDDEN, HIDDEN, HIDDEN]), 3));
    }

    #[test]
    fn 块跨出可见区时_缺的一头按到边处理() {
        // 末尾还没到 END:从 BEGIN 起到最后一行都隐藏
        let (out, n) = redact(v(&["ok", "-----BEGIN RSA PRIVATE KEY-----", "MIIE", "MIIF"]));
        assert_eq!((out, n), (v(&["ok", HIDDEN, HIDDEN, HIDDEN]), 3));
        // BEGIN 已滚出顶端:从第一行到 END 都隐藏
        let (out, n) = redact(v(&["MIIE", "MIIF", "-----END RSA PRIVATE KEY-----", "$ ls"]));
        assert_eq!((out, n), (v(&[HIDDEN, HIDDEN, HIDDEN, "$ ls"]), 3));
    }

    #[test]
    fn 公钥与证书不隐藏() {
        let lines = v(&[
            "-----BEGIN CERTIFICATE-----",
            "MIIDdzCCAl+gAwIBAgIE",
            "-----END CERTIFICATE-----",
            "-----BEGIN PUBLIC KEY-----",
            "MFkwEwYHKoZIzj0CAQYI",
            "-----END PUBLIC KEY-----",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFWFjRo3UTwnXO3ylCFlseQ7 me@host",
        ]);
        assert_eq!(redact(lines.clone()), (lines, 0));
    }

    #[test]
    fn 常见令牌就地替换_一行多个只算一行() {
        let gh = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let (out, n) = redact(v(&[
            "aws_access_key_id = AKIAIOSFODNN7EXAMPLE",
            &format!("export GH={gh} X=ASIAIOSFODNN7EXAMPLE"),
            "token: github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
            "slack xoxb-123456789012-abcdefABCDEF",
            "nothing here",
        ]));
        assert_eq!(
            out,
            v(&[
                "aws_access_key_id = [已隐藏]",
                "export GH=[已隐藏] X=[已隐藏]",
                "token: [已隐藏]",
                "slack [已隐藏]",
                "nothing here",
            ])
        );
        assert_eq!(n, 4);
    }

    #[test]
    fn 形似但不是令牌的不动() {
        let lines = v(&[
            "AKIAshort",
            "XAKIAIOSFODNN7EXAMPLE",
            "akiaiosfodnn7example",
            "ghp_tooshort",
            "my_ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8",
            "xoxb-",
            "中文 AKIA 混排",
        ]);
        assert_eq!(redact(lines.clone()), (lines, 0));
    }

    #[test]
    fn 令牌紧跟中文或标点也认() {
        let (out, n) = redact(v(&["密钥:AKIAIOSFODNN7EXAMPLE。", "\"AKIAIOSFODNN7EXAMPLE\""]));
        assert_eq!(out, v(&["密钥:[已隐藏]。", "\"[已隐藏]\""]));
        assert_eq!(n, 2);
    }

    #[test]
    fn 完整块之后的孤立_end_只隐藏块之后的行() {
        // 块前的普通行不能被后面一个孤立 END 连带隐藏
        let (out, n) = redact(v(&[
            "$ echo a",
            "-----BEGIN RSA PRIVATE KEY-----",
            "MIIE",
            "-----END RSA PRIVATE KEY-----",
            "MIIF",
            "-----END RSA PRIVATE KEY-----",
        ]));
        assert_eq!(out, v(&["$ echo a", HIDDEN, HIDDEN, HIDDEN, HIDDEN, HIDDEN]));
        assert_eq!(n, 5);
    }

    #[test]
    fn 标记行要求_begin_end_后有空格() {
        let lines = v(&["-----BEGINNING PRIVATE KEY-----", "x", "-----ENDING PRIVATE KEY-----"]);
        assert_eq!(redact(lines.clone()), (lines, 0));
    }

    #[test]
    fn 令牌长度边界与前缀() {
        // 恰好达到最短长度的要认
        let pat = format!("github_pat_{}", "a".repeat(22));
        let xox = format!("xoxp-{}", "1".repeat(10));
        let ghr = format!("ghr_{}", "Z9".repeat(18));
        let (out, n) = redact(v(&[&pat, &xox, &ghr]));
        assert_eq!((out, n), (v(&[HIDDEN, HIDDEN, HIDDEN]), 3));
        // 差一个字符的不认;AKIA 后面紧跟小写字母说明是更长的一个词
        let lines = v(&[
            &format!("github_pat_{}", "a".repeat(21)),
            &format!("xoxp-{}", "1".repeat(9)),
            "AKIAIOSFODNN7EXAMPLEx",
        ]);
        assert_eq!(redact(lines.clone()), (lines, 0));
    }
}
