import { useMemo, useState } from "react";
import { Play } from "lucide-react";
import { AiDock } from "@/components/AiDock";
import { DockFiles } from "./DockFiles";
import { DockMonitor } from "./DockMonitor";
import { CastPlayer } from "@/components/CastPlayer";
import { Switch } from "@/components/ui";
import { fmtDuration } from "@/lib/format";
import { useDataStore } from "@/stores/data";
import { useFeaturesStore } from "@/stores/features";
import { useSessionStore } from "@/stores/session";
import { useUiStore } from "@/stores/ui";
import type { Recording } from "@/types";

// 右栏只有 284px,五个页签用短名
const TABS = [
  { key: "snip", label: "片段", title: "快捷片段" },
  { key: "files", label: "文件", title: "当前主机的远端文件" },
  { key: "mon", label: "监控", title: "当前主机的资源占用" },
  { key: "rec", label: "录制", title: "会话录制" },
  { key: "ai", label: "AI", title: "AI 助手" },
] as const;

/** 终端右栏:快捷片段 / 文件 / 监控 / 录制 / AI 助手五选一。 */
export function RightDock() {
  const { rightTab, setRightTab } = useUiStore();
  const { snippets, recordings } = useDataStore();
  const runCommand = useSessionStore((s) => s.runCommand);
  const go = useUiStore((s) => s.go);
  const bump = useDataStore((s) => s.bumpSnippet);
  const [playRec, setPlayRec] = useState<Recording | null>(null);
  const aiOn = useFeaturesStore((s) => s.features.ai);
  const recSyncOn = useFeaturesStore((s) => s.features.recordingSync);
  const setRecordingSync = useDataStore((s) => s.setRecordingSync);
  // AI 关掉时页签消失,若当时正停在 AI 页就退回片段,避免右栏空白
  const tab = rightTab === "ai" && !aiOn ? "snip" : rightTab;

  const quick = useMemo(
    () => [...snippets].sort((a, b) => b.useCount - a.useCount).slice(0, 4),
    [snippets],
  );

  return (
    <div className="dock">
      <div className="dock-seg">
        {TABS.filter((t) => t.key !== "ai" || aiOn).map((t) => (
          <div
            key={t.key}
            className="dock-tab"
            data-active={tab === t.key ? "true" : "false"}
            title={t.title}
            onClick={() => setRightTab(t.key)}
          >
            {t.label}
          </div>
        ))}
      </div>

      {tab === "snip" && (
        <div className="dock-list vscroll">
          {quick.map((q) => (
            <div
              key={q.id}
              className="snip"
              onClick={() => {
                void runCommand(q.command);
                void bump(q.id);
              }}
            >
              <div className="snip-name">{q.name}</div>
              <div className="snip-cmd">{q.command}</div>
            </div>
          ))}
          <div className="link-more" onClick={() => go("snippets")}>
            管理全部片段 →
          </div>
        </div>
      )}

      {tab === "files" && <DockFiles />}
      {tab === "mon" && <DockMonitor />}

      {tab === "rec" && (
        <div className="dock-list vscroll">
          {recordings.map((r) => (
            <div key={r.id} className="snip row gap-10" style={{ cursor: "default" }}>
              <div className="round-btn" title="回放" onClick={() => setPlayRec(r)}>
                <Play size={14} />
              </div>
              <div className="grow lh-snug">
                <div className="snip-name ellipsis mb-0">{r.name}</div>
                <div className="fs-xs t-faint">
                  {r.sessionHost} · {r.startedAt}
                </div>
              </div>
              <span
                title={recSyncOn ? (r.syncEnabled ? "随云同步上传" : "仅本地") : "平台已禁止录制同步"}
                style={{ opacity: recSyncOn ? 1 : 0.45 }}
              >
                <Switch on={r.syncEnabled && recSyncOn} onChange={(on) => recSyncOn && void setRecordingSync(r.id, on)} />
              </span>
              <span className="mono fs-xs t-muted">{fmtDuration(r.durationMs)}</span>
            </div>
          ))}
          <div className="fs-xs t-faint lh-normal" style={{ padding: "4px 2px" }}>
            录制以 asciicast 格式保存;打开开关后随云同步上传(需在同步范围里启用「会话录制」)。
          </div>
        </div>
      )}

      {tab === "ai" && aiOn && <AiDock />}
      {playRec && <CastPlayer recording={playRec} onClose={() => setPlayRec(null)} />}
    </div>
  );
}
