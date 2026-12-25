import { create } from "zustand";
import { ipc } from "@/ipc";
import { explainRunError, toWire, type ChatEntry, type RunRecord } from "@/lib/chatRun";
import { useSessionStore } from "@/stores/session";
import type { AiProvider, AiSettings } from "@/types";

export type { ChatEntry, RunRecord } from "@/lib/chatRun";

interface AiState {
  settings: AiSettings;
  loaded: boolean;
  messages: ChatEntry[];
  busy: boolean;
  load: () => Promise<void>;
  activeProvider: () => AiProvider | null;
  saveProvider: (p: Omit<AiProvider, "hasKey">, apiKey?: string) => Promise<void>;
  deleteProvider: (id: string) => Promise<void>;
  setActive: (id: string) => Promise<void>;
  /** 侧栏对话:追加用户消息 → 请求 → 追加回复 */
  send: (text: string, terminalContext: string) => Promise<void>;
  /** 终端协助:把一段输出交给 AI 解释,结果进入对话流 */
  explain: (terminalContext: string) => Promise<void>;
  /** 长输出摘要:把一大段终端输出交给 AI 结构化总结,结果进入对话流 */
  summarize: (terminalContext: string) => Promise<void>;
  /** 自然语言 → 单条命令(不进对话流,由调用方确认后注入终端) */
  toCommand: (request: string, terminalContext: string) => Promise<string>;
  /** 对话里「在终端运行」:经 agentExec 执行并收集结果,结果进入对话流后自动请 AI 分析 */
  runAndAnalyze: (sessionId: string, command: string) => Promise<void>;
  /** 停止等这条命令的结果(命令本身不受影响) */
  cancelRun: (runId: string) => void;
  /** 「终端里还有命令在跑」时,用户确认终端已空闲后重试 */
  retryRun: (runId: string) => Promise<void>;
  clear: () => void;
}

export const useAiStore = create<AiState>((set, get) => ({
  settings: { providers: [], activeId: null },
  loaded: false,
  messages: [],
  busy: false,

  load: async () => {
    set({ settings: await ipc.aiGetSettings(), loaded: true });
  },

  activeProvider: () => {
    const { providers, activeId } = get().settings;
    return providers.find((p) => p.id === activeId) ?? null;
  },

  saveProvider: async (p, apiKey) => {
    set({ settings: await ipc.aiSaveProvider(p, apiKey) });
  },

  deleteProvider: async (id) => {
    set({ settings: await ipc.aiDeleteProvider(id) });
  },

  setActive: async (id) => {
    set({ settings: await ipc.aiSetActive(id) });
  },

  send: async (text, terminalContext) => {
    const next = [...get().messages, { role: "user" as const, text }];
    set({ messages: next, busy: true });
    try {
      const reply = await ipc.aiAsk(toWire(next, nonce(), false), terminalContext, "chat");
      set({ messages: [...next, { role: "assistant", text: reply }] });
    } catch (e) {
      set({ messages: [...next, { role: "assistant", text: friendly(e) }] });
    } finally {
      set({ busy: false });
    }
  },

  explain: async (terminalContext) => {
    const ask = "解释一下上面这段终端输出。";
    const next = [...get().messages, { role: "user" as const, text: ask }];
    set({ messages: next, busy: true });
    try {
      const reply = await ipc.aiAsk([{ role: "user", content: ask }], terminalContext, "explain");
      set({ messages: [...next, { role: "assistant", text: reply }] });
    } catch (e) {
      set({ messages: [...next, { role: "assistant", text: friendly(e) }] });
    } finally {
      set({ busy: false });
    }
  },

  summarize: async (terminalContext) => {
    const ask = "总结一下上面这段终端输出。";
    const next = [...get().messages, { role: "user" as const, text: ask }];
    set({ messages: next, busy: true });
    try {
      const reply = await ipc.aiAsk([{ role: "user", content: ask }], terminalContext, "summary");
      set({ messages: [...next, { role: "assistant", text: reply }] });
    } catch (e) {
      set({ messages: [...next, { role: "assistant", text: friendly(e) }] });
    } finally {
      set({ busy: false });
    }
  },

  toCommand: async (request, terminalContext) => {
    set({ busy: true });
    try {
      return await ipc.aiAsk([{ role: "user", content: request }], terminalContext, "command");
    } finally {
      set({ busy: false });
    }
  },

  runAndAnalyze: async (sessionId, command) => {
    const run: RunRecord = { id: crypto.randomUUID(), sessionId, command, state: "running" };
    set({ messages: [...get().messages, { role: "run", run }] });
    await execute(run.id);
  },

  cancelRun: (runId) => {
    const run = findRun(runId);
    if (!run || run.state !== "running") return;
    patchRun(runId, { state: "cancelled" });
    // 让后端放弃等这一步;它转入残留状态,下次执行前若命令还没结束会报 BUSY
    void ipc.agentCancel(run.sessionId, runId).catch(() => {});
  },

  retryRun: async (runId) => {
    const run = findRun(runId);
    if (!run || run.state !== "error") return;
    try {
      await ipc.agentReset(run.sessionId);
    } catch (e) {
      patchRun(runId, { error: explainRunError(e).text, busy: false });
      return;
    }
    patchRun(runId, { state: "running", error: undefined, busy: undefined });
    await execute(runId);
  },

  clear: () => set({ messages: [] }),
}));

function findRun(id: string): RunRecord | undefined {
  for (const m of useAiStore.getState().messages) if (m.role === "run" && m.run.id === id) return m.run;
  return undefined;
}

/** 按 id 改一条 run;清空过对话就找不到,直接忽略 */
function patchRun(id: string, patch: Partial<RunRecord>) {
  useAiStore.setState((s) => ({
    messages: s.messages.map((m) => (m.role === "run" && m.run.id === id ? { role: "run", run: { ...m.run, ...patch } } : m)),
  }));
}

function nonce(): string {
  return crypto.randomUUID().slice(0, 8);
}

/** 执行一条 run 并收集结果,拿到结果后请 AI 分析 */
async function execute(runId: string) {
  const run = findRun(runId);
  if (!run) return;
  const { sessionId, command } = run;
  useSessionStore.getState().focusSession(sessionId);

  // 收集靠在命令尾部挂哨兵,只有 POSIX 系 shell 支持;不支持就退回成只写入终端
  try {
    await ipc.agentCheckShell(sessionId);
  } catch (e) {
    if (String(e).includes("AGENT_SHELL_UNSUPPORTED")) {
      await useSessionStore.getState().runCommand(command, sessionId);
      patchRun(runId, { state: "fallback" });
      return;
    }
    const { text, busy } = explainRunError(e);
    patchRun(runId, { state: "error", error: text, busy });
    return;
  }

  try {
    // approved=true:用户点了运行,等同批准;命令不加非交互加固,sudo 之类照常能输密码
    const r = await ipc.agentExec(sessionId, runId, command, false, true);
    if (findRun(runId)?.state !== "running") return; // 用户已停止收集
    patchRun(runId, {
      state: "done",
      result: { output: r.output, exitCode: r.exitCode, truncated: r.truncated, endedBy: r.endedBy },
    });
  } catch (e) {
    if (findRun(runId)?.state !== "running") return;
    const { text, busy } = explainRunError(e);
    patchRun(runId, { state: "error", error: text, busy });
    return;
  }
  await analyze();
}

/** 把带结果的对话发给 AI,回复接在后面。对话正忙时等它结束再发 */
async function analyze() {
  while (useAiStore.getState().busy) await new Promise((r) => setTimeout(r, 200));
  const before = useAiStore.getState().messages;
  useAiStore.setState({ busy: true });
  try {
    const reply = await ipc.aiAsk(toWire(before, nonce(), true), "", "chat");
    appendIfSameChat(before, { role: "assistant", text: reply });
  } catch (e) {
    appendIfSameChat(before, { role: "assistant", text: friendly(e) });
  } finally {
    useAiStore.setState({ busy: false });
  }
}

/** 等回复期间用户清空了对话,回复就别再塞回去 */
function appendIfSameChat(before: ChatEntry[], entry: ChatEntry) {
  const now = useAiStore.getState().messages;
  if (now.length === 0 && before.length > 0) return;
  useAiStore.setState({ messages: [...now, entry] });
}

function friendly(e: unknown): string {
  const s = String(e);
  if (s.includes("AI_NOT_CONFIGURED")) return "尚未配置可用的 AI 模型 —— 点右上角齿轮添加。";
  return "请求失败:" + s.replace(/^(?:Error:\s*)?[A-Za-z_]+:\s*/, "");
}
