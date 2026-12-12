/** 移动端底部 Tab (#108)。设计文档「各屏保留 / 隐藏建议」:
 *  保留主机、终端、监控、片段、同步 / 团队 / 设置(归「我的」);
 *  传输、转发、证书、密钥在移动端隐藏 —— 误入时回落到主机。 */
import type { Screen } from "../types.ts";

export type MobileTab = "hosts" | "terminal" | "monitor" | "snippets" | "me";

export const MOBILE_TABS: { tab: MobileTab; label: string; screen: Screen }[] = [
  { tab: "hosts", label: "主机", screen: "hosts" },
  { tab: "terminal", label: "终端", screen: "terminal" },
  { tab: "monitor", label: "监控", screen: "monitor" },
  { tab: "snippets", label: "片段", screen: "snippets" },
  { tab: "me", label: "我的", screen: "sync" },
];

const KEPT: ReadonlySet<Screen> = new Set<Screen>(["hosts", "terminal", "monitor", "snippets", "sync", "settings", "teams"]);

/** 移动端实际显示的屏 */
export function mobileScreen(screen: Screen): Screen {
  return KEPT.has(screen) ? screen : "hosts";
}

/** 当前屏高亮哪个 Tab */
export function tabOf(screen: Screen): MobileTab {
  const s = mobileScreen(screen);
  if (s === "sync" || s === "settings" || s === "teams") return "me";
  return s as MobileTab;
}
