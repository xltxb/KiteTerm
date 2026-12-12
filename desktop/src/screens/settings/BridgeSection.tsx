import { useCallback, useEffect, useState } from "react";
import { ipc } from "@/ipc";
import { Badge, Button, Segmented, Switch } from "@/components/ui";
import { confirmAction, showError } from "@/lib/dialog";
import { MCP_CLIENTS, mcpConfig, type McpClient } from "@/lib/mcpConfig";
import type { BridgeActivity, BridgeCliInfo, BridgeClient, BridgeStatus } from "@/types";

const ACTION_LABEL: Record<string, string> = { screen_read: "读屏", screen_denied: "拒绝读屏", command_run: "只读执行", command_approved: "批准执行", command_denied: "拒绝执行" };
const ACTIVITY_SHOWN = 20;

function when(iso: string | null): string {
  if (!iso) return "从未使用";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

/** 设置 → 外部工具 (#79):本机接口总开关(默认关)、已配对的工具与撤销;读屏许可与活动日志 (#81);
 *  命令行工具与 MCP 配置 (#85) */
export function BridgeSection() {
  const [status, setStatus] = useState<BridgeStatus | null>(null);
  const [clients, setClients] = useState<BridgeClient[]>([]);
  const [activity, setActivity] = useState<BridgeActivity[]>([]);
  const [showAll, setShowAll] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [cli, setCli] = useState<BridgeCliInfo | null>(null);
  const [mcpClient, setMcpClient] = useState<McpClient>("claude");
  const [copied, setCopied] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const [s, c, a] = await Promise.all([ipc.bridgeStatus(), ipc.bridgeClients(), ipc.bridgeActivity()]);
      setStatus(s);
      setClients(c);
      setActivity(a);
    } catch (e) {
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    ipc.bridgeCliInfo().then(setCli, () => {});
  }, []);

  useEffect(() => {
    void refresh();
    const a = ipc.onBridgeClientsChanged(() => void refresh());
    const b = ipc.onBridgeActivityChanged(() => void ipc.bridgeActivity().then(setActivity, () => {}));
    return () => {
      a();
      b();
    };
  }, [refresh]);

  const setPolicy = async (policy: "ask" | "always") => {
    try {
      setStatus(await ipc.bridgeSetScreenPolicy(policy));
    } catch (e) {
      setError(String(e));
    }
  };

  const toggle = async (on: boolean) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      setStatus(await ipc.bridgeSetEnabled(on));
      setClients(await ipc.bridgeClients());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const installCli = async () => {
    try {
      setCli(await ipc.bridgeInstallCli());
    } catch (e) {
      await showError(`安装命令行工具失败:${String(e)}`);
    }
  };

  const snippet = cli ? mcpConfig(mcpClient, cli.path, cli.os) : null;
  const copySnippet = async () => {
    if (!snippet) return;
    try {
      // 数据已在手,点击时直接写剪贴板 (#66)
      await navigator.clipboard.writeText(snippet.text);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch (e) {
      await showError(`复制失败:${String(e)}`);
    }
  };

  const revoke = async (c: BridgeClient) => {
    if (!(await confirmAction(`撤销「${c.name}」后它会立即断开,需要重新运行 kite pair 才能再用。`, "撤销访问"))) return;
    await ipc.bridgeRevoke(c.id);
    void refresh();
  };

  const revokeAll = async () => {
    if (!(await confirmAction("撤销全部已配对的工具?它们会立即断开。", "撤销全部"))) return;
    await ipc.bridgeRevokeAll();
    void refresh();
  };

  return (
    <div className="card pad-band mb-16">
      <div className="settings-section-title">外部工具</div>
      <div className="settings-row">
        <div className="grow lh-snug">
          <div className="w-semi fs-md t-strong">允许本机工具访问</div>
          <div className="fs-sm t-faint">
            让 Claude Code、Codex 等通过 kite 命令行使用 KiteTerm 里的主机与会话;每个工具需先运行 kite pair,并在弹窗里确认
          </div>
        </div>
        <Switch on={!!status?.enabled} onChange={(on) => void toggle(on)} />
      </div>
      {status?.enabled && (
        <div className="fs-sm lh-snug py-6">
          {status.blocked ? (
            <span className="t-danger">管理员已关闭外部工具访问,本机接口暂停监听;重新开放后会自动恢复</span>
          ) : status.listening ? (
            <span className="t-muted">
              正在监听 <span className="mono">{status.endpoint}</span>
            </span>
          ) : (
            <span className="t-danger">{status.error ?? "未在监听"}</span>
          )}
        </div>
      )}
      {error && <div className="alert alert-danger mt-8">{error}</div>}

      <div className="settings-row">
        <div className="grow lh-snug">
          <div className="w-semi fs-md t-strong">读屏许可</div>
          <div className="fs-sm t-faint">
            屏幕与回滚里的内容会交给外部工具及其 AI 服务商;私钥块与常见令牌会尽量隐藏,但不能保证
          </div>
        </div>
        <Segmented
          options={[
            { value: "ask", label: "每个会话首次确认" },
            { value: "always", label: "始终允许" },
          ]}
          value={status?.screenPolicy ?? "ask"}
          onChange={(v) => void setPolicy(v)}
        />
      </div>

      {cli && (
        <>
          <div className="settings-row">
            <div className="grow lh-snug">
              <div className="w-semi fs-md t-strong">命令行工具 kite</div>
              {cli.exists ? (
                <div className="fs-sm t-faint mono ellipsis">{cli.path}</div>
              ) : (
                <div className="fs-sm t-danger">没有找到 kite(开发版需先构建,安装包里会随应用一起安装)</div>
              )}
              {cli.linked && cli.linkDirOnPath && cli.linkPath && (
                <div className="fs-sm t-muted">
                  已链接到 <span className="mono">{cli.linkPath}</span>,终端里可以直接输入 kite
                </div>
              )}
              {cli.linked && !cli.linkDirOnPath && cli.linkPath && (
                <div className="fs-sm t-muted">
                  已链接到 <span className="mono">{cli.linkPath}</span>,但该目录不在 PATH 里:在 shell 配置里加{" "}
                  <span className="mono">export PATH="$HOME/.local/bin:$PATH"</span> 后才能直接输入 kite
                </div>
              )}
            </div>
            {cli.linkPath &&
              cli.exists &&
              (cli.linked ? (
                <Badge color="success" dot>
                  已安装
                </Badge>
              ) : (
                <Button variant="ghost" onClick={() => void installCli()}>
                  安装命令行工具
                </Button>
              ))}
          </div>
          <div className="settings-row">
            <div className="grow lh-snug">
              <div className="w-semi fs-md t-strong">MCP 配置</div>
              <div className="fs-sm t-faint">{snippet?.hint}</div>
            </div>
            <Segmented
              options={MCP_CLIENTS.map((c) => ({ value: c.id, label: c.label }))}
              value={mcpClient}
              onChange={(v) => setMcpClient(v)}
            />
          </div>
          {snippet && (
            <div className="row gap-8 mt-8">
              <pre className="grow mono fs-sm mcp-snippet">{snippet.text}</pre>
              <Button variant="ghost" onClick={() => void copySnippet()}>
                {copied ? "已复制" : "复制"}
              </Button>
            </div>
          )}
          <div className="fs-sm t-faint lh-snug py-6">
            使用前先在终端运行 <span className="mono">kite pair --name 工具名</span> 完成配对。三家客户端默认的工具超时可能短于等你批准的时间,上面的配置已调到 600 秒
          </div>
        </>
      )}

      {clients.length > 0 && (
        <>
          <div className="row mt-12">
            <span className="grow fs-sm t-faint">已配对的工具</span>
            <span className="fs-sm t-danger clickable" onClick={() => void revokeAll()}>
              撤销全部
            </span>
          </div>
          {clients.map((c) => (
            <div key={c.id} className="settings-row">
              <div className="grow lh-snug">
                <div className="row gap-8 w-semi fs-md t-strong">
                  {c.name}
                  {c.online && (
                    <Badge color="success" dot>
                      在线
                    </Badge>
                  )}
                </div>
                <div className="fs-sm t-faint">
                  配对于 {when(c.createdAt)} · 最后使用 {when(c.lastUsedAt)}
                </div>
              </div>
              <Button variant="ghost" onClick={() => void revoke(c)}>
                撤销
              </Button>
            </div>
          ))}
        </>
      )}
      {activity.length > 0 && (
        <>
          <div className="row mt-12">
            <span className="grow fs-sm t-faint">活动日志(最近 {activity.length} 条)</span>
          </div>
          {(showAll ? activity : activity.slice(0, ACTIVITY_SHOWN)).map((a) => (
            <div key={a.id} className="row gap-8 fs-sm lh-snug py-6">
              <span className="t-faint mono">{when(a.at)}</span>
              <span className="t-strong">{a.clientName}</span>
              <span className={a.action === "screen_denied" ? "t-danger" : "t-muted"}>
                {ACTION_LABEL[a.action] ?? a.action}
              </span>
              <span className="t-muted">{a.hostName}</span>
              <span className="grow t-faint ellipsis">{a.detail}</span>
            </div>
          ))}
          {!showAll && activity.length > ACTIVITY_SHOWN && (
            <span className="fs-sm t-accent clickable" onClick={() => setShowAll(true)}>
              显示全部 {activity.length} 条
            </span>
          )}
        </>
      )}
    </div>
  );
}
