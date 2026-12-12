//! `kite` 命令行:`pair`、`status`、`hosts`、`sessions`、`screen`、`run`、`mcp`。

pub mod client;
pub mod mcp;
pub mod store;

use std::io::Write;
use std::path::PathBuf;

pub use client::{CallError, Client};
pub use store::TokenStore;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_PROFILE: &str = "default";
pub const DEFAULT_NAME: &str = "kite 命令行";
/// 读屏回滚行数上限(与桌面端一致)
pub const MAX_SCROLLBACK: u32 = 2000;
/// 需批准命令的等待上限(秒,与桌面端一致)
pub const MAX_APPROVAL_SEC: u32 = 600;

/// 退出码
pub mod exit {
    pub const OK: i32 = 0;
    pub const USAGE: i32 = 64;
    /// 尚未配对 / 令牌失效
    pub const UNPAIRED: i32 = 2;
    /// 连不上桌面端
    pub const UNAVAILABLE: i32 = 3;
    /// 配对被拒绝 / 超时 / 忙
    pub const PAIR_FAILED: i32 = 4;
    /// 用户拒绝 / 没有确认
    pub const DENIED: i32 = 5;
    /// 会话被占用 / 终端不空闲,稍后再试
    pub const BUSY: i32 = 6;
    /// `kite run` 等待超时(命令可能还在运行),同 `timeout(1)`
    pub const TIMED_OUT: i32 = 124;
    /// `kite run` 的命令被中断(Ctrl-C)
    pub const INTERRUPTED: i32 = 130;
    pub const OTHER: i32 = 1;
}

pub struct Ctx {
    pub endpoint: PathBuf,
    pub store: TokenStore,
}

impl Ctx {
    /// 端点按平台规则推导(`KITE_BRIDGE` 可覆盖);令牌存储见 [`TokenStore::from_env`]
    pub fn from_env() -> std::io::Result<Self> {
        Ok(Self { endpoint: kite_bridge_proto::endpoint::default_endpoint()?, store: TokenStore::from_env()? })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Pair { name: String, profile: String },
    Status { profile: String },
    Hosts { query: Option<String>, json: bool, profile: String },
    Sessions { json: bool, profile: String },
    Screen { session: String, scrollback: u32, json: bool, profile: String },
    Run { session: String, command: String, json: bool, profile: String, timeout: Option<u32> },
    Mcp { profile: String },
    Help,
    Version,
}

/// 解析参数;出错返回给用户看的说明
pub fn parse(args: &[String]) -> Result<Command, String> {
    let Some(cmd) = args.first() else { return Ok(Command::Help) };
    // (带值的参数, 开关参数, 最多几个位置参数)
    let (valued, flags, max_pos): (&[&str], &[&str], usize) = match cmd.as_str() {
        "help" | "-h" | "--help" => return Ok(Command::Help),
        "--version" | "-V" | "version" => return Ok(Command::Version),
        "pair" => (&["--name", "--profile"], &[], 0),
        "status" => (&["--profile"], &[], 0),
        "hosts" => (&["--profile"], &["--json"], 1),
        "sessions" => (&["--profile"], &["--json"], 0),
        "screen" => (&["--profile", "--scrollback"], &["--json"], 1),
        // 会话之后的参数全部属于远端命令,在下面单独处理
        "run" => (&["--profile", "--timeout"], &["--json"], 1),
        "mcp" => (&["--profile"], &[], 0),
        other => return Err(format!("未知命令 {other}")),
    };
    let mut name = DEFAULT_NAME.to_string();
    let mut profile = DEFAULT_PROFILE.to_string();
    let mut json = false;
    let mut scrollback: u32 = 0;
    let mut timeout: Option<u32> = None;
    let mut pos: Vec<String> = Vec::new();
    let mut it = args[1..].iter();
    let mut rest: Vec<String> = Vec::new();
    while let Some(arg) = it.next() {
        if cmd == "run" && (arg == "--" || !pos.is_empty()) {
            // `--` 之后、或已拿到会话之后:剩下的原样组成命令
            if arg == "--" && pos.is_empty() {
                match it.next() {
                    Some(s) => pos.push(s.clone()),
                    None => break,
                }
                continue;
            }
            if !(arg == "--" && rest.is_empty()) {
                rest.push(arg.clone());
            }
            rest.extend(it.by_ref().cloned());
            break;
        }
        if !arg.starts_with('-') {
            if pos.len() == max_pos {
                return Err(format!("{cmd} 不接受多余的参数 {arg}"));
            }
            pos.push(arg.clone());
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (arg.as_str(), None),
        };
        if flags.contains(&flag) && inline.is_none() {
            json = true;
            continue;
        }
        if !valued.contains(&flag) {
            return Err(format!("{cmd} 不支持参数 {arg}"));
        }
        let value = match inline {
            Some(v) => v,
            None => it.next().cloned().ok_or_else(|| format!("{flag} 需要一个值"))?,
        };
        match flag {
            "--name" => name = value,
            "--scrollback" => {
                scrollback = value
                    .parse()
                    .ok()
                    .filter(|n| *n <= MAX_SCROLLBACK)
                    .ok_or_else(|| format!("--scrollback 需要 0–{MAX_SCROLLBACK} 的整数"))?;
            }
            "--timeout" => {
                timeout = Some(
                    value
                        .parse()
                        .ok()
                        .filter(|n| (1..=MAX_APPROVAL_SEC).contains(n))
                        .ok_or_else(|| format!("--timeout 需要 1–{MAX_APPROVAL_SEC} 的整数(秒)"))?,
                );
            }
            _ => profile = value,
        }
    }
    if profile.is_empty()
        || profile.len() > 64
        || !profile.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!("配置名 {profile:?} 不合法:只能用字母、数字、- 和 _"));
    }
    Ok(match cmd.as_str() {
        "pair" => Command::Pair { name, profile },
        "hosts" => Command::Hosts { query: pos.pop(), json, profile },
        "sessions" => Command::Sessions { json, profile },
        "mcp" => Command::Mcp { profile },
        "screen" => match pos.pop() {
            Some(session) => Command::Screen { session, scrollback, json, profile },
            None => return Err("screen 需要指定会话 id 或主机名".into()),
        },
        "run" => match pos.pop() {
            None => return Err("run 需要指定会话 id 或主机名".into()),
            Some(_) if rest.is_empty() => return Err("run 需要在会话之后给出要执行的命令".into()),
            Some(session) => Command::Run { session, command: rest.join(" "), json, profile, timeout },
        },
        _ => Command::Status { profile },
    })
}

pub const USAGE: &str = "用法:
  kite pair [--name 名称] [--profile 配置名]   与 KiteTerm 配对(需在桌面端确认)
  kite status [--profile 配置名]               检查与 KiteTerm 的连接
  kite hosts [查询] [--json]                   列出已保存的主机(按名称/地址/用户/分组/标签过滤)
  kite sessions [--json]                       列出 KiteTerm 中已打开的 SSH 会话
  kite screen <会话|主机> [--scrollback 行数] [--json]
                                               读取会话的终端屏幕(每个会话首次读取需在桌面端确认)
  kite run [--json] [--timeout 秒] <会话|主机> <命令...>
                                               在会话终端里执行命令,退出码同远端命令(超时 124、中断 130)。
                                               只读命令自动执行;其余需在桌面端批准,--timeout 为等批准加执行的
                                               总上限(默认 120,最大 600),拒绝或超时退出码 5
  kite mcp [--profile 配置名]                  作为 MCP 服务端运行(由 Claude Code / Codex / OpenCode 等以 stdio 启动)
  kite --version

不同工具可用不同的 --profile 分别配对(默认 default),在 KiteTerm「设置 → 外部工具」里可单独撤销。";

/// 执行一条命令,返回退出码
pub async fn run(args: &[String], ctx: &Ctx, out: &mut (dyn Write + Send), err: &mut (dyn Write + Send)) -> i32 {
    let cmd = match parse(args) {
        Ok(c) => c,
        Err(m) => {
            let _ = writeln!(err, "kite: {m}\n\n{USAGE}");
            return exit::USAGE;
        }
    };
    match cmd {
        Command::Help => {
            let _ = writeln!(out, "{USAGE}");
            exit::OK
        }
        Command::Version => {
            let _ = writeln!(out, "kite {VERSION}(协议 {})", kite_bridge_proto::PROTOCOL);
            exit::OK
        }
        Command::Pair { name, profile } => pair(ctx, &name, &profile, out, err).await,
        Command::Status { profile } => status(ctx, &profile, out, err).await,
        Command::Hosts { query, json, profile } => hosts(ctx, &profile, query, json, out, err).await,
        Command::Sessions { json, profile } => sessions(ctx, &profile, json, out, err).await,
        Command::Screen { session, scrollback, json, profile } => {
            screen(ctx, &profile, session, scrollback, json, out, err).await
        }
        Command::Mcp { .. } => {
            let _ = writeln!(err, "kite: kite mcp 需由 MCP 客户端(Claude Code / Codex / OpenCode 等)以 stdio 方式启动");
            exit::USAGE
        }
        Command::Run { session, command, json, profile, timeout } => {
            run_command(ctx, &profile, session, command, timeout, json, out, err).await
        }
    }
}

fn unavailable(ctx: &Ctx, err: &mut (dyn Write + Send), e: &std::io::Error) -> i32 {
    let _ = writeln!(
        err,
        "kite: 无法连接 KiteTerm({}):{e}\n请确认 KiteTerm 正在运行,并已在「设置 → 外部工具」中打开本机接口。",
        ctx.endpoint.display()
    );
    exit::UNAVAILABLE
}

pub(crate) fn profile_flag(profile: &str) -> String {
    if profile == DEFAULT_PROFILE {
        String::new()
    } else {
        format!(" --profile {profile}")
    }
}

fn display_code(code: &str) -> String {
    match code.char_indices().nth(3) {
        Some((i, _)) => format!("{} {}", &code[..i], &code[i..]),
        None => code.to_string(),
    }
}

fn call_failed(err: &mut (dyn Write + Send), e: CallError) -> i32 {
    use kite_bridge_proto::msg::kind;
    match e {
        CallError::Io(e) => {
            let _ = writeln!(err, "kite: 与 KiteTerm 的连接中断:{e}");
            exit::OTHER
        }
        CallError::Rpc(e) => {
            let (msg, code) = match e.kind() {
                kind::PAIR_REJECTED => ("配对请求被拒绝。".to_string(), exit::PAIR_FAILED),
                kind::PAIR_TIMEOUT => ("没有在 KiteTerm 中确认,配对已取消。".to_string(), exit::PAIR_FAILED),
                kind::PAIR_BUSY => (e.message.clone(), exit::PAIR_FAILED),
                kind::UNAUTHORIZED => ("令牌无效或已被撤销,请重新运行 kite pair。".to_string(), exit::UNPAIRED),
                kind::BRIDGE_DISABLED => ("管理员已关闭 KiteTerm 的外部工具访问。".to_string(), exit::UNAVAILABLE),
                kind::SCREEN_DENIED => (e.message.clone(), exit::DENIED),
                kind::SCREEN_UNAVAILABLE => (e.message.clone(), exit::UNAVAILABLE),
                kind::APPROVAL_REQUIRED | kind::APPROVAL_DENIED | kind::APPROVAL_TIMEOUT => (e.message.clone(), exit::DENIED),
                kind::RATE_LIMITED => (e.message.clone(), exit::BUSY),
                kind::SESSION_BUSY | kind::TERMINAL_NOT_IDLE => (e.message.clone(), exit::BUSY),
                _ => (e.message.clone(), exit::OTHER),
            };
            let _ = writeln!(err, "kite: {msg}");
            code
        }
    }
}

async fn pair(ctx: &Ctx, name: &str, profile: &str, out: &mut (dyn Write + Send), err: &mut (dyn Write + Send)) -> i32 {
    use kite_bridge_proto::msg::{PairRequestParams, PairRequestResult, PairWaitResult, M_PAIR_REQUEST, M_PAIR_WAIT};
    let mut c = match Client::connect(&ctx.endpoint).await {
        Ok(c) => c,
        Err(e) => return unavailable(ctx, err, &e),
    };
    let params = PairRequestParams { name: name.into(), cli_version: VERSION.into(), protocol: kite_bridge_proto::PROTOCOL };
    let started: PairRequestResult = match c.call(M_PAIR_REQUEST, json(&params)).await.map(from) {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return call_failed(err, CallError::Io(e)),
        Err(e) => return call_failed(err, e),
    };
    let _ = writeln!(
        out,
        "请在 KiteTerm 中确认配对请求。\n比对码:{}(请确认与 KiteTerm 弹窗里显示的一致)",
        display_code(&started.code)
    );
    let _ = out.flush();
    let done: PairWaitResult = match c.call(M_PAIR_WAIT, serde_json::json!({ "pairingId": started.pairing_id })).await.map(from) {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return call_failed(err, CallError::Io(e)),
        Err(e) => return call_failed(err, e),
    };
    if let Err(e) = ctx.store.set(profile, &done.token) {
        let _ = writeln!(err, "kite: 配对成功,但保存令牌失败:{e}");
        return exit::OTHER;
    }
    let _ = writeln!(out, "已配对。可以用 kite status{} 检查连接。", profile_flag(profile));
    exit::OK
}

/// 读令牌 → 连接 → 握手;失败时已打印提示,返回退出码
async fn connect_authed(
    ctx: &Ctx,
    profile: &str,
    err: &mut (dyn Write + Send),
) -> Result<(Client, kite_bridge_proto::msg::HelloResult), i32> {
    use kite_bridge_proto::msg::{HelloParams, HelloResult, M_HELLO};
    let token = match ctx.store.get(profile) {
        Ok(Some(t)) => t,
        Ok(None) => {
            let _ = writeln!(err, "kite: 尚未配对,请先运行 kite pair{}", profile_flag(profile));
            return Err(exit::UNPAIRED);
        }
        Err(e) => {
            let _ = writeln!(err, "kite: 读取令牌失败:{e}");
            return Err(exit::OTHER);
        }
    };
    let mut c = match Client::connect(&ctx.endpoint).await {
        Ok(c) => c,
        Err(e) => return Err(unavailable(ctx, err, &e)),
    };
    let params = HelloParams { token, cli_version: VERSION.into(), protocol: kite_bridge_proto::PROTOCOL };
    match c.call(M_HELLO, json(&params)).await.map(from::<HelloResult>) {
        Ok(Ok(h)) => Ok((c, h)),
        Ok(Err(e)) => Err(call_failed(err, CallError::Io(e))),
        Err(e) => Err(call_failed(err, e)),
    }
}

/// 握手后调一个方法并解析结果
async fn call_authed<T: serde::de::DeserializeOwned>(
    ctx: &Ctx,
    profile: &str,
    method: &str,
    params: serde_json::Value,
    err: &mut (dyn Write + Send),
) -> Result<T, i32> {
    let (mut c, _) = connect_authed(ctx, profile, err).await?;
    match c.call(method, params).await.map(from::<T>) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(call_failed(err, CallError::Io(e))),
        Err(e) => Err(call_failed(err, e)),
    }
}

async fn status(ctx: &Ctx, profile: &str, out: &mut (dyn Write + Send), err: &mut (dyn Write + Send)) -> i32 {
    match connect_authed(ctx, profile, err).await {
        Ok((_, h)) => {
            let _ = writeln!(out, "已连接 KiteTerm {}(客户端「{}」)", h.desktop_version, h.client_name);
            exit::OK
        }
        Err(code) => code,
    }
}

fn print_json<T: serde::Serialize>(out: &mut (dyn Write + Send), v: &T) -> i32 {
    match serde_json::to_string_pretty(v) {
        Ok(s) => {
            let _ = writeln!(out, "{s}");
            exit::OK
        }
        Err(_) => exit::OTHER,
    }
}

async fn hosts(
    ctx: &Ctx,
    profile: &str,
    query: Option<String>,
    as_json: bool,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> i32 {
    use kite_bridge_proto::msg::{HostsListParams, HostsListResult, M_HOSTS_LIST};
    let has_query = query.as_deref().is_some_and(|q| !q.trim().is_empty());
    let r: HostsListResult = match call_authed(ctx, profile, M_HOSTS_LIST, json(&HostsListParams { query }), err).await {
        Ok(r) => r,
        Err(code) => return code,
    };
    if as_json {
        return print_json(out, &r);
    }
    if r.hosts.is_empty() {
        let msg = if has_query { "没有匹配的主机。" } else { "KiteTerm 里还没有保存任何主机。" };
        let _ = writeln!(out, "{msg}");
        return exit::OK;
    }
    let _ = writeln!(out, "名称\t地址\t分组\t认证\t已连接会话");
    for h in &r.hosts {
        let auth = if h.auth == "key" { "密钥" } else { "密码" };
        let sessions = if h.sessions.is_empty() { "-".to_string() } else { h.sessions.join(",") };
        let group = if h.group.is_empty() { "-" } else { &h.group };
        let _ = writeln!(out, "{}\t{}@{}:{}\t{}\t{}\t{}", h.name, h.user, h.addr, h.port, group, auth, sessions);
    }
    exit::OK
}

async fn sessions(ctx: &Ctx, profile: &str, as_json: bool, out: &mut (dyn Write + Send), err: &mut (dyn Write + Send)) -> i32 {
    use kite_bridge_proto::msg::{SessionsListResult, M_SESSIONS_LIST};
    let r: SessionsListResult = match call_authed(ctx, profile, M_SESSIONS_LIST, serde_json::json!({}), err).await {
        Ok(r) => r,
        Err(code) => return code,
    };
    if as_json {
        return print_json(out, &r);
    }
    if r.sessions.is_empty() {
        let _ = writeln!(out, "没有已连接的 SSH 会话。外部工具只能使用 KiteTerm 中已打开的会话,请先在 KiteTerm 里连接主机。");
        return exit::OK;
    }
    let _ = writeln!(out, "会话\t主机\t地址\t状态\t尺寸");
    for s in &r.sessions {
        let mark = if s.active { "(当前标签)" } else { "" };
        let _ = writeln!(
            out,
            "{}\t{}\t{}@{}\t{}\t{}x{}{}",
            s.id, s.host_name, s.user, s.addr, s.state, s.cols, s.rows, mark
        );
    }
    exit::OK
}

async fn screen(
    ctx: &Ctx,
    profile: &str,
    session: String,
    scrollback: u32,
    as_json: bool,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> i32 {
    use kite_bridge_proto::msg::{ScreenReadParams, ScreenReadResult, M_SCREEN_READ};
    let params = ScreenReadParams { session, scrollback: Some(scrollback) };
    let r: ScreenReadResult = match call_authed(ctx, profile, M_SCREEN_READ, json(&params), err).await {
        Ok(r) => r,
        Err(code) => return code,
    };
    if as_json {
        return print_json(out, &r);
    }
    for l in &r.lines {
        let _ = writeln!(out, "{l}");
    }
    if r.alternate {
        let _ = writeln!(err, "kite: 该会话正在运行全屏程序(vim、less、top 等)");
    }
    if r.redacted > 0 {
        let _ = writeln!(err, "kite: 隐藏了 {} 行疑似密钥的内容", r.redacted);
    }
    exit::OK
}

#[allow(clippy::too_many_arguments)]
async fn run_command(
    ctx: &Ctx,
    profile: &str,
    session: String,
    command: String,
    timeout: Option<u32>,
    as_json: bool,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> i32 {
    use kite_bridge_proto::msg::{CommandRunParams, CommandRunResult, M_COMMAND_RUN};
    let params = CommandRunParams { session, command, reason: None, timeout_sec: timeout };
    let r: CommandRunResult = match call_authed(ctx, profile, M_COMMAND_RUN, json(&params), err).await {
        Ok(r) => r,
        Err(code) => return code,
    };
    if as_json {
        return print_json(out, &r);
    }
    if !r.output.is_empty() {
        let _ = writeln!(out, "{}", r.output);
    }
    if r.truncated {
        let _ = writeln!(err, "kite: 输出过长,只保留了最后一部分");
    }
    match r.ended_by.as_str() {
        "timeout" => {
            let _ = writeln!(err, "kite: 等待超时,命令可能还在终端里运行");
            exit::TIMED_OUT
        }
        "interrupted" => {
            let _ = writeln!(err, "kite: 命令被中断");
            exit::INTERRUPTED
        }
        _ => r.exit_code,
    }
}

fn json<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

fn from<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> std::io::Result<T> {
    serde_json::from_value(v).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn 解析_pair_默认名称与配置名() {
        assert_eq!(
            parse(&a(&["pair"])),
            Ok(Command::Pair { name: DEFAULT_NAME.into(), profile: DEFAULT_PROFILE.into() })
        );
        assert_eq!(
            parse(&a(&["pair", "--name", "Claude Code", "--profile", "claude"])),
            Ok(Command::Pair { name: "Claude Code".into(), profile: "claude".into() })
        );
        assert_eq!(
            parse(&a(&["pair", "--name=Codex"])),
            Ok(Command::Pair { name: "Codex".into(), profile: DEFAULT_PROFILE.into() })
        );
    }

    #[test]
    fn 解析_status_与帮助版本() {
        assert_eq!(parse(&a(&["status"])), Ok(Command::Status { profile: DEFAULT_PROFILE.into() }));
        assert_eq!(parse(&a(&["status", "--profile", "x"])), Ok(Command::Status { profile: "x".into() }));
        assert_eq!(parse(&a(&[])), Ok(Command::Help));
        assert_eq!(parse(&a(&["help"])), Ok(Command::Help));
        assert_eq!(parse(&a(&["-h"])), Ok(Command::Help));
        assert_eq!(parse(&a(&["--version"])), Ok(Command::Version));
    }

    #[test]
    fn 解析错误给出说明() {
        assert!(parse(&a(&["frobnicate"])).unwrap_err().contains("frobnicate"));
        assert!(parse(&a(&["pair", "--name"])).unwrap_err().contains("--name"), "缺值");
        assert!(parse(&a(&["pair", "--bogus"])).unwrap_err().contains("--bogus"));
        assert!(parse(&a(&["status", "--name", "x"])).is_err(), "status 不接受 --name");
        assert!(parse(&a(&["pair", "--profile", ""])).is_err(), "配置名不能为空");
        assert!(parse(&a(&["pair", "--profile", "a/b"])).is_err(), "配置名只允许字母数字 - _");
    }

    #[test]
    fn 解析_hosts_与_sessions() {
        let d = DEFAULT_PROFILE.to_string();
        assert_eq!(parse(&a(&["hosts"])), Ok(Command::Hosts { query: None, json: false, profile: d.clone() }));
        assert_eq!(
            parse(&a(&["hosts", "web", "--json", "--profile", "claude"])),
            Ok(Command::Hosts { query: Some("web".into()), json: true, profile: "claude".into() })
        );
        assert_eq!(
            parse(&a(&["hosts", "--json", "prod"])),
            Ok(Command::Hosts { query: Some("prod".into()), json: true, profile: d.clone() })
        );
        assert_eq!(parse(&a(&["sessions"])), Ok(Command::Sessions { json: false, profile: d.clone() }));
        assert_eq!(parse(&a(&["sessions", "--json"])), Ok(Command::Sessions { json: true, profile: d.clone() }));
        assert!(parse(&a(&["hosts", "a", "b"])).is_err(), "只接受一个查询词");
        assert!(parse(&a(&["sessions", "x"])).is_err(), "sessions 不接受位置参数");
        assert!(parse(&a(&["hosts", "--json=1"])).is_err(), "--json 不带值");
        assert!(parse(&a(&["pair", "--json"])).is_err());
        assert!(parse(&a(&["pair", "x"])).is_err(), "pair 不接受位置参数");
    }

    #[test]
    fn 解析_screen() {
        let d = DEFAULT_PROFILE.to_string();
        assert_eq!(
            parse(&a(&["screen", "web-1"])),
            Ok(Command::Screen { session: "web-1".into(), scrollback: 0, json: false, profile: d.clone() })
        );
        assert_eq!(
            parse(&a(&["screen", "--scrollback", "200", "s1", "--json"])),
            Ok(Command::Screen { session: "s1".into(), scrollback: 200, json: true, profile: d.clone() })
        );
        assert_eq!(
            parse(&a(&["screen", "s1", "--scrollback=2000"])),
            Ok(Command::Screen { session: "s1".into(), scrollback: 2000, json: false, profile: d.clone() })
        );
        assert!(parse(&a(&["screen"])).is_err(), "必须指定会话或主机");
        assert!(parse(&a(&["screen", "a", "b"])).is_err());
        assert!(parse(&a(&["screen", "s1", "--scrollback", "x"])).is_err());
        assert!(parse(&a(&["screen", "s1", "--scrollback", "2001"])).is_err(), "上限 2000");
        assert!(parse(&a(&["screen", "s1", "--scrollback", "-1"])).is_err());
        assert!(parse(&a(&["hosts", "--scrollback", "1"])).is_err(), "只有 screen 接受 --scrollback");
    }

    #[test]
    fn 解析_run_会话之后的参数原样组成命令() {
        let d = DEFAULT_PROFILE.to_string();
        let r = |s: &str, c: &str, j: bool, p: &str| Ok(Command::Run { session: s.into(), command: c.into(), json: j, profile: p.into(), timeout: None });
        assert_eq!(parse(&a(&["run", "web-1", "uptime"])), r("web-1", "uptime", false, &d));
        // 会话之后的 -la、--json 都属于远端命令,不是 kite 的参数
        assert_eq!(parse(&a(&["run", "web-1", "ls", "-la", "/var/log"])), r("web-1", "ls -la /var/log", false, &d));
        assert_eq!(parse(&a(&["run", "--json", "--profile", "claude", "s1", "jq", "--json"])), r("s1", "jq --json", true, "claude"));
        assert_eq!(parse(&a(&["run", "s1", "--", "df", "-h"])), r("s1", "df -h", false, &d));
        assert_eq!(parse(&a(&["run", "--", "s1", "df"])), r("s1", "df", false, &d));
        // 整条命令作为一个参数也可以
        assert_eq!(parse(&a(&["run", "s1", "ps aux | head"])), r("s1", "ps aux | head", false, &d));
        assert!(parse(&a(&["run"])).is_err(), "缺会话");
        assert!(parse(&a(&["run", "s1"])).unwrap_err().contains("命令"), "缺命令");
        assert!(parse(&a(&["run", "s1", "--"])).is_err(), "-- 之后没有命令");
        assert!(parse(&a(&["run", "--bogus", "s1", "ls"])).is_err());
        assert!(parse(&a(&["run", "--scrollback", "1", "s1", "ls"])).is_err());
    }

    #[test]
    fn 解析_run_的_timeout() {
        let d = DEFAULT_PROFILE.to_string();
        assert_eq!(
            parse(&a(&["run", "--timeout", "300", "s1", "rm", "a"])),
            Ok(Command::Run { session: "s1".into(), command: "rm a".into(), json: false, profile: d.clone(), timeout: Some(300) })
        );
        assert_eq!(
            parse(&a(&["run", "--timeout=600", "s1", "ls"])),
            Ok(Command::Run { session: "s1".into(), command: "ls".into(), json: false, profile: d.clone(), timeout: Some(600) })
        );
        for bad in ["0", "601", "x", "-1"] {
            assert!(parse(&a(&["run", "--timeout", bad, "s1", "ls"])).is_err(), "{bad}");
        }
        assert!(parse(&a(&["screen", "--timeout", "5", "s1"])).is_err(), "只有 run 接受 --timeout");
        // 会话之后的 --timeout 属于远端命令
        assert_eq!(
            parse(&a(&["run", "s1", "timeout", "--timeout", "5"])),
            Ok(Command::Run { session: "s1".into(), command: "timeout --timeout 5".into(), json: false, profile: d, timeout: None })
        );
    }

    #[tokio::test]
    async fn 用法错误返回_64_并打印用法() {
        let ctx = Ctx { endpoint: "/nonexistent/kite.sock".into(), store: TokenStore::file(std::env::temp_dir().join("kite-cli-usage")) };
        let (mut o, mut e) = (Vec::new(), Vec::new());
        assert_eq!(run(&a(&["nope"]), &ctx, &mut o, &mut e).await, exit::USAGE);
        assert!(String::from_utf8(e).unwrap().contains("用法"));
        let (mut o, mut e) = (Vec::new(), Vec::new());
        assert_eq!(run(&a(&["--version"]), &ctx, &mut o, &mut e).await, exit::OK);
        assert!(String::from_utf8(o).unwrap().contains(VERSION));
    }

    #[tokio::test]
    async fn 未配对时_status_提示先配对() {
        let dir = std::env::temp_dir().join(format!("kite-cli-unpaired-{}", std::process::id()));
        let ctx = Ctx { endpoint: "/nonexistent/kite.sock".into(), store: TokenStore::file(dir) };
        let (mut o, mut e) = (Vec::new(), Vec::new());
        assert_eq!(run(&a(&["status"]), &ctx, &mut o, &mut e).await, exit::UNPAIRED);
        assert!(String::from_utf8(e).unwrap().contains("kite pair"));
    }

    #[tokio::test]
    async fn 连不上桌面端时提示打开本机接口() {
        let dir = std::env::temp_dir().join(format!("kite-cli-down-{}", std::process::id()));
        let ctx = Ctx { endpoint: dir.join("none.sock"), store: TokenStore::file(dir.clone()) };
        ctx.store.set("default", "tok").unwrap();
        let (mut o, mut e) = (Vec::new(), Vec::new());
        assert_eq!(run(&a(&["status"]), &ctx, &mut o, &mut e).await, exit::UNAVAILABLE);
        assert!(String::from_utf8(e).unwrap().contains("外部工具"));
        let (mut o, mut e) = (Vec::new(), Vec::new());
        assert_eq!(run(&a(&["pair"]), &ctx, &mut o, &mut e).await, exit::UNAVAILABLE);
    }
}
