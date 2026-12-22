import { useEffect, useState } from "react";
import { Check, Plus, X } from "lucide-react";
import { Button, TextInput } from "@/components/ui";
import { ipc } from "@/ipc";
import { useNodeWardenStore } from "@/stores/nodewarden";
import { useDataStore } from "@/stores/data";
import type { Host, VaultItem } from "@/types";

/** 认证方式下拉里代表「NodeWarden 条目」的值(与密钥 id 不会冲突) */
const VAULT = "__nodewarden__";
const KIND_LABEL: Record<VaultItem["kind"], string> = { login: "登录", sshKey: "SSH 密钥" };

/** 新建 / 编辑主机 */
export function HostModal({ edit, onClose }: { edit?: Host; onClose: () => void }) {
  const { groups, keys, saveHost, createGroup } = useDataStore();
  const [form, setForm] = useState(
    edit
      ? { name: edit.name, addr: edit.addr, port: String(edit.port), user: edit.user, groupId: edit.groupId, keyId: edit.keyId ?? "", tags: edit.tags.join(", ") }
      : { name: "", addr: "", port: "22", user: "root", groupId: groups[0]?.id ?? "", keyId: keys[0]?.id ?? "", tags: "" },
  );
  const set = (k: string, v: string) => setForm((f) => ({ ...f, [k]: v }));
  // 团队主机不允许绑定 NodeWarden 条目
  const personal = !edit?.space || edit.space === "personal";
  const [vaultItemId, setVaultItemId] = useState<string | null>(edit?.vaultItemId ?? null);
  const [auth, setAuth] = useState(personal && edit?.vaultItemId ? VAULT : form.keyId);
  const useVault = auth === VAULT;
  const valid = form.name.trim() && form.addr.trim() && (!useVault || vaultItemId);
  const nwUnlocked = useNodeWardenStore((s) => s.status.unlocked);

  const chooseAuth = (v: string) => {
    setAuth(v);
    if (v === VAULT) {
      if (!useNodeWardenStore.getState().status.unlocked) useNodeWardenStore.getState().openUnlock();
    } else {
      set("keyId", v);
    }
  };

  // 内联新建分组:创建后直接选中,避免为了建组中断填写流程
  const [creatingGroup, setCreatingGroup] = useState<string | null>(null);
  const addGroup = async () => {
    const name = (creatingGroup ?? "").trim();
    if (!name) return;
    const g = await createGroup(name);
    set("groupId", g.id);
    setCreatingGroup(null);
  };

  return (
    <div className="modal-overlay" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <h3 className="modal-title">{edit ? "编辑主机" : "新建主机"}</h3>
        <div className="form-grid">
          <TextInput label="名称" placeholder="prod-web-03" value={form.name} onChange={(e) => set("name", e.target.value)} />
          <TextInput label="用户" placeholder="root" value={form.user} onChange={(e) => set("user", e.target.value)} />
          <TextInput label="地址" placeholder="10.24.0.33" value={form.addr} onChange={(e) => set("addr", e.target.value)} />
          <TextInput label="端口" placeholder="22" value={form.port} onChange={(e) => set("port", e.target.value)} />
          <div>
            <label className="input-label">分组</label>
            {creatingGroup === null ? (
              <div className="row gap-6">
                <select className="input grow" value={form.groupId} onChange={(e) => set("groupId", e.target.value)}>
                  {groups.map((g) => <option key={g.id} value={g.id}>{g.name}</option>)}
                </select>
                <div onClick={() => setCreatingGroup("")} title="新建分组" className="icon-btn">
                  <Plus size={15} />
                </div>
              </div>
            ) : (
              <div className="row gap-6">
                <input
                  className="input grow"
                  autoFocus
                  placeholder="新分组名称"
                  value={creatingGroup}
                  onChange={(e) => setCreatingGroup(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void addGroup();
                    if (e.key === "Escape") setCreatingGroup(null);
                  }}
                />
                <div onClick={() => void addGroup()} className="icon-btn" data-tone="accent">
                  <Check size={15} />
                </div>
                <div onClick={() => setCreatingGroup(null)} className="icon-btn">
                  <X size={15} />
                </div>
              </div>
            )}
          </div>
          <div>
            <label className="input-label">认证密钥</label>
            <select className="input w-full" value={auth} onChange={(e) => chooseAuth(e.target.value)}>
              {keys.map((k) => <option key={k.id} value={k.id}>{k.name}</option>)}
              <option value="">(密码认证)</option>
              {personal && <option value={VAULT}>NodeWarden 条目</option>}
            </select>
          </div>
        </div>
        {useVault && (
          <div className="mt-12">
            <VaultItemPicker unlocked={nwUnlocked} value={vaultItemId} onChange={setVaultItemId} />
          </div>
        )}
        <div className="mt-12">
          <TextInput label="标签(逗号分隔)" placeholder="nginx, node" value={form.tags} onChange={(e) => set("tags", e.target.value)} />
        </div>
        <div className="modal-actions">
          <Button variant="ghost" onClick={onClose}>取消</Button>
          <Button
            variant="primary"
            disabled={!valid}
            onClick={async () => {
              await saveHost({
                id: edit?.id,
                name: form.name.trim(),
                addr: form.addr.trim(),
                port: Number(form.port) || 22,
                user: form.user.trim() || "root",
                groupId: form.groupId,
                // 条目与密钥互斥:选条目时清空密钥,反之清空条目(团队主机不发送条目字段)
                keyId: useVault ? null : form.keyId || null,
                ...(personal ? { vaultItemId: useVault ? vaultItemId : null } : {}),
                tags: form.tags.split(",").map((t) => t.trim()).filter(Boolean),
              });
              onClose();
            }}
          >
            {edit ? "保存" : "创建"}
          </Button>
        </div>
      </div>
    </div>
  );
}

/** NodeWarden 条目选择:解锁后搜索(去抖 250ms),选中即绑定 */
function VaultItemPicker({ unlocked, value, onChange }: { unlocked: boolean; value: string | null; onChange: (id: string) => void }) {
  const [query, setQuery] = useState("");
  const [items, setItems] = useState<VaultItem[]>([]);
  const [bound, setBound] = useState<VaultItem | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!unlocked) return;
    let alive = true;
    const t = setTimeout(() => {
      ipc.nodewardenListItems(query.trim()).then(
        (r) => { if (alive) { setItems(r); setError(null); } },
        (e) => { if (alive) setError(String(e)); },
      );
    }, 250);
    return () => { alive = false; clearTimeout(t); };
  }, [unlocked, query]);

  // 已绑定条目的名称:解锁后按 id 查一次
  useEffect(() => {
    if (!unlocked || !value) { setBound(null); return; }
    if (bound?.id === value) return;
    const hit = items.find((i) => i.id === value);
    if (hit) { setBound(hit); return; }
    let alive = true;
    ipc.nodewardenListItems("").then((r) => { if (alive) setBound(r.find((i) => i.id === value) ?? null); }, () => {});
    return () => { alive = false; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [unlocked, value]);

  if (!unlocked) {
    return (
      <div className="row gap-8 fs-sm t-muted">
        <span className="grow">{value ? "已绑定条目(解锁后显示名称)" : "NodeWarden 已上锁,解锁后可选择条目"}</span>
        <Button variant="outline" onClick={() => useNodeWardenStore.getState().openUnlock()}>解锁</Button>
      </div>
    );
  }

  return (
    <div>
      <label className="input-label">NodeWarden 条目</label>
      {value && (
        <div className="fs-sm t-muted mb-8">已绑定:<span className="t-strong">{bound ? bound.name : "(条目不存在或已删除)"}</span></div>
      )}
      <TextInput placeholder="搜索条目…" className="w-full" value={query} onChange={(e) => setQuery(e.target.value)} />
      {error && <div className="fs-sm t-danger mt-8">{error}</div>}
      <div className="card mt-8 nw-items">
        {items.length === 0 && <div className="list-row fs-sm t-faint">没有匹配的条目</div>}
        {items.map((it) => (
          <div
            key={it.id}
            className="list-row hoverable clickable"
            data-active={it.id === value ? "true" : "false"}
            onClick={() => { onChange(it.id); setBound(it); }}
          >
            <span className="grow t-strong">{it.name}</span>
            <span className="fs-sm t-faint">{KIND_LABEL[it.kind]}</span>
            {it.username && <span className="fs-sm t-muted mono">{it.username}</span>}
            {it.id === value && <Check size={14} />}
          </div>
        ))}
      </div>
    </div>
  );
}
