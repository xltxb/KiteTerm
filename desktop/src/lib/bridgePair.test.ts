/** 配对弹窗的状态 (#79)。
 *
 *  桌面端同一时刻只受理一个配对请求;弹窗要能被后端关闭(超时、命令行断开),
 *  点击只能生效一次,点了但后端说已失效时要告诉用户,而不是假装成功。
 */
import {
  createConsentPrompts,
  createPairPrompts,
  NOTICE_CONSENT_CLOSED,
  NOTICE_CONSENT_EXPIRED,
  type ConsentPrompt,
  type PairPrompt,
} from "./bridgePair.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) {
    failed++;
    console.error("✗", msg);
  }
}

const p = (id: string): PairPrompt => ({ id, name: "Claude Code", code: "482 913", pid: 42, exe: "/usr/bin/kite" });

function setup(result = true) {
  const calls: [string, boolean][] = [];
  let release: (v: boolean) => void = () => {};
  const pending = new Promise<boolean>((r) => (release = r));
  const s = createPairPrompts(async (id, approve) => {
    calls.push([id, approve]);
    return result;
  });
  return { s, calls, release, pending };
}

{
  const { s } = setup();
  check(s.view().prompt === null, "初始没有弹窗");
  s.request(p("a"));
  check(s.view().prompt?.id === "a", "收到请求即显示");
  s.closed("other");
  check(s.view().prompt?.id === "a", "关闭别的 id 不影响当前弹窗");
  s.closed("a");
  check(s.view().prompt === null, "后端关闭(超时/命令行断开)后弹窗消失");
  check(s.view().notice === "配对请求已取消或超时", "并告诉用户为什么消失");
}

{
  const { s, calls } = setup();
  s.request(p("a"));
  await s.respond(true);
  check(calls.length === 1 && calls[0][0] === "a" && calls[0][1] === true, "允许时带上 id 调用后端");
  check(s.view().prompt === null && s.view().notice === null, "成功后关闭,不留提示");
  await s.respond(true);
  check(calls.length === 1, "没有弹窗时点击无效");
}

{
  const { s, calls } = setup();
  s.request(p("a"));
  const r1 = s.respond(false);
  const r2 = s.respond(true);
  await Promise.all([r1, r2]);
  check(calls.length === 1 && calls[0][1] === false, "连点只生效第一次");
}

{
  const { s } = setup(false);
  s.request(p("a"));
  await s.respond(true);
  check(s.view().prompt === null, "后端说已失效:关闭弹窗");
  check(s.view().notice === "配对请求已失效,请在命令行重新运行 kite pair", "并提示重试");
}

{
  const { s } = setup();
  s.request(p("a"));
  s.closed("a");
  s.request(p("b"));
  check(s.view().prompt?.id === "b" && s.view().notice === null, "新请求清掉旧提示");
  s.dismissNotice();
  check(s.view().notice === null, "提示可关闭");
}

{
  const { s } = setup();
  let n = 0;
  const un = s.subscribe(() => n++);
  s.request(p("a"));
  s.closed("a");
  un();
  s.request(p("b"));
  check(n === 2, `订阅收到变化通知,退订后不再收到 (n=${n})`);
}

{
  // 请求在回调进行中被后端关闭:回调结束不应把新的弹窗也关掉
  let release: (v: boolean) => void = () => {};
  const s = createPairPrompts(() => new Promise<boolean>((r) => (release = r)));
  s.request(p("a"));
  const r = s.respond(true);
  s.request(p("b"));
  release(true);
  await r;
  check(s.view().prompt?.id === "b", "旧请求的回调结果不影响新弹窗");
}

{
  // 后端调用抛错(例如 IPC 失败)按失效处理,不能当成已允许
  const s = createPairPrompts(async () => {
    throw new Error("ipc down");
  });
  s.request(p("a"));
  await s.respond(true);
  check(s.view().prompt === null && s.view().notice === "配对请求已失效,请在命令行重新运行 kite pair", "调用失败时如实提示");
}

// ---- 读屏许可弹窗 (#81):同一套状态,文案不同 ----
{
  const calls: [string, boolean][] = [];
  const c = createConsentPrompts(async (id, allow) => {
    calls.push([id, allow]);
    return true;
  });
  const cp = (id: string): ConsentPrompt => ({ id, clientName: "Claude Code", sessionId: "s1", hostName: "web-1" });
  c.request(cp("k1"));
  check(c.view().prompt?.hostName === "web-1", "显示读屏许可");
  await c.respond(true);
  check(c.view().prompt === null && c.view().notice === null && calls[0][0] === "k1" && calls[0][1], "允许后关闭");
  c.request(cp("k2"));
  c.closed("k2");
  check(c.view().notice === NOTICE_CONSENT_CLOSED && NOTICE_CONSENT_CLOSED.includes("读屏"), "读屏许可被后端关闭时的说明");
  const d = createConsentPrompts(async () => false);
  d.request(cp("k3"));
  await d.respond(false);
  check(d.view().notice === NOTICE_CONSENT_EXPIRED && NOTICE_CONSENT_EXPIRED.includes("读屏"), "已失效时的说明");
}

if (failed) {
  console.error(`bridgePair: ${failed} 项失败`);
  process.exit(1);
}
console.log("bridgePair: 全部通过");
