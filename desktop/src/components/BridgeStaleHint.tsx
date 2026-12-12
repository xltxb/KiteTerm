import { AlertTriangle } from "lucide-react";
import { ipc } from "@/ipc";
import { useBridgeStaleStore } from "@/stores/bridgeStale";

/** 外部命令可能仍在运行 (#83):确认终端已空闲后,外部工具与 AI 才能继续往这个会话注入命令 */
export function BridgeStaleHint({ sessionId }: { sessionId: string }) {
  const stale = useBridgeStaleStore((s) => !!s.stale[sessionId]);
  const clear = useBridgeStaleStore((s) => s.clear);
  if (!stale) return null;
  return (
    <div className="error-hint bridge-stale-hint" role="status">
      <AlertTriangle size={13} />
      <span className="grow ellipsis">外部工具的命令可能仍在运行</span>
      <span
        className="clickable t-accent"
        title="确认命令已结束、回到了提示符"
        onClick={() => {
          void ipc.agentReset(sessionId).catch(() => {});
          clear(sessionId);
        }}
      >
        终端已空闲
      </span>
      <span className="clickable t-faint" onClick={() => clear(sessionId)}>
        忽略
      </span>
    </div>
  );
}
