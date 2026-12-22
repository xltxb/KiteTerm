import { useEffect, useRef } from "react";
import { WebglAddon } from "@xterm/addon-webgl";
import { getTerminal, setHighlightEnabled } from "@/stores/session";
import { useUiStore } from "@/stores/ui";
import { ensureAddons, getAddons } from "./xterm";
import { pinchFontSize } from "@/lib/mobileKeys";

/** xterm 的挂载点。终端实例由 session store 持有,这里只负责接上 DOM 与尺寸。 */
export function XtermPane({ sessionId }: { sessionId: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const { settings } = useUiStore();

  useEffect(() => {
    const el = ref.current;
    const term = getTerminal(sessionId);
    if (!el || !term) return;
    const addons = ensureAddons(term);
    if (!addons.opened) {
      term.open(el);
      addons.opened = true;
      try {
        const webgl = new WebglAddon();
        webgl.onContextLoss(() => {
          console.error("[kite:term] WebGL context 丢失 —— 此后渲染退化为 DOM,终端会明显变卡");
        });
        term.loadAddon(webgl);
      } catch (e) {
        // xterm 5.x 已移除内置 canvas renderer,挂不上 WebGL 时退到的是 DOM
        // renderer(每字符一个 DOM 元素),会明显变卡 —— 所以这里不静默吞掉
        console.error("[kite:term] WebGL 不可用,已退回 DOM renderer:", e);
      }
    } else if (term.element && term.element.parentElement !== el) {
      el.appendChild(term.element);
    }
    // 移动端输入法:关掉自动大写 / 纠错 / 拼写检查,免得改写命令 (#109)
    for (const [k, v] of [["autocapitalize", "off"], ["autocorrect", "off"], ["autocomplete", "off"], ["spellcheck", "false"]]) {
      term.textarea?.setAttribute(k, v);
    }
    addons.fit.fit();
    term.focus();
    const ro = new ResizeObserver(() => addons.fit.fit());
    ro.observe(el);
    // 双指捏合缩放字号 (8~24)。缩放过程中只改字号预览,松手才写设置并 fit,
    // 免得频繁 resize 远端 PTY
    let pinch: { dist: number; font: number } | null = null;
    const dist = (t: TouchList) => Math.hypot(t[0].clientX - t[1].clientX, t[0].clientY - t[1].clientY);
    const onStart = (e: TouchEvent) => {
      if (e.touches.length === 2) pinch = { dist: dist(e.touches), font: term.options.fontSize ?? 13 };
    };
    const onMove = (e: TouchEvent) => {
      if (!pinch || e.touches.length !== 2) return;
      e.preventDefault();
      term.options.fontSize = pinchFontSize(pinch.font, dist(e.touches) / pinch.dist);
    };
    const onEnd = () => {
      if (!pinch) return;
      pinch = null;
      useUiStore.getState().setSettings({ terminalFontSize: term.options.fontSize ?? 13 });
      addons.fit.fit();
    };
    el.addEventListener("touchstart", onStart, { passive: true });
    el.addEventListener("touchmove", onMove, { passive: false });
    el.addEventListener("touchend", onEnd);
    el.addEventListener("touchcancel", onEnd);
    return () => {
      ro.disconnect();
      el.removeEventListener("touchstart", onStart);
      el.removeEventListener("touchmove", onMove);
      el.removeEventListener("touchend", onEnd);
      el.removeEventListener("touchcancel", onEnd);
      // 切换会话时这个 div 会被 React 复用:不把旧实例的 DOM 摘掉,term.open 会把
      // 新画布追加到旧画布后面,旧的仍盖在上面 —— 表现为标签/状态栏是新会话、
      // 画面却还是上一个会话。实例本身留在注册表里,切回来时再挂回去,缓冲不丢。
      term.element?.remove();
    };
  }, [sessionId]);

  useEffect(() => {
    const term = getTerminal(sessionId);
    if (!term) return;
    term.options.fontSize = settings.terminalFontSize;
    term.options.cursorBlink = settings.cursorBlink;
    getAddons(term)?.fit.fit();
  }, [sessionId, settings.terminalFontSize, settings.cursorBlink]);

  // 「输出高亮」开关对所有会话生效,由 session store 统一重画
  useEffect(() => {
    setHighlightEnabled(settings.outputHighlight);
  }, [settings.outputHighlight]);

  return <div ref={ref} className="vterm term-canvas" />;
}
