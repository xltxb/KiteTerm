/** 移动端监控概览、片段一键发送、设置子集 (#111) */
import { overviewOrder, snippetTarget, settingsSubset } from "./mobileView.ts";

let failed = 0;
const check = (ok: boolean, msg: string) => { if (!ok) { failed++; console.error("✗ " + msg); } };
const eq = (a: unknown, b: unknown, msg: string) => check(JSON.stringify(a) === JSON.stringify(b), `${msg}: ${JSON.stringify(a)} ≠ ${JSON.stringify(b)}`);

const ss = (id: string, hostId: string, state = "connected", kind = "ssh") => ({ id, hostId, state, kind });

// —— 片段发送目标 ——
eq(snippetTarget([ss("a", "h1"), ss("b", "h2")], "b"), { kind: "send", sessionId: "b" }, "优先发给当前会话");
eq(snippetTarget([ss("a", "h1"), ss("b", "h2")], null), { kind: "send", sessionId: "a" }, "没有当前会话时发给第一个已连接会话");
eq(snippetTarget([ss("a", "h1", "connecting"), ss("b", "h2")], "a"), { kind: "send", sessionId: "b" }, "当前会话未连接时改发已连接的");
eq(snippetTarget([ss("a", "h1", "broken")], "a"), { kind: "connect" }, "没有已连接会话时去连主机");
eq(snippetTarget([], null), { kind: "connect" }, "没有会话");
eq(snippetTarget([ss("l", "", "connected", "local"), ss("b", "h2")], "l"), { kind: "send", sessionId: "l" }, "桌面上当前是本地终端也照发");
eq(snippetTarget([ss("a", "h1"), ss("b", "h2")], "zzz"), { kind: "send", sessionId: "a" }, "当前 id 已失效");

// —— 监控概览排序 ——
const sm = (hostId: string) => ({ hostId });
eq(overviewOrder([sm("h1"), sm("h2"), sm("h3")], "h2").map((s) => s.hostId), ["h2", "h1", "h3"], "当前主机排第一");
eq(overviewOrder([sm("h1"), sm("h2")], null).map((s) => s.hostId), ["h1", "h2"], "无当前主机保持原序");
eq(overviewOrder([sm("h1"), sm("h2")], "hx").map((s) => s.hostId), ["h1", "h2"], "当前主机无样本保持原序");
const src = [sm("h1"), sm("h2")];
overviewOrder(src, "h2");
eq(src.map((s) => s.hostId), ["h1", "h2"], "不改动传入的数组");

// —— 设置子集 ——
const desk = settingsSubset(false, true);
eq(desk.behaviors, ["restoreSessions", "autoReconnect", "confirmOnQuit", "naturalLanguageInput"], "桌面全部行为");
check(desk.fontFamily && desk.cursorBlink && desk.transfer && desk.bridge && desk.shortcuts, "桌面全部分区");
eq(settingsSubset(false, false).behaviors, ["restoreSessions", "autoReconnect", "confirmOnQuit"], "AI 关闭时去掉白话直连");
const mob = settingsSubset(true, true);
eq(mob.behaviors, ["autoReconnect"], "手机只留自动重连");
check(!mob.fontFamily && !mob.cursorBlink && !mob.transfer && !mob.bridge && !mob.shortcuts, "手机隐藏字体、光标、传输、外部工具、快捷键");

check(desk.nodewarden === true, "桌面显示 NodeWarden");
check(mob.nodewarden === true, "手机也显示 NodeWarden");

if (failed) { console.error(`mobileView: ${failed} 项失败`); process.exit(1); }
console.log("mobileView: 全部通过");
