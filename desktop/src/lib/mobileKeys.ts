/** 移动端终端按键栏 (#109)。纯函数,便于在 node 里测。
 *
 *  - 按键栏贴在软键盘上沿,按键直接映射为终端序列写入会话,不经过输入法
 *  - Ctrl / Alt 粘滞:点一次对下一个键生效,长按锁定,锁定时再点解除
 *  - 粘滞时软键盘打出的单个 ASCII 字符按修饰改写(c → ^C);整词提交(联想、粘贴)不动 */

export type ModState = "off" | "once" | "locked";
export interface Mods {
  ctrl: ModState;
  alt: ModState;
}
export const NO_MODS: Mods = { ctrl: "off", alt: "off" };

export const KEY_BAR_PAGES: string[][] = [
  ["Esc", "Tab", "Ctrl", "Alt", "↑", "↓", "←", "→", "|", "/", "-", "~", "Home", "End", "PgUp", "PgDn"],
  ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"],
];

const ARROW: Record<string, string> = { "↑": "A", "↓": "B", "→": "C", "←": "D" };
const TILDE: Record<string, number> = {
  PgUp: 5, PgDn: 6, F5: 15, F6: 17, F7: 18, F8: 19, F9: 20, F10: 21, F11: 23, F12: 24,
};
const SS3_F: Record<string, string> = { F1: "P", F2: "Q", F3: "R", F4: "S" };

/** xterm 的修饰参数:1 + Shift(1) + Alt(2) + Ctrl(4) */
function modParam(m: Mods): number {
  return 1 + (m.alt !== "off" ? 2 : 0) + (m.ctrl !== "off" ? 4 : 0);
}

/** 按键栏某个键要写入终端的序列。`appCursor`:远端开了应用光标模式(vim、less 里) */
export function keySeq(key: string, mods: Mods = NO_MODS, appCursor = false): string {
  const p = modParam(mods);
  if (key === "Ctrl" || key === "Alt") return "";
  if (key === "Esc") return "\x1b";
  if (key === "Tab") return "\t";
  if (ARROW[key]) {
    if (p > 1) return `\x1b[1;${p}${ARROW[key]}`;
    return (appCursor ? "\x1bO" : "\x1b[") + ARROW[key];
  }
  if (key === "Home") return p > 1 ? `\x1b[1;${p}H` : "\x1b[H";
  if (key === "End") return p > 1 ? `\x1b[1;${p}F` : "\x1b[F";
  if (SS3_F[key]) return p > 1 ? `\x1b[1;${p}${SS3_F[key]}` : `\x1bO${SS3_F[key]}`;
  if (TILDE[key] !== undefined) return p > 1 ? `\x1b[${TILDE[key]};${p}~` : `\x1b[${TILDE[key]}~`;
  return applyMods(key, mods).data;
}

export function tapMod(m: Mods, which: keyof Mods): Mods {
  return { ...m, [which]: m[which] === "off" ? "once" : "off" };
}

export function holdMod(m: Mods, which: keyof Mods): Mods {
  return { ...m, [which]: "locked" };
}

function ctrlChar(ch: string): string | null {
  if (ch === " ") return "\x00";
  if (ch === "?") return "\x7f";
  const c = ch.toUpperCase().charCodeAt(0);
  // @ A–Z [ \ ] ^ _ → 0x00–0x1f
  if (c >= 0x40 && c <= 0x5f) return String.fromCharCode(c & 0x1f);
  return null;
}

/** 软键盘输入经过粘滞修饰后的结果,以及用掉一次后的修饰状态 */
export function applyMods(data: string, m: Mods): { data: string; mods: Mods } {
  if (m.ctrl === "off" && m.alt === "off") return { data, mods: m };
  // 只改写单个可打印 ASCII 字符;整词提交与非 ASCII 原样通过,也不消耗粘滞
  if (data.length !== 1 || data.charCodeAt(0) < 0x20 || data.charCodeAt(0) > 0x7e) return { data, mods: m };
  let out = data;
  if (m.ctrl !== "off") {
    const c = ctrlChar(data);
    if (c !== null) out = c;
  }
  if (m.alt !== "off") out = "\x1b" + out;
  const used = (s: ModState): ModState => (s === "once" ? "off" : s);
  return { data: out, mods: { ctrl: used(m.ctrl), alt: used(m.alt) } };
}

/** 双指缩放:以开始时的字号乘缩放比例,取整并限制在 8~24 */
export function pinchFontSize(start: number, scale: number): number {
  if (!Number.isFinite(scale) || scale <= 0) return start;
  return Math.max(8, Math.min(24, Math.round(start * scale)));
}
