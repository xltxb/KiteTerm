/** 外部工具执行命令前的空闲检查与 AI 任务租约上报 (#82)。
 *
 *  后端发 `bridge://idle-check`,这里看终端是否空闲后回传:开着全屏程序、行内有半条命令,
 *  或刚按过键,都不能注入 —— 注入前的清行会吞掉用户正在敲的字。 */

/** 最后一次按键后多久才算「没在打字」 */
export const TYPING_GRACE_MS = 3000;

export interface IdleProbe {
  /** 终端处于备用屏(vim、less、top 等) */
  alternate: boolean;
  /** 提示符之后的当前输入 */
  inputLine: string;
  /** 用户在这个会话里最后一次按键的时间 */
  lastKeyAt: number | undefined;
  now: number;
}

/** 空闲返回 null,否则返回原因 */
export function idleVerdict(p: IdleProbe): string | null {
  if (p.alternate) return "终端正在运行全屏程序(vim、less、top 等)";
  if (p.inputLine.trim()) return "用户正在终端里输入命令";
  if (p.lastKeyAt !== undefined && p.now - p.lastKeyAt < TYPING_GRACE_MS) return "用户刚在终端里按过键";
  return null;
}

export interface IdleRequest {
  reqId: string;
  sessionId: string;
}

export async function handleIdleRequest(
  req: IdleRequest,
  probe: (sessionId: string) => IdleProbe | undefined,
  reply: (reqId: string, error: string | null) => Promise<unknown>,
): Promise<void> {
  let error: string | null;
  try {
    const p = probe(req.sessionId);
    error = p ? idleVerdict(p) : "会话的终端不存在";
  } catch (e) {
    error = `检查终端状态失败:${String(e)}`;
  }
  try {
    await reply(req.reqId, error);
  } catch {
    // 后端已超时放弃这次请求
  }
}

/** AI 分步任务进行中(running / waiting)占用会话;只在占用状态变化时上报 */
export function syncLeases(
  prev: Record<string, { status: string }>,
  next: Record<string, { status: string }>,
  report: (sessionId: string, on: boolean) => void,
): void {
  const busy = (t?: { status: string }) => !!t && t.status !== "ended";
  for (const id of new Set([...Object.keys(prev), ...Object.keys(next)])) {
    const a = busy(prev[id]);
    const b = busy(next[id]);
    if (a !== b) report(id, b);
  }
}
