import { create } from "zustand";

/** 外部命令被放弃等待(超时 / 客户端断开)、可能还在终端里运行的会话 (#83)。
 *  终端上给出「终端已空闲」入口:判断终端是否空闲只能是人,外部工具没有 reset 方法。 */
interface BridgeStaleState {
  stale: Record<string, true>;
  mark: (sessionId: string) => void;
  clear: (sessionId: string) => void;
}

export const useBridgeStaleStore = create<BridgeStaleState>((set) => ({
  stale: {},
  mark: (id) => set((s) => ({ stale: { ...s.stale, [id]: true } })),
  clear: (id) =>
    set((s) => {
      const { [id]: _, ...rest } = s.stale;
      return { stale: rest };
    }),
}));
