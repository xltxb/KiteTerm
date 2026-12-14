/** 远程吊销设备的前端逻辑 (#112) */
import assert from "node:assert/strict";
import { deviceErrorKind, revokePrompt, sortDevices } from "./devices.ts";
import type { PlatformDevice } from "./devices.ts";

const d = (id: string, lastSeenAt: string | null, current = false): PlatformDevice => ({
  deviceId: id, name: id, kind: "laptop", lastSeenAt, current,
});

// 错误分类:被吊销要整页重载(本地数据已清),旧平台不支持要给出说明而不是报错
assert.equal(deviceErrorKind("DEVICE_REVOKED: 此设备已在其他设备上被吊销"), "revoked");
assert.equal(deviceErrorKind(new Error("UNSUPPORTED: 管理平台尚不支持设备管理")), "unsupported");
assert.equal(deviceErrorKind("LOGIN_REQUIRED: 登录已失效"), "login");
assert.equal(deviceErrorKind("无法连接管理平台: timeout"), "other");
// 只认开头的错误码,消息正文里提到不算
assert.equal(deviceErrorKind("无法连接: 返回 DEVICE_REVOKED 字样"), "other");

// 排序:本机最前,其余按最近在线倒序,从没在线过的排最后
assert.deepEqual(
  sortDevices([d("a", "2026-12-01T00:00:00Z"), d("never", null), d("me", "2026-01-01T00:00:00Z", true), d("b", "2026-12-10T00:00:00Z")])
    .map((x) => x.deviceId),
  ["me", "b", "a", "never"],
);
const input = [d("x", null), d("me", null, true)];
sortDevices(input);
assert.deepEqual(input.map((x) => x.deviceId), ["x", "me"], "不改原数组");

// 确认文案:写明设备名,并说清楚吊销做不到什么
const p = revokePrompt(d("老 iPhone", null));
assert.ok(p.includes("老 iPhone"));
assert.ok(p.includes("下次联网"), p);
assert.ok(p.includes("离线"), p);

console.log("devices: 全部通过");
