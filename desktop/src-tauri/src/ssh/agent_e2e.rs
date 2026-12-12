//! AI 分步执行(以及外部工具执行命令)的端到端测试:真实 SSH 通道 + 真实 shell。
//!
//! 测试 SSH 服务端在伪终端里起一个 `/bin/sh`,客户端走产品代码的 `open_shell_channel`
//! 拿到交互式 shell;会话的控制消息经产品代码的 [`agent_ctl`] 处理(注入前清行、用户键入、
//! 停止、确认空闲),步骤由 [`crate::agent::exec_step`] 发起 —— 与线上同一条
//! 「判定 → 包装 → 注入 → 等哨兵 → 取退出码 → 清洗输出」链路。
//!
//! 测不到的只有 `run_session` 本身:它要 Tauri 的 `AppHandle`(见 forward/e2e.rs 开头的说明)。
//! 这里的 [`drive`] 照它的样子把通道输出、控制消息和超时喂给同一个 [`AgentGate`]。
//!
//! 只读命令的输入接的是 /dev/null,本身挂不住;要一条「卡住」的只读命令,就在 shell 的
//! 工作目录里放一个命名管道,`cat` 它会一直等到有人往里写。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;

use super::{agent_ctl, open_shell_channel, ClientHandler, Ctl, SessionEntry, SessionManager, ShellCtl};
use crate::agent::{exec_step, AgentGate, AgentStepResult, StepEnd};
use crate::models::SessionInfo;
use crate::test_support::{spawn_ssh_server_in, temp_dir};

const SID: &str = "s-e2e";

fn info() -> SessionInfo {
    SessionInfo {
        id: SID.into(),
        host_id: "h1".into(),
        host_name: "测试主机".into(),
        user: "tester".into(),
        addr: "127.0.0.1".into(),
        port: 22,
        state: "connected".into(),
        latency_ms: None,
        cipher: String::new(),
        cols: 120,
        rows: 32,
        recording: false,
        recording_since: None,
        kind: "ssh".into(),
    }
}

/// 照 `run_session` 的样子驱动一个交互式 shell:通道输出喂给 gate,控制消息走 [`agent_ctl`],
/// 自动步骤到点调 `on_deadline`
async fn drive(mut channel: russh::Channel<russh::client::Msg>, mut ctl_rx: mpsc::UnboundedReceiver<Ctl>, mut agent: AgentGate) {
    loop {
        let deadline = agent.deadline();
        tokio::select! {
            msg = channel.wait() => match msg {
                Some(russh::ChannelMsg::Data { ref data }) => agent.on_output(data),
                Some(russh::ChannelMsg::Close) | None => break,
                _ => {}
            },
            ctl = ctl_rx.recv() => {
                let Some(ctl) = ctl else { break };
                match agent_ctl(&mut agent, &channel, ctl).await {
                    ShellCtl::Done | ShellCtl::Other(_) => {}
                    ShellCtl::ChannelClosed => break,
                }
            }
            _ = super::until(deadline) => agent.on_deadline(),
        }
    }
}

struct Fx {
    mgr: SessionManager,
    dir: PathBuf,
    ctl: mpsc::UnboundedSender<Ctl>,
}

impl Fx {
    /// 连上测试服务端、开交互式 shell,登记成会话 `SID`
    async fn new(tag: &str, agent: AgentGate) -> Fx {
        let dir = temp_dir(tag);
        let port = spawn_ssh_server_in(dir.clone()).await;
        let dbdir = temp_dir(&format!("{tag}-db"));
        let handler = ClientHandler {
            db: Arc::new(crate::db::Db::open(dbdir).unwrap()),
            host_id: "h1".into(),
            presented_mismatch: Arc::new(Mutex::new(None)),
            r_targets: Arc::new(Mutex::new(std::collections::HashMap::new())),
        };
        let mut handle = russh::client::connect(Arc::new(russh::client::Config::default()), ("127.0.0.1", port), handler)
            .await
            .expect("应能连上测试 SSH 服务端");
        assert!(handle.authenticate_password("tester", "pw").await.unwrap().success());
        let channel = open_shell_channel(&handle, 120, 32).await.expect("测试服务端应给出交互式 shell");
        let (ctl, ctl_rx) = mpsc::unbounded_channel();
        let mgr = SessionManager::default();
        mgr.sessions.lock().unwrap().insert(
            SID.into(),
            SessionEntry { info: info(), ctl: ctl.clone(), handle: Some(Arc::new(Mutex::new(Arc::new(handle)))), recorder: Arc::new(Mutex::new(None)) },
        );
        tokio::spawn(drive(channel, ctl_rx, agent));
        Fx { mgr, dir, ctl }
    }

    /// 自动执行一条只读命令(AI 声明只读、用户未批准)
    async fn auto(&self, step: &str, cmd: &str) -> AgentStepResult {
        tokio::time::timeout(Duration::from_secs(20), exec_step(&self.mgr, SID, step, cmd, true, false))
            .await
            .expect("这一步应有结果")
            .unwrap()
    }

    /// 用户批准后执行
    async fn approved(&self, step: &str, cmd: &str) -> AgentStepResult {
        tokio::time::timeout(Duration::from_secs(20), exec_step(&self.mgr, SID, step, cmd, false, true))
            .await
            .expect("这一步应有结果")
            .unwrap()
    }

    /// 后台发起一步,返回它的任务
    fn auto_bg(&self, step: &str, cmd: &str) -> tokio::task::JoinHandle<crate::error::Result<AgentStepResult>> {
        let (mgr_ctl, step, cmd) = (self.ctl.clone(), step.to_string(), cmd.to_string());
        let mgr = SessionManager::default();
        mgr.sessions.lock().unwrap().insert(
            SID.into(),
            SessionEntry { info: info(), ctl: mgr_ctl, handle: None, recorder: Arc::new(Mutex::new(None)) },
        );
        tokio::spawn(async move { exec_step(&mgr, SID, &step, &cmd, true, false).await })
    }

    fn type_keys(&self, bytes: &[u8]) {
        self.ctl.send(Ctl::Data(bytes.to_vec())).unwrap();
    }

    fn fifo(&self, name: &str) -> PathBuf {
        let p = self.dir.join(name);
        let ok = std::process::Command::new("mkfifo").arg(&p).status().unwrap().success();
        assert!(ok, "mkfifo 失败");
        p
    }
}

/// 往命名管道写一行再关掉:正在 `cat` 它的命令随之读到内容并结束
fn feed(p: &Path, text: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
    f.write_all(text.as_bytes()).unwrap();
}

#[tokio::test]
async fn 注入命令_等到哨兵_拿到退出码与干净的输出() {
    let fx = Fx::new("agent-e2e-exit", AgentGate::default()).await;
    std::fs::write(fx.dir.join("hello.txt"), "第一行\nsecond\n").unwrap();

    let r = fx.auto("1", "cat hello.txt").await;
    assert!(r.auto_ran);
    assert_eq!(r.exit_code, 0);
    assert_eq!(r.ended_by, StepEnd::Exit);
    assert!(r.output.contains("第一行") && r.output.contains("second"), "{:?}", r.output);
    assert!(!r.output.contains("KTEND") && !r.output.contains("</dev/null"), "输出里不该留着包装与哨兵: {:?}", r.output);

    let r = fx.auto("2", "ls no-such-file").await;
    assert_ne!(r.exit_code, 0, "失败命令的退出码要如实带回");
    assert!(r.output.contains("no-such-file"), "{:?}", r.output);

    let r = fx.approved("3", "sh -c 'exit 7'").await;
    assert!(!r.auto_ran);
    assert_eq!(r.exit_code, 7);
}

#[tokio::test]
async fn 注入前先清掉用户敲了一半的输入() {
    let fx = Fx::new("agent-e2e-kill", AgentGate::default()).await;
    std::fs::write(fx.dir.join("a.txt"), "aaa\n").unwrap();
    // 用户敲了半条命令没回车;不清掉的话会和注入的命令拼成一行
    fx.type_keys(b"rm -rf zzz");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let r = fx.auto("1", "cat a.txt").await;
    assert_eq!(r.exit_code, 0, "{:?}", r.output);
    assert!(r.output.contains("aaa"), "{:?}", r.output);
}

#[tokio::test]
async fn 自动步骤超时后转残留_迟到的哨兵才放行() {
    let fx = Fx::new("agent-e2e-timeout", AgentGate::with_auto_timeout(Duration::from_millis(400))).await;
    let pipe = fx.fifo("pipe");

    let r = fx.auto("1", "cat pipe").await;
    assert_eq!(r.ended_by, StepEnd::TimedOut);
    assert_eq!(r.exit_code, -1);

    // cat 还在跑:这时再注入就会被敲进它的标准输入,所以必须拒绝
    let e = exec_step(&fx.mgr, SID, "2", "ls", true, false).await.unwrap_err();
    assert!(e.0.starts_with("AGENT_BUSY_STALE"), "{}", e.0);

    // 让 cat 结束:迟到的哨兵到达后放行
    feed(&pipe, "late\n");
    let mut ok = None;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Ok(r) = exec_step(&fx.mgr, SID, "3", "ls", true, false).await {
            ok = Some(r);
            break;
        }
    }
    let r = ok.expect("迟到的哨兵到达后应放行");
    assert_eq!(r.exit_code, 0);
    assert!(r.output.contains("pipe"), "{:?}", r.output);
}

#[tokio::test]
async fn 自动步骤执行中按_ctrl_c_中断并放行() {
    let fx = Fx::new("agent-e2e-ctrlc", AgentGate::default()).await;
    fx.fifo("pipe");

    let task = fx.auto_bg("1", "cat pipe");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!task.is_finished(), "cat 应卡在命名管道上");
    fx.type_keys(b"\x03");
    let r = tokio::time::timeout(Duration::from_secs(5), task).await.expect("Ctrl-C 后这一步应结束").unwrap().unwrap();
    assert_eq!(r.ended_by, StepEnd::Interrupted);
    assert_eq!(r.exit_code, 130);

    // shell 回到提示符,下一步照常执行
    let r = fx.auto("2", "ls").await;
    assert_eq!(r.exit_code, 0);
    assert!(r.output.contains("pipe"), "{:?}", r.output);
}

#[tokio::test]
async fn 超时残留遇到_ctrl_c_解除() {
    let fx = Fx::new("agent-e2e-stale-ctrlc", AgentGate::with_auto_timeout(Duration::from_millis(400))).await;
    fx.fifo("pipe");
    assert_eq!(fx.auto("1", "cat pipe").await.ended_by, StepEnd::TimedOut);
    fx.type_keys(b"\x03");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r = fx.auto("2", "ls").await;
    assert_eq!(r.exit_code, 0, "{:?}", r.output);
}

#[tokio::test]
async fn 自动步骤的标准输入接_dev_null_等输入的命令立即结束() {
    // 不接 /dev/null 的话,裸 cat 会等终端输入,一直卡到超时
    let fx = Fx::new("agent-e2e-stdin", AgentGate::with_auto_timeout(Duration::from_secs(3))).await;
    let r = fx.auto("1", "cat").await;
    assert_eq!(r.ended_by, StepEnd::Exit);
    assert_eq!(r.exit_code, 0);
}

#[tokio::test]
async fn 停止批准的步骤后转残留_ctrl_c_不解除_确认空闲才放行() {
    let fx = Fx::new("agent-e2e-reset", AgentGate::default()).await;
    fx.fifo("pipe");
    let (mgr_ctl, mgr) = (fx.ctl.clone(), SessionManager::default());
    mgr.sessions.lock().unwrap().insert(
        SID.into(),
        SessionEntry { info: info(), ctl: mgr_ctl, handle: None, recorder: Arc::new(Mutex::new(None)) },
    );
    // 批准的步骤没有上限,可能是吞掉 Ctrl-C 的交互式程序
    let task = tokio::spawn(async move { exec_step(&mgr, SID, "1", "cat pipe", false, true).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    fx.ctl.send(Ctl::AgentCancel("1".into())).unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap().unwrap();
    assert_eq!(r.ended_by, StepEnd::Interrupted);

    // 命令其实已被 Ctrl-C 结束,但判断不了交互式程序退没退,仍然不放行
    fx.type_keys(b"\x03");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let e = exec_step(&fx.mgr, SID, "2", "ls", true, false).await.unwrap_err();
    assert!(e.0.starts_with("AGENT_BUSY_STALE"), "{}", e.0);

    // 用户确认终端已空闲
    fx.ctl.send(Ctl::AgentReset).unwrap();
    let r = fx.auto("3", "ls").await;
    assert_eq!(r.exit_code, 0, "{:?}", r.output);
    assert!(r.output.contains("pipe"), "{:?}", r.output);
}

/// 外部工具(`kite run`)经桥接的 [`SessionSource`] 走的就是这条链路:只读自动执行、
/// 客户端断开时放弃等待(会话转残留,不会把下一条命令敲进还在跑的程序)
#[tokio::test]
async fn 外部工具经桥接接口执行只读命令_断开时放弃等待转残留() {
    use crate::bridge::server::SessionSource;
    let fx = Fx::new("agent-e2e-bridge", AgentGate::default()).await;
    std::fs::write(fx.dir.join("b.txt"), "bridge-ok\n").unwrap();
    let src: &dyn SessionSource = &fx.mgr;

    // 测试服务端不接 exec 通道,探测拿不到结果时按「支持」处理
    assert_eq!(src.check_shell(SID).await, Ok(()));

    let r = tokio::time::timeout(Duration::from_secs(20), src.exec(SID, "x1", "cat b.txt", false)).await.unwrap().unwrap();
    assert!(r.auto_ran, "外部工具只走自动执行");
    assert_eq!((r.exit_code, r.ended_by), (0, StepEnd::Exit));
    assert!(r.output.contains("bridge-ok"), "{:?}", r.output);

    // 一条卡住的只读命令:客户端断开 → cancel 同一步
    let pipe = fx.fifo("pipe");
    let mgr2 = SessionManager::default();
    mgr2.sessions.lock().unwrap().insert(
        SID.into(),
        SessionEntry { info: info(), ctl: fx.ctl.clone(), handle: None, recorder: Arc::new(Mutex::new(None)) },
    );
    let bg = tokio::spawn(async move { SessionSource::exec(&mgr2, SID, "x2", "cat pipe", false).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    src.cancel(SID, "x2");
    let r = tokio::time::timeout(Duration::from_secs(5), bg).await.expect("cancel 后应立即返回").unwrap();
    assert!(r.is_err() || r.as_ref().unwrap().ended_by != StepEnd::Exit, "{r:?}");

    // cat 还在跑:下一条必须被拒绝
    let e = src.exec(SID, "x3", "ls", false).await.unwrap_err();
    assert!(e.0.starts_with("AGENT_BUSY_STALE"), "{}", e.0);
    feed(&pipe, "late\n");
}

/// 外部工具的命令经用户批准后:按批准步骤执行 —— 不受自动步骤的时限约束(由桥上的总时限兜底)
#[tokio::test]
async fn 外部工具批准的命令按批准步骤执行_不受自动步骤时限() {
    use crate::bridge::server::SessionSource;
    let fx = Fx::new("agent-e2e-bridge-approved", AgentGate::with_auto_timeout(Duration::from_millis(400))).await;
    let src: &dyn SessionSource = &fx.mgr;
    let r = tokio::time::timeout(Duration::from_secs(20), src.exec(SID, "a1", "sleep 1; echo done", true)).await.unwrap().unwrap();
    assert!(!r.auto_ran, "批准的步骤不是自动执行");
    assert_eq!((r.exit_code, r.ended_by), (0, StepEnd::Exit), "{:?}", r.output);
    assert!(r.output.contains("done"), "{:?}", r.output);
}
