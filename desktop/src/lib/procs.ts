/** 监控页进程列表的排序与显示 (#69)。 */

export interface Proc {
  pid: number;
  user: string;
  /** busybox 的 ps 没有 %CPU / %MEM 列,此时为 null */
  cpu: number | null;
  mem: number | null;
  elapsed: string;
  command: string;
}

export type ProcSortKey = "cpu" | "mem";

/** 按 CPU 或内存降序;没有数值的排最后,并列时按 PID 升序。返回新数组 */
export function sortProcs(procs: readonly Proc[], key: ProcSortKey): Proc[] {
  return [...procs].sort((a, b) => {
    const x = a[key], y = b[key];
    if (x === null && y !== null) return 1;
    if (y === null && x !== null) return -1;
    if (x !== null && y !== null && x !== y) return y - x;
    return a.pid - b.pid;
  });
}

export function fmtPct(v: number | null): string {
  return v === null ? "—" : v.toFixed(1);
}
