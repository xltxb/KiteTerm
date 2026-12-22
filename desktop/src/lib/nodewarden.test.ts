/**
 * NodeWarden 错误分类用例：node --experimental-strip-types src/lib/nodewarden.test.ts
 */
import { nodewardenErrorKind } from "./nodewarden.ts";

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

if (failed) { console.error(`nodewarden: ${failed} 个用例失败`); process.exit(1); }
console.log("nodewarden: 全部通过");
