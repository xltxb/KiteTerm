/** 右栏文件页签的目录浏览状态 (#70)。
 *
 *  - 每个会话各记各的目录,切换标签页再回来还在原处
 *  - 快速连点目录时,先发后到的响应作废,不覆盖最新的那次
 *  - 进不去的目录(权限不足等)留在原位置,只显示错误
 *
 *  不依赖 React 与 IPC,列目录函数由调用方注入,便于测试。 */

export interface DockView<E> {
  path: string;
  files: E[];
  loading: boolean;
  error: string | null;
  /** 列过至少一次(成功或失败);界面据此决定要不要自动加载 */
  loaded: boolean;
}

type List<E> = (sessionId: string, path: string) => Promise<E[]>;

export function createDockBrowser<E>(list: List<E>) {
  const empty: DockView<E> = Object.freeze({ path: "/", files: [], loading: false, error: null, loaded: false }) as DockView<E>;
  const views = new Map<string, DockView<E>>();
  const seq = new Map<string, number>();
  const subs = new Set<() => void>();

  const view = (sid: string): DockView<E> => views.get(sid) ?? empty;
  const put = (sid: string, patch: Partial<DockView<E>>) => {
    views.set(sid, { ...view(sid), ...patch });
    subs.forEach((fn) => fn());
  };

  async function open(sid: string, path: string): Promise<void> {
    const n = (seq.get(sid) ?? 0) + 1;
    seq.set(sid, n);
    put(sid, { loading: true, error: null });
    try {
      const files = await list(sid, path);
      if (seq.get(sid) !== n) return;
      put(sid, { path, files, loading: false, loaded: true });
    } catch (e) {
      if (seq.get(sid) !== n) return;
      put(sid, { loading: false, loaded: true, error: String(e instanceof Error ? e.message : e) });
    }
  }

  return {
    view,
    open,
    refresh: (sid: string) => open(sid, view(sid).path),
    /** 会话关闭后丢掉它的状态;仍在路上的响应也一并作废 */
    forget: (sid: string) => {
      seq.set(sid, (seq.get(sid) ?? 0) + 1);
      views.delete(sid);
      subs.forEach((fn) => fn());
    },
    /** 只保留 `live` 里的会话;没有要清的就不通知 */
    prune: (live: ReadonlySet<string>) => {
      const dead = [...views.keys()].filter((sid) => !live.has(sid));
      if (!dead.length) return;
      for (const sid of dead) {
        seq.set(sid, (seq.get(sid) ?? 0) + 1);
        views.delete(sid);
      }
      subs.forEach((fn) => fn());
    },
    subscribe: (fn: () => void) => {
      subs.add(fn);
      return () => void subs.delete(fn);
    },
  };
}
