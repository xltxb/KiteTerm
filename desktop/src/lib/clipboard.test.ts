/** 先取数据再写剪贴板 (#66)。
 *
 *  macOS 的 WKWebView 要求在点击那一刻发起剪贴板写入,先 await 一次 IPC 再
 *  writeText 会被拒。用 ClipboardItem 携带 Promise,点击时同步发起写入。 */
import { copyLater } from "./clipboard.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) { console.error("FAIL: " + msg); failed++; }
}

class FakeItem {
  items: Record<string, Promise<Blob>>;
  constructor(items: Record<string, Promise<Blob>>) { this.items = items; }
}

{
  const calls: string[] = [];
  let resolveText!: (s: string) => void;
  const text = new Promise<string>((r) => { resolveText = r; });
  const clip = {
    write: async (items: FakeItem[]) => {
      calls.push("write");
      const blob = await items[0].items["text/plain"];
      calls.push("got:" + (await blob.text()));
    },
    writeText: async () => { calls.push("writeText"); },
  };
  const done = copyLater(text, clip as never, FakeItem as never);
  check(calls[0] === "write", "数据还没取回就已经发起写入(仍在点击的同步阶段)");
  resolveText("ssh-ed25519 AAAA");
  await done;
  check(calls.includes("got:ssh-ed25519 AAAA"), "写入的是取回的内容");
  check(!calls.includes("writeText"), "支持 ClipboardItem 时不再用 writeText");
}

{
  const calls: string[] = [];
  const clip = { writeText: async (t: string) => { calls.push("writeText:" + t); } };
  await copyLater(Promise.resolve("abc"), clip as never, undefined);
  check(calls[0] === "writeText:abc", "不支持 ClipboardItem 时退回 writeText");
}

{
  let rejected = false;
  const clip = { write: async () => { throw new Error("NotAllowedError"); } };
  try { await copyLater(Promise.resolve("x"), clip as never, FakeItem as never); } catch { rejected = true; }
  check(rejected, "写入失败要抛出,调用方才能提示用户");
}

if (failed) {
  console.error(`clipboard: ${failed} 项失败`);
  process.exit(1);
}
console.log("clipboard: 全部通过");
