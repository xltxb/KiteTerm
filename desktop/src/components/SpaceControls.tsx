/** 团队空间的列表控件 (#102):空间筛选、团队徽标、移动归属。团队空间关闭或没有团队时都不显示。 */
import { useState } from "react";
import { ArrowRightLeft } from "lucide-react";
import { Button } from "@/components/ui";
import { ipc } from "@/ipc";
import { useFeature } from "@/stores/features";
import { useTeamsStore } from "@/stores/teams";
import { useDataStore } from "@/stores/data";
import { moveTargets, moveWarning, readonlyReason, spaceBadge, spaceOptions } from "@/lib/spaces";
import { showError } from "@/lib/dialog";

function useTeamsOn(): boolean {
  const on = useFeature("teamVault");
  const teams = useTeamsStore((s) => s.teams);
  return on && teams.some((t) => t.status !== "removed");
}

export function SpaceFilter() {
  const on = useTeamsOn();
  const { teams, filter, setFilter } = useTeamsStore();
  if (!on) return null;
  return (
    <select className="input" style={{ width: 140 }} value={filter} onChange={(e) => setFilter(e.target.value)} title="按空间筛选">
      {spaceOptions(teams).map((o) => (
        <option key={o.value} value={o.value}>{o.label}</option>
      ))}
    </select>
  );
}

export function SpaceBadge({ space }: { space?: string }) {
  const teams = useTeamsStore((s) => s.teams);
  const badge = spaceBadge(space, teams);
  if (!badge) return null;
  const name = teams.find((t) => `team:${t.tid}` === space)?.name ?? "团队";
  return (
    <span className="tag-pill" title={`团队:${name}`} style={{ fontWeight: 600 }}>
      {badge}
    </span>
  );
}

/** 只读空间的编辑入口置灰用:返回原因(可写为 null) */
export function useReadonly(space?: string): string | null {
  const teams = useTeamsStore((s) => s.teams);
  return readonlyReason(space, teams);
}

export function MoveSpaceButton({
  entity,
  id,
  space,
  withKey,
}: {
  entity: "host" | "key" | "snippet";
  id: string;
  space?: string;
  /** 主机引用了密钥:移入团队时提示私钥 */
  withKey?: boolean;
}) {
  const on = useTeamsOn();
  const teams = useTeamsStore((s) => s.teams);
  const reloadData = useDataStore((s) => s.load);
  const [open, setOpen] = useState(false);
  const targets = moveTargets(space, teams);
  const [target, setTarget] = useState("");
  const [busy, setBusy] = useState(false);
  if (!on || targets.length === 0) return null;
  const chosen = target || targets[0].value;
  return (
    <>
      <div className="icon-action sm" title="移动归属" onClick={(e) => { e.stopPropagation(); setOpen(true); }}>
        <ArrowRightLeft size={13} />
      </div>
      {open && (
        <div className="modal-overlay" onClick={() => setOpen(false)}>
          <div className="modal" onClick={(e) => e.stopPropagation()}>
            <h3 className="modal-title">移动归属</h3>
            <label className="input-label">移到</label>
            <select className="input w-full" value={chosen} onChange={(e) => setTarget(e.target.value)}>
              {targets.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
            </select>
            <div className="fs-sm t-body lh-normal mt-12">{moveWarning(space, chosen, teams, { entity, withKey })}</div>
            <div className="modal-actions">
              <Button variant="ghost" onClick={() => setOpen(false)}>取消</Button>
              <Button
                variant="primary"
                loading={busy}
                onClick={async () => {
                  setBusy(true);
                  try {
                    await ipc.teamMoveEntity(entity, id, chosen);
                    await reloadData();
                    setOpen(false);
                  } catch (e) {
                    await showError(String(e));
                  } finally {
                    setBusy(false);
                  }
                }}
              >
                移动
              </Button>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
