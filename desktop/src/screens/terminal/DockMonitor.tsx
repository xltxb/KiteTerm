import { useEffect } from "react";
import { Activity } from "lucide-react";
import { Bar, ProcTable } from "@/components/monitor";
import { DOCK_UNAVAILABLE, dockTarget, sampleFor } from "@/lib/dockFiles";
import { useMonitorStore } from "@/stores/monitor";
import { useSessionStore } from "@/stores/session";
import { useUiStore } from "@/stores/ui";

/** 终端右栏「监控」页签 (#70):当前标签页主机的资源占用,数据与监控页同源(每 5s) */
export function DockMonitor() {
  const sessions = useSessionStore((s) => s.sessions);
  const activeId = useSessionStore((s) => s.activeId);
  const { samples, load } = useMonitorStore();
  const go = useUiStore((s) => s.go);
  const target = dockTarget(sessions.find((s) => s.id === activeId));

  useEffect(() => { void load(); }, [load]);

  if (!target.ok) {
    return <div className="dock-list"><div className="fs-sm t-faint lh-normal">{DOCK_UNAVAILABLE[target.reason]}</div></div>;
  }
  const m = sampleFor(samples, target.hostId);
  return (
    <div className="dock-list vscroll">
      <div className="row gap-8">
        <Activity size={14} className="t-muted" />
        <span className="grow mono fs-sm w-semi t-strong ellipsis">{target.hostName}</span>
        {m && <span className="mono fs-xs t-faint">{m.uptime}</span>}
      </div>
      {!m && <div className="fs-sm t-faint">正在采集,约 5 秒后显示…</div>}
      {m && !m.online && <div className="fs-sm t-danger">采集失败(仅支持 Linux 远端)</div>}
      {m && m.online && (
        <>
          <Bar label="CPU" val={m.cpu} />
          <Bar label="MEM" val={m.mem} />
          <Bar label="DISK" val={m.disk} />
          <div className="row gap-10 mono fs-xs t-muted wrap">
            <span>{m.load}</span>
            <span>{m.netUp} {m.netDown}</span>
          </div>
          <ProcTable procs={m.procs ?? []} fold={5} compact />
        </>
      )}
      <div className="link-more" onClick={() => go("monitor")}>全部主机 →</div>
    </div>
  );
}
