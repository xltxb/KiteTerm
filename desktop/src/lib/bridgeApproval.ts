/** 外部工具命令的审批弹窗状态 (#83),与 React 解耦以便测试。
 *
 *  - 多个审批排队,一次只弹一个;排队中的数量显示在角标上。
 *  - 命令原文由后端保存,这里只回 审批 id + 批准 / 拒绝。
 *  - 破坏性命令批准要点两次(与 AI 分步执行的批准卡片同一套 `isRisky`);拒绝一次即可。
 *  - 后端主动关闭(超时、客户端断开):当前弹窗给出说明,排队中的悄悄移除。 */
import { isRisky } from "./riskyCommand.ts";

export interface ApprovalPrompt {
  id: string;
  /** 配对时登记的名称 */
  clientName: string;
  sessionId: string;
  hostName: string;
  user: string;
  addr: string;
  command: string;
  /** 只读判定给出的需批准原因 */
  why: string;
  /** 客户端附带的说明(不可信) */
  clientReason: string | null;
  timeoutSec: number;
}

export interface ApprovalView {
  prompt: ApprovalPrompt | null;
  /** 当前之外还在排队的数量 */
  queued: number;
  notice: string | null;
  risky: boolean;
  /** 破坏性命令已点过一次批准,等第二次确认 */
  armed: boolean;
}

export const NOTICE_APPROVAL_CLOSED = "命令请求已取消或超时,没有执行";
export const NOTICE_APPROVAL_EXPIRED = "命令请求已失效,没有执行";

export function createApprovals(
  respond: (id: string, approve: boolean) => Promise<boolean>,
  now: () => number = Date.now,
) {
  let queue: { p: ApprovalPrompt; at: number }[] = [];
  let notice: string | null = null;
  let armed = false;
  let busy: string | null = null;
  let view: ApprovalView = build();
  const subs = new Set<() => void>();

  function build(): ApprovalView {
    const p = queue[0]?.p ?? null;
    return { prompt: p, queued: Math.max(0, queue.length - 1), notice, risky: !!p && isRisky(p.command), armed };
  }
  function changed() {
    view = build();
    subs.forEach((cb) => cb());
  }
  function shift(n: string | null) {
    queue = queue.slice(1);
    armed = false;
    busy = null;
    notice = n;
  }

  return {
    view: () => view,
    request(p: ApprovalPrompt) {
      queue = [...queue, { p, at: now() }];
      if (queue.length === 1) notice = null;
      changed();
    },
    closed(id: string) {
      const i = queue.findIndex((q) => q.p.id === id);
      if (i < 0) return;
      if (i === 0) shift(NOTICE_APPROVAL_CLOSED);
      else queue = queue.filter((q) => q.p.id !== id);
      changed();
    },
    /** 当前弹窗还剩多少秒自动拒绝 */
    remaining(): number {
      const q = queue[0];
      if (!q) return 0;
      return Math.max(0, Math.ceil((q.at + q.p.timeoutSec * 1000 - now()) / 1000));
    },
    async respond(approve: boolean) {
      const p = queue[0]?.p;
      if (!p || busy === p.id) return;
      if (approve && isRisky(p.command) && !armed) {
        armed = true;
        changed();
        return;
      }
      busy = p.id;
      let ok = false;
      try {
        ok = await respond(p.id, approve);
      } catch {
        ok = false;
      }
      // 等待期间后端已关闭这个审批
      if (queue[0]?.p.id !== p.id) return;
      shift(ok ? null : NOTICE_APPROVAL_EXPIRED);
      changed();
    },
    dismissNotice() {
      if (notice) {
        notice = null;
        changed();
      }
    },
    subscribe(cb: () => void) {
      subs.add(cb);
      return () => {
        subs.delete(cb);
      };
    },
  };
}

export type Approvals = ReturnType<typeof createApprovals>;
