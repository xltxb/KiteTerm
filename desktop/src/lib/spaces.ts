/** 团队空间在界面上的纯逻辑 (#102):列表筛选、徽标、只读判定、移动归属提示。
 *  空间标识与后端一致:`personal` 或 `team:{tid}`。 */

export const PERSONAL = "personal";

export interface TeamRow {
  tid: string;
  name: string;
  role: "admin" | "member" | "readonly";
  ver: number;
  /** pending_key:等待管理员确认;removed:已被移出(本机数据已清理) */
  status: "active" | "pending_key" | "removed";
  exportPolicy: string;
}

export interface SpaceOption {
  value: string;
  label: string;
}

const teamSpace = (tid: string) => `team:${tid}`;

function liveTeams(teams: TeamRow[]): TeamRow[] {
  return teams.filter((t) => t.status !== "removed").sort((a, b) => a.name.localeCompare(b.name, "zh"));
}

export function teamOf(space: string | undefined, teams: TeamRow[]): TeamRow | undefined {
  if (!space?.startsWith("team:")) return undefined;
  const tid = space.slice("team:".length);
  return teams.find((t) => t.tid === tid);
}

/** 列表顶部的空间筛选:全部 / 个人 / 各团队(已移出的不列) */
export function spaceOptions(teams: TeamRow[]): SpaceOption[] {
  return [
    { value: "all", label: "全部" },
    { value: PERSONAL, label: "个人" },
    ...liveTeams(teams).map((t) => ({
      value: teamSpace(t.tid),
      label: t.status === "pending_key" ? `${t.name}(等待确认)` : t.name,
    })),
  ];
}

/** 缺 `space` 字段的条目(旧后端)当作个人 */
export function filterBySpace<T extends { space?: string }>(items: T[], filter: string): T[] {
  if (filter === "all") return items;
  return items.filter((x) => (x.space ?? PERSONAL) === filter);
}

/** 行上的团队徽标:团队名前两个字;个人为 null */
export function spaceBadge(space: string | undefined, teams: TeamRow[]): string | null {
  if (!space || space === PERSONAL) return null;
  const t = teamOf(space, teams);
  if (!t) return "团队";
  return Array.from(t.name.trim()).slice(0, 2).join("").toUpperCase();
}

/** 不可编辑的原因;可编辑为 null */
export function readonlyReason(space: string | undefined, teams: TeamRow[]): string | null {
  if (!space || space === PERSONAL) return null;
  const t = teamOf(space, teams);
  if (!t || t.status === "removed") return "已不在该团队";
  if (t.status !== "active") return "等待管理员确认";
  if (t.role === "readonly") return "只读成员";
  return null;
}

/** 可移到的空间:当前空间可写时,列出除自己外的可写空间 */
export function moveTargets(current: string | undefined, teams: TeamRow[]): SpaceOption[] {
  const cur = current ?? PERSONAL;
  if (readonlyReason(cur, teams)) return [];
  const all: SpaceOption[] = [
    { value: PERSONAL, label: "个人" },
    ...liveTeams(teams)
      .filter((t) => !readonlyReason(teamSpace(t.tid), teams))
      .map((t) => ({ value: teamSpace(t.tid), label: t.name })),
  ];
  return all.filter((o) => o.value !== cur);
}

const ENTITY_NAME: Record<string, string> = { host: "该主机", key: "该密钥", snippet: "该片段" };

/** 移动归属的确认文案 */
export function moveWarning(
  from: string | undefined,
  to: string,
  teams: TeamRow[],
  opts: { entity: "host" | "key" | "snippet"; withKey?: boolean },
): string {
  const what = ENTITY_NAME[opts.entity];
  if (to !== PERSONAL) {
    const name = teamOf(to, teams)?.name ?? "团队";
    const key = opts.entity === "key" || opts.withKey ? "(含私钥)" : "";
    return `「${name}」的全部成员(含只读成员)将能看到${what}${key}。移入后即使再移出,也无法收回已同步到他们设备上的副本。`;
  }
  const name = teamOf(from, teams)?.name ?? "团队";
  return `${what}将从「${name}」移到个人空间,团队里会删除它;但其他成员的设备上仍保留副本。`;
}

export interface SpaceSection<T> {
  space: string;
  label: string;
  items: T[];
}

/** 按空间分节:个人在前,团队按名称;空的空间不出节 */
export function groupBySpace<T extends { space?: string }>(items: T[], teams: TeamRow[]): SpaceSection<T>[] {
  const order = [PERSONAL, ...liveTeams(teams).map((t) => teamSpace(t.tid))];
  const extra = [...new Set(items.map((x) => x.space ?? PERSONAL))].filter((s) => !order.includes(s));
  return [...order, ...extra]
    .map((space) => ({
      space,
      label: space === PERSONAL ? "个人" : teamOf(space, teams)?.name ?? "团队",
      items: items.filter((x) => (x.space ?? PERSONAL) === space),
    }))
    .filter((s) => s.items.length > 0);
}
