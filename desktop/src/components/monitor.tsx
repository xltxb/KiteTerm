import { useState } from "react";
import { Readout } from "@/components/ui";
import { fmtPct, sortProcs, type Proc, type ProcSortKey } from "@/lib/procs";

/** 监控读数条与进程表,监控页与终端右栏共用 */
export function Bar({ label, val }: { label: string; val: number }) {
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

/** 进程列表 (#69):按 CPU / 内存排序,默认显示前 8 条。
 *  `compact` 用于终端右栏:只留命令、CPU%、MEM% 三列,PID 等放进悬停提示 */
export function ProcTable({ procs, fold = PROC_FOLDED, compact = false }: { procs: Proc[]; fold?: number; compact?: boolean }) {
  const [key, setKey] = useState<ProcSortKey>("cpu");
  const [all, setAll] = useState(false);
  if (procs.length === 0) {
    return <div className="fs-xs t-faint">没有进程数据(远端 ps 不可用)</div>;
  }
  const basic = procs.every((p) => p.cpu === null);
  const sorted = basic ? procs : sortProcs(procs, key);
  const shown = all ? sorted : sorted.slice(0, fold);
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
      <table className={compact ? "proc-table compact mono fs-xs" : "proc-table mono fs-xs"}>
        <thead>
          {compact ? (
            <tr className="t-faint"><th>命令</th><th className="num">CPU%</th><th className="num">MEM%</th></tr>
          ) : (
            <tr className="t-faint">
              <th>PID</th><th>用户</th><th className="num">CPU%</th><th className="num">MEM%</th><th>运行</th><th>命令</th>
            </tr>
          )}
        </thead>
        <tbody>
          {shown.map((p) => compact ? (
            <tr key={p.pid} title={`PID ${p.pid} · ${p.user}${p.elapsed ? " · 运行 " + p.elapsed : ""}\n${p.command}`}>
              <td className="ellipsis t-strong">{p.command}</td>
              <td className="num">{fmtPct(p.cpu)}</td>
              <td className="num">{fmtPct(p.mem)}</td>
            </tr>
          ) : (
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
      {sorted.length > fold && (
        <div className="link-more" onClick={() => setAll(!all)}>
          {all ? "收起" : `显示全部 ${sorted.length} 个`}
        </div>
      )}
      {basic && <div className="fs-xs t-faint">{compact ? "远端为 busybox,没有占用数据" : "远端为 busybox,ps 不提供 CPU、内存占用和运行时长,这里按 PID 列出前 40 个"}</div>}
    </div>
  );
}
