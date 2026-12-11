import { useEffect, useState } from "react";
import { Readout, ScreenHeader } from "@/components/ui";
import { useMonitorStore } from "@/stores/monitor";
import { fmtPct, sortProcs, type Proc, type ProcSortKey } from "@/lib/procs";

function Bar({ label, val }: { label: string; val: number }) {
  const tone: "ok" | "warn" | "bad" = val >= 90 ? "bad" : val >= 75 ? "warn" : "ok";
  const color =
    val >= 90 ? "var(--danger)" :
    val >= 75 ? "var(--warning)" :
    "var(--accent)";
  return (
    <div className="row gap-10">
      <div style={{ width: 64 }}>
        <Readout label={label} value={val} unit="%" tone={tone} />
      </div>
      {/* 填充宽度与配色随读数变化,只有这两项保留内联 */}
      <div className="progress grow">
        <div style={{ width: `${val}%`, background: color }} />
      </div>
    </div>
  );
}

const PROC_FOLDED = 8;

/** 进程列表 (#69):按 CPU / 内存排序,默认显示前 8 条 */
function ProcTable({ procs }: { procs: Proc[] }) {
  const [key, setKey] = useState<ProcSortKey>("cpu");
  const [all, setAll] = useState(false);
  if (procs.length === 0) {
    return <div className="fs-xs t-faint">没有进程数据(远端 ps 不可用)</div>;
  }
  const basic = procs.every((p) => p.cpu === null);
  const sorted = basic ? procs : sortProcs(procs, key);
  const shown = all ? sorted : sorted.slice(0, PROC_FOLDED);
  return (
    <div className="col gap-6">
      <div className="row gap-10">
        <span className="grow fs-xs w-semi t-muted">进程</span>
        {!basic && (
          <div className="seg">
            {(["cpu", "mem"] as const).map((k) => (
              <div key={k} className="seg-item tight mono" data-active={key === k ? "true" : "false"} onClick={() => setKey(k)}>
                {k === "cpu" ? "CPU" : "MEM"}
              </div>
            ))}
          </div>
        )}
      </div>
      <table className="proc-table mono fs-xs">
        <thead>
          <tr className="t-faint">
            <th>PID</th><th>用户</th><th className="num">CPU%</th><th className="num">MEM%</th><th>运行</th><th>命令</th>
          </tr>
        </thead>
        <tbody>
          {shown.map((p) => (
            <tr key={p.pid}>
              <td>{p.pid}</td>
              <td className="ellipsis" title={p.user}>{p.user}</td>
              <td className="num">{fmtPct(p.cpu)}</td>
              <td className="num">{fmtPct(p.mem)}</td>
              <td>{p.elapsed || "—"}</td>
              <td className="ellipsis t-strong" title={p.command}>{p.command}</td>
            </tr>
          ))}
        </tbody>
      </table>
      {sorted.length > PROC_FOLDED && (
        <div className="link-more" onClick={() => setAll(!all)}>
          {all ? "收起" : `显示全部 ${sorted.length} 个`}
        </div>
      )}
      {basic && <div className="fs-xs t-faint">远端为 busybox,ps 不提供 CPU、内存占用和运行时长,这里按 PID 列出前 40 个</div>}
    </div>
  );
}

export function MonitorScreen() {
  const { samples, load } = useMonitorStore();

  useEffect(() => { void load(); }, [load]);

  return (
    <div className="screen vscroll">
      <div className="screen-inner wide">
        <ScreenHeader eyebrow="MONITORING" title="服务器监控" screen="monitor">
          <span className="fs-sm t-faint">每 5s 刷新 · 经 SSH 采集,无需装 agent</span>
        </ScreenHeader>

        {samples.length === 0 && (
          <div className="card empty-state fs-md" style={{ padding: "36px 20px" }}>
            暂无监控数据 — 连接主机后自动开始采集。
          </div>
        )}

        <div className="grid-2">
          {samples.map((m) => (
            <div key={m.hostId} className="card hover-card col gap-12 pad-card">
              <div className="row gap-10">
                <span className={m.online ? "dot-lg dot-ok" : "dot-lg dot-danger"} />
                <span className="grow mono w-semi fs-md t-strong">{m.hostName}</span>
                <span className="mono fs-xs t-faint">{m.uptime}</span>
              </div>
              <Bar label="CPU" val={m.cpu} />
              <Bar label="MEM" val={m.mem} />
              <Bar label="DISK" val={m.disk} />
              <div className="row gap-14 mono fs-xs t-muted">
                <span>{m.load}</span>
                <span>{m.netUp} {m.netDown}</span>
              </div>
              {m.online && <ProcTable procs={m.procs ?? []} />}
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
