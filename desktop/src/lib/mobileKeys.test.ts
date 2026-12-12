/** 移动端终端按键栏 (#109):按键序列、Ctrl / Alt 粘滞、字号缩放。 */
import {
  KEY_BAR_PAGES,
  NO_MODS,
  applyMods,
  keySeq,
  pinchFontSize,
  tapMod,
  holdMod,
  type Mods,
} from "./mobileKeys.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) {
    console.error("FAIL: " + msg);
    failed++;
  }
}
const eq = (a: unknown, b: unknown, msg: string) => check(JSON.stringify(a) === JSON.stringify(b), `${msg}:得到 ${JSON.stringify(a)}`);

// ---- 1. 按键栏布局(设计文档「终端交互」) ----
eq(KEY_BAR_PAGES[0], ["Esc", "Tab", "Ctrl", "Alt", "↑", "↓", "←", "→", "|", "/", "-", "~", "Home", "End", "PgUp", "PgDn"], "第一页");
eq(KEY_BAR_PAGES[1], ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"], "第二页 F1–F12");

// ---- 2. 按键序列 ----
eq(keySeq("Esc"), "\x1b", "Esc");
eq(keySeq("Tab"), "\t", "Tab");
eq(keySeq("|"), "|", "普通字符原样");
eq(keySeq("↑"), "\x1b[A", "方向键(普通模式)");
eq(keySeq("←"), "\x1b[D", "左");
eq(keySeq("↑", NO_MODS, true), "\x1bOA", "应用光标模式下方向键用 SS3(vim / less 里)");
eq(keySeq("Home"), "\x1b[H", "Home");
eq(keySeq("End"), "\x1b[F", "End");
eq(keySeq("PgUp"), "\x1b[5~", "PgUp");
eq(keySeq("PgDn"), "\x1b[6~", "PgDn");
eq(keySeq("F1"), "\x1bOP", "F1");
eq(keySeq("F4"), "\x1bOS", "F4");
eq(keySeq("F5"), "\x1b[15~", "F5");
eq(keySeq("F10"), "\x1b[21~", "F10");
eq(keySeq("F11"), "\x1b[23~", "F11(跳过 22)");
eq(keySeq("F12"), "\x1b[24~", "F12");
eq(keySeq("Ctrl"), "", "修饰键本身不发送");

const ctrl: Mods = { ctrl: "once", alt: "off" };
const alt: Mods = { ctrl: "off", alt: "once" };
eq(keySeq("↑", ctrl), "\x1b[1;5A", "Ctrl+↑");
eq(keySeq("→", alt), "\x1b[1;3C", "Alt+→");
eq(keySeq("↓", { ctrl: "once", alt: "locked" }), "\x1b[1;7B", "Ctrl+Alt+↓");
eq(keySeq("↑", ctrl, true), "\x1b[1;5A", "带修饰的方向键不用 SS3");
eq(keySeq("Esc", ctrl), "\x1b", "Esc 不受 Ctrl 影响");

// ---- 3. 粘滞状态机:点一次对下一个键生效,长按锁定 ----
eq(tapMod(NO_MODS, "ctrl"), { ctrl: "once", alt: "off" }, "点 Ctrl:粘滞一次");
eq(tapMod(ctrl, "ctrl"), NO_MODS, "再点一次取消");
eq(holdMod(NO_MODS, "ctrl"), { ctrl: "locked", alt: "off" }, "长按锁定");
eq(tapMod({ ctrl: "locked", alt: "off" }, "ctrl"), NO_MODS, "锁定时点一下解除");
eq(tapMod(ctrl, "alt"), { ctrl: "once", alt: "once" }, "Ctrl 与 Alt 互不影响");

// ---- 4. 修饰作用在软键盘输入上 ----
{
  const r = applyMods("c", ctrl);
  eq(r.data, "\x03", "Ctrl 粘滞时软键盘 c → ^C");
  eq(r.mods, NO_MODS, "用掉一次后恢复");
}
eq(applyMods("C", ctrl).data, "\x03", "大写也映射(自动大写的输入法)");
eq(applyMods("d", ctrl).data, "\x04", "^D");
eq(applyMods("[", ctrl).data, "\x1b", "^[ = Esc");
eq(applyMods(" ", ctrl).data, "\x00", "^Space = NUL");
eq(applyMods("?", ctrl).data, "\x7f", "^? = DEL");
{
  const r = applyMods("c", { ctrl: "locked", alt: "off" });
  eq(r.data, "\x03", "锁定时同样映射");
  eq(r.mods, { ctrl: "locked", alt: "off" }, "锁定不因使用而解除");
}
eq(applyMods("b", alt).data, "\x1bb", "Alt 前缀 ESC(readline 的 Alt+B)");
eq(applyMods("x", { ctrl: "once", alt: "once" }).data, "\x1b\x18", "Ctrl+Alt+x");
{
  const r = applyMods("ls -la", ctrl);
  eq(r.data, "ls -la", "整词提交(输入法联想 / 粘贴)不改写");
  eq(r.mods, ctrl, "也不消耗粘滞");
}
eq(applyMods("c", NO_MODS).data, "c", "无修饰原样");
eq(applyMods("中", ctrl).data, "中", "非 ASCII 不映射");
eq(applyMods("中", ctrl).mods, ctrl, "非 ASCII 不消耗粘滞");

// ---- 5. 双指缩放字号:8~24 ----
eq(pinchFontSize(13, 1), 13, "比例 1 不变");
eq(pinchFontSize(13, 1.5), 20, "放大取整");
eq(pinchFontSize(13, 0.5), 8, "缩小到下限 8(6.5 → 8)");
eq(pinchFontSize(20, 3), 24, "上限 24");
eq(pinchFontSize(13, Number.NaN), 13, "异常比例不变");

if (failed) {
  console.error(`mobileKeys: ${failed} 项失败`);
  process.exit(1);
}
console.log("mobileKeys: 全部通过");
