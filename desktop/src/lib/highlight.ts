/**
 * 终端输出高亮规则(纯函数,不依赖 xterm)。
 *
 * 很多远端主机的提示符和命令输出都不带 ANSI 颜色,一屏全是同一个前景色,
 * 提示符、标签、数值混在一起很难扫读。这里按行找出值得区分的片段,
 * 由 lib/termHighlight.ts 用 xterm decoration 叠色 —— 只覆盖默认前景色的字符,
 * 程序自己上过色的输出保持原样。
 */

export type HighlightKind =
  | "promptUser" // root@mail
  | "promptPath" // :~ 或 :/etc/nginx
  | "promptMark" // # 或 $
  | "tree" // |-  `-  ├─ └─ 之类的树形连线
  | "label" // 行首「Currently failed:」这类键名
  | "ip" // IPv4 / IPv4:port / CIDR
  | "number"; // 独立的数字

export interface HighlightSpan {
  start: number;
  end: number; // 不含
  kind: HighlightKind;
}

// user@host:path# —— 允许前面有 (venv) 之类的前缀;path 不能含空白
const PROMPT = /^(\(\S+\)\s+)?([\w.-]+@[\w.-]+)(:[^\s#$]*)?\s?([#$%>])(?=\s|$)/;
// 行首的树形连线:| |- `- ├─ └─ │ 及空白
const TREE = /^[\s|`├└│─-]*[|`├└│][\s|`├└│─-]*/;
// 键名:字母开头,允许空格/连字符/下划线/括号,以冒号收尾、后面跟空白或行尾
const LABEL = /^[A-Za-z][\w ()/.-]{0,40}?:(?=\s|$)/;
const IPV4 = /\b(?:25[0-5]|2[0-4]\d|1?\d?\d)(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}(?:\/\d{1,2}|:\d{1,5})?\b/g;
// 独立数字(前后不是字母数字/点/冒号,避免吃掉版本号、时间、IP 片段)
const NUMBER = /(?<![\w.:/-])\d+(?:\.\d+)?(?![\w.:/-])/g;

export function highlightLine(text: string): HighlightSpan[] {
  const spans: HighlightSpan[] = [];
  if (!text.trim()) return spans;

  const p = PROMPT.exec(text);
  if (p) {
    let i = p[1]?.length ?? 0;
    spans.push({ start: i, end: i + p[2].length, kind: "promptUser" });
    i += p[2].length;
    if (p[3]) {
      spans.push({ start: i, end: i + p[3].length, kind: "promptPath" });
    }
    const markAt = p.index + p[0].length - 1;
    spans.push({ start: markAt, end: markAt + 1, kind: "promptMark" });
    // 提示符后面是用户敲的命令,不再做其他高亮
    return spans;
  }

  let rest = 0;
  const t = TREE.exec(text);
  if (t && t[0].trim()) {
    const start = t[0].length - t[0].trimStart().length;
    const end = t[0].trimEnd().length;
    spans.push({ start, end, kind: "tree" });
    rest = t[0].length;
  }
  const l = LABEL.exec(text.slice(rest));
  if (l) {
    spans.push({ start: rest, end: rest + l[0].length, kind: "label" });
  }

  const taken = (s: number, e: number) => spans.some((x) => s < x.end && e > x.start);
  for (const m of text.matchAll(IPV4)) {
    const s = m.index!, e = s + m[0].length;
    if (!taken(s, e)) spans.push({ start: s, end: e, kind: "ip" });
  }
  for (const m of text.matchAll(NUMBER)) {
    const s = m.index!, e = s + m[0].length;
    if (!taken(s, e)) spans.push({ start: s, end: e, kind: "number" });
  }
  return spans.sort((a, b) => a.start - b.start);
}
