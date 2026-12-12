import { useEffect, useMemo, useSyncExternalStore } from "react";
import { Eye } from "lucide-react";
import { ipc } from "@/ipc";
import { createConsentPrompts } from "@/lib/bridgePair";
import { handleScreenRequest } from "@/lib/bridgeScreen";
import { handleIdleRequest } from "@/lib/bridgeIdle";
import { getTerminal, idleProbe } from "@/stores/session";
import { useBridgeReadStore } from "@/stores/bridgeRead";
import { Button } from "@/components/ui";

/** 外部工具读屏 (#81):应答读屏请求,并弹出「每个会话首次读屏」的许可确认。挂在应用根部。 */
export function BridgeScreenDialog() {
  const prompts = useMemo(() => createConsentPrompts((id, allow) => ipc.bridgeScreenConsentRespond(id, allow)), []);
  const view = useSyncExternalStore(prompts.subscribe, prompts.view);

  useEffect(() => {
    const a = ipc.onBridgeScreenRequest((r) =>
      void handleScreenRequest(r, getTerminal, ipc.bridgeScreenReply.bind(ipc), useBridgeReadStore.getState().flash),
    );
    const d = ipc.onBridgeIdleCheck((r) => void handleIdleRequest(r, idleProbe, ipc.bridgeIdleReply.bind(ipc)));
    const b = ipc.onBridgeScreenConsent((p) => prompts.request(p));
    const c = ipc.onBridgeScreenConsentClosed((id) => prompts.closed(id));
    return () => {
      a();
      b();
      c();
      d();
    };
  }, [prompts]);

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
      <div className="modal md" role="dialog" aria-label="读屏请求">
        <h3 className="modal-title row gap-8">
          <Eye size={17} />
          读屏请求
        </h3>
        <div className="col gap-12 fs-md lh-snug">
          <div className="w-semi t-strong">
            「{p.clientName}」请求读取 {p.hostName} 的终端屏幕
          </div>
          <div className="fs-sm t-muted">
            允许后,它在这个会话关闭或断开前读屏不再询问。
            <b className="t-strong">屏幕与回滚里的内容(包括你之前查看过的文件)会交给该工具及其 AI 服务商。</b>
            私钥块与常见令牌会尽量隐藏,但不能保证。
          </div>
          <div className="fs-sm t-faint mono">会话 {p.sessionId}</div>
        </div>
        <div className="modal-actions">
          <Button variant="ghost" onClick={() => void prompts.respond(false)}>拒绝</Button>
          <Button variant="primary" onClick={() => void prompts.respond(true)}>允许</Button>
        </div>
      </div>
    </div>
  );
}
