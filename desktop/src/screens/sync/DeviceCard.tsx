import { useState } from "react";
import { Laptop, Monitor, Pencil, Smartphone, Tablet } from "lucide-react";
import { Badge, Button, TextInput } from "@/components/ui";
import { showError } from "@/lib/dialog";
import { useSyncStore } from "@/stores/sync";

function deviceIcon(kind: string) {
  if (kind === "phone") return <Smartphone size={15} />;
  if (kind === "tablet") return <Tablet size={15} />;
  if (kind === "desktop") return <Monitor size={15} />;
  return <Laptop size={15} />;
}

/** 已注册设备列表:本机会额外打上标记 */
export function DeviceCard() {
  const status = useSyncStore((s) => s.status);
  const renameDevice = useSyncStore((s) => s.renameDevice);
  const [editing, setEditing] = useState<string | null>(null);

  const save = async () => {
    if (editing === null) return;
    try {
      await renameDevice(editing);
      setEditing(null);
    } catch (e) {
      await showError(String(e));
    }
  };

  return (
    <div className="card pad-band mb-16">
      {status.devices.length === 0 && (
        <div className="fs-sm t-faint py-16">暂无已注册设备。</div>
      )}
      {status.devices.map((d) => (
        <div key={d.id} className="settings-row">
          <div className="icon-chip md" data-tone="neutral">
            {deviceIcon(d.kind)}
          </div>
          <div className="grow lh-snug">
            {d.current && editing !== null ? (
              <TextInput
                value={editing}
                autoFocus
                maxLength={40}
                placeholder="留空则用主机名"
                onChange={(e) => setEditing(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void save();
                  if (e.key === "Escape") setEditing(null);
                }}
              />
            ) : (
              <div className="w-semi fs-md t-strong">{d.name}</div>
            )}
            <div className="fs-xs t-faint">{d.current ? `本机 · ${d.lastSeenAt}` : d.lastSeenAt}</div>
          </div>
          {d.current && editing !== null && (
            <Button size="sm" onClick={() => void save()}>保存</Button>
          )}
          {d.current && editing === null && (
            <button className="icon-btn" title="重命名本机" aria-label="重命名本机" onClick={() => setEditing(d.name)}>
              <Pencil size={13} />
            </button>
          )}
          {d.current && <Badge color="accent">本机</Badge>}
        </div>
      ))}
    </div>
  );
}
