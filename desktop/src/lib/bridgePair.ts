/** 配对弹窗的状态 (#79),与 React 解耦以便测试。
 *
 *  - 后端同一时刻只受理一个配对请求,所以只有一个弹窗;新请求直接替换。
 *  - 后端可以主动关闭(超时、命令行断开),此时给出说明而不是悄悄消失。
 *  - 一次点击只生效一次;后端说已失效时如实告诉用户。
 */

export interface PairPrompt {
  id: string;
  name: string;
  /** 展示形式,如 `482 913` */
  code: string;
  pid: number | null;
  exe: string | null;
}

export interface PairView {
  prompt: PairPrompt | null;
  /** 弹窗非正常消失时给用户的说明 */
  notice: string | null;
}

export const NOTICE_CLOSED = "配对请求已取消或超时";
export const NOTICE_EXPIRED = "配对请求已失效,请在命令行重新运行 kite pair";

export function createPairPrompts(respond: (id: string, approve: boolean) => Promise<boolean>) {
  let view: PairView = { prompt: null, notice: null };
  let busy: string | null = null;
  const subs = new Set<() => void>();
  const set = (v: PairView) => {
    view = v;
    subs.forEach((cb) => cb());
  };

  return {
    view: () => view,
    request(p: PairPrompt) {
      busy = null;
      set({ prompt: p, notice: null });
    },
    closed(id: string) {
      if (view.prompt?.id !== id) return;
      set({ prompt: null, notice: NOTICE_CLOSED });
    },
    async respond(approve: boolean) {
      const p = view.prompt;
      if (!p || busy === p.id) return;
      busy = p.id;
      let ok = false;
      try {
        ok = await respond(p.id, approve);
      } catch {
        ok = false;
      }
      // 等待期间弹窗已换成别的请求:结果只属于旧请求
      if (view.prompt?.id !== p.id) return;
      busy = null;
      set({ prompt: null, notice: ok ? null : NOTICE_EXPIRED });
    },
    dismissNotice() {
      if (view.notice) set({ ...view, notice: null });
    },
    subscribe(cb: () => void) {
      subs.add(cb);
      return () => {
        subs.delete(cb);
      };
    },
  };
}

export type PairPrompts = ReturnType<typeof createPairPrompts>;
