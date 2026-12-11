//! 服务器监控:复用活跃 SSH 会话,每 5s 采样 CPU/内存/磁盘/负载/网络/进程(Linux,无需 agent)

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Emitter};

use crate::models::{MonitorSample, ProcInfo};
use crate::ssh::{self, SessionManager};

const SAMPLE_CMD: &str = concat!(
    "grep -m1 '^cpu ' /proc/stat; ",
    "awk 'NR>2{gsub(\":\",\" \"); r+=$2; t+=$10} END{print \"NETX\", r, t}' /proc/net/dev; ",
    "sleep 1; ",
    "grep -m1 '^cpu ' /proc/stat; ",
    "awk 'NR>2{gsub(\":\",\" \"); r+=$2; t+=$10} END{print \"NETX\", r, t}' /proc/net/dev; ",
    "free -b | sed -n 2p; ",
    "df -P / | sed -n 2p; ",
    "cat /proc/loadavg; ",
    "uptime; ",
    // 进程:按 CPU、按内存各取前 20(两段会重复,解析时按 PID 去重),行首加 PROC 标记。
    // 不用 `ps --sort`(busybox 不支持),也不用 $(...)、if/fi(登录 shell 可能是 fish)。
    "ps -eo pid=,user=,pcpu=,pmem=,etime=,comm= 2>/dev/null | sort -k3 -rn | head -n 20 | sed 's/^ */PROC /'; ",
    "ps -eo pid=,user=,pcpu=,pmem=,etime=,comm= 2>/dev/null | sort -k4 -rn | head -n 20 | sed 's/^ */PROC /'; ",
    // busybox 降级:它的 ps -o 没有 %CPU、%MEM、etime,只取 PID、用户、命令。
    // procps 下这条只列当前终端的进程,有 PROC 行时解析会忽略它
    "ps -o pid=,user=,comm= 2>/dev/null | head -n 40 | sed 's/^ */PROCB /'"
);

/// 进程列表最多保留多少条
const MAX_PROCS: usize = 40;

#[derive(Default)]
pub struct MonitorState {
    pub samples: Mutex<Vec<MonitorSample>>,
}

fn fmt_rate(bytes_per_sec: f64) -> String {
    if bytes_per_sec >= 1024.0 * 1024.0 {
        format!("{:.1} MB/s", bytes_per_sec / 1024.0 / 1024.0)
    } else {
        format!("{:.1} KB/s", bytes_per_sec / 1024.0)
    }
}

/// 取前 n 个空白分隔的字段,剩余部分(保留内部空格)作为最后一项
fn split_fields(line: &str, n: usize) -> Option<(Vec<&str>, &str)> {
    let mut rest = line.trim_start();
    let mut fields = Vec::with_capacity(n);
    for _ in 0..n {
        let end = rest.find(char::is_whitespace)?;
        fields.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    let tail = rest.trim_end();
    if tail.is_empty() { None } else { Some((fields, tail)) }
}

/// `PROC pid user pcpu pmem etime comm...`
fn parse_proc(line: &str) -> Option<ProcInfo> {
    let (f, command) = split_fields(line, 5)?;
    let pct = |x: &str| x.parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0);
    Some(ProcInfo {
        pid: f[0].parse().ok()?,
        user: f[1].to_string(),
        cpu: Some(pct(f[2])?),
        mem: Some(pct(f[3])?),
        elapsed: f[4].to_string(),
        command: command.to_string(),
    })
}

/// busybox:`PROCB pid user comm...`
fn parse_proc_basic(line: &str) -> Option<ProcInfo> {
    let (f, command) = split_fields(line, 2)?;
    Some(ProcInfo {
        pid: f[0].parse().ok()?,
        user: f[1].to_string(),
        cpu: None,
        mem: None,
        elapsed: String::new(),
        command: command.to_string(),
    })
}

fn parse_sample(host_id: &str, host_name: &str, out: &str) -> MonitorSample {
    let mut cpu_lines: Vec<Vec<u64>> = Vec::new();
    let mut net_lines: Vec<(f64, f64)> = Vec::new();
    let mut mem = 0u8;
    let mut disk = 0u8;
    let mut load = String::new();
    let mut uptime = String::new();
    let mut procs: Vec<ProcInfo> = Vec::new();
    let mut basic: Vec<ProcInfo> = Vec::new();

    for line in out.lines() {
        let l = line.trim();
        // 进程行必须最先判断:命令名可能含 %、" up " 或数字,不能被下面的规则误认
        if let Some(rest) = l.strip_prefix("PROC ") {
            if let Some(p) = parse_proc(rest) {
                if !procs.iter().any(|q| q.pid == p.pid) {
                    procs.push(p);
                }
            }
        } else if let Some(rest) = l.strip_prefix("PROCB ") {
            if let Some(p) = parse_proc_basic(rest) {
                if !basic.iter().any(|q| q.pid == p.pid) {
                    basic.push(p);
                }
            }
        } else if l.starts_with("cpu ") {
            let nums: Vec<u64> = l.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
            cpu_lines.push(nums);
        } else if l.starts_with("NETX") {
            let p: Vec<f64> = l.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
            if p.len() >= 2 {
                net_lines.push((p[0], p[1]));
            }
        } else if l.starts_with("Mem") {
            let p: Vec<f64> = l.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
            if p.len() >= 2 && p[0] > 0.0 {
                mem = ((p[1] / p[0]) * 100.0).round() as u8;
            }
        } else if l.contains('%') && l.split_whitespace().count() >= 5 {
            if let Some(cap) = l.split_whitespace().find(|f| f.ends_with('%')) {
                disk = cap.trim_end_matches('%').parse().unwrap_or(0);
            }
        } else if l.contains(" up ") && (l.contains("load average") || l.contains("user")) {
            if let Some(pos) = l.find(" up ") {
                let rest = &l[pos + 1..];
                let cut = rest.find(',').unwrap_or(rest.len());
                uptime = rest[..cut].trim().to_string();
            }
        } else if load.is_empty() && l.split_whitespace().count() == 5 {
            if let Some(first) = l.split_whitespace().next() {
                if first.parse::<f64>().is_ok() {
                    load = format!("load {first}");
                }
            }
        }
    }

    let cpu = if cpu_lines.len() >= 2 && cpu_lines[0].len() >= 4 && cpu_lines[1].len() >= 4 {
        let total0: u64 = cpu_lines[0].iter().sum();
        let total1: u64 = cpu_lines[1].iter().sum();
        let idle0 = cpu_lines[0][3] + cpu_lines[0].get(4).copied().unwrap_or(0);
        let idle1 = cpu_lines[1][3] + cpu_lines[1].get(4).copied().unwrap_or(0);
        let dt = total1.saturating_sub(total0);
        let di = idle1.saturating_sub(idle0);
        if dt > 0 { (100.0 * (dt - di.min(dt)) as f64 / dt as f64).round() as u8 } else { 0 }
    } else {
        0
    };

    if procs.is_empty() {
        procs = basic;
    } else {
        procs.sort_by(|a, b| b.cpu.unwrap_or(0.0).total_cmp(&a.cpu.unwrap_or(0.0)));
    }
    procs.truncate(MAX_PROCS);

    let (net_up, net_down) = if net_lines.len() >= 2 {
        let rx = (net_lines[1].0 - net_lines[0].0).max(0.0);
        let tx = (net_lines[1].1 - net_lines[0].1).max(0.0);
        (format!("↑ {}", fmt_rate(tx)), format!("↓ {}", fmt_rate(rx)))
    } else {
        ("↑ —".into(), "↓ —".into())
    };

    MonitorSample {
        host_id: host_id.to_string(),
        host_name: host_name.to_string(),
        online: true,
        uptime,
        cpu,
        mem,
        disk,
        load,
        net_up,
        net_down,
        procs,
    }
}

/// 启动全局监控循环:对每台有活跃会话的主机采样并推送
pub fn spawn_monitor_loop(app: AppHandle, sessions: Arc<SessionManager>, state: Arc<MonitorState>) {
    tokio::spawn(async move {
        loop {
            let targets: HashMap<String, (String, Arc<russh::client::Handle<crate::ssh::ClientHandler>>)> = {
                let s = sessions.sessions.lock().unwrap();
                s.values()
                    .filter(|e| e.info.state == "connected")
                    .filter_map(|e| {
                        let handle = e.handle.as_ref()?.lock().unwrap().clone();
                        Some((e.info.host_id.clone(), (e.info.host_name.clone(), handle)))
                    })
                    .collect()
            };
            let mut samples = Vec::new();
            for (host_id, (host_name, handle)) in targets {
                match ssh::exec_capture(&handle, SAMPLE_CMD).await {
                    Ok(out) => samples.push(parse_sample(&host_id, &host_name, &out)),
                    Err(_) => samples.push(MonitorSample {
                        host_id,
                        host_name,
                        online: false,
                        uptime: String::new(),
                        cpu: 0,
                        mem: 0,
                        disk: 0,
                        load: String::new(),
                        net_up: "↑ —".into(),
                        net_down: "↓ —".into(),
                        procs: Vec::new(),
                    }),
                }
            }
            *state.samples.lock().unwrap() = samples.clone();
            let _ = app.emit("monitor://samples", samples);
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "cpu  100 0 100 800 0 0 0 0 0 0\n\
NETX 1000 2000\n\
cpu  150 0 150 900 0 0 0 0 0 0\n\
NETX 3048 4048\n\
Mem: 1000 250 750 0 0 0\n\
/dev/sda1 1000 420 580 42% /\n\
0.52 0.40 0.30 1/200 999\n\
 10:00:00 up 3 days,  2 users,  load average: 0.52, 0.40, 0.30\n";

    fn with(extra: &str) -> MonitorSample {
        parse_sample("h", "host", &format!("{BASE}{extra}"))
    }

    #[test]
    fn 解析进程行() {
        let s = with("PROC 1234 www-data 12.5 3.1 1-02:03:04 nginx\nPROC 1 root 0.1 0.0 10:26 systemd\n");
        assert_eq!(s.procs.len(), 2);
        let p = &s.procs[0];
        assert_eq!(p.pid, 1234);
        assert_eq!(p.user, "www-data");
        assert_eq!(p.cpu, Some(12.5));
        assert_eq!(p.mem, Some(3.1));
        assert_eq!(p.elapsed, "1-02:03:04");
        assert_eq!(p.command, "nginx");
    }

    #[test]
    fn 命令名含空格() {
        let s = with("PROC 77 root 0.0 0.0 05:00 tmux: server\n");
        assert_eq!(s.procs[0].command, "tmux: server");
    }

    #[test]
    fn 按_cpu_降序且按_pid_去重() {
        // 按 CPU 与按内存各取前 N,两段会有重复进程
        let s = with(
            "PROC 1 root 0.1 9.0 10:00 a\nPROC 2 root 50.0 1.0 10:00 b\n\
PROC 1 root 0.1 9.0 10:00 a\nPROC 3 root 5.0 0.5 10:00 c\n",
        );
        let pids: Vec<u32> = s.procs.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![2, 3, 1]);
    }

    #[test]
    fn 坏行跳过() {
        let s = with("PROC abc root 1 1 1 x\nPROC 5 root\nPROC 6 root nan? 1.0 00:01 y\nPROC 7 root 1.0 1.0 00:01 ok\n");
        let pids: Vec<u32> = s.procs.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![7]);
    }

    #[test]
    fn busybox_无_cpu_内存列时降级() {
        // busybox 的 ps 只有 pid、user、comm 等少数列,没有 %CPU、%MEM、etime
        let s = with("PROCB 1 root init\nPROCB 42 nobody dnsmasq -k\n");
        assert_eq!(s.procs.len(), 2);
        assert_eq!(s.procs[1].pid, 42);
        assert_eq!(s.procs[1].user, "nobody");
        assert_eq!(s.procs[1].command, "dnsmasq -k");
        assert_eq!(s.procs[1].cpu, None);
        assert_eq!(s.procs[1].mem, None);
        assert_eq!(s.procs[1].elapsed, "");
    }

    #[test]
    fn 有完整进程行时忽略_busybox_行() {
        // procps 下降级的那条 ps 也会跑,只列出当前终端的进程,不应混进来
        let s = with("PROC 2 root 1.0 1.0 00:01 b\nPROCB 9 root zsh\n");
        let pids: Vec<u32> = s.procs.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![2]);
    }

    #[test]
    fn 进程行不干扰其他指标() {
        // 命令名里有 %、" up "、五个数字时也不能被当成磁盘、运行时长、负载
        let s = with("PROC 8 root 1.0 1.0 00:01 a 99% b c d\nPROC 9 root 1.0 1.0 00:01 x up y, user\n");
        assert_eq!(s.cpu, 50);
        assert_eq!(s.mem, 25);
        assert_eq!(s.disk, 42);
        assert_eq!(s.load, "load 0.52");
        assert_eq!(s.uptime, "up 3 days");
        assert_eq!(s.procs.len(), 2);
    }

    #[test]
    fn busybox_行也按_pid_去重() {
        let s = with("PROCB 1 root init\nPROCB 1 root init\nPROCB 2 root sh\n");
        assert_eq!(s.procs.len(), 2);
    }

    #[test]
    fn 最多保留_40_个() {
        let extra: String = (1..=60).map(|i| format!("PROC {i} root 1.0 1.0 00:01 p{i}\n")).collect();
        assert_eq!(with(&extra).procs.len(), MAX_PROCS);
    }

    #[test]
    fn 非法百分比跳过() {
        // Rust 的 f32 解析接受 NaN、inf 和负数,ps 不会输出这些
        let s = with("PROC 1 root NaN 1.0 00:01 a\nPROC 2 root 1.0 inf 00:01 b\nPROC 3 root -1.0 1.0 00:01 c\nPROC 4 root 1.0 1.0 00:01 d\n");
        let pids: Vec<u32> = s.procs.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![4]);
    }

    #[test]
    fn 缺命令名的行跳过() {
        assert!(parse_proc("5 root 1.0 1.0 00:01 ").is_none());
        assert!(parse_proc_basic("5 root ").is_none());
    }

    #[test]
    fn 没有进程输出时为空() {
        assert!(with("").procs.is_empty());
    }

    #[test]
    fn 采样命令不依赖_sort_选项与_shell_变量() {
        // busybox ps 不支持 --sort;远端登录 shell 可能是 fish,不能用 $(...)、if/fi
        assert!(!SAMPLE_CMD.contains("--sort"));
        assert!(!SAMPLE_CMD.contains("$("));
        assert!(!SAMPLE_CMD.contains(" fi"));
        assert!(SAMPLE_CMD.contains("PROC "));
        assert!(SAMPLE_CMD.contains("PROCB "));
        // busybox 的 ps -o 只认 user,group,comm,args,pid,ppid,pgid,nice,rgroup,ruser,tty,vsz,sid,stat,rss
        let fallback = SAMPLE_CMD.lines().last().unwrap_or("");
        let fallback = SAMPLE_CMD.split(';').find(|c| c.contains("PROCB")).unwrap_or(fallback);
        assert!(!fallback.contains("etime") && !fallback.contains("pcpu") && !fallback.contains("pmem"));
    }
}
