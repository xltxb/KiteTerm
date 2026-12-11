/** 多行粘贴护栏 (#67)。
 *
 *  远端 shell 开了括号粘贴模式(bash 5.1+、zsh 默认开启)时,xterm 会把粘贴内容包成
 *  `ESC[200~ … ESC[201~`。xterm 不过滤剪贴板里的控制字符:内容里夹带的 `ESC[201~`
 *  会让 shell 以为粘贴已经结束,后面的行立即执行。所以粘贴内容里的控制字符一律剔除,
 *  只保留 Tab 与换行。 */

const BEGIN = "\x1b[200~";
const END = "\x1b[201~";
/** C0 控制字符与 DEL,保留 \t \n \r */
const CONTROL = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g;

export type PasteInfo = {
  kind: "paste";
  /** 剔除控制字符后要下发的内容(括号粘贴时带外层标记) */
  data: string;
  multiline: boolean;
  lines: number;
  preview: string;
  /** 是否剔除过控制字符 */
  stripped: boolean;
};

export type InputKind = { kind: "keys" } | PasteInfo;

/** 区分按键输入与粘贴。Alt+Enter 是 `ESC \r`,不是粘贴 */
export function analyzeInput(data: string): InputKind {
  let inner: string;
  let bracketed = false;
  if (data.length >= BEGIN.length + END.length && data.startsWith(BEGIN) && data.endsWith(END)) {
    inner = data.slice(BEGIN.length, data.length - END.length);
    bracketed = true;
  } else if (data.length > 1 && /[\r\n]/.test(data) && !/^\x1b[\s\S]$/.test(data)) {
    inner = data;
  } else {
    return { kind: "keys" };
  }
  const clean = inner.replace(CONTROL, "");
  return {
    kind: "paste",
    data: bracketed ? BEGIN + clean + END : clean,
    multiline: /[\r\n]/.test(clean),
    lines: clean.split(/\r\n?|\n/).filter((l) => l.length > 0).length,
    preview: clean.slice(0, 160).replace(/[\r\n]+/g, " ⏎ "),
    stripped: clean !== inner,
  };
}

/** 多行粘贴的确认文案。输入镜像开启时写明会发到几个会话 */
export function pasteConfirmText(
  p: Pick<PasteInfo, "lines" | "preview" | "stripped">,
  targets: number,
): string {
  const where = targets > 1 ? ` ${targets} 个会话` : "终端";
  const note = p.stripped ? "\n\n已剔除其中的控制字符(如 ESC),它们可能让内容提前执行。" : "";
  return `将粘贴 ${p.lines} 行内容到${where}(可能立即执行):\n\n${p.preview}${note}\n\n确认粘贴?`;
}
