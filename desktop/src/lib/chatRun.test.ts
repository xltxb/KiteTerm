/** 对话「在终端运行」结果收集的自检 */
import { ANALYZE_ASK, describeRun, explainRunError, toWire, type ChatEntry, type RunRecord } from "./chatRun.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) { console.error("FAIL: " + msg); failed++; }
}

const N = "n0nce123";
const ok: RunRecord = {
  id: "r1", sessionId: "s", command: "df -h", state: "done",
  result: { output: "/dev/vda1 80G 31G", exitCode: 0, truncated: false, endedBy: "exit" },
};
const bad: RunRecord = {
  id: "r2", sessionId: "s", command: "systemctl restart nginx", state: "done",
  result: { output: "Job failed", exitCode: 1, truncated: true, endedBy: "exit" },
};

// 1) 结果里有命令、退出码、带本轮标识的界标
{
  const d = describeRun(ok, N, 4096);
  check(d.includes("df -h") && d.includes("退出码: 0"), "要写明命令和退出码");
  check(d.includes(`BEGIN TERMINAL OUTPUT ${N}`) && d.includes(`END TERMINAL OUTPUT ${N}`), "输出包在本轮界标里");
  check(describeRun(bad, N, 4096).includes("截断"), "截断要告诉 AI");
}

// 2) 超时 / 中断要说明退出码只是占位
{
  const t = describeRun({ ...ok, result: { ...ok.result!, exitCode: -1, endedBy: "timeout" } }, N, 4096);
  check(t.includes("占位"), "超时时退出码是占位");
  const c = describeRun({ ...ok, state: "cancelled", result: undefined }, N, 4096);
  check(c.includes("停止了结果收集") && !c.includes("BEGIN"), "停止收集时不伪造输出");
}

// 3) 最后一条 run 后追加分析请求,成功的也要分析
{
  const w = toWire([{ role: "user", text: "磁盘满了吗" }, { role: "assistant", text: "```df -h```" }, { role: "run", run: ok }], N, true);
  check(w[w.length - 1].role === "user", "最后一条必须是 user");
  check(w[w.length - 1].content.includes(ANALYZE_ASK), "成功的结果也要请求分析");
  check(w[0].content.startsWith(`本轮数据块标识: ${N}`), "第一条 user 消息先给出本轮标识");
}

// 4) 相邻 user 合并,保持交替
{
  const e: ChatEntry[] = [{ role: "user", text: "q" }, { role: "run", run: ok }, { role: "run", run: bad }];
  const w = toWire(e, N, true);
  check(w.length === 1 && w[0].role === "user", "连续的 user/run 合并成一条");
  check(w[0].content.includes("df -h") && w[0].content.includes("restart nginx"), "合并后两条结果都在");
  check(w[0].content.indexOf(ANALYZE_ASK) > w[0].content.indexOf("restart nginx"), "分析请求挂在最后一条 run 后");
}

// 5) 还在跑的 run 不进历史;早先结果压缩额度
{
  const long = "x".repeat(5000);
  const early: RunRecord = { ...ok, id: "e", result: { ...ok.result!, output: long } };
  const w = toWire([
    { role: "run", run: early }, { role: "assistant", text: "a" },
    { role: "user", text: "再看看" }, { role: "run", run: { ...ok, id: "p", state: "running" } },
  ], N, false);
  check(!w.some((m) => m.content.includes("我在终端运行了这条命令: df -h\n退出码") && m.content.includes("x".repeat(2000))),
    "更早的结果要被压缩");
  check(w[w.length - 1].content === "再看看", "running 的 run 不发给 AI");
}

// 6) 结尾是 assistant 时去掉,模型才会回应
{
  const w = toWire([{ role: "user", text: "q" }, { role: "assistant", text: "a" }], N, false);
  check(w.length === 1 && w[0].role === "user", "末尾的 assistant 被去掉");
}

// 7) 错误码
check(explainRunError("AGENT_BUSY_STALE: 上一步的命令可能还在终端里运行").busy, "BUSY 可重试");
check(explainRunError("Error: AGENT_SESSION_CLOSED: 会话已关闭").text === "会话已关闭", "会话关闭");

if (failed > 0) { console.error(`chatRun 自检未通过:${failed} 项`); process.exit(1); }
console.log("CHAT_RUN_PASS");
