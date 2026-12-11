/** 先取数据再写剪贴板 (#66)。
 *
 *  macOS 的 WKWebView 要求在用户点击的那一刻发起剪贴板写入,先 await 一次 IPC
 *  再 writeText 会被拒(NotAllowedError)。ClipboardItem 可以携带 Promise:
 *  点击时同步发起写入,数据随后再到。不支持时退回 writeText。失败会抛出,由调用方提示。 */
export async function copyLater(
  text: Promise<string>,
  clip: Pick<Clipboard, "write" | "writeText"> = navigator.clipboard,
  Item: typeof ClipboardItem | undefined = globalThis.ClipboardItem,
): Promise<void> {
  if (Item && clip.write) {
    const blob = text.then((t) => new Blob([t], { type: "text/plain" }));
    await clip.write([new Item({ "text/plain": blob })]);
    return;
  }
  await clip.writeText(await text);
}
