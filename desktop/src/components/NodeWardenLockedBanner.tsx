import { Lock } from "lucide-react";
import { Button } from "@/components/ui";
import { useNodeWardenStore } from "@/stores/nodewarden";

/** 保险库上锁导致后台连接(自动重连、端口转发)静默失败时的顶部提示 */
export function NodeWardenLockedBanner() {
  const pending = useNodeWardenStore((s) => s.pending);
  const openUnlock = useNodeWardenStore((s) => s.openUnlock);
  if (pending <= 0) return null;
  return (
    <div className="alert alert-warning nw-banner">
      <Lock size={14} />
      <span className="grow">NodeWarden 已上锁,{pending} 个连接在等待</span>
      <Button size="sm" variant="primary" onClick={() => openUnlock()}>解锁</Button>
    </div>
  );
}
