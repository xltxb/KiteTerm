import { useEffect, useMemo } from "react";
import { ScreenHeader } from "@/components/ui";
import { Bar, ProcTable } from "@/components/monitor";
import { useMonitorStore } from "@/stores/monitor";
import { useSessionStore } from "@/stores/session";
import { useUiStore } from "@/stores/ui";
import { overviewOrder } from "@/lib/mobileView";

export function MonitorScreen() {
  const { samples, load } = useMonitorStore();
  const compact = useUiStore((s) => s.widthTier === "compact");
  const currentHostId = useSessionStore((s) => s.sessions.find((x) => x.id === s.activeId)?.hostId ?? null);
  // 手机上当前会话的主机排第一并标「当前」,进程只列前 5 (#111)
  const ordered = useMemo(() => overviewOrder(samples, compact ? currentHostId : null), [samples, compact, currentHostId]);

  useEffect(() => { void load(); }, [load]);

  return (
    <div className="screen vscroll">
      <div className="screen-inner wide">
        <ScreenHeader eyebrow="MONITORING" title="服务器监控" screen="monitor">
          <span className="fs-sm t-faint desk-only">每 5s 刷新 · 经 SSH 采集,无需装 agent</span>
        </ScreenHeader>

        {samples.length === 0 && (
          <div className="card empty-state fs-md" style={{ padding: "36px 20px" }}>
            暂无监控数据 — 连接主机后自动开始采集。
          </div>
        )}

        <div className="grid-2">
          {ordered.map((m) => (
            <div key={m.hostId} className="card hover-card col gap-12 pad-card">
              <div className="row gap-10">
                <span className={m.online ? "dot-lg dot-ok" : "dot-lg dot-danger"} />
                <span className="grow mono w-semi fs-md t-strong ellipsis">{m.hostName}</span>
                {compact && m.hostId === currentHostId && <span className="tag-pill">当前</span>}
                <span className="mono fs-xs t-faint">{m.uptime}</span>
              </div>
              <Bar label="CPU" val={m.cpu} />
              <Bar label="MEM" val={m.mem} />
              <Bar label="DISK" val={m.disk} />
              <div className="row gap-14 mono fs-xs t-muted">
                <span>{m.load}</span>
                <span>{m.netUp} {m.netDown}</span>
              </div>
              {m.online && (compact ? <ProcTable procs={m.procs ?? []} fold={5} compact /> : <ProcTable procs={m.procs ?? []} />)}
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
