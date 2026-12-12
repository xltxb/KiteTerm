/** 移动端连接生命周期 (#110):回前台 / 网络恢复立即重连、后台遮罩 */
import { reconnectTargets, shouldMask } from "./lifecycle.ts";

let failed = 0;
const eq = (a: unknown, b: unknown, msg: string) => { if (JSON.stringify(a) !== JSON.stringify(b)) { failed++; console.error(`✗ ${msg}: ${JSON.stringify(a)} ≠ ${JSON.stringify(b)}`); } };

const s = (id: string, state: string, kind = "ssh") => ({ id, state, kind });
eq(reconnectTargets([s("a", "connecting"), s("b", "connected"), s("c", "connecting")]), ["a", "c"], "只催正在重连的会话");
eq(reconnectTargets([s("a", "connected"), s("b", "disconnected")]), [], "已连接的不动,免得误杀运行中的程序;已放弃的也不动");
eq(reconnectTargets([s("l", "connecting", "local")]), [], "本地终端不参与");
eq(reconnectTargets([]), [], "没有会话");

eq(shouldMask(true, "hidden", true), true, "手机切后台时遮罩");
eq(shouldMask(true, "visible", false), true, "手机失焦(进多任务切换)时遮罩");
eq(shouldMask(true, "visible", true), false, "前台不遮");
eq(shouldMask(false, "hidden", false), false, "桌面不遮");

if (failed) { console.error(`lifecycle: ${failed} 项失败`); process.exit(1); }
console.log("lifecycle: 全部通过");
