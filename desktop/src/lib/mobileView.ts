/** 移动端监控概览、片段一键发送、设置子集 (#111)。纯函数,便于测试。 */

interface SessionLike { id: string; state: string }

export type SnippetTarget = { kind: "send"; sessionId: string } | { kind: "connect" };

/** 片段发到哪个会话:当前会话已连接就发它,否则发第一个已连接的;都没有就去连主机。
 *  (以前只看「有没有会话」,当前会话为空或已断时会跳到终端页却什么都没发。) */
export function snippetTarget(sessions: readonly SessionLike[], activeId: string | null): SnippetTarget {
  const active = sessions.find((s) => s.id === activeId);
  if (active && active.state === "connected") return { kind: "send", sessionId: active.id };
  const first = sessions.find((s) => s.state === "connected");
  return first ? { kind: "send", sessionId: first.id } : { kind: "connect" };
}

/** 监控概览:当前会话的主机排第一,其余保持原序;不改动传入数组 */
export function overviewOrder<T extends { hostId: string }>(samples: readonly T[], currentHostId: string | null): T[] {
  const cur = samples.find((s) => s.hostId === currentHostId);
  if (!cur) return [...samples];
  return [cur, ...samples.filter((s) => s !== cur)];
}

export type BehaviorKey = "restoreSessions" | "autoReconnect" | "confirmOnQuit" | "naturalLanguageInput";
const ALL_BEHAVIORS: BehaviorKey[] = ["restoreSessions", "autoReconnect", "confirmOnQuit", "naturalLanguageInput"];

export interface SettingsSubset {
  fontFamily: boolean;
  cursorBlink: boolean;
  behaviors: BehaviorKey[];
  transfer: boolean;
  bridge: boolean;
  shortcuts: boolean;
  /** NodeWarden 凭据保险库:手机也要能登录/解锁 */
  nodewarden: boolean;
}

/** 设置页显示哪些项:手机只留主题、字号、自动重连(设计文档「MVP 范围」) */
export function settingsSubset(compact: boolean, aiOn: boolean): SettingsSubset {
  if (compact) {
    return { fontFamily: false, cursorBlink: false, behaviors: ["autoReconnect"], transfer: false, bridge: false, shortcuts: false, nodewarden: true };
  }
  return {
    fontFamily: true,
    cursorBlink: true,
    behaviors: ALL_BEHAVIORS.filter((b) => b !== "naturalLanguageInput" || aiOn),
    transfer: true,
    bridge: true,
    shortcuts: true,
    nodewarden: true,
  };
}
