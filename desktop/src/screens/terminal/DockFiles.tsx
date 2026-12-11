import { useEffect, useState, useSyncExternalStore } from "react";
import { ArrowUp, Download, File, Folder, RefreshCw, Server, Upload } from "lucide-react";
import { RemoteEditor } from "@/components/RemoteEditor";
import { ipc } from "@/ipc";
import { fmtBytes } from "@/lib/format";
import { pickDirectory, pickFiles, showError } from "@/lib/dialog";
import { createDockBrowser } from "@/lib/dockBrowser";
import {
  DOCK_UNAVAILABLE, crumbs, dockTarget, downloadRequest, joinRemote, parentRemote, uploadRequests,
} from "@/lib/dockFiles";
import { useSessionStore } from "@/stores/session";
import { useTransferStore } from "@/stores/transfer";
import { useUiStore } from "@/stores/ui";
import type { FileEntry } from "@/types";

/** 全局一份:切走右栏、切换页签再回来,目录位置都还在 */
const browser = createDockBrowser<FileEntry>((sid, path) => ipc.sftpList(sid, path));

/** 终端右栏「文件」页签 (#70):浏览当前标签页主机的远端目录,上传下载走传输队列 */
export function DockFiles() {
  const sessions = useSessionStore((s) => s.sessions);
  const activeId = useSessionStore((s) => s.activeId);
  const target = dockTarget(sessions.find((s) => s.id === activeId));
  const sid = target.ok ? target.sessionId : "";
  const v = useSyncExternalStore(browser.subscribe, () => browser.view(sid));
  const jobs = useTransferStore((s) => s.jobs);
  const initTransfers = useTransferStore((s) => s.init);
  const go = useUiStore((s) => s.go);
  const [editing, setEditing] = useState<string | null>(null);

  useEffect(() => { void initTransfers(); }, [initTransfers]);
  // 第一次切到某个会话时列根目录
  useEffect(() => {
    if (sid && !browser.view(sid).loaded && !browser.view(sid).loading) void browser.open(sid, "/");
  }, [sid]);
  // 关掉的会话不再占着状态
  useEffect(() => {
    browser.prune(new Set(sessions.map((s) => s.id)));
  }, [sessions]);

  if (!target.ok) {
    return <div className="dock-list"><div className="fs-sm t-faint lh-normal">{DOCK_UNAVAILABLE[target.reason]}</div></div>;
  }

  const enqueue = async (reqs: Parameters<typeof ipc.enqueueTransfer>[0][]) => {
    try {
      for (const r of reqs) await ipc.enqueueTransfer(r);
      await initTransfers();
    } catch (e) {
      await showError(`加入传输队列失败:${String(e)}`);
    }
  };
  const upload = async () => {
    const paths = await pickFiles();
    if (paths.length) await enqueue(uploadRequests(sid, v.path, paths));
  };
  const download = async (name: string) => {
    const dir = await pickDirectory();
    if (dir) await enqueue([downloadRequest(sid, v.path, name, dir)]);
  };
  const active = jobs.filter((j) => j.state === "queued" || j.state === "running").length;

  return (
    <div className="dock-list">
      <div className="row gap-8">
        <Server size={14} className="t-muted" />
        <span className="grow mono fs-sm w-semi t-strong ellipsis" title={`${target.hostName} 的远端文件`}>
          {target.hostName}
        </span>
        <span className="icon-btn sm plain" title="上传文件到当前目录" onClick={() => void upload()}><Upload size={14} /></span>
        <span className="icon-btn sm plain" title="刷新" onClick={() => void browser.refresh(sid)}>
          <RefreshCw size={14} style={{ opacity: v.loading ? 0.4 : 1 }} />
        </span>
      </div>
      <div className="dock-crumbs mono fs-xs">
        {crumbs(v.path).map((c, i) => (
          <span key={c.path}>
            {i > 1 && <span className="t-faint sep">/</span>}
            <span className="clickable t-muted" onClick={() => void browser.open(sid, c.path)}>{c.name}</span>
          </span>
        ))}
      </div>
      {v.error && <div className="fs-xs t-danger lh-normal">{v.error}</div>}
      <div className="dock-files vscroll">
        {v.path !== "/" && (
          <div className="dock-file dir hover-row" onClick={() => void browser.open(sid, parentRemote(v.path))}>
            <ArrowUp size={14} /><span className="grow">..</span>
          </div>
        )}
        {v.files.map((f) => (
          <div
            key={f.name}
            className={f.isDir ? "dock-file dir hover-row" : "dock-file hover-row"}
            onClick={() =>
              f.isDir ? void browser.open(sid, joinRemote(v.path, f.name)) : setEditing(joinRemote(v.path, f.name))
            }
            title={f.isDir ? f.modified : `点击编辑 · ${f.modified}`}
          >
            {f.isDir ? <Folder size={14} /> : <File size={14} />}
            <span className="grow ellipsis t-strong">{f.name}</span>
            {!f.isDir && <span className="mono fs-xs t-faint">{fmtBytes(f.size, "—")}</span>}
            {!f.isDir && (
              <span className="icon-btn sm plain" title="下载" onClick={(e) => { e.stopPropagation(); void download(f.name); }}>
                <Download size={13} />
              </span>
            )}
          </div>
        ))}
        {v.loaded && !v.error && v.files.length === 0 && <div className="fs-xs t-faint">空目录</div>}
      </div>
      {editing && (
        <RemoteEditor
          sessionId={sid}
          hostName={target.hostName}
          path={editing}
          onClose={() => {
            setEditing(null);
            void browser.refresh(sid);
          }}
        />
      )}
      <div className="link-more" onClick={() => go("transfer")}>
        {active ? `传输队列 · ${active} 个进行中 →` : "传输队列 →"}
      </div>
    </div>
  );
}
