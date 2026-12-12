/** 移动端底部 Tab (#108):五个 Tab、各屏归属哪个 Tab、移动端隐藏的屏回落到哪里。 */
import { MOBILE_TABS, mobileScreen, tabOf } from "./mobileNav.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) {
    console.error("FAIL: " + msg);
    failed++;
  }
}

check(
  MOBILE_TABS.map((t) => t.label).join(",") === "主机,终端,监控,片段,我的",
  "底部 Tab:主机 / 终端 / 监控 / 片段 / 我的",
);
check(MOBILE_TABS[0].screen === "hosts", "主机在第一位:打开即可连接");

// 各屏归属
check(tabOf("hosts") === "hosts" && tabOf("terminal") === "terminal", "主机、终端各自一个 Tab");
check(tabOf("monitor") === "monitor" && tabOf("snippets") === "snippets", "监控、片段各自一个 Tab");
for (const s of ["sync", "settings", "teams"] as const) check(tabOf(s) === "me", `${s} 归「我的」`);

// 移动端隐藏的屏回落(设计文档「各屏保留 / 隐藏建议」)
for (const s of ["transfer", "forwards", "certs", "keys"] as const) {
  check(mobileScreen(s) === "hosts", `${s} 在移动端隐藏,回落到主机`);
}
for (const s of ["hosts", "terminal", "monitor", "snippets", "sync", "settings", "teams"] as const) {
  check(mobileScreen(s) === s, `${s} 在移动端保留`);
}

if (failed) {
  console.error(`mobileNav: ${failed} 项失败`);
  process.exit(1);
}
console.log("mobileNav: 全部通过");
