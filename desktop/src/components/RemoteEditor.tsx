import { useEffect, useMemo, useRef, useSyncExternalStore } from "react";
import { FileCode, X } from "lucide-react";
import { Button } from "@/components/ui";
import { ipc } from "@/ipc";
import { confirmAction } from "@/lib/dialog";
import { createRemoteEditor } from "@/lib/remoteEditor";

/** SFTP 远程编辑 (#71):在应用内打开远端文本文件,⌘S / Ctrl+S 保存。 */
export function RemoteEditor({
  sessionId,
  hostName,
  path,
  onClose,
}: {
  sessionId: string;
  hostName: string;
  path: string;
  onClose: () => void;
}) {
  const ed = useMemo(
    () =>
      createRemoteEditor({
        read: () => ipc.sftpReadText(sessionId, path),
        write: (content, hash, force) => ipc.sftpWriteText(sessionId, path, content, hash, force),
      }),
    [sessionId, path],
  );
  const st = useSyncExternalStore(ed.subscribe, ed.state);
  const area = useRef<HTMLTextAreaElement>(null);

  useEffect(() => { void ed.open(); }, [ed]);
  useEffect(() => { if (st.status === "ready") area.current?.focus(); }, [st.status]);

  const close = async () => {
    if (ed.state().dirty && !(await confirmAction("有未保存的修改,确定关闭?修改会丢失。", "关闭编辑器"))) return;
    onClose();
  };

  const onKey = (e: React.KeyboardEvent) => {
    // 编辑器里的按键不交给窗口级快捷键(⌘W 关标签、⌘T 开本地终端等)
    e.stopPropagation();
    const mod = e.metaKey || e.ctrlKey;
    const k = e.key.toLowerCase();
    if (mod && k === "s") {
      e.preventDefault();
      void ed.save();
    } else if ((mod && k === "w") || e.key === "Escape") {
      e.preventDefault();
      void close();
    } else if (e.key === "Tab" && !mod && e.target === area.current) {
      // Tab 插入制表符,而不是把焦点移走
      e.preventDefault();
      const t = area.current!;
      t.setRangeText("\t", t.selectionStart, t.selectionEnd, "end");
      ed.edit(t.value);
    }
  };

  const lines = st.content ? st.content.split("\n").length : 0;
  const state =
    st.status === "saving" ? "保存中…" :
    st.status === "loading" ? "读取中…" :
    st.dirty ? "未保存" : st.status === "ready" ? "已保存" : "";

  return (
    <div className="modal-overlay" onKeyDown={onKey}>
      <div className="modal flush remote-editor col" onClick={(e) => e.stopPropagation()}>
        <div className="sheet-head">
          <FileCode size={15} className="t-muted" />
          <span className="mono fs-sm t-muted nowrap">{hostName}:</span>
          <span className="mono fs-sm w-semi t-strong ellipsis grow" title={path}>{path}</span>
          <span className={st.dirty ? "fs-xs t-warning nowrap" : "fs-xs t-faint nowrap"}>{state}</span>
          <X size={16} className="clickable t-muted" onClick={() => void close()} />
        </div>

        {st.status === "conflict" && (
          <div className="alert alert-warning row gap-10 remote-editor-bar">
            <span className="grow">远端文件在你编辑期间被修改了,没有保存。</span>
            <Button variant="secondary" onClick={() => void ed.reload()}>重新加载(放弃我的修改)</Button>
            <Button variant="danger" onClick={() => void ed.overwrite()}>仍然覆盖</Button>
          </div>
        )}
        {st.error && st.status !== "error" && (
          <div className="alert alert-danger remote-editor-bar">保存失败:{st.error}</div>
        )}

        {st.status === "error" ? (
          <div className="grow fs-sm t-danger lh-normal" style={{ padding: 24 }}>{st.error}</div>
        ) : (
          <textarea
            ref={area}
            className="remote-editor-text mono grow"
            value={st.content}
            onChange={(e) => ed.edit(e.target.value)}
            readOnly={st.status === "loading"}
            spellCheck={false}
            autoCapitalize="off"
            autoCorrect="off"
            wrap="off"
          />
        )}

        <div className="row gap-10 bd-top remote-editor-foot">
          <span className="fs-xs t-faint grow">
            {st.status !== "error" && st.status !== "loading" && `${lines} 行 · UTF-8 · 保存时检查远端是否被改过`}
          </span>
          <Button variant="secondary" onClick={() => void close()}>关闭</Button>
          <Button
            onClick={() => void ed.save()}
            disabled={st.status !== "ready" || !st.dirty}
            loading={st.status === "saving"}
          >
            保存 <span className="t-faint fs-xs">{/Mac/i.test(navigator.platform) ? "⌘S" : "Ctrl+S"}</span>
          </Button>
        </div>
      </div>
    </div>
  );
}
