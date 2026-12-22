/**
 * 把 lib/highlight.ts 的规则用 xterm decoration 叠到终端上。
 *
 * - 不改写数据流:只在渲染层盖一层前景色,复制、搜索、录制拿到的仍是原文。
 * - 只给「默认前景色」的字符上色;程序自己输出了颜色的片段保持原样。
 * - 全屏程序(alternate buffer:vim、top、less…)不处理。
 * - 只扫视口内的行,写入后去抖处理,大段刷屏不会每帧都扫。
 */
import type { IBufferLine, IDecoration, IMarker, Terminal } from "@xterm/xterm";
import { highlightLine, type HighlightKind } from "./highlight.ts";

const KIND_VAR: Record<HighlightKind, string> = {
  promptUser: "--term-green",
  promptPath: "--term-blue",
  promptMark: "--term-yellow",
  tree: "--term-bright-black",
  label: "--term-cyan",
  ip: "--term-magenta",
  number: "--term-yellow",
};

interface LineEntry {
  text: string;
  marker: IMarker;
  decorations: IDecoration[];
}

export interface TermHighlighter {
  /** 主题切换后调用:清掉旧颜色,按新调色板重画 */
  refresh(): void;
  dispose(): void;
}

function readColors(): Record<HighlightKind, string> {
  const style = getComputedStyle(document.documentElement);
  const out = {} as Record<HighlightKind, string>;
  for (const [kind, cssVar] of Object.entries(KIND_VAR) as [HighlightKind, string][]) {
    out[kind] = style.getPropertyValue(cssVar).trim();
  }
  return out;
}

/** 按单元格拼出行文本,同时记下每个字符对应的列(宽字符占两列) */
function lineText(line: IBufferLine, cols: number): { text: string; colOf: number[] } {
  let text = "";
  const colOf: number[] = [];
  for (let x = 0; x < cols; x++) {
    const cell = line.getCell(x);
    if (!cell) break;
    if (cell.getWidth() === 0) continue; // 宽字符的占位格
    const ch = cell.getChars() || " ";
    for (let k = 0; k < ch.length; k++) colOf.push(x);
    text += ch;
  }
  const trimmed = text.replace(/\s+$/, "");
  return { text: trimmed, colOf: colOf.slice(0, trimmed.length) };
}

export function attachHighlighter(term: Terminal, isEnabled: () => boolean): TermHighlighter {
  const lines = new Map<number, LineEntry>();
  let colors = readColors();
  let timer: ReturnType<typeof setTimeout> | null = null;

  const drop = (y: number) => {
    const e = lines.get(y);
    if (!e) return;
    e.decorations.forEach((d) => d.dispose());
    e.marker.dispose();
    lines.delete(y);
  };
  const clear = () => [...lines.keys()].forEach(drop);

  const scan = () => {
    timer = null;
    const buf = term.buffer.active;
    if (!isEnabled() || buf.type !== "normal") return;
    const cursorAbs = buf.baseY + buf.cursorY;
    const top = buf.viewportY;
    const bottom = Math.min(top + term.rows, buf.length);
    // 清掉已经滚出缓冲区的记录
    for (const [y, e] of lines) if (e.marker.isDisposed || y < top - term.rows * 4) drop(y);

    for (let y = top; y < bottom; y++) {
      const line = buf.getLine(y);
      if (!line) continue;
      const { text, colOf } = lineText(line, term.cols);
      const old = lines.get(y);
      if (old && old.text === text && old.marker.line === y && !old.marker.isDisposed) continue;
      drop(y);
      const spans = highlightLine(text);
      if (!spans.length) continue;
      const marker = term.registerMarker(y - cursorAbs);
      if (!marker) continue;
      const decorations: IDecoration[] = [];
      for (const s of spans) {
        const color = colors[s.kind];
        if (!color) continue;
        // 跳过带颜色的单元格:把片段切成「连续默认前景色」的若干段
        let runStart = -1;
        const flush = (endCol: number) => {
          if (runStart < 0) return;
          const d = term.registerDecoration({ marker, x: runStart, width: endCol - runStart, foregroundColor: color });
          if (d) decorations.push(d);
          runStart = -1;
        };
        const startCol = colOf[s.start];
        const endCol = colOf[s.end - 1] + 1;
        for (let x = startCol; x < endCol; x++) {
          const cell = line.getCell(x);
          const plain = !!cell && cell.isFgDefault() && !cell.isInverse();
          if (plain && runStart < 0) runStart = x;
          if (!plain) flush(x);
        }
        flush(endCol);
      }
      lines.set(y, { text, marker, decorations });
    }
  };

  const schedule = () => {
    if (timer) return;
    timer = setTimeout(scan, 60);
  };

  const subs = [
    term.onWriteParsed(schedule),
    term.onScroll(schedule),
    term.onResize(() => { clear(); schedule(); }),
    term.buffer.onBufferChange(() => { clear(); schedule(); }),
  ];

  return {
    refresh() {
      colors = readColors();
      clear();
      schedule();
    },
    dispose() {
      if (timer) clearTimeout(timer);
      subs.forEach((s) => s.dispose());
      clear();
    },
  };
}
