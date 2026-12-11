/** 远程编辑器的状态 (#71)。
 *
 *  - 保存时带上打开(或上次保存)时的内容指纹;远端被改过就进入「冲突」,
 *    用户的修改保留,由用户选「重新加载」(放弃修改)或「覆盖」
 *  - 保存失败(断线等)留在编辑状态,修改不丢
 *  - 保存期间继续打的字,保存完仍算未保存
 *
 *  读写函数由调用方注入,不依赖 React 与 IPC。 */

export type EditorStatus = "loading" | "ready" | "saving" | "conflict" | "error";

export interface EditorState {
  status: EditorStatus;
  content: string;
  /** 与最近一次读出或保存的内容不同 */
  dirty: boolean;
  error: string | null;
}

type Outcome = { kind: "saved"; hash: string; size: number } | { kind: "conflict"; size: number };

export interface RemoteIo {
  read: () => Promise<{ content: string; size: number; hash: string }>;
  write: (content: string, expectedHash: string, force: boolean) => Promise<Outcome>;
}

const msg = (e: unknown) => String(e instanceof Error ? e.message : e);

export function createRemoteEditor(io: RemoteIo) {
  let st: EditorState = { status: "loading", content: "", dirty: false, error: null };
  let saved = "";
  let hash = "";
  const subs = new Set<() => void>();
  const set = (patch: Partial<EditorState>) => {
    st = { ...st, ...patch };
    st.dirty = st.content !== saved;
    subs.forEach((fn) => fn());
  };

  async function load() {
    set({ status: "loading", error: null });
    try {
      const t = await io.read();
      saved = t.content;
      hash = t.hash;
      set({ status: "ready", content: t.content });
    } catch (e) {
      set({ status: "error", error: msg(e) });
    }
  }

  async function write(force: boolean) {
    const content = st.content;
    set({ status: "saving", error: null });
    try {
      const out = await io.write(content, hash, force);
      if (out.kind === "conflict") {
        set({ status: "conflict" });
        return;
      }
      saved = content;
      hash = out.hash;
      set({ status: "ready" });
    } catch (e) {
      set({ status: "ready", error: msg(e) });
    }
  }

  return {
    state: () => st,
    subscribe: (fn: () => void) => {
      subs.add(fn);
      return () => void subs.delete(fn);
    },
    open: load,
    /** 放弃本地修改,重新读远端 */
    reload: load,
    edit: (content: string) => {
      if (st.status === "loading" || st.status === "error") return;
      set({ content, error: null });
    },
    save: async () => {
      if (st.status !== "ready" || !st.dirty) return;
      await write(false);
    },
    /** 冲突时确认覆盖远端 */
    overwrite: async () => {
      if (st.status !== "conflict") return;
      await write(true);
    },
  };
}
