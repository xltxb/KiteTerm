/** 外部工具读屏 (#81):从 xterm buffer 抽取「与屏幕所见逐行一致」的内容。 */
import { readScreen, type TermLike } from "./readScreen.ts";
import { handleScreenRequest } from "./bridgeScreen.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) {
    failed++;
    console.error("✗", msg);
  }
}
const eq = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

/** 假 buffer:all 是缓冲里的全部行(含回滚),可见区是从 baseY 起的 rows 行 */
function term(all: string[], o: { rows: number; baseY: number; cursorY?: number; cursorX?: number; type?: "normal" | "alternate" }): TermLike {
  const trims: boolean[] = [];
  const t: TermLike & { trims: boolean[] } = {
    cols: 40,
    rows: o.rows,
    trims,
    buffer: {
      active: {
        type: o.type ?? "normal",
        baseY: o.baseY,
        cursorY: o.cursorY ?? 0,
        cursorX: o.cursorX ?? 0,
        length: all.length,
        getLine: (i: number) =>
          i >= 0 && i < all.length
            ? {
                translateToString: (trim?: boolean) => {
                  trims.push(!!trim);
                  return trim ? all[i].replace(/\s+$/, "") : all[i];
                },
              }
            : undefined,
      },
    },
  };
  return t;
}

const all = ["h0", "h1", "h2", "h3", "h4", "$ ls   ", "a  b", "$ "];

{
  // 可见区:从 baseY 起 rows 行,去尾随空白;光标相对可见区
  const s = readScreen(term(all, { rows: 3, baseY: 5, cursorY: 2, cursorX: 2 }));
  check(eq(s.lines, ["$ ls", "a  b", "$"]), "可见区 3 行,去掉尾随空白:" + JSON.stringify(s.lines));
  check(eq(s.cursor, { row: 2, col: 2 }), "光标相对可见区");
  check(s.cols === 40 && s.rows === 3 && s.alternate === false, "尺寸与缓冲类型");
}
{
  const s = readScreen(term(all, { rows: 3, baseY: 5 }), 2);
  check(eq(s.lines, ["h3", "h4", "$ ls", "a  b", "$"]), "回滚 2 行在可见区之前:" + JSON.stringify(s.lines));
  const s2 = readScreen(term(all, { rows: 3, baseY: 5 }), 100);
  check(s2.lines.length === 8 && s2.lines[0] === "h0", "回滚多于已有行时从第 0 行起");
  for (const bad of [-3, Number.NaN, 1.7]) {
    const s3 = readScreen(term(all, { rows: 3, baseY: 5 }), bad);
    check(s3.lines.length === (bad === 1.7 ? 4 : 3), `回滚 ${bad} 取非负整数`);
  }
}
{
  // vim:备用缓冲,没有回滚
  const s = readScreen(term(["~", "~", '"a.txt" 2L'], { rows: 3, baseY: 0, type: "alternate", cursorY: 0 }), 50);
  check(s.alternate === true, "备用缓冲标记");
  check(eq(s.lines, ["~", "~", '"a.txt" 2L']), "备用缓冲的可见区");
}
{
  // 缓冲比可见区短(刚打开的终端):缺的行按空行补齐,行数等于 rows
  const s = readScreen(term(["$ "], { rows: 3, baseY: 0 }));
  check(eq(s.lines, ["$", "", ""]), "不足 rows 行时补空行:" + JSON.stringify(s.lines));
}
{
  const t = term(all, { rows: 3, baseY: 5 }) as TermLike & { trims: boolean[] };
  readScreen(t);
  check(t.trims.length > 0 && t.trims.every(Boolean), "按 trimRight 取行");
}

// ---- 事件处理:找终端、回传、出错如实回报 ----
{
  const replies: unknown[] = [];
  const reply = async (reqId: string, snap: unknown, err: string | null) => {
    replies.push([reqId, snap, err]);
  };
  const t = term(all, { rows: 3, baseY: 5, cursorY: 2, cursorX: 2 });
  const flashed: string[] = [];
  await handleScreenRequest({ reqId: "r1", sessionId: "s1", scrollback: 1 }, (id) => (id === "s1" ? t : undefined), reply, (id) =>
    flashed.push(id),
  );
  const [rid, snap, err] = replies[0] as [string, { lines: string[] }, string | null];
  check(rid === "r1" && err === null && eq(snap.lines, ["h4", "$ ls", "a  b", "$"]), "回传快照:" + JSON.stringify(replies[0]));
  check(eq(flashed, ["s1"]), "读屏时在标签上提示");

  await handleScreenRequest({ reqId: "r2", sessionId: "gone", scrollback: 0 }, () => undefined, reply, () => {});
  check(eq(replies[1], ["r2", null, "会话的终端不存在"]), "找不到终端时回报错误:" + JSON.stringify(replies[1]));

  const broken = { cols: 1, rows: 1, buffer: { active: null } } as unknown as TermLike;
  await handleScreenRequest({ reqId: "r3", sessionId: "s1", scrollback: 0 }, () => broken, reply, () => {});
  const [, s3, e3] = replies[2] as [string, unknown, string | null];
  check(s3 === null && typeof e3 === "string" && e3.length > 0, "读取异常时回报错误而不是不响应");

  // 回传本身失败(后端已超时)不抛出
  let threw = false;
  try {
    await handleScreenRequest({ reqId: "r4", sessionId: "s1", scrollback: 0 }, () => t, async () => {
      throw new Error("expired");
    }, () => {});
  } catch {
    threw = true;
  }
  check(!threw, "回传失败不抛出");
}

if (failed) {
  console.error(`readScreen: ${failed} 项失败`);
  process.exit(1);
}
console.log("readScreen: 全部通过");
