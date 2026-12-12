/** 配对弹窗 (#79) 与读屏许可弹窗 (#81) 的状态,与 React 解耦以便测试。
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

/** 读屏许可弹窗 (#81) */
export interface ConsentPrompt {
  id: string;
  clientName: string;
  sessionId: string;
  hostName: string;
}

export interface PromptView<P> {
  prompt: P | null;
  /** 弹窗非正常消失时给用户的说明 */
  notice: string | null;
}

export const NOTICE_CLOSED = "配对请求已取消或超时";
export const NOTICE_EXPIRED = "配对请求已失效,请在命令行重新运行 kite pair";
export const NOTICE_CONSENT_CLOSED = "读屏请求已取消或超时";
export const NOTICE_CONSENT_EXPIRED = "读屏请求已失效,没有读取屏幕";

export type PairView = PromptView<PairPrompt>;

export function createPairPrompts(respond: (id: string, approve: boolean) => Promise<boolean>) {
  return createPrompts<PairPrompt>(respond, NOTICE_CLOSED, NOTICE_EXPIRED);
}

export function createConsentPrompts(respond: (id: string, allow: boolean) => Promise<boolean>) {
  return createPrompts<ConsentPrompt>(respond, NOTICE_CONSENT_CLOSED, NOTICE_CONSENT_EXPIRED);
}

function createPrompts<P extends { id: string }>(
  respond: (id: string, approve: boolean) => Promise<boolean>,
  closedNotice: string,
  expiredNotice: string,
) {
  let view: PromptView<P> = { prompt: null, notice: null };
  let busy: string | null = null;
  const subs = new Set<() => void>();
  const set = (v: PromptView<P>) => {
    view = v;
    subs.forEach((cb) => cb());
  };

  return {
    view: () => view,
    request(p: P) {
      busy = null;
      set({ prompt: p, notice: null });
    },
    closed(id: string) {
      if (view.prompt?.id !== id) return;
      set({ prompt: null, notice: closedNotice });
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
      set({ prompt: null, notice: ok ? null : expiredNotice });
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
export type ConsentPrompts = ReturnType<typeof createConsentPrompts>;
