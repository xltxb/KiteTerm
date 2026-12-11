/** 远程编辑器的状态 (#71)。 */
import { createRemoteEditor } from "./remoteEditor.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) { console.error("FAIL: " + msg); failed++; }
}

type Saved = { kind: "saved"; hash: string; size: number } | { kind: "conflict"; size: number };

function fakeRemote(initial: string) {
  const r = {
    content: initial,
    hash: "h0",
    writes: [] as { content: string; expected: string; force: boolean }[],
    readFail: null as string | null,
    writeFail: null as string | null,
    async read() {
      if (r.readFail) throw new Error(r.readFail);
      return { content: r.content, size: r.content.length, hash: r.hash };
    },
    async write(content: string, expected: string, force: boolean): Promise<Saved> {
      r.writes.push({ content, expected, force });
      if (r.writeFail) throw new Error(r.writeFail);
      if (!force && expected !== r.hash) return { kind: "conflict", size: r.content.length };
      r.content = content;
      r.hash = "h" + r.writes.length;
      return { kind: "saved", hash: r.hash, size: content.length };
    },
  };
  return r;
}

async function main() {
  {
    const r = fakeRemote("a=1\n");
    const e = createRemoteEditor(r);
    check(e.state().status === "loading", "初始加载中");
    await e.open();
    check(e.state().status === "ready" && e.state().content === "a=1\n" && !e.state().dirty, "加载完成");
    e.edit("a=2\n");
    check(e.state().dirty, "改过即未保存");
    e.edit("a=1\n");
    check(!e.state().dirty, "改回原样不算未保存");
    e.edit("a=2\n");
    await e.save();
    check(r.content === "a=2\n" && r.writes[0].expected === "h0" && !r.writes[0].force, "按打开时的指纹保存");
    check(e.state().status === "ready" && !e.state().dirty, "保存后干净");
    e.edit("a=3\n");
    await e.save();
    check(r.writes[1].expected === "h1", "第二次保存用上次保存返回的新指纹");
  }
  {
    // 打开失败
    const r = fakeRemote("x");
    r.readFail = "看起来是二进制文件";
    const e = createRemoteEditor(r);
    await e.open();
    check(e.state().status === "error" && e.state().error!.includes("二进制"), "打开失败显示原因");
  }
  {
    // 冲突:保留用户的修改,可以重新加载或覆盖
    const r = fakeRemote("v1");
    const e = createRemoteEditor(r);
    await e.open();
    r.content = "v2"; r.hash = "other";
    e.edit("mine");
    await e.save();
    check(e.state().status === "conflict", "远端被改过时进入冲突");
    check(e.state().content === "mine" && e.state().dirty, "冲突时保留用户的修改");
    check(r.content === "v2", "没有写入");
    await e.overwrite();
    check(r.content === "mine" && r.writes[1].force, "覆盖时强制写入");
    check(e.state().status === "ready" && !e.state().dirty, "覆盖后干净");
  }
  {
    const r = fakeRemote("v1");
    const e = createRemoteEditor(r);
    await e.open();
    r.content = "v2"; r.hash = "other";
    e.edit("mine");
    await e.save();
    await e.reload();
    check(e.state().status === "ready" && e.state().content === "v2" && !e.state().dirty, "重新加载放弃修改,用远端最新内容");
    e.edit("v3");
    await e.save();
    check(r.content === "v3", "重新加载后按新指纹可以正常保存");
  }
  {
    // 保存失败(断线等):留在编辑状态,修改不丢
    const r = fakeRemote("v1");
    const e = createRemoteEditor(r);
    await e.open();
    e.edit("mine");
    r.writeFail = "SFTP 通道失败";
    await e.save();
    check(e.state().status === "ready" && e.state().content === "mine" && e.state().dirty, "保存失败修改不丢");
    check(e.state().error!.includes("SFTP"), "显示保存失败原因");
    r.writeFail = null;
    e.edit("mine2");
    check(e.state().error === null, "继续编辑清掉错误");
  }
  {
    // 保存期间继续打字:保存成功后,新打的字仍算未保存
    const r = fakeRemote("v1");
    const e = createRemoteEditor(r);
    await e.open();
    e.edit("a");
    const p = e.save();
    check(e.state().status === "saving", "保存中");
    e.edit("ab");
    await p;
    check(e.state().content === "ab" && e.state().dirty, "保存期间的新修改不被吞掉");
  }
  {
    // 保存中不重复提交;没改动不保存
    const r = fakeRemote("v1");
    const e = createRemoteEditor(r);
    await e.open();
    await e.save();
    check(r.writes.length === 0, "没改动不写");
    e.edit("x");
    const p1 = e.save();
    const p2 = e.save();
    await Promise.all([p1, p2]);
    check(r.writes.length === 1, "保存中再按保存不重复提交");
  }
  {
    // 保存失败后直接重试成功:错误要清掉
    const r = fakeRemote("v1");
    const e = createRemoteEditor(r);
    await e.open();
    e.edit("mine");
    r.writeFail = "断线";
    await e.save();
    r.writeFail = null;
    await e.save();
    check(e.state().error === null && !e.state().dirty, "重试成功后清掉错误");
  }
  {
    // 打开失败后重新加载成功:错误要清掉
    const r = fakeRemote("v1");
    r.readFail = "超时";
    const e = createRemoteEditor(r);
    await e.open();
    r.readFail = null;
    await e.reload();
    check(e.state().status === "ready" && e.state().error === null, "重新加载成功后清掉错误");
  }
  {
    // 加载中、打开失败时不能编辑;不在冲突状态时不能强制覆盖
    const r = fakeRemote("v1");
    const e = createRemoteEditor(r);
    e.edit("too early");
    check(e.state().content === "", "加载中忽略编辑");
    await e.open();
    e.edit("x");
    await e.overwrite();
    check(r.writes.length === 0, "非冲突状态下覆盖无效");
    const r2 = fakeRemote("v1");
    r2.readFail = "二进制";
    const e2 = createRemoteEditor(r2);
    await e2.open();
    e2.edit("x");
    check(e2.state().content === "" && e2.state().status === "error", "打开失败时忽略编辑");
  }
  {
    // 通知订阅者
    const r = fakeRemote("v1");
    const e = createRemoteEditor(r);
    let n = 0;
    e.subscribe(() => n++);
    await e.open();
    check(n >= 1, "状态变化通知");
    const s1 = e.state();
    check(e.state() === s1, "状态不变时返回同一对象");
  }
}

main().then(() => {
  if (failed) {
    console.error(`remoteEditor: ${failed} 项失败`);
    process.exit(1);
  }
  console.log("remoteEditor: 全部通过");
});
