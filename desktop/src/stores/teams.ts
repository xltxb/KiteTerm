import { create } from "zustand";
import { ipc } from "@/ipc";
import type { TeamRow } from "@/lib/spaces";
import type { HostGroup } from "@/types";

interface TeamsState {
  teams: TeamRow[];
  /** 各团队空间的分组 */
  groups: (HostGroup & { space: string })[];
  /** 上次团队同步的错误 [tid, 错误] */
  errors: [string, string][];
  /** 列表筛选:all / personal / team:{tid},主机、密钥、片段三个列表共用 */
  filter: string;
  setFilter: (f: string) => void;
  load: () => Promise<void>;
}

export const useTeamsStore = create<TeamsState>((set, get) => ({
  teams: [],
  groups: [],
  errors: [],
  filter: "all",
  setFilter: (filter) => set({ filter }),
  load: async () => {
    try {
      const [teams, errors, groups] = await Promise.all([ipc.teamList(), ipc.teamSyncErrors(), ipc.teamGroups()]);
      // 当前筛选的团队已不在(被移出):退回全部
      const f = get().filter;
      const alive = f === "all" || f === "personal" || teams.some((t) => `team:${t.tid}` === f && t.status !== "removed");
      set({ teams, errors, groups, filter: alive ? f : "all" });
    } catch {
      // 后端暂不可用:保持现状
    }
  },
}));
