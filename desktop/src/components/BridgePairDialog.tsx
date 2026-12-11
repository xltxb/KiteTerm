import { useEffect, useMemo, useSyncExternalStore } from "react";
import { Plug } from "lucide-react";
import { ipc } from "@/ipc";
import { createPairPrompts } from "@/lib/bridgePair";
import { Button } from "@/components/ui";

/** 本机工具(kite 命令行 / MCP)的配对确认弹窗 (#79)。挂在应用根部,任何界面下都能弹出。 */
export function BridgePairDialog() {
  const prompts = useMemo(() => createPairPrompts((id, approve) => ipc.bridgePairRespond(id, approve)), []);
  const view = useSyncExternalStore(prompts.subscribe, prompts.view);

  useEffect(() => {
    const a = ipc.onBridgePairRequest((p) => prompts.request(p));
    const b = ipc.onBridgePairClosed((id) => prompts.closed(id));
    return () => {
      a();
      b();
    };
  }, [prompts]);

  // 提示几秒后自动消失
  useEffect(() => {
    if (!view.notice) return;
    const t = setTimeout(() => prompts.dismissNotice(), 4000);
    return () => clearTimeout(t);
  }, [view.notice, prompts]);

  const p = view.prompt;
  if (!p) {
    return view.notice ? (
      <div className="bridge-notice alert alert-warning" onClick={() => prompts.dismissNotice()}>
        {view.notice}
      </div>
    ) : null;
  }
  return (
    <div className="modal-overlay">
      <div className="modal md" role="dialog" aria-label="配对请求">
        <h3 className="modal-title row gap-8">
          <Plug size={17} />
          配对请求
        </h3>
        <div className="col gap-12 fs-md lh-snug">
          {/* 名称是对方自报的,原样显示(不能套用标题的大写样式) */}
          <div className="w-semi t-strong">「{p.name}」请求访问 KiteTerm</div>
          <div>
            <div className="fs-sm t-faint">比对码</div>
            <div className="bridge-code mono">{p.code}</div>
            <div className="fs-sm t-muted">请确认与命令行里显示的一致;不一致或不是你发起的,请拒绝。</div>
          </div>
          {(p.exe || p.pid != null) && (
            <div className="fs-sm t-faint mono ellipsis" title={p.exe ?? undefined}>
              请求进程:{p.exe ?? "未知"}
              {p.pid != null && ` (pid ${p.pid})`}
            </div>
          )}
          <div className="fs-sm t-muted">
            允许后,它可以查看主机列表与已连接的会话,并通过 KiteTerm 执行操作;非只读命令每次都会在这里请你批准。
            <b className="t-strong">屏幕内容与命令输出会交给该工具及其 AI 服务商。</b>
          </div>
        </div>
        <div className="modal-actions">
          <Button variant="ghost" onClick={() => void prompts.respond(false)}>拒绝</Button>
          <Button variant="primary" onClick={() => void prompts.respond(true)}>允许</Button>
        </div>
      </div>
    </div>
  );
}
