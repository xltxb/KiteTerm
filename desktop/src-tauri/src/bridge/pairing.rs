//! 配对状态机与令牌工具(纯逻辑,时间由调用方传入,便于测试)。
//!
//! - 同一时刻只受理一个待确认的配对请求;超过期限视为拒绝。
//! - 拒绝(含超时)后一段冷却期内的新请求直接拒,防止恶意进程刷弹窗。
//! - 令牌 32 字节随机数,只把 SHA-256 存库。

use std::time::{Duration, Instant};

pub const PAIR_TIMEOUT: Duration = Duration::from_secs(60);
pub const REJECT_COOLDOWN: Duration = Duration::from_secs(10);
/// 客户端名称在弹窗与列表里展示的最大字符数
pub const MAX_NAME_CHARS: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub id: String,
    pub name: String,
    pub code: String,
    pub deadline: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BeginError {
    /// 已有一个请求在等用户确认
    Busy,
    /// 刚拒绝过,冷却中
    Cooldown,
}

#[derive(Debug, Default)]
pub struct PairGate {
    pending: Option<Pending>,
    cooldown_until: Option<Instant>,
}

impl PairGate {
    /// 开始一次配对。`name` 应已经过 [`sanitize_name`]。
    pub fn begin(&mut self, now: Instant, id: String, name: String, code: String, timeout: Duration) -> Result<Pending, BeginError> {
        if let Some(p) = &self.pending {
            if now < p.deadline {
                return Err(BeginError::Busy);
            }
            // 到期没人处理,按拒绝算
            let deadline = p.deadline;
            self.pending = None;
            self.cooldown_until = Some(deadline + REJECT_COOLDOWN);
        }
        if self.cooldown_until.is_some_and(|t| now < t) {
            return Err(BeginError::Cooldown);
        }
        let p = Pending { id, name, code, deadline: now + timeout };
        self.pending = Some(p.clone());
        Ok(p)
    }

    /// 结束一次配对。id 不是当前待确认的请求时返回 false(不改状态)。拒绝会进入冷却。
    pub fn finish(&mut self, id: &str, approved: bool, now: Instant) -> bool {
        if self.pending.as_ref().map(|p| p.id.as_str()) != Some(id) {
            return false;
        }
        self.pending = None;
        if !approved {
            self.cooldown_until = Some(now + REJECT_COOLDOWN);
        }
        true
    }

    #[cfg(test)]
    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }
}

/// 6 位数字比对码(含前导零)
pub fn new_code() -> String {
    use rand::Rng;
    format!("{:06}", rand::thread_rng().gen_range(0..1_000_000u32))
}

/// 展示用:`482913` → `482 913`
pub fn display_code(code: &str) -> String {
    match code.char_indices().nth(3) {
        Some((i, _)) => format!("{} {}", &code[..i], &code[i..]),
        None => code.to_string(),
    }
}

/// 32 字节随机令牌,base64url 无填充
pub fn new_token() -> String {
    use base64::Engine;
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// 令牌的 SHA-256(十六进制),库里只存这个
pub fn token_hash(token: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// 客户端自报的名称:去掉控制字符、首尾空白,截断到上限;空则给默认名
pub fn sanitize_name(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|&c| !is_invisible(c)).collect();
    let name: String = cleaned.trim().chars().take(MAX_NAME_CHARS).collect();
    let name = name.trim_end().to_string();
    if name.is_empty() {
        "未命名客户端".into()
    } else {
        name
    }
}

/// 控制字符与会改变显示效果的不可见字符(双向控制、零宽)
fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Duration = PAIR_TIMEOUT;

    fn begin(g: &mut PairGate, now: Instant, id: &str) -> Result<Pending, BeginError> {
        g.begin(now, id.into(), "Claude Code".into(), "123456".into(), T)
    }

    #[test]
    fn 空闲时可以开始_并记下期限() {
        let mut g = PairGate::default();
        let now = Instant::now();
        let p = begin(&mut g, now, "a").unwrap();
        assert_eq!(p.deadline, now + T);
        assert_eq!(g.pending().unwrap().id, "a");
    }

    #[test]
    fn 已有待确认请求时第二个被拒() {
        let mut g = PairGate::default();
        let now = Instant::now();
        begin(&mut g, now, "a").unwrap();
        assert_eq!(begin(&mut g, now, "b"), Err(BeginError::Busy));
        assert_eq!(g.pending().unwrap().id, "a", "原请求不受影响");
    }

    #[test]
    fn 过期的待确认请求不再占位_且按拒绝进入冷却() {
        let mut g = PairGate::default();
        let now = Instant::now();
        begin(&mut g, now, "a").unwrap();
        assert_eq!(begin(&mut g, now + T, "b"), Err(BeginError::Cooldown), "到期即视为拒绝");
        assert!(begin(&mut g, now + T + REJECT_COOLDOWN, "c").is_ok());
    }

    #[test]
    fn 批准后立即可以再配对() {
        let mut g = PairGate::default();
        let now = Instant::now();
        begin(&mut g, now, "a").unwrap();
        assert!(g.finish("a", true, now));
        assert!(g.pending().is_none());
        assert!(begin(&mut g, now, "b").is_ok());
    }

    #[test]
    fn 拒绝后冷却期内的新请求被拒_过了冷却期可以() {
        let mut g = PairGate::default();
        let now = Instant::now();
        begin(&mut g, now, "a").unwrap();
        assert!(g.finish("a", false, now));
        assert_eq!(begin(&mut g, now + REJECT_COOLDOWN - Duration::from_millis(1), "b"), Err(BeginError::Cooldown));
        assert!(begin(&mut g, now + REJECT_COOLDOWN, "c").is_ok());
    }

    #[test]
    fn 结束不存在的请求不改状态() {
        let mut g = PairGate::default();
        let now = Instant::now();
        begin(&mut g, now, "a").unwrap();
        assert!(!g.finish("x", false, now));
        assert_eq!(g.pending().unwrap().id, "a");
        assert_eq!(begin(&mut g, now, "b"), Err(BeginError::Busy), "没进入冷却,仍是 Busy");
    }

    #[test]
    fn 比对码是_6_位数字_且会变化() {
        let codes: Vec<String> = (0..50).map(|_| new_code()).collect();
        for c in &codes {
            assert_eq!(c.len(), 6);
            assert!(c.bytes().all(|b| b.is_ascii_digit()), "{c}");
        }
        let distinct: std::collections::HashSet<_> = codes.iter().collect();
        assert!(distinct.len() > 40);
        assert_eq!(display_code("012345"), "012 345");
    }

    #[test]
    fn 令牌随机_哈希是_64_位十六进制且确定() {
        let a = new_token();
        let b = new_token();
        assert_ne!(a, b);
        assert_eq!(a.len(), 43, "32 字节 base64url 无填充");
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
        let h = token_hash(&a);
        assert_eq!(h.len(), 64);
        assert!(h.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(h, token_hash(&a));
        assert_ne!(h, token_hash(&b));
        assert_eq!(token_hash("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn 名称清理控制字符并截断() {
        assert_eq!(sanitize_name("  Claude Code  "), "Claude Code");
        assert_eq!(sanitize_name("evil\u{1b}[31mname\n"), "evil[31mname");
        assert_eq!(sanitize_name("a\u{202e}b"), "ab", "去掉双向控制符,防止弹窗文字被反转伪装");
        assert_eq!(sanitize_name("   "), "未命名客户端");
        let long = "长".repeat(100);
        assert_eq!(sanitize_name(&long).chars().count(), MAX_NAME_CHARS);
    }
}
