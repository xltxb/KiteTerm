/** AI 命令栏该把命令写进哪个会话。
 *
 *  只认打开命令栏时绑定的那个会话:命令是按它的终端输出生成的,用户中途切到别的
 *  标签页时,命令不能跟着写进别的主机。绑定的会话已关闭就不写 (#31)。 */
export function commandTarget(boundId: string | null, liveIds: string[]): string | null {
  return boundId !== null && liveIds.includes(boundId) ? boundId : null;
}
