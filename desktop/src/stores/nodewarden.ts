import { create } from "zustand";
import { ipc } from "@/ipc";
import type { NodeWardenStatus } from "@/types";
import { mergeDialog, type NodeWardenDialogState } from "@/lib/nodewarden";

/** 解锁/登录对话框状态;见 NodeWardenDialogState */
export type NodeWardenDialog = NodeWardenDialogState | null;

interface NodeWardenState {
  status: NodeWardenStatus;
  /** 因保险库锁定而静默失败的后台连接数(顶部提示用) */
  pending: number;
  dialog: NodeWardenDialog;
  wired: boolean;
  refresh: () => Promise<void>;
  /** 打开解锁(未配置或 opts.login 时为登录);对话框已开时回调排队,成功后全部执行 */
  openUnlock: (onDone?: () => void, opts?: { login?: boolean }) => void;
  closeDialog: () => void;
  wire: () => void;
}

export const useNodeWardenStore = create<NodeWardenState>((set, get) => ({
  status: { configured: false, unlocked: false },
  pending: 0,
  dialog: null,
  wired: false,

  refresh: async () => {
    try {
      set({ status: await ipc.nodewardenStatus() });
    } catch {
      /* 查询失败保持原状态 */
    }
  },

  // 已配置则解锁,否则走登录
  openUnlock: (onDone, opts) => {
    const mode = opts?.login || !get().status.configured ? "login" : "unlock";
    set({ dialog: mergeDialog(get().dialog, mode, onDone) });
  },

  closeDialog: () => set({ dialog: null }),

  // 订阅后端事件,只接一次
  wire: () => {
    if (get().wired) return;
    set({ wired: true });
    ipc.onNodewardenPending((count) => set({ pending: count }));
    ipc.onNodewardenLocked(() => { void get().refresh(); });
    ipc.onNodewardenUnlocked(() => { set({ pending: 0 }); void get().refresh(); });
    void get().refresh();
  },
}));
