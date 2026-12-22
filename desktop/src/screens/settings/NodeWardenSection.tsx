import { useEffect, useState } from "react";
import { Badge, Button } from "@/components/ui";
import { ipc } from "@/ipc";
import { confirmAction, showError } from "@/lib/dialog";
import { useNodeWardenStore } from "@/stores/nodewarden";

/** 设置 → NodeWarden:登录 / 解锁 / 立即上锁 / 退出登录 */
export function NodeWardenSection() {
  const status = useNodeWardenStore((s) => s.status);
  const refresh = useNodeWardenStore((s) => s.refresh);
  const openUnlock = useNodeWardenStore((s) => s.openUnlock);
  const [busy, setBusy] = useState(false);

  useEffect(() => { void refresh(); }, [refresh]);

  const run = async (fn: () => Promise<void>, title: string) => {
    setBusy(true);
    try {
      await fn();
    } catch (err) {
      void showError(String(err), title);
    } finally {
      await refresh();
      setBusy(false);
    }
  };

  const logout = async () => {
    if (!(await confirmAction("退出后会清除本机保存的 NodeWarden 登录信息,已绑定条目的主机需重新登录后才能连接。", "退出登录"))) return;
    await run(() => ipc.nodewardenLogout(), "退出登录失败");
  };

  return (
    <div className="card pad-band mb-16">
      <div className="settings-section-title">NodeWarden</div>
      {!status.configured ? (
        <div className="settings-row">
          <div className="grow lh-snug">
            <div className="w-semi fs-md t-strong">凭据保险库</div>
            <div className="fs-sm t-faint">登录 NodeWarden 后,主机可绑定保险库中的账号密码或 SSH 私钥,连接时实时读取</div>
          </div>
          <Button variant="primary" onClick={() => openUnlock()}>登录</Button>
        </div>
      ) : (
        <>
          <div className="settings-row">
            <div className="grow lh-snug">
              <div className="w-semi fs-md t-strong row gap-8">
                {status.email}
                <Badge color={status.unlocked ? "success" : "warning"} dot>{status.unlocked ? "已解锁" : "已上锁"}</Badge>
              </div>
              <div className="fs-sm t-faint mono">{status.serverUrl}</div>
            </div>
            {status.unlocked ? (
              <Button variant="outline" loading={busy} onClick={() => void run(() => ipc.nodewardenLock(), "上锁失败")}>立即上锁</Button>
            ) : (
              <Button variant="primary" onClick={() => openUnlock()}>解锁</Button>
            )}
          </div>
          <div className="settings-row">
            <div className="grow lh-snug">
              <div className="w-semi fs-md t-strong">退出登录</div>
              <div className="fs-sm t-faint">清除本机的 NodeWarden 登录信息</div>
            </div>
            <Button variant="danger" disabled={busy} onClick={() => void logout()}>退出登录</Button>
          </div>
        </>
      )}
    </div>
  );
}
