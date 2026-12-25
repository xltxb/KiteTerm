/** 对话里「在终端运行」的结果收集:把一次执行整理成发给 AI 的内容。
 *
 *  对话模式原来只把命令写进终端就不管了,AI 看不到退出码和输出,只能等用户追问时
 *  顺手读一屏。现在命令经后端 agentExec(批准模式)执行,结果作为一条 run 消息进入
 *  对话流,随后自动请 AI 分析。这里只做纯数据转换,便于在 node 里直接测。
 *
 *  输出包进带随机界标的数据块,理由与 agentEngine.describeStep 相同:输出可被远端
 *  控制,固定界标会被预埋伪造。 */
import { clip } from "./agentEngine.ts";
import type { AgentStepResult } from "../types.ts";

export type RunState =
  /** 正在等命令结束 */
  | "running"
  /** 收到了结果(不论退出码) */
  | "done"
  /** 执行本身出错:会话断开、终端里还有命令在等结果等 */
  | "error"
  /** 用户点了「停止收集」 */
  | "cancelled"
  /** 远端 shell 不支持收集结果,退回成只写入终端 */
  | "fallback";

export interface RunRecord {
  id: string;
  sessionId: string;
  command: string;
  state: RunState;
  result?: Pick<AgentStepResult, "output" | "exitCode" | "truncated" | "endedBy">;
  error?: string;
  /** 错误是「终端里还有命令在跑」—— 卡片给出「终端已空闲,重试」 */
  busy?: boolean;
}

export type ChatEntry =
  | { role: "user" | "assistant"; text: string }
  | { role: "run"; run: RunRecord };

export interface WireMessage {
  role: "user" | "assistant";
  content: string;
}

/** 最近一条结果给足,更早的只留个大概 —— 与分步执行的取舍一致 */
export const RUN_FEED_LATEST = 4096;
export const RUN_FEED_EARLIER = 1024;

/** 一次执行在对话历史里的样子 */
export function describeRun(run: RunRecord, nonce: string, limit: number): string {
  const lines = [`我在终端运行了这条命令: ${run.command}`];
  if (run.state === "fallback") {
    lines.push("(远端 shell 不支持收集结果,输出没有记录下来。)");
    return lines.join("\n");
  }
  if (run.state === "cancelled") {
    lines.push("(我停止了结果收集,命令可能仍在终端里运行。)");
    return lines.join("\n");
  }
  if (run.state === "error" || !run.result) {
    lines.push(`(没能执行或没拿到结果: ${run.error ?? "未知原因"})`);
    return lines.join("\n");
  }
  const r = run.result;
  lines.push(`退出码: ${r.exitCode}`);
  if (r.endedBy === "timeout") lines.push("结果: 等待超时,命令可能仍在运行,上面的退出码只是占位。");
  if (r.endedBy === "interrupted") lines.push("结果: 已被中断(Ctrl-C),上面的退出码只是占位。");
  lines.push(`--- BEGIN TERMINAL OUTPUT ${nonce} ---`);
  if (r.truncated) lines.push("输出已被截断,以下不是完整内容。");
  lines.push(clip(r.output ?? "", limit));
  lines.push(`--- END TERMINAL OUTPUT ${nonce} ---`);
  return lines.join("\n");
}

/** 结果后面追加的请求:成功失败都要分析 */
export const ANALYZE_ASK =
  "请分析这条命令的执行结果:成功了就说明结果意味着什么、有没有值得注意的地方;" +
  "失败了就说明原因,并给出下一步该运行的命令。";

/** 对话流 → 发给模型的消息。
 *
 *  run 消息变成 user 消息;最后一条 run 用完整额度并追加分析请求,更早的压缩。
 *  相邻的 user 消息合并成一条 —— 有的模型接口要求 user/assistant 严格交替。 */
export function toWire(entries: ChatEntry[], nonce: string, analyzeLast: boolean): WireMessage[] {
  const lastRun = entries.map((e) => e.role).lastIndexOf("run");
  const out: WireMessage[] = [];
  let hasRun = false;
  entries.forEach((e, i) => {
    let content: string;
    if (e.role === "run") {
      if (e.run.state === "running") return;
      hasRun = true;
      content = describeRun(e.run, nonce, i === lastRun ? RUN_FEED_LATEST : RUN_FEED_EARLIER);
      if (analyzeLast && i === lastRun) content += "\n\n" + ANALYZE_ASK;
    } else {
      content = e.text;
    }
    const role = e.role === "assistant" ? "assistant" : "user";
    const prev = out[out.length - 1];
    if (prev && prev.role === role) prev.content += "\n\n" + content;
    else out.push({ role, content });
  });
  // 界标标识要先告诉模型,它才分得清哪对界标是真的
  if (hasRun && out.length > 0) {
    const first = out.findIndex((m) => m.role === "user");
    if (first >= 0) out[first].content = `本轮数据块标识: ${nonce}\n\n` + out[first].content;
  }
  // 最后一条必须是 user,否则模型不会回应
  while (out.length > 0 && out[out.length - 1].role !== "user") out.pop();
  return out;
}

/** 后端错误码 → 给用户看的话;busy 表示可以「终端已空闲,重试」 */
export function explainRunError(e: unknown): { text: string; busy: boolean } {
  const s = String(e);
  const text = s.replace(/^(?:Error:\s*)?[A-Za-z_]+:\s*/, "");
  if (s.includes("AGENT_BUSY")) return { text, busy: true };
  if (s.includes("AGENT_SESSION_CLOSED") || s.includes("AGENT_NO_SESSION")) return { text: "会话已关闭", busy: false };
  return { text, busy: false };
}
