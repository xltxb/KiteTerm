/** 外部工具读屏请求的处理 (#81):后端发 `bridge://screen-request`,这里抽取后回传。 */
import { readScreen, type ScreenSnapshot, type TermLike } from "./readScreen.ts";

export interface ScreenRequest {
  reqId: string;
  sessionId: string;
  scrollback: number;
}

export async function handleScreenRequest(
  req: ScreenRequest,
  getTerm: (id: string) => TermLike | undefined,
  reply: (reqId: string, snapshot: ScreenSnapshot | null, error: string | null) => Promise<unknown>,
  flash: (sessionId: string) => void,
): Promise<void> {
  let snap: ScreenSnapshot | null = null;
  let error: string | null = null;
  const term = getTerm(req.sessionId);
  if (!term) {
    error = "会话的终端不存在";
  } else {
    try {
      snap = readScreen(term, req.scrollback);
      flash(req.sessionId);
    } catch (e) {
      error = `读取终端失败:${String(e)}`;
    }
  }
  try {
    await reply(req.reqId, snap, error);
  } catch {
    // 后端已超时放弃这次请求:没什么可做的
  }
}
