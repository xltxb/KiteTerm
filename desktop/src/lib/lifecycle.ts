/** 移动端连接生命周期 (#110)。纯函数,便于测试。 */

interface SessionLike { id: string; state: string; kind: string }

/** 回前台 / 网络恢复时要「立即重连」的会话:只催正在退避等待(connecting)的 SSH 会话。
 *  已连接的不动 —— 连接可能其实还活着,强行重连会杀掉远端正在跑的程序;
 *  已放弃(disconnected)的后台任务已经结束,催不动。 */
export function reconnectTargets(sessions: readonly SessionLike[]): string[] {
  return sessions.filter((s) => s.kind === "ssh" && s.state === "connecting").map((s) => s.id);
}

/** 是否盖上隐私遮罩:手机上切后台或失焦(进多任务切换器)时遮住终端与主机列表,
 *  免得系统截取的后台快照里留下屏幕内容。桌面不遮。 */
export function shouldMask(compact: boolean, visibility: DocumentVisibilityState | string, focused: boolean): boolean {
  return compact && (visibility === "hidden" || !focused);
}
