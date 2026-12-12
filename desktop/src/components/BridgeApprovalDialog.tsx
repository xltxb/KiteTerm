import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { ShieldAlert } from "lucide-react";
import { ipc } from "@/ipc";
import { createApprovals } from "@/lib/bridgeApproval";
import { useBridgeStaleStore } from "@/stores/bridgeStale";
import { Badge, Button } from "@/components/ui";

/** 外部工具请求执行命令 (#83):应用级审批弹窗,用户此时可能在任何屏幕。挂在应用根部。
 *  命令原文由后端保存;这里只回 审批 id + 批准 / 拒绝。 */
export function BridgeApprovalDialog() {
  const approvals = useMemo(() => createApprovals((id, ok) => ipc.bridgeApprovalRespond(id, ok)), []);
  const view = useSyncExternalStore(approvals.subscribe, approvals.view);
  const [, tick] = useState(0);

  useEffect(() => {
    const a = ipc.onBridgeApprovalRequest((p) => approvals.request(p));
    const b = ipc.onBridgeApprovalClosed((id) => approvals.closed(id));
    const c = ipc.onBridgeTerminalStale((sid) => useBridgeStaleStore.getState().mark(sid));
    return () => {
      a();
      b();
      c();
    };
  }, [approvals]);

  // 倒计时每秒刷新
  useEffect(() => {
    if (!view.prompt) return;
    const t = setInterval(() => tick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [view.prompt]);

  useEffect(() => {
    if (!view.notice) return;
    const t = setTimeout(() => approvals.dismissNotice(), 4000);
    return () => clearTimeout(t);
  }, [view.notice, approvals]);

  const p = view.prompt;
  if (!p) {
    return view.notice ? (
      <div className="bridge-notice alert alert-warning" onClick={() => approvals.dismissNotice()}>
        {view.notice}
      </div>
    ) : null;
  }
  return (
    <div className="modal-overlay">
      <div className="modal md" role="dialog" aria-label="外部工具请求执行命令">
        <h3 className="modal-title row gap-8">
          <ShieldAlert size={17} />
          <span className="grow">外部工具请求执行命令</span>
          {view.queued > 0 && <Badge color="warning">还有 {view.queued} 个请求</Badge>}
        </h3>
        <div className="col gap-10 fs-md lh-snug">
          <div className="fs-sm">
            <span className="t-faint">来自:</span>
            <b className="t-strong">{p.clientName}</b>
            <span className="t-faint">(配对时登记的名称)</span>
          </div>
          <div className="fs-sm">
            <span className="t-faint">主机:</span>
            <b className="t-strong">{p.hostName}</b>
            <span className="mono t-muted">
              {" "}
              {p.user}@{p.addr}
            </span>
          </div>
          {/* 命令原文在最显眼处,等宽;用户批准时眼睛必须落在命令上 */}
          <pre className="agent-cmd">{p.command}</pre>
          <div className="fs-sm t-muted">需要批准:{p.why}</div>
          {p.clientReason && (
            <div className="fs-sm t-muted">
              客户端说明(由 {p.clientName} 提供,未经核实):「{p.clientReason}」
            </div>
          )}
          {view.risky && <div className="fs-sm t-danger">这条命令有破坏性,请确认后再执行。</div>}
          <div className="fs-sm t-faint">
            将在该会话的终端里执行,输出会返回给 {p.clientName}。{approvals.remaining()} 秒后自动拒绝。
          </div>
        </div>
        <div className="modal-actions">
          <Button variant="ghost" onClick={() => void approvals.respond(false)}>
            拒绝
          </Button>
          <Button variant={view.risky ? "danger" : "primary"} onClick={() => void approvals.respond(true)}>
            {view.risky && view.armed ? "确认执行?" : "批准执行"}
          </Button>
        </div>
      </div>
    </div>
  );
}
