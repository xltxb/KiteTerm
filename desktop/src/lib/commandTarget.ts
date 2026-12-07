/** AI 命令栏该把命令写进哪个会话。
 *
 *  只认打开命令栏时绑定的那个会话:命令是按它的终端输出生成的,用户中途切到别的
 *  标签页时,命令不能跟着写进别的主机。绑定的会话已关闭就不写 (#31)。 */
export function commandTarget(boundId: string | null, liveIds: string[]): string | null {
  return boundId !== null && liveIds.includes(boundId) ? boundId : null;
}

/** 从终端白话打开的命令栏的 React key。
 *
 *  命令栏打开时绑定会话(见上)。它开着的时候白话换成了另一个会话的,或同一会话又
 *  敲了一句新的,必须换一个新实例:沿用旧实例会把命令写进旧会话、或还显示上一句生成的
 *  命令 (#41)。用 JSON 拼接,会话 id 与白话里有什么字符都不会撞车。 */
export function commandBarKey(p: { sessionId: string; text: string }): string {
  return JSON.stringify([p.sessionId, p.text]);
}
