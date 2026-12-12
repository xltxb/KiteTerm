import { useCallback, useEffect, useState } from "react";
import { ipc } from "@/ipc";
import { Badge, Button, Switch } from "@/components/ui";
import { confirmAction } from "@/lib/dialog";
import type { BridgeClient, BridgeStatus } from "@/types";

function when(iso: string | null): string {
  if (!iso) return "从未使用";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

/** 设置 → 外部工具 (#79):本机接口总开关(默认关)、已配对的工具与撤销 */
export function BridgeSection() {
  const [status, setStatus] = useState<BridgeStatus | null>(null);
  const [clients, setClients] = useState<BridgeClient[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      const [s, c] = await Promise.all([ipc.bridgeStatus(), ipc.bridgeClients()]);
      setStatus(s);
      setClients(c);
    } catch (e) {
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
    return ipc.onBridgeClientsChanged(() => void refresh());
  }, [refresh]);

  const toggle = async (on: boolean) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      setStatus(await ipc.bridgeSetEnabled(on));
      setClients(await ipc.bridgeClients());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const revoke = async (c: BridgeClient) => {
    if (!(await confirmAction(`撤销「${c.name}」后它会立即断开,需要重新运行 kite pair 才能再用。`, "撤销访问"))) return;
    await ipc.bridgeRevoke(c.id);
    void refresh();
  };

  const revokeAll = async () => {
    if (!(await confirmAction("撤销全部已配对的工具?它们会立即断开。", "撤销全部"))) return;
    await ipc.bridgeRevokeAll();
    void refresh();
  };

  return (
    <div className="card pad-band mb-16">
      <div className="settings-section-title">外部工具</div>
      <div className="settings-row">
        <div className="grow lh-snug">
          <div className="w-semi fs-md t-strong">允许本机工具访问</div>
          <div className="fs-sm t-faint">
            让 Claude Code、Codex 等通过 kite 命令行使用 KiteTerm 里的主机与会话;每个工具需先运行 kite pair,并在弹窗里确认
          </div>
        </div>
        <Switch on={!!status?.enabled} onChange={(on) => void toggle(on)} />
      </div>
      {status?.enabled && (
        <div className="fs-sm lh-snug py-6">
          {status.blocked ? (
            <span className="t-danger">管理员已关闭外部工具访问,本机接口暂停监听;重新开放后会自动恢复</span>
          ) : status.listening ? (
            <span className="t-muted">
              正在监听 <span className="mono">{status.endpoint}</span>
            </span>
          ) : (
            <span className="t-danger">{status.error ?? "未在监听"}</span>
          )}
        </div>
      )}
      {error && <div className="alert alert-danger mt-8">{error}</div>}

      {clients.length > 0 && (
        <>
          <div className="row mt-12">
            <span className="grow fs-sm t-faint">已配对的工具</span>
            <span className="fs-sm t-danger clickable" onClick={() => void revokeAll()}>
              撤销全部
            </span>
          </div>
          {clients.map((c) => (
            <div key={c.id} className="settings-row">
              <div className="grow lh-snug">
                <div className="row gap-8 w-semi fs-md t-strong">
                  {c.name}
                  {c.online && (
                    <Badge color="success" dot>
                      在线
                    </Badge>
                  )}
                </div>
                <div className="fs-sm t-faint">
                  配对于 {when(c.createdAt)} · 最后使用 {when(c.lastUsedAt)}
                </div>
              </div>
              <Button variant="ghost" onClick={() => void revoke(c)}>
                撤销
              </Button>
            </div>
          ))}
        </>
      )}
    </div>
  );
}
