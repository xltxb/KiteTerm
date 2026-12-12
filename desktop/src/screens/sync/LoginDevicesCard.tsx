import { useCallback, useEffect, useState } from "react";
import { Laptop, Monitor, RefreshCw, Smartphone, Tablet } from "lucide-react";
import { Badge, Button } from "@/components/ui";
import { ipc } from "@/ipc";
import { confirmAction, showError } from "@/lib/dialog";
import { deviceErrorKind, revokePrompt, sortDevices, type PlatformDevice } from "@/lib/devices";
import { onDeviceRevoked, useSyncStore } from "@/stores/sync";

function icon(kind: string) {
  if (kind === "phone") return <Smartphone size={15} />;
  if (kind === "tablet") return <Tablet size={15} />;
  if (kind === "desktop") return <Monitor size={15} />;
  return <Laptop size={15} />;
}

type Load =
  | { state: "loading" }
  | { state: "ok"; list: PlatformDevice[] }
  | { state: "unsupported" }
  | { state: "error"; message: string };

/** 登录过本账户的设备,可远程吊销丢失的那台 (#112)。只在已登录时显示 */
export function LoginDevicesCard() {
  const account = useSyncStore((s) => s.account);
  const refreshAccount = useSyncStore((s) => s.refreshAccount);
  const [load, setLoad] = useState<Load>({ state: "loading" });
  const [busy, setBusy] = useState<string | null>(null);

  const handle = useCallback(async (e: unknown): Promise<Load | null> => {
    const kind = deviceErrorKind(e);
    if (kind === "revoked") { await onDeviceRevoked(String(e)); return null; }
    if (kind === "login") { await refreshAccount(); return null; }
    if (kind === "unsupported") return { state: "unsupported" };
    return { state: "error", message: String(e) };
  }, [refreshAccount]);

  const reload = useCallback(async () => {
    setLoad({ state: "loading" });
    try {
      setLoad({ state: "ok", list: sortDevices(await ipc.devicesList()) });
    } catch (e) {
      const next = await handle(e);
      if (next) setLoad(next);
    }
  }, [handle]);

  useEffect(() => { if (account) void reload(); }, [account, reload]);

  if (!account) return null;

  const revoke = async (d: PlatformDevice) => {
    if (!(await confirmAction(revokePrompt(d), "吊销设备"))) return;
    setBusy(d.deviceId);
    try {
      await ipc.devicesRevoke(d.deviceId);
      await reload();
    } catch (e) {
      const next = await handle(e);
      if (next?.state === "error") await showError(next.message);
      else if (next) setLoad(next);
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="card pad-band mb-16">
      <div className="settings-row">
        <div className="grow lh-snug">
          <div className="w-semi fs-md t-strong">登录的设备</div>
          <div className="fs-xs t-faint">设备丢了就在这里吊销:令牌立即作废,它下次联网时清空本地数据</div>
        </div>
        <button className="icon-btn" title="刷新" aria-label="刷新登录的设备" onClick={() => void reload()}>
          <RefreshCw size={13} />
        </button>
      </div>
      {load.state === "loading" && <div className="fs-sm t-faint py-16">正在读取…</div>}
      {load.state === "unsupported" && (
        <div className="fs-sm t-faint py-16">管理平台尚不支持远程吊销设备。</div>
      )}
      {load.state === "error" && <div className="fs-sm t-danger py-16">{load.message}</div>}
      {load.state === "ok" && load.list.length === 0 && (
        <div className="fs-sm t-faint py-16">平台没有返回任何设备。</div>
      )}
      {load.state === "ok" && load.list.map((d) => (
        <div key={d.deviceId} className="settings-row" data-device={d.deviceId}>
          <div className="icon-chip md" data-tone="neutral">{icon(d.kind)}</div>
          <div className="grow lh-snug">
            <div className="w-semi fs-md t-strong">{d.name}</div>
            <div className="fs-xs t-faint">{d.lastSeenAt ? `最近在线 ${d.lastSeenAt}` : "从未在线"}</div>
          </div>
          {d.current ? (
            <Badge color="accent">本机</Badge>
          ) : (
            <Button size="sm" variant="danger" disabled={busy !== null} onClick={() => void revoke(d)}>
              {busy === d.deviceId ? "吊销中…" : "吊销"}
            </Button>
          )}
        </div>
      ))}
    </div>
  );
}
