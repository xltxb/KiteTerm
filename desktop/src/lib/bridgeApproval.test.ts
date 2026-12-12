/** 外部工具命令的审批弹窗状态 (#83)。 */
import { createApprovals, NOTICE_APPROVAL_CLOSED, NOTICE_APPROVAL_EXPIRED, type ApprovalPrompt } from "./bridgeApproval.ts";

let failed = 0;
function check(ok: boolean, msg: string) {
  if (!ok) {
    failed++;
    console.error("FAIL:", msg);
  }
}
const eq = (a: unknown, b: unknown, msg: string) => check(JSON.stringify(a) === JSON.stringify(b), `${msg}: ${JSON.stringify(a)} != ${JSON.stringify(b)}`);

const P = (id: string, command = "systemctl restart nginx", timeoutSec = 120): ApprovalPrompt => ({
  id,
  clientName: "Claude Code",
  sessionId: "s1",
  hostName: "web-1",
  user: "deploy",
  addr: "10.0.0.5",
  command,
  why: "不在只读白名单内",
  clientReason: null,
  timeoutSec,
});

let now = 1_000_000;
const sent: [string, boolean][] = [];
let answer = true;
const a = createApprovals(async (id, ok) => {
  sent.push([id, ok]);
  return answer;
}, () => now);

// 排队:一次只弹一个,其余计数
a.request(P("a"));
a.request(P("b"));
a.request(P("c"));
eq(a.view().prompt?.id, "a", "先来的先弹");
eq(a.view().queued, 2, "排队中的数量");
check(a.view().notice === null, "无提示");

// 倒计时:按收到的时间算
now += 30_000;
eq(a.remaining(), 90, "剩余秒数");

// 普通命令点一次就批准
await a.respond(true);
eq(sent, [["a", true]], "回复的是审批 id");
eq(a.view().prompt?.id, "b", "下一个顶上");
eq(a.view().queued, 1, "剩一个排队");
eq(a.remaining(), 90, "下一个按它自己收到的时间计时");

// 后端关闭了排队中的那个:悄悄移除,不打扰
a.closed("c");
eq(a.view().queued, 0, "排队中的被移除");
check(a.view().notice === null, "排队中的失效不提示");

// 后端关闭了当前这个:提示
a.closed("b");
check(a.view().prompt === null, "当前的被关闭");
eq(a.view().notice, NOTICE_APPROVAL_CLOSED, "说明已取消或超时");
a.dismissNotice();
check(a.view().notice === null, "提示可关掉");

// 破坏性命令:批准要点两次;拒绝一次即可
a.request(P("d", "rm -rf /var/www"));
check(a.view().risky, "rm -rf 是破坏性命令");
check(!a.view().armed, "初始未待确认");
await a.respond(true);
eq(sent.length, 1, "第一次点批准只进入待确认");
check(a.view().armed, "进入待确认");
await a.respond(true);
eq(sent.at(-1), ["d", true], "第二次才真正批准");
a.request(P("e", "rm -rf /tmp/x"));
check(!a.view().armed, "换了一条命令,待确认状态不延续");
await a.respond(false);
eq(sent.at(-1), ["e", false], "拒绝一次生效");

// 后端说已失效:如实提示
answer = false;
a.request(P("f"));
await a.respond(true);
eq(a.view().notice, NOTICE_APPROVAL_EXPIRED, "已失效时提示没有执行");
check(a.view().prompt === null, "弹窗关闭");

// 双击只生效一次
answer = true;
a.request(P("g"));
const n = sent.length;
await Promise.all([a.respond(true), a.respond(true)]);
eq(sent.length, n + 1, "连点只发一次");

// 回复出错当作失效
const b = createApprovals(async () => {
  throw new Error("x");
}, () => now);
b.request(P("h"));
await b.respond(false);
eq(b.view().notice, NOTICE_APPROVAL_EXPIRED, "出错按失效处理");

// 订阅
let calls = 0;
const un = a.subscribe(() => calls++);
a.request(P("i"));
un();
a.request(P("j"));
eq(calls, 1, "订阅与退订");

if (failed) {
  console.error(`bridgeApproval: ${failed} 项失败`);
  process.exit(1);
}
console.log("bridgeApproval: 全部通过");
