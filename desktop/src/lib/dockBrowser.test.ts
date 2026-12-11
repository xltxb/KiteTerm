/** 右栏文件页签的目录浏览状态 (#70)。 */
import { createDockBrowser } from "./dockBrowser.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) { console.error("FAIL: " + msg); failed++; }
}

type Entry = { name: string; isDir: boolean; size: number; modified: string };
const f = (name: string, isDir = false): Entry => ({ name, isDir, size: 1, modified: "" });

// 可控的假 sftpList:每次调用挂起,由测试决定何时、以什么结果返回
function fakeList() {
  const calls: { sid: string; path: string; resolve: (v: Entry[]) => void; reject: (e: unknown) => void }[] = [];
  const list = (sid: string, path: string) =>
    new Promise<Entry[]>((resolve, reject) => calls.push({ sid, path, resolve, reject }));
  return { list, calls };
}
const tick = () => new Promise((r) => setTimeout(r, 0));

async function main() {
  {
    const { list, calls } = fakeList();
    const b = createDockBrowser(list);
    check(b.view("s1").path === "/" && b.view("s1").files.length === 0, "初始在根目录");
    check(!b.view("s1").loaded, "初始未加载过");
    const p = b.open("s1", "/etc");
    check(b.view("s1").loading, "加载中");
    calls[0].resolve([f("hosts")]);
    await p;
    check(b.view("s1").path === "/etc" && b.view("s1").files[0].name === "hosts" && !b.view("s1").loading, "加载完成");
    check(b.view("s1").loaded, "加载过");
  }
  {
    // 快速连点两个目录,先发的后回来,不能覆盖后发的
    const { list, calls } = fakeList();
    const b = createDockBrowser(list);
    const p1 = b.open("s1", "/a");
    const p2 = b.open("s1", "/b");
    calls[1].resolve([f("in-b")]);
    await p2;
    calls[0].resolve([f("in-a")]);
    await p1;
    check(b.view("s1").path === "/b" && b.view("s1").files[0].name === "in-b", "过时的响应被丢弃");
    check(!b.view("s1").loading, "过时响应不把 loading 改回去");
  }
  {
    // 进不去的目录:留在原位置并显示错误
    const { list, calls } = fakeList();
    const b = createDockBrowser(list);
    const p1 = b.open("s1", "/home");
    calls[0].resolve([f("me", true)]);
    await p1;
    const p2 = b.open("s1", "/root");
    calls[1].reject(new Error("Permission denied"));
    await p2;
    const v = b.view("s1");
    check(v.path === "/home" && v.files[0].name === "me", "失败时保留原目录与列表");
    check(!!v.error && v.error.includes("Permission denied"), "显示错误");
    check(!v.loading, "失败后不再加载中");
    check(v.loaded, "失败不影响已加载过的标记");
    const p3 = b.open("s1", "/tmp");
    check(b.view("s1").error === null, "再次导航清掉错误");
    calls[2].resolve([]);
    await p3;
  }
  {
    // 每个会话各记各的目录
    const { list, calls } = fakeList();
    const b = createDockBrowser(list);
    const p1 = b.open("s1", "/var");
    const p2 = b.open("s2", "/opt");
    calls[0].resolve([]);
    calls[1].resolve([]);
    await Promise.all([p1, p2]);
    check(b.view("s1").path === "/var" && b.view("s2").path === "/opt", "按会话分别记住");
    check(calls[1].sid === "s2", "列目录用对应会话");
    // 一个会话的请求不会让另一个会话的响应作废
    const p3 = b.open("s1", "/x");
    const p4 = b.open("s2", "/y");
    calls[3].resolve([f("y")]);
    calls[2].resolve([f("x")]);
    await Promise.all([p3, p4]);
    check(b.view("s1").path === "/x" && b.view("s2").path === "/y", "会话之间互不影响");
  }
  {
    // 刷新:重新列当前目录;会话关闭后清掉
    const { list, calls } = fakeList();
    const b = createDockBrowser(list);
    const p1 = b.open("s1", "/srv");
    calls[0].resolve([f("old")]);
    await p1;
    const p2 = b.refresh("s1");
    check(calls[1].path === "/srv", "刷新当前目录");
    calls[1].resolve([f("new")]);
    await p2;
    check(b.view("s1").files[0].name === "new", "刷新后更新列表");
    b.forget("s1");
    check(b.view("s1").path === "/" && b.view("s1").files.length === 0, "会话关闭后回到初始状态");
    check(!b.view("s1").loaded, "会话关闭后未加载");
  }
  {
    // 第一次就失败(如 SFTP 子系统没开):也算加载过,避免界面反复重试
    const { list, calls } = fakeList();
    const b = createDockBrowser(list);
    const p = b.open("s1", "/");
    calls[0].reject("subsystem request failed");
    await p;
    check(b.view("s1").loaded && b.view("s1").error === "subsystem request failed", "首次失败也标记已加载");
  }
  {
    // 过时的请求失败了,也不能把错误盖到最新的目录上
    const { list, calls } = fakeList();
    const b = createDockBrowser(list);
    const p1 = b.open("s1", "/slow");
    const p2 = b.open("s1", "/fast");
    calls[1].resolve([f("ok")]);
    await p2;
    calls[0].reject("timeout");
    await p1;
    check(b.view("s1").error === null && b.view("s1").path === "/fast", "过时的失败响应被丢弃");
  }
  {
    // 会话关掉后才回来的响应,不能让它的状态复活
    for (const how of ["forget", "prune"] as const) {
      const { list, calls } = fakeList();
      const b = createDockBrowser(list);
      const p = b.open("s1", "/late");
      if (how === "forget") b.forget("s1"); else b.prune(new Set());
      calls[0].resolve([f("x")]);
      await p;
      check(!b.view("s1").loaded, `${how} 之后到达的响应被丢弃`);
    }
  }
  {
    // 只保留仍然打开的会话
    const { list, calls } = fakeList();
    const b = createDockBrowser(list);
    const p1 = b.open("s1", "/a");
    const p2 = b.open("s2", "/b");
    calls[0].resolve([]);
    calls[1].resolve([]);
    await Promise.all([p1, p2]);
    let n = 0;
    b.subscribe(() => n++);
    b.prune(new Set(["s2"]));
    check(!b.view("s1").loaded && b.view("s2").path === "/b", "清掉已关闭的会话");
    check(n === 1, "有变化时通知一次");
    b.prune(new Set(["s2"]));
    check(n === 1, "没有变化时不通知(避免 effect 里循环渲染)");
  }
  {
    // 状态变化通知订阅者(给 React 重新渲染)
    const { list, calls } = fakeList();
    const b = createDockBrowser(list);
    let n = 0;
    const off = b.subscribe(() => n++);
    const p = b.open("s1", "/");
    calls[0].resolve([]);
    await p;
    check(n >= 2, "开始加载与加载完成都会通知");
    off();
    const before = n;
    const p2 = b.open("s1", "/a");
    calls[1].resolve([]);
    await p2;
    check(n === before, "取消订阅后不再通知");
  }
  {
    // view() 在状态不变时返回同一对象(useSyncExternalStore 需要稳定快照)
    const { list } = fakeList();
    const b = createDockBrowser(list);
    check(b.view("s9") === b.view("s9"), "未加载过的会话返回稳定快照");
    await tick();
  }
}

main().then(() => {
  if (failed) {
    console.error(`dockBrowser: ${failed} 项失败`);
    process.exit(1);
  }
  console.log("dockBrowser: 全部通过");
});
