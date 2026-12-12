/** 外部工具执行命令前的空闲检查与 AI 任务租约上报 (#82)。 */
import { handleIdleRequest, idleVerdict, syncLeases, TYPING_GRACE_MS } from "./bridgeIdle.ts";

let failed = 0;
function check(ok: boolean, msg: string) {
  if (!ok) {
    failed++;
    console.error("FAIL:", msg);
  }
}
const eq = (a: unknown, b: unknown, msg: string) => check(JSON.stringify(a) === JSON.stringify(b), `${msg}: ${JSON.stringify(a)} != ${JSON.stringify(b)}`);

const NOW = 100_000;
const base = { alternate: false, inputLine: "", lastKeyAt: undefined as number | undefined, now: NOW };

eq(idleVerdict(base), null, "提示符后没有输入、没开全屏程序、近期没按键:空闲");
check(idleVerdict({ ...base, alternate: true })?.includes("全屏") ?? false, "vim / less / top 中:不空闲");
check(idleVerdict({ ...base, inputLine: "git pu" })?.includes("输入") ?? false, "行内有半条命令:不空闲");
eq(idleVerdict({ ...base, inputLine: "   " }), null, "只有空白算空行");
check(idleVerdict({ ...base, lastKeyAt: NOW - 500 }) !== null, "刚按过键:不空闲");
check(idleVerdict({ ...base, lastKeyAt: NOW - TYPING_GRACE_MS + 1 }) !== null, "宽限期内:不空闲");
eq(idleVerdict({ ...base, lastKeyAt: NOW - TYPING_GRACE_MS }), null, "宽限期过了:空闲");

// 回传
const replies: [string, string | null][] = [];
const reply = async (id: string, e: string | null) => {
  replies.push([id, e]);
};
await handleIdleRequest({ reqId: "r1", sessionId: "s1" }, () => ({ ...base }), reply);
await handleIdleRequest({ reqId: "r2", sessionId: "gone" }, () => undefined, reply);
await handleIdleRequest({ reqId: "r3", sessionId: "s1" }, () => ({ ...base, alternate: true }), reply);
await handleIdleRequest(
  { reqId: "r4", sessionId: "s1" },
  () => {
    throw new Error("boom");
  },
  reply,
);
eq(replies[0], ["r1", null], "空闲回 null");
check(replies[1][0] === "r2" && !!replies[1][1], "终端不存在:不空闲");
check(replies[2][0] === "r3" && !!replies[2][1]?.includes("全屏"), "全屏:带原因");
check(replies[3][0] === "r4" && !!replies[3][1], "检查出错也要回传,不能让后端干等");
// 后端已超时:回传抛错不能冒出去
await handleIdleRequest({ reqId: "r5", sessionId: "s1" }, () => ({ ...base }), async () => {
  throw new Error("expired");
});

// 租约:任务进行中(running / waiting)占用会话,结束或消失即释放;只在变化时上报
type T = { status: "running" | "waiting" | "ended" };
const calls: [string, boolean][] = [];
const rep = (id: string, on: boolean) => calls.push([id, on]);
const t = (status: T["status"]): T => ({ status });
syncLeases({}, { s1: t("running") }, rep);
syncLeases({ s1: t("running") }, { s1: t("waiting") }, rep);
syncLeases({ s1: t("waiting") }, { s1: t("ended") }, rep);
syncLeases({ s1: t("ended") }, { s1: t("ended"), s2: t("waiting") }, rep);
syncLeases({ s1: t("ended"), s2: t("waiting") }, { s1: t("ended") }, rep);
syncLeases({}, { s3: t("ended") }, rep);
eq(calls, [["s1", true], ["s1", false], ["s2", true], ["s2", false]], "租约上报");

if (failed) {
  console.error(`bridgeIdle: ${failed} 项失败`);
  process.exit(1);
}
console.log("bridgeIdle: 全部通过");
