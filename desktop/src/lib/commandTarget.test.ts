/** AI 命令栏的写入目标自检 (#31)。
 *
 *  命令是针对打开命令栏时那个会话的输出生成的,写入也必须落在那个会话 ——
 *  用户中途切到别的标签页,命令不能跟着跑到别的主机上。 */
import { commandBarKey, commandTarget } from "./commandTarget.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) { console.error("FAIL: " + msg); failed++; }
}

check(commandTarget("a", ["a", "b"]) === "a", "打开时的会话还在:写入它");
check(commandTarget("a", ["b"]) === null, "打开时的会话已关闭:不写入,不能改写到当前活跃会话");
check(commandTarget(null, ["a"]) === null, "打开时没有会话:不写入");

// 从终端白话打开的命令栏按会话绑定。命令栏开着时白话换成了另一个会话的,
// 必须换一个新实例,不能沿用旧绑定把命令写进旧会话 (#41)
check(commandBarKey({ sessionId: "a", text: "看磁盘" }) !== commandBarKey({ sessionId: "b", text: "看磁盘" }),
  "会话不同,key 不同");
check(commandBarKey({ sessionId: "a", text: "看磁盘" }) !== commandBarKey({ sessionId: "a", text: "看内存" }),
  "同一会话换了白话,key 也不同,否则还显示上一句生成的命令");
check(commandBarKey({ sessionId: "a:b", text: "c" }) !== commandBarKey({ sessionId: "a", text: "b:c" }),
  "拼接不能撞车");
check(commandBarKey({ sessionId: "a", text: "看磁盘" }) === commandBarKey({ sessionId: "a", text: "看磁盘" }),
  "同一条白话 key 稳定");

if (failed) {
  console.error(`commandTarget: ${failed} 项失败`);
  process.exit(1);
}
console.log("commandTarget: 全部通过");
