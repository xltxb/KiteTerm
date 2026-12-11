/** 终端里的复制粘贴快捷键 (#65)。
 *
 *  xterm.js 默认把 Ctrl+C / Ctrl+V 当控制字符(中断、^V)发给远端,Windows 上就没有任何
 *  键盘方式能复制或粘贴。这里按 Windows Terminal 的习惯:
 *  - Ctrl+Shift+C 复制;有选区时 Ctrl+C 也复制,没有选区时照常发中断
 *  - Ctrl+V / Ctrl+Shift+V 粘贴(vim 的列选择可改用 Ctrl+Q)
 *  macOS 的 ⌘C / ⌘V 由 Tauri 默认菜单处理,Ctrl 组合照常是控制字符。 */

export type ClipboardKeyEvent = Pick<
  KeyboardEvent,
  "type" | "key" | "ctrlKey" | "shiftKey" | "altKey" | "metaKey"
>;

/** 这次按键要当作复制 / 粘贴处理,还是照常交给终端(null) */
export function clipboardAction(
  ev: ClipboardKeyEvent,
  hasSelection: boolean,
  isMac: boolean,
): "copy" | "paste" | null {
  if (isMac || !ev.ctrlKey || ev.altKey || ev.metaKey) return null;
  const k = ev.key.toLowerCase();
  if (k === "v") return "paste";
  if (k === "c" && (ev.shiftKey || hasSelection)) return "copy";
  return null;
}
