/** 多行粘贴护栏 (#67)。 */
import { analyzeInput, pasteConfirmText } from "./paste.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) { console.error("FAIL: " + msg); failed++; }
}

const BEGIN = "\x1b[200~";
const END = "\x1b[201~";

// 不是粘贴:单键与 Alt 组合
check(analyzeInput("a").kind === "keys", "单个字符");
check(analyzeInput("\r").kind === "keys", "回车");
check(analyzeInput("\x1b\r").kind === "keys", "Alt+Enter 不是粘贴");
check(analyzeInput("\x1b[A").kind === "keys", "方向键");

// 粘贴
const plain = analyzeInput("ls\rpwd\r");
check(plain.kind === "paste" && plain.multiline && plain.lines === 2, "未开括号粘贴的多行粘贴");
const single = analyzeInput(BEGIN + "ls -la" + END);
check(single.kind === "paste" && !single.multiline, "括号粘贴的单行不用确认");
const multi = analyzeInput(BEGIN + "ls\rpwd" + END);
check(multi.kind === "paste" && multi.multiline && multi.lines === 2, "括号粘贴的多行");
check(multi.kind === "paste" && multi.data === BEGIN + "ls\rpwd" + END, "干净的内容原样下发");

// 预览不带括号粘贴标记
check(multi.kind === "paste" && !multi.preview.includes("[200~") && !multi.preview.includes("[201~"),
  "预览不显示 [200~ / [201~");
check(multi.kind === "paste" && multi.preview === "ls ⏎ pwd", "预览用 ⏎ 表示换行");

// 内容里夹带的 ESC 等控制字符不能下发:ESC[201~ 会提前结束括号粘贴,后面的行直接执行
const evil = analyzeInput(BEGIN + "echo safe" + END + "\rid\r" + END);
check(evil.kind === "paste" && evil.data === BEGIN + "echo safe[201~\rid\r" + END,
  "内容里的 ESC 被剔除,只保留外层的一对标记");
check(evil.kind === "paste" && evil.stripped, "标出剔除过控制字符");
const ctl = analyzeInput("a\x03b\x07\x08\tc\rd\r");
check(ctl.kind === "paste" && ctl.data === "ab\tc\rd\r", "未开括号粘贴时也剔除控制字符,保留 Tab 与换行");
check(analyzeInput(BEGIN + "x\x1by" + END).kind === "paste", "单行括号粘贴里有 ESC 也按粘贴处理");
check((() => { const r = analyzeInput(BEGIN + "x\x1by" + END); return r.kind === "paste" && r.data === BEGIN + "xy" + END; })(),
  "单行粘贴同样剔除 ESC");

// 确认文案
check(pasteConfirmText({ lines: 2, preview: "ls ⏎ pwd", stripped: false }, 1).includes("2 行"), "写明行数");
check(!pasteConfirmText({ lines: 2, preview: "ls ⏎ pwd", stripped: false }, 1).includes("个会话"),
  "只发一个会话时不提会话数");
check(pasteConfirmText({ lines: 2, preview: "ls ⏎ pwd", stripped: false }, 3).includes("3 个会话"),
  "输入镜像开启时写明会发到几个会话");
check(pasteConfirmText({ lines: 2, preview: "x", stripped: true }, 1).includes("控制字符"),
  "剔除过控制字符时提示用户");

if (failed) {
  console.error(`paste: ${failed} 项失败`);
  process.exit(1);
}
console.log("paste: 全部通过");
