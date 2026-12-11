/** 监控页进程列表的排序与显示 (#69)。 */
import { sortProcs, fmtPct, type Proc } from "./procs.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) { console.error("FAIL: " + msg); failed++; }
}

const p = (pid: number, cpu: number | null, mem: number | null): Proc =>
  ({ pid, user: "root", cpu, mem, elapsed: "00:01", command: "x" + pid });

const list = [p(1, 5, 30), p(2, 50, 1), p(3, 5, 2), p(4, 0, 60)];

check(sortProcs(list, "cpu").map((x) => x.pid).join() === "2,1,3,4", "按 CPU 降序,并列时按 PID 升序");
check(sortProcs(list, "mem").map((x) => x.pid).join() === "4,1,3,2", "按内存降序");
check(list.map((x) => x.pid).join() === "1,2,3,4", "不修改传入的数组");

const bb = [p(9, null, null), p(3, null, null), p(5, 1, 1)];
check(sortProcs(bb, "cpu").map((x) => x.pid).join() === "5,3,9", "没有数值(busybox)排在最后,按 PID 升序");

check(sortProcs([p(7, 5, 0), p(2, 5, 0)], "cpu").map((x) => x.pid).join() === "2,7", "并列时按 PID 升序,与输入顺序无关");
check(sortProcs([p(8, 1, 1), p(6, null, null)], "cpu").map((x) => x.pid).join() === "8,6", "有数值在前(无数值在后输入)");
check(sortProcs([p(6, null, null), p(8, 1, 1)], "cpu").map((x) => x.pid).join() === "8,6", "有数值在前(无数值在前输入)");

check(fmtPct(12.345) === "12.3", "保留一位小数");
check(fmtPct(0) === "0.0", "零");
check(fmtPct(null) === "—", "无数值显示破折号");

if (failed) {
  console.error(`procs: ${failed} 项失败`);
  process.exit(1);
}
console.log("procs: 全部通过");
