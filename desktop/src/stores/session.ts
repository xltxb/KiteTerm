import { applyMods, NO_MODS, type Mods } from "@/lib/mobileKeys";
import { create, type StoreApi } from "zustand";
import type { IdleProbe } from "@/lib/bridgeIdle";
import { Terminal } from "@xterm/xterm";
import { ipc } from "@/ipc";
import { mirrorTargets } from "@/lib/broadcast";
import { analyzeInput, pasteConfirmText } from "@/lib/paste";
import { clipboardAction } from "@/lib/terminalKeys";
import { confirmAction, pickDirectory, pickFiles, showError } from "@/lib/dialog";
import { looksLikeError } from "@/lib/errorDetect";
import { looksLikeNaturalLanguage, stripPrompt } from "@/lib/nlDetect";
import { terminalTheme } from "@/theme/terminal";
import { attachHighlighter, type TermHighlighter } from "@/lib/termHighlight";
import type { SessionInfo } from "@/types";

/**
 * xterm 实例不放进 store(非可序列化、更新频繁),模块级注册表按会话 ID 持有;
 * 会话存续期间保留实例,切标签仅重新挂载 DOM,输出缓冲不丢失。
 */
const terminals = new Map<string, Terminal>();
/** 每个会话的输出高亮层(见 lib/termHighlight.ts),随终端一起创建/销毁 */
const highlighters = new Map<string, TermHighlighter>();
/** 设置里的「输出高亮」开关;由 setHighlightEnabled 同步进来 */
let highlightOn = true;

/** 开关输出高亮:关掉时清除所有已叠的颜色,打开时按当前视口重画 */
export function setHighlightEnabled(on: boolean): void {
  if (on === highlightOn) return;
  highlightOn = on;
  for (const h of highlighters.values()) h.refresh();
}
/** 每个会话最后一次按键的时间,外部工具执行命令前据此判断用户是否在打字 (#82) */
const lastKeyAt = new Map<string, number>();

/**
 * 密码认证主机在本次运行期间用过的密码,按主机 ID 记住(仅内存,不落盘),
 * 复制标签页时直接复用,免得再弹一次密码框;退出应用即失效。
 */
const passwords = new Map<string, string>();

export function getTerminal(id: string): Terminal | undefined {
  return terminals.get(id);
}

/** 主题切换后重新给所有存活的终端上色。
 *
 *  xterm 的 theme 是创建时快照的 CSS 变量取值,不会自己跟着 data-theme 变 ——
 *  后台标签页的实例也在这个表里,所以必须整表刷一遍,不能只刷当前挂载的那个。 */
export function retheme(): void {
  const theme = terminalTheme();
  for (const term of terminals.values()) {
    term.options.theme = theme;
  }
  for (const h of highlighters.values()) h.refresh();
}

/** 提取会话终端最近 maxLines 行输出(AI 助手上下文用) */
export function getTerminalContext(id: string, maxLines = 80): string {
  const term = terminals.get(id);
  if (!term) return "";
  const buf = term.buffer.active;
  const end = buf.baseY + buf.cursorY;
  const start = Math.max(0, end - maxLines);
  const lines: string[] = [];
  for (let i = start; i <= end; i++) {
    lines.push(buf.getLine(i)?.translateToString(true) ?? "");
  }
  return lines.join("\n").trim();
}

/** 读取光标所在行里用户已输入的部分(去掉 shell 提示符) */
/** 外部工具执行命令前的空闲检查所需的终端状态;终端不存在时返回 undefined */
export function idleProbe(id: string): IdleProbe | undefined {
  const term = terminals.get(id);
  if (!term) return undefined;
  return {
    alternate: term.buffer.active.type === "alternate",
    inputLine: readCurrentInputLine(id),
    lastKeyAt: lastKeyAt.get(id),
    now: Date.now(),
  };
}

export function readCurrentInputLine(id: string): string {
  const term = terminals.get(id);
  if (!term) return "";
  const buf = term.buffer.active;
  const raw = buf.getLine(buf.baseY + buf.cursorY)?.translateToString(true) ?? "";
  return stripPrompt(raw);
}

/** 被拦下的白话输入,等待 AI 处理 */
export interface PendingAiInput {
  sessionId: string;
  text: string;
}

/** 疑似命令失败时给出的提示 —— 只对当前活跃会话生效 */
export interface ErrorHint {
  sessionId: string;
  snippet: string;
}

interface SessionState {
  sessions: SessionInfo[];
  activeId: string | null;
  wired: boolean;
  /** 终端里敲了白话并回车 —— 由终端界面接手交给 AI */
  pendingAiInput: PendingAiInput | null;
  /** 运行期开关,由设置同步 */
  nlEnabled: boolean;
  setNlEnabled: (on: boolean) => void;
  clearPendingAiInput: () => void;
  /** 疑似出错的最近输出片段,命中即在终端左下角提示「AI 诊断」 */
  errorHint: ErrorHint | null;
  /** 运行期开关,由「错误诊断提示」子功能门禁同步 */
  diagnoseEnabled: boolean;
  setDiagnoseEnabled: (on: boolean) => void;
  clearErrorHint: () => void;
  /** 清掉终端当前行(Ctrl+U + Ctrl+K),用于把白话替换成真正的命令 */
  clearInputLine: (id: string) => Promise<void>;
  open: (hostId: string, password?: string) => Promise<string>;
  /** 打开本地终端 */
  openLocal: () => Promise<string>;
  /** 复制一个标签页:对同一主机再开一条会话(本地终端则再开一个本地终端) */
  duplicate: (id: string) => Promise<string>;
  /** 输入镜像:开启后当前终端的每个按键同步下发到所有已连接的 SSH 会话 */
  mirror: boolean;
  toggleMirror: () => void;
  /** 移动端按键栏的 Ctrl / Alt 粘滞状态 (#109);桌面上恒为 off */
  mods: Mods;
  setMods: (m: Mods) => void;
  close: (id: string) => Promise<void>;
  setActive: (id: string) => void;
  /** 往会话里写命令。传了 `sessionId` 就写进那个会话并切过去,否则写进当前活跃会话 */
  runCommand: (command: string, sessionId?: string) => Promise<void>;
  /** 切到这个会话并让终端获得焦点,让用户看得见命令写进了哪里 */
  focusSession: (id: string) => void;
  toggleRecording: (id: string) => Promise<void>;
  wire: () => void;
}

const IS_MAC = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform || navigator.userAgent);

/** 为一条已由后端打开的会话创建 xterm、挂接输入与尺寸,并登记到 store */
function attach(
  info: SessionInfo,
  set: StoreApi<SessionState>["setState"],
  get: () => SessionState,
): string {
  const term = new Terminal({
    fontFamily: '"JetBrains Mono", "SF Mono", ui-monospace, Menlo, monospace',
    fontSize: 13,
    // 行距别再往上调:xterm 的方块/竖线光标永远撑满整格,1.2 时光标≈16px,
    // 才对得上原型里 8×15px 的小方块;原型的 1.75 行距在 xterm 里换不来同样的光标。
    lineHeight: 1.2,
    cursorBlink: true,
    scrollback: 10_000,
    theme: terminalTheme(),
    // registerDecoration 在 xterm 5 仍属 proposed API,输出高亮(lib/termHighlight.ts)需要它
    allowProposedApi: true,
  });
  // 输入镜像开启时按键要下发到多条会话,统一走这里;关闭时等价于只写本会话
  const dispatch = (data: string) => {
    for (const target of mirrorTargets(info.id, get().sessions, get().mirror)) {
      void ipc.writeSession(target, data);
    }
  };
  term.onData((raw) => {
    lastKeyAt.set(info.id, Date.now());
    // 按键栏的 Ctrl / Alt 粘滞:软键盘打出的单个字符按修饰改写(c → ^C)
    const modded = applyMods(raw, get().mods);
    if (modded.mods !== get().mods) set({ mods: modded.mods });
    const data = modded.data;
    // 用户按下回车即视为「开始一条新命令」,先清掉上一条残留的错误提示
    if (data === "\r") set({ errorHint: null });
    // 白话直连:光标行是自然语言而非命令时,拦下回车交给 AI
    // (只拦单独的回车键;粘贴进来的整块内容不在此列)
    if (data === "\r" && get().nlEnabled) {
      const line = readCurrentInputLine(info.id);
      if (looksLikeNaturalLanguage(line)) {
        set({ pendingAiInput: { sessionId: info.id, text: line.replace(/^\?\s*/, "") } });
        return; // 回车不下发,原文留在行内 —— 用户取消也不丢输入
      }
    }
    // 粘贴护栏:粘贴内容剔除控制字符;多行粘贴需确认,防止误执行 (#67)。
    // 确认框是异步的(见 lib/dialog.ts),所以要等确认后再下发,不能先写再问。
    const input = analyzeInput(data);
    if (input.kind === "paste") {
      if (!input.multiline) return dispatch(input.data);
      const targets = mirrorTargets(info.id, get().sessions, get().mirror).length;
      void confirmAction(pasteConfirmText(input, targets), "确认粘贴").then((ok) => {
        if (ok) dispatch(input.data);
      });
      return;
    }
    dispatch(data);
  });
  // Windows 上的复制粘贴快捷键 (#65)。复制直接写剪贴板;粘贴不拦默认行为,
  // 让浏览器触发 paste 事件,由 xterm 照常处理并经过上面的粘贴护栏
  term.attachCustomKeyEventHandler((ev) => {
    const action = clipboardAction(ev, term.hasSelection(), IS_MAC);
    if (!action) return true;
    if (action === "copy" && ev.type === "keydown") {
      ev.preventDefault();
      const text = term.getSelection();
      if (text) void navigator.clipboard.writeText(text).catch(() => {});
      // 与 Windows Terminal 一致:Ctrl+C 复制后清掉选区,下一次 Ctrl+C 就是中断
      if (!ev.shiftKey) term.clearSelection();
    }
    return false;
  });
  term.onResize(({ cols, rows }) => void ipc.resizeSession(info.id, cols, rows));
  terminals.set(info.id, term);
  highlighters.set(info.id, attachHighlighter(term, () => highlightOn));
  set((s) => ({ sessions: [...s.sessions, info], activeId: info.id }));
  return info.id;
}

export const useSessionStore = create<SessionState>((set, get) => ({
  sessions: [],
  activeId: null,
  wired: false,
  pendingAiInput: null,
  nlEnabled: true,
  errorHint: null,
  diagnoseEnabled: true,
  mirror: false,
  mods: NO_MODS,
  setMods: (m) => set({ mods: m }),

  setNlEnabled: (on) => set({ nlEnabled: on }),
  clearPendingAiInput: () => set({ pendingAiInput: null }),
  setDiagnoseEnabled: (on) => set({ diagnoseEnabled: on }),
  clearErrorHint: () => set({ errorHint: null }),
  toggleMirror: () => set((s) => ({ mirror: !s.mirror })),

  clearInputLine: async (id) => {
    // Ctrl+U 清到行首,Ctrl+K 清到行尾 —— 覆盖光标在中间的情况
    await ipc.writeSession(id, "\x15\x0b");
  },

  wire: () => {
    if (get().wired) return;
    set({ wired: true });
    // 疑似出错的判定去抖:只盯着当前活跃会话,数据静默 350ms 后再看最近几行是否像错误,
    // 避免大段刷屏输出时每帧都扫一遍
    let debounce: ReturnType<typeof setTimeout> | null = null;
    ipc.onSessionData((id, data) => {
      terminals.get(id)?.write(data);
      if (!get().diagnoseEnabled || id !== get().activeId) return;
      if (debounce) clearTimeout(debounce);
      debounce = setTimeout(() => {
        const ctx = getTerminalContext(id, 8);
        const lines = ctx.split("\n");
        if (looksLikeError(lines)) set({ errorHint: { sessionId: id, snippet: lines.slice(-3).join("\n") } });
      }, 350);
    });
    ipc.onSessionState((info) => {
      set((s) => ({
        sessions: s.sessions.some((x) => x.id === info.id)
          ? s.sessions.map((x) => (x.id === info.id ? info : x))
          : s.sessions,
      }));
    });
    // 远端跑 rz 时后端发出此事件,弹多选文件框回传选中的本地路径(取消则传空数组)
    ipc.onZmodemPickFiles((sessionId) => {
      // 对话框被拒绝(用户取消/异常)时回传空数组,解除后端对 SendFiles 的等待(等同取消)
      void pickFiles()
        .then((paths) => ipc.zmodemSendFiles(sessionId, paths))
        .catch(() => ipc.zmodemSendFiles(sessionId, []));
    });
    // 远端跑 sz 时后端发出此事件,弹目录选择框回传保存位置(取消/异常则传 null,后端中止 sz)
    ipc.onZmodemPickDir((sessionId, defaultDir) => {
      void pickDirectory(defaultDir || undefined)
        .then((dir) => ipc.zmodemReceiveInto(sessionId, dir))
        .catch(() => ipc.zmodemReceiveInto(sessionId, null));
    });
  },

  open: async (hostId, password) => {
    get().wire();
    const info = await ipc.openSession(hostId, password);
    if (password !== undefined) passwords.set(hostId, password);
    return attach(info, set, get);
  },

  openLocal: async () => {
    get().wire();
    let info: SessionInfo;
    try {
      info = await ipc.openLocalSession();
    } catch (e) {
      // PTY 或 shell 启动失败:弹原生提示,不抛给调用方(入口都是 fire-and-forget)
      void showError(String(e), "打开本地终端失败");
      return "";
    }
    return attach(info, set, get);
  },

  duplicate: async (id) => {
    const src = get().sessions.find((x) => x.id === id);
    if (!src) return "";
    if (src.kind === "local") return get().openLocal();
    try {
      return await get().open(src.hostId, passwords.get(src.hostId));
    } catch (e) {
      // 入口是双击标签(fire-and-forget),失败弹原生提示;
      // 密码缓存缺失或指纹变更等情况提示用户回主机列表重新连接
      void showError(String(e), `复制「${src.hostName}」标签页失败`);
      return "";
    }
  },

  close: async (id) => {
    await ipc.closeSession(id);
    highlighters.get(id)?.dispose();
    highlighters.delete(id);
    terminals.get(id)?.dispose();
    terminals.delete(id);
    lastKeyAt.delete(id);
    set((s) => {
      const sessions = s.sessions.filter((x) => x.id !== id);
      return {
        sessions,
        activeId: s.activeId === id ? (sessions[sessions.length - 1]?.id ?? null) : s.activeId,
      };
    });
  },

  setActive: (id) => set({ activeId: id }),

  focusSession: (id) => {
    if (id !== get().activeId) set({ activeId: id });
    set({ errorHint: null });
    terminals.get(id)?.focus();
  },

  runCommand: async (command, sessionId) => {
    const activeId = sessionId ?? get().activeId;
    if (!activeId) return;
    // 指定的会话不在前台时切过去,让用户看得见命令写进了哪里
    get().focusSession(activeId);
    // {{cursor}} 占位符:写入占位符前后的内容,把光标移回占位处停留待编辑,不自动执行
    const marker = "{{cursor}}";
    const at = command.indexOf(marker);
    if (at >= 0) {
      const before = command.slice(0, at);
      const after = command.slice(at + marker.length);
      const left = "\x1b[D".repeat(after.length);
      await ipc.writeSession(activeId, before + after + left);
      return;
    }
    await ipc.writeSession(activeId, command + "\r");
  },

  toggleRecording: async (id) => {
    const s = get().sessions.find((x) => x.id === id);
    if (!s) return;
    if (s.recording) await ipc.stopRecording(id);
    else await ipc.startRecording(id);
  },
}));
