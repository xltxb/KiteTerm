import { useEffect, useState } from "react";
import { AlertTriangle, Copy, RefreshCw, ShieldAlert, UserMinus, Users } from "lucide-react";
import { Badge, Button, ScreenHeader, TextInput } from "@/components/ui";
import { ipc } from "@/ipc";
import type { TeamRole } from "@/ipc/api";
import { useFeature } from "@/stores/features";
import { useTeamsStore } from "@/stores/teams";
import { useSyncStore } from "@/stores/sync";
import { confirmAction, showError } from "@/lib/dialog";
import type { TeamRow } from "@/lib/spaces";
import type { IdentityInfo, TeamMember } from "@/types";

const ROLE_LABEL: Record<string, string> = { admin: "管理员", member: "成员", readonly: "只读", pending: "待确认" };
const ROLES: TeamRole[] = ["member", "readonly", "admin"];

function NameModal({
  title, label, placeholder, action, onSubmit, onClose,
}: {
  title: string; label: string; placeholder: string; action: string;
  onSubmit: (v: string) => Promise<void>; onClose: () => void;
}) {
  const [v, setV] = useState("");
  const [busy, setBusy] = useState(false);
  return (
    <div className="modal-overlay" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <h3 className="modal-title">{title}</h3>
        <TextInput label={label} placeholder={placeholder} value={v} onChange={(e) => setV(e.target.value)} autoFocus />
        <div className="modal-actions">
          <Button variant="ghost" onClick={onClose}>取消</Button>
          <Button
            variant="primary"
            loading={busy}
            disabled={!v.trim()}
            onClick={async () => {
              setBusy(true);
              try {
                await onSubmit(v.trim());
                onClose();
              } catch (e) {
                await showError(String(e));
              } finally {
                setBusy(false);
              }
            }}
          >
            {action}
          </Button>
        </div>
      </div>
    </div>
  );
}

function InviteCard({ team }: { team: TeamRow }) {
  const [role, setRole] = useState<TeamRole>("member");
  const [link, setLink] = useState("");
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  return (
    <div className="card pad-card mt-12">
      <div className="fs-sm t-strong w-semi">邀请成员</div>
      <div className="row gap-8 mt-8">
        <select className="input" style={{ width: 120 }} value={role} onChange={(e) => setRole(e.target.value as TeamRole)}>
          {ROLES.map((r) => <option key={r} value={r}>{ROLE_LABEL[r]}</option>)}
        </select>
        <Button
          variant="secondary"
          loading={busy}
          onClick={async () => {
            setBusy(true);
            try {
              setLink(await ipc.teamInvite(team.tid, role));
              setCopied(false);
            } catch (e) {
              await showError(String(e));
            } finally {
              setBusy(false);
            }
          }}
        >
          生成邀请链接
        </Button>
      </div>
      {link && (
        <>
          <div className="row gap-8 mt-8">
            <div className="mono fs-xs grow ellipsis bg-sunken bd-subtle r-md p-10" title={link}>{link}</div>
            <div
              className="icon-action"
              title="复制"
              onClick={async () => {
                await navigator.clipboard.writeText(link);
                setCopied(true);
              }}
            >
              <Copy size={14} />
            </div>
          </div>
          <div className="fs-xs t-faint mt-4">{copied ? "已复制 ✓ " : ""}有效期 7 天,最多 10 人使用。</div>
        </>
      )}
      <div className="fs-xs t-faint mt-8 lh-normal">
        链接里带着邀请密钥:请通过聊天工具直接发给对方,不要经邮件转发。对方加入后,你下次同步时会自动为其开通。
      </div>
    </div>
  );
}

function MembersCard({ team, me }: { team: TeamRow; me: string | null }) {
  const [members, setMembers] = useState<TeamMember[] | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState("");
  const [confirmRole, setConfirmRole] = useState<Record<string, TeamRole>>({});
  const isAdmin = team.role === "admin";
  const load = async () => {
    setError("");
    try {
      setMembers(await ipc.teamRoster(team.tid));
    } catch (e) {
      setError(String(e));
    }
  };
  useEffect(() => {
    setMembers(null);
    void load();
  }, [team.tid, team.ver]);

  const act = async (uid: string, f: () => Promise<void>) => {
    setBusy(uid);
    try {
      await f();
      await load();
      await useTeamsStore.getState().load();
    } catch (e) {
      await showError(String(e));
    } finally {
      setBusy("");
    }
  };

  return (
    <div className="card pad-card mt-12">
      <div className="row gap-8">
        <span className="fs-sm t-strong w-semi grow">成员{members ? ` · ${members.filter((m) => !m.pending).length}` : ""}</span>
        <div className="icon-action sm" title="刷新" onClick={() => void load()}><RefreshCw size={13} /></div>
      </div>
      {error && <div className="fs-sm t-danger mt-8">{error}</div>}
      {!members && !error && <div className="fs-sm t-faint mt-8">读取中…</div>}
      {members?.map((m) => (
        <div key={m.uid} className="row gap-8 mt-10 member-row" style={{ alignItems: "center", borderTop: "1px solid var(--border-subtle)", paddingTop: 10 }}>
          <div className="grow lh-normal">
            <div className="row gap-6">
              <span className="mono fs-sm t-strong">{m.uid}{m.uid === me ? "(我)" : ""}</span>
              <Badge color={m.pending ? "warning" : m.role === "admin" ? "accent" : "neutral"}>{ROLE_LABEL[m.role]}</Badge>
              {m.fpChanged && (
                <Badge color="danger"><ShieldAlert size={11} /> 指纹已变化</Badge>
              )}
            </div>
            {(m.pending || m.fpChanged) && m.safetyCode && (
              <div className="mono fs-xs t-faint mt-4" style={{ wordSpacing: "0.3em" }}>安全码 {m.safetyCode}</div>
            )}
            {m.fpChanged && (
              <div className="fs-xs t-danger mt-4">
                平台上此人的身份密钥与之前记录的不一致(对方重置了身份,或平台被篡改)。核对前不会给新公钥封装团队密钥,也不能轮换。
              </div>
            )}
            {m.pending && (
              <div className="fs-xs t-faint mt-4">
                {m.hasProof ? "已凭邀请链接申请,你下次同步时自动开通。" : "没有邀请证明:请当面或电话核对上面的安全码后再确认。"}
              </div>
            )}
          </div>
          {isAdmin && m.pending && !m.hasProof && (
            <>
              <select
                className="input"
                style={{ width: 96 }}
                value={confirmRole[m.uid] ?? "member"}
                onChange={(e) => setConfirmRole({ ...confirmRole, [m.uid]: e.target.value as TeamRole })}
              >
                {ROLES.map((r) => <option key={r} value={r}>{ROLE_LABEL[r]}</option>)}
              </select>
              <Button
                variant="secondary"
                loading={busy === m.uid}
                onClick={async () => {
                  if (!(await confirmAction(`确认已核对 ${m.uid} 的安全码,并为其开通团队?`, "确认成员"))) return;
                  await act(m.uid, () => ipc.teamConfirmMember(team.tid, m.uid, confirmRole[m.uid] ?? "member"));
                }}
              >
                核对后确认
              </Button>
            </>
          )}
          {isAdmin && !m.pending && m.uid !== me && (
            <div
              className="icon-action sm"
              title="移除成员"
              onClick={async () => {
                const ok = await confirmAction(
                  `移除 ${m.uid}?移除后会轮换团队密钥,对方拿不到之后的数据;但对方设备上已同步的主机、密钥无法收回,` +
                    "其用过的 SSH 私钥应视为泄露,请在目标服务器上更换。",
                  "移除成员",
                );
                if (ok) await act(m.uid, () => ipc.teamRemoveMember(team.tid, m.uid));
              }}
            >
              {busy === m.uid ? <RefreshCw size={13} className="spin" /> : <UserMinus size={13} />}
            </div>
          )}
        </div>
      ))}
    </div>
  );
}

function TeamDetail({ team, me, myCode }: { team: TeamRow; me: string | null; myCode: string }) {
  const errors = useTeamsStore((s) => s.errors).filter(([tid]) => tid === team.tid);
  if (team.status === "removed") {
    return (
      <div className="card pad-card">
        <div className="fs-sm t-body lh-normal">你已不在「{team.name}」。本机的团队数据已清理。</div>
      </div>
    );
  }
  return (
    <div>
      <div className="card pad-card row gap-16">
        <div className="grow">
          <div className="fs-md t-strong w-bold">{team.name}</div>
          <div className="fs-xs t-faint mt-4">
            我的角色:{ROLE_LABEL[team.role]} · 密钥版本 {team.ver || "—"}
          </div>
        </div>
        {team.status === "pending_key" && <Badge color="warning" dot>等待管理员确认</Badge>}
      </div>
      {errors.map(([, e]) => (
        <div key={e} className="card pad-card mt-12 row gap-8 t-danger fs-sm"><AlertTriangle size={14} /> 上次同步失败:{e}</div>
      ))}
      {team.status === "pending_key" ? (
        <div className="card pad-card mt-12 fs-sm t-body lh-normal">
          加入申请已提交,需要团队管理员在线同步一次为你开通。管理员若要求核对,请把你的安全码告诉他:
          <div className="mono fs-sm mt-8" style={{ wordSpacing: "0.4em" }}>{myCode || "(完成一次同步后显示)"}</div>
        </div>
      ) : (
        <>
          <MembersCard team={team} me={me} />
          {team.role === "admin" && <InviteCard team={team} />}
        </>
      )}
    </div>
  );
}

export function TeamsScreen() {
  const on = useFeature("teamVault");
  const { teams, errors, load } = useTeamsStore();
  const lastSync = useSyncStore((s) => s.status.lastSyncAt);
  const [selected, setSelected] = useState<string | null>(null);
  const [modal, setModal] = useState<"create" | "join" | null>(null);
  const [me, setMe] = useState<string | null>(null);
  const [identity, setIdentity] = useState<IdentityInfo | null>(null);

  useEffect(() => {
    void load();
    ipc.accountCurrent().then((a) => setMe(a?.id ?? null)).catch(() => setMe(null));
    ipc.identityInfo().then(setIdentity).catch(() => setIdentity(null));
  }, [lastSync]);

  const visible = teams.filter((t) => t.status !== "removed" || t.tid === selected);
  const current = visible.find((t) => t.tid === selected) ?? visible[0];
  const general = errors.filter(([tid]) => !tid);

  return (
    <div className="screen vscroll">
      <div className="screen-inner wide">
        <ScreenHeader eyebrow="TEAMS" title="团队" count={visible.length ? String(visible.length) : undefined} screen="teams">
          {on && (
            <>
              <Button variant="ghost" onClick={() => setModal("join")}>加入团队</Button>
              <Button variant="primary" onClick={() => setModal("create")}>新建团队</Button>
            </>
          )}
        </ScreenHeader>

        {!on && <div className="card empty-state boxed fs-md">管理员尚未开启团队空间</div>}
        {on && !identity && (
          <div className="card pad-card fs-sm t-body mb-12">还没有身份密钥:先在「同步」页设好主密码并完成一次同步。</div>
        )}
        {general.map(([, e]) => (
          <div key={e} className="card pad-card mb-12 row gap-8 t-danger fs-sm"><AlertTriangle size={14} /> 团队同步失败:{e}</div>
        ))}

        {on && visible.length === 0 && (
          <div className="card empty-state boxed fs-md col gap-8">
            <Users size={22} />
            <div>还没有团队。新建一个,或打开管理员发给你的邀请链接加入。</div>
            <div className="fs-xs t-faint">团队里的主机、密钥、片段用团队密钥端到端加密,平台看不到内容。</div>
          </div>
        )}

        {on && visible.length > 0 && current && (
          <div className="row gap-16 teams-layout" style={{ alignItems: "flex-start" }}>
            <div className="col gap-8 teams-list" style={{ width: 220, flexShrink: 0 }}>
              {visible.map((t) => (
                <div
                  key={t.tid}
                  className="card hover-card pad-card"
                  data-active={t.tid === current.tid}
                  style={t.tid === current.tid ? { borderColor: "var(--accent)" } : undefined}
                  onClick={() => setSelected(t.tid)}
                >
                  <div className="fs-sm t-strong w-semi ellipsis">{t.name}</div>
                  <div className="fs-xs t-faint mt-4">
                    {t.status === "pending_key" ? "等待确认" : t.status === "removed" ? "已移出" : ROLE_LABEL[t.role]}
                  </div>
                </div>
              ))}
            </div>
            <div className="grow">
              <TeamDetail team={current} me={me} myCode={identity?.safetyCode ?? ""} />
            </div>
          </div>
        )}
      </div>
      {modal === "create" && (
        <NameModal
          title="新建团队"
          label="团队名称"
          placeholder="运维组"
          action="创建"
          onClose={() => setModal(null)}
          onSubmit={async (name) => {
            const t = await ipc.teamCreate(name);
            await load();
            setSelected(t.tid);
          }}
        />
      )}
      {modal === "join" && (
        <NameModal
          title="加入团队"
          label="邀请链接"
          placeholder="kiteterm://join?team=…"
          action="加入"
          onClose={() => setModal(null)}
          onSubmit={async (link) => {
            const t = await ipc.teamJoin(link);
            await load();
            setSelected(t.tid);
          }}
        />
      )}
    </div>
  );
}
