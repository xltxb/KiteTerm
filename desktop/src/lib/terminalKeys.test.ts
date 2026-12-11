/** 终端里的复制粘贴快捷键 (#65)。
 *
 *  xterm.js 默认把 Ctrl+C / Ctrl+V 当控制字符发给远端,Windows 上就没有任何
 *  键盘方式能复制或粘贴。按 Windows Terminal 的习惯处理;macOS 走 ⌘C/⌘V 菜单,不动。 */
import { clipboardAction } from "./terminalKeys.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) { console.error("FAIL: " + msg); failed++; }
}

const key = (k: string, mods: { ctrl?: boolean; shift?: boolean; alt?: boolean; meta?: boolean } = {}, type = "keydown") => ({
  type,
  key: k,
  ctrlKey: !!mods.ctrl,
  shiftKey: !!mods.shift,
  altKey: !!mods.alt,
  metaKey: !!mods.meta,
});

// Windows / Linux
check(clipboardAction(key("c", { ctrl: true }), true, false) === "copy", "有选区时 Ctrl+C 复制");
check(clipboardAction(key("c", { ctrl: true }), false, false) === null, "无选区时 Ctrl+C 照常发中断");
check(clipboardAction(key("C", { ctrl: true, shift: true }), true, false) === "copy", "Ctrl+Shift+C 复制");
check(clipboardAction(key("C", { ctrl: true, shift: true }), false, false) === "copy",
  "无选区时 Ctrl+Shift+C 也不发给远端");
check(clipboardAction(key("v", { ctrl: true }), false, false) === "paste", "Ctrl+V 粘贴");
check(clipboardAction(key("V", { ctrl: true, shift: true }), false, false) === "paste", "Ctrl+Shift+V 粘贴");
check(clipboardAction(key("v", { ctrl: true }, "keyup"), false, false) === "paste",
  "keyup 也要拦下,否则 xterm 还会处理这次按键");
check(clipboardAction(key("x", { ctrl: true }), true, false) === null, "其他 Ctrl 组合照常");
check(clipboardAction(key("c", { ctrl: true, alt: true }), true, false) === null, "带 Alt 的不算");
check(clipboardAction(key("v"), false, false) === null, "单按 v 照常输入");
check(clipboardAction(key("с", { ctrl: true }), true, false) === null, "非拉丁字母不算(西里尔 с)");

// macOS:⌘C/⌘V 由系统菜单处理,Ctrl+C / Ctrl+V 照常是控制字符
check(clipboardAction(key("c", { ctrl: true }), true, true) === null, "macOS 上 Ctrl+C 照常发中断");
check(clipboardAction(key("v", { ctrl: true }), false, true) === null, "macOS 上 Ctrl+V 照常发 ^V");
check(clipboardAction(key("c", { meta: true }), true, true) === null, "macOS 上 ⌘C 交给系统菜单");

if (failed) {
  console.error(`terminalKeys: ${failed} 项失败`);
  process.exit(1);
}
console.log("terminalKeys: 全部通过");
