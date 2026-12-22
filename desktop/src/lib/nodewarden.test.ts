/**
 * NodeWarden 错误分类用例：node --experimental-strip-types src/lib/nodewarden.test.ts
 */
import { nodewardenErrorKind, mergeDialog, runDialogCallbacks } from "./nodewarden.ts";

let failed = 0;
function expect(msg: string, want: string | null) {
  const got = nodewardenErrorKind(msg);
  if (got !== want) { failed++; console.error(`  ✗ ${JSON.stringify(msg)} → ${got}，应为 ${want}`); }
}

expect("NODEWARDEN_LOCKED: x", "locked");
expect("invoke error: NODEWARDEN_NOT_CONFIGURED: y", "notConfigured");
expect("TWO_FACTOR_REQUIRED: z", "twoFactor");
expect("认证失败", null);
expect("", null);

// 对话框已开时再次请求:回调排队不丢,登录模式优先
{
  const calls: string[] = [];
  let d = mergeDialog(null, "unlock", () => calls.push("a"));
  d = mergeDialog(d, "unlock", () => calls.push("b"));
  d = mergeDialog(d, "unlock");
  if (d.mode !== "unlock" || d.callbacks.length !== 2) { failed++; console.error("  ✗ 回调应排队为 2 个"); }
  d = mergeDialog(d, "login", () => calls.push("c"));
  if (d.mode !== "login") { failed++; console.error("  ✗ 未登录请求应切到登录模式"); }
  if (mergeDialog(d, "unlock").mode !== "login") { failed++; console.error("  ✗ 已是登录模式不应退回解锁"); }
  runDialogCallbacks(d);
  if (calls.join(",") !== "a,b,c") { failed++; console.error(`  ✗ 回调应全部按序执行,实际 ${calls}`); }
}

if (failed) { console.error(`nodewarden: ${failed} 个用例失败`); process.exit(1); }
console.log("nodewarden: 全部通过");
