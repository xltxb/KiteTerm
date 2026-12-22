import { useMemo, useState } from "react";
import { Folders, SquareTerminal } from "lucide-react";
import { Badge, Button, ScreenHeader, TextInput } from "@/components/ui";
import { ipc } from "@/ipc";
import { GroupsModal } from "@/screens/hosts/GroupsModal";
import { HostModal } from "@/screens/hosts/HostModal";
import { HostRow } from "@/screens/hosts/HostRow";
import { PasswordModal } from "@/screens/hosts/PasswordModal";
import { useDataStore } from "@/stores/data";
import { useSessionStore } from "@/stores/session";
import { useUiStore } from "@/stores/ui";
import type { Host } from "@/types";
import { SpaceBadge, SpaceFilter } from "@/components/SpaceControls";
import { useTeamsStore } from "@/stores/teams";
import { filterBySpace, groupBySpace, PERSONAL } from "@/lib/spaces";
import { confirmAction, showError } from "@/lib/dialog";
import { nodewardenErrorKind } from "@/lib/nodewarden";
import { useNodeWardenStore } from "@/stores/nodewarden";

export function HostsScreen() {
  const { groups, hosts, deleteHost } = useDataStore();
  const keys = useDataStore((s) => s.keys);
  const open = useSessionStore((s) => s.open);
  const openLocal = useSessionStore((s) => s.openLocal);
  const go = useUiStore((s) => s.go);
  const [query, setQuery] = useState("");
  const [showNew, setShowNew] = useState(false);
  const [showGroups, setShowGroups] = useState(false);
  const [editHost, setEditHost] = useState<Host | null>(null);
  const [connecting, setConnecting] = useState<string | null>(null);

  const { teams, groups: teamGroups, filter: spaceFilter } = useTeamsStore();
  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    const bySpace = filterBySpace(hosts, spaceFilter);
    if (!q) return bySpace;
    return bySpace.filter((h) => (h.name + " " + h.addr + " " + h.user + " " + h.tags.join(" ")).toLowerCase().includes(q));
  }, [hosts, query, spaceFilter]);
  // 按空间分节,节内按分组;找不到分组的主机归入「未分组」,不能凭空消失
  const sections = useMemo(
    () =>
      groupBySpace(filtered, teams).map((sec) => {
        const gs = sec.space === PERSONAL ? groups : teamGroups.filter((g) => g.space === sec.space);
        const known = new Set(gs.map((g) => g.id));
        const buckets = gs.map((g) => ({ id: g.id, name: g.name, hosts: sec.items.filter((h) => h.groupId === g.id) }));
        const orphans = sec.items.filter((h) => !known.has(h.groupId));
        if (orphans.length) buckets.push({ id: `${sec.space}:none`, name: "未分组", hosts: orphans });
        return { ...sec, buckets: buckets.filter((b) => b.hosts.length > 0) };
      }),
    [filtered, teams, groups, teamGroups],
  );
  const showSections = sections.length > 1 || sections.some((s) => s.space !== PERSONAL);

  const keyName = (id: string | null) => keys.find((k) => k.id === id)?.name ?? "密码认证";

  const [pwHost, setPwHost] = useState<Host | null>(null);
  const [pwError, setPwError] = useState<string | null>(null);

  const connect = async (h: Host, password?: string) => {
    setConnecting(h.id);
    try {
      await open(h.id, password);
      setPwHost(null);
      setPwError(null);
      go("terminal");
    } catch (err) {
      const msg = String(err);
      if (msg.includes("PASSWORD_REQUIRED")) {
        setPwHost(h);
        setPwError(null);
      } else if (nodewardenErrorKind(msg) === "locked" || nodewardenErrorKind(msg) === "notConfigured") {
        // 绑定了 NodeWarden 条目:解锁(未配置时直接走登录)成功后重试同一次连接。
        // 对话框开着时行上不转圈(finally 也会清,这里先清以免等待期间闪烁)
        setConnecting(null);
        const login = nodewardenErrorKind(msg) === "notConfigured";
        useNodeWardenStore.getState().openUnlock(() => void connect(h, password), { login });
      } else if (msg.includes("HOSTKEY_CHANGED")) {
        const detail = msg.replace(/^.*HOSTKEY_CHANGED:\s*/, "");
        if (await confirmAction(detail + "\n\n信任新指纹并重试连接?", "主机指纹已变更")) {
          await ipc.trustHostKey(h.id);
          setConnecting(null);
          return connect(h, password);
        }
      } else if (password !== undefined) {
        setPwError(msg);
      } else {
        void showError(msg, "连接失败");
      }
    } finally {
      setConnecting(null);
    }
  };

  return (
    <div className="screen vscroll">
      <div className="screen-inner wide">
        <ScreenHeader eyebrow="HOSTS" title="主机" count={String(hosts.length)} screen="hosts">
          <SpaceFilter />
          <TextInput className="search" placeholder="搜索主机、标签…" value={query} onChange={(e) => setQuery(e.target.value)} />
          <Button variant="outline" className="desk-only" onClick={() => setShowGroups(true)}>
            <Folders size={14} />管理分组
          </Button>
          <Button variant="outline" className="desk-only" onClick={() => { go("terminal"); void openLocal(); }}>
            <SquareTerminal size={14} />本地终端
          </Button>
          <Button variant="primary" className="desk-only" onClick={() => setShowNew(true)}>新建主机</Button>
        </ScreenHeader>

        {sections.map((sec) => (
          <div key={sec.space}>
            {showSections && (
              <div className="row gap-8 fs-md w-bold t-strong mb-10">
                {sec.label}
                <SpaceBadge space={sec.space} />
              </div>
            )}
        {sec.buckets.map((g) => {
          const ghosts = g.hosts;
          return (
            <div key={g.id} className="mb-20">
              <div className="fs-sm w-bold t-muted tracking-wide mb-8">{g.name}</div>
              <div className="card clip">
                {ghosts.map((h) => (
                  <HostRow
                    key={h.id}
                    host={h}
                    keyName={h.vaultItemId ? "NodeWarden 条目" : keyName(h.keyId)}
                    connecting={connecting === h.id}
                    onConnect={() => void connect(h)}
                    onEdit={() => setEditHost(h)}
                    onDelete={async () => { if (await confirmAction(`删除主机 ${h.name}?`, "删除主机")) await deleteHost(h.id); }}
                  />
                ))}
              </div>
            </div>
          );
        })}
          </div>
        ))}

        {filtered.length === 0 && (
          <div className="card empty-state boxed fs-md t-faint">
            没有匹配的主机 {query && <Badge color="neutral" className="ml-6">{query}</Badge>}
          </div>
        )}
      </div>
      {showNew && <HostModal onClose={() => setShowNew(false)} />}
      {showGroups && <GroupsModal onClose={() => setShowGroups(false)} />}
      {editHost && <HostModal edit={editHost} onClose={() => setEditHost(null)} />}
      {pwHost && (
        <PasswordModal
          host={pwHost}
          error={pwError}
          busy={connecting === pwHost.id}
          onSubmit={(pw) => void connect(pwHost, pw)}
          onClose={() => { setPwHost(null); setPwError(null); }}
        />
      )}
    </div>
  );
}
