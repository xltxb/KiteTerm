/** 外部工具读屏 (#81):从 xterm buffer 抽取屏幕内容。 */

export interface ScreenSnapshot {
  cols: number;
  rows: number;
  alternate: boolean;
  cursor: { row: number; col: number };
  lines: string[];
}

interface LineLike {
  translateToString(trimRight?: boolean): string;
}

/** xterm `Terminal` 里用得到的部分(便于测试) */
export interface TermLike {
  cols: number;
  rows: number;
  buffer: {
    active: {
      type: "normal" | "alternate";
      baseY: number;
      cursorY: number;
      cursorX: number;
      length: number;
      getLine(i: number): LineLike | undefined;
    };
  };
}

/** 可见区(从 baseY 起 rows 行,与用户看到的一致,不随用户往上滚而变)+ 之前 scrollback 行回滚。
 *  行去掉尾随空白;缓冲不足 rows 行时补空行,保证可见区恰好 rows 行。光标相对可见区顶端。 */
export function readScreen(term: TermLike, scrollback = 0): ScreenSnapshot {
  const buf = term.buffer.active;
  const extra = Number.isFinite(scrollback) ? Math.max(0, Math.floor(scrollback)) : 0;
  const start = Math.max(0, buf.baseY - extra);
  const end = buf.baseY + term.rows; // 不含
  const lines: string[] = [];
  for (let i = start; i < end; i++) {
    lines.push(buf.getLine(i)?.translateToString(true) ?? "");
  }
  return {
    cols: term.cols,
    rows: term.rows,
    alternate: buf.type === "alternate",
    cursor: { row: buf.cursorY, col: buf.cursorX },
    lines,
  };
}
