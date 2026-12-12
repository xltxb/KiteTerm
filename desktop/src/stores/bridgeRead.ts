import { create } from "zustand";

/** 外部工具刚读过屏幕的会话 (#81):标签上短暂显示一个提示 */
const SHOW_MS = 2000;
const timers = new Map<string, ReturnType<typeof setTimeout>>();

interface BridgeReadState {
  reading: Record<string, true>;
  flash: (sessionId: string) => void;
}

export const useBridgeReadStore = create<BridgeReadState>((set) => ({
  reading: {},
  flash: (id) => {
    clearTimeout(timers.get(id));
    set((s) => ({ reading: { ...s.reading, [id]: true } }));
    timers.set(
      id,
      setTimeout(() => {
        timers.delete(id);
        set((s) => {
          const { [id]: _, ...rest } = s.reading;
          return { reading: rest };
        });
      }, SHOW_MS),
    );
  },
}));
