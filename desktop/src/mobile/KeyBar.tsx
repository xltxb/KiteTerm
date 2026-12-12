/** 手机上的终端辅助按键栏 (#109):贴在软键盘上沿,一行可横滑;第二页 F1–F12。
 *  按键直接写入会话,不经过输入法;按下时阻止默认行为,免得抢走终端焦点收起键盘。 */
import { useRef, useState } from "react";
import { ipc } from "@/ipc";
import { KEY_BAR_PAGES, holdMod, keySeq, tapMod, type Mods } from "@/lib/mobileKeys";
import { getTerminal, useSessionStore } from "@/stores/session";

const HOLD_MS = 450;

export function KeyBar({ sessionId }: { sessionId: string }) {
  const mods = useSessionStore((s) => s.mods);
  const setMods = useSessionStore((s) => s.setMods);
  const [page, setPage] = useState(0);
  const holdTimer = useRef<number | null>(null);
  const held = useRef(false);

  const press = (key: string) => {
    const term = getTerminal(sessionId);
    const seq = keySeq(key, mods, !!term?.modes.applicationCursorKeysMode);
    if (seq) void ipc.writeSession(sessionId, seq);
    // 用掉一次的粘滞恢复;锁定的保留
    const used = (s: Mods["ctrl"]) => (s === "once" ? "off" : s);
    if (mods.ctrl === "once" || mods.alt === "once") setMods({ ctrl: used(mods.ctrl), alt: used(mods.alt) });
    term?.focus();
  };

  const modDown = (which: keyof Mods) => {
    held.current = false;
    holdTimer.current = window.setTimeout(() => {
      held.current = true;
      setMods(holdMod(useSessionStore.getState().mods, which));
    }, HOLD_MS);
  };
  const modUp = (which: keyof Mods) => {
    if (holdTimer.current) window.clearTimeout(holdTimer.current);
    holdTimer.current = null;
    if (!held.current) setMods(tapMod(useSessionStore.getState().mods, which));
  };

  return (
    <div className="key-bar" onMouseDown={(e) => e.preventDefault()}>
      <div className="key-bar-keys">
        {KEY_BAR_PAGES[page].map((k) => {
          const mod = k === "Ctrl" ? "ctrl" : k === "Alt" ? "alt" : null;
          if (mod) {
            return (
              <button
                key={k}
                type="button"
                className="key-btn"
                data-mod={mods[mod]}
                aria-pressed={mods[mod] !== "off"}
                onPointerDown={(e) => { e.preventDefault(); modDown(mod); }}
                onPointerUp={() => modUp(mod)}
                onPointerCancel={() => { if (holdTimer.current) window.clearTimeout(holdTimer.current); }}
              >
                {k}
              </button>
            );
          }
          return (
            <button key={k} type="button" className="key-btn" onPointerDown={(e) => { e.preventDefault(); press(k); }}>
              {k}
            </button>
          );
        })}
      </div>
      <button
        type="button"
        className="key-btn key-page"
        onPointerDown={(e) => { e.preventDefault(); setPage((page + 1) % KEY_BAR_PAGES.length); }}
        title="切换按键页"
      >
        {page === 0 ? "Fn" : "⌨"}
      </button>
    </div>
  );
}
