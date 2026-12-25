// 对话里「在终端运行」的一次执行。与 AgentStepCard 同一个约束:机器记的(命令原文、
// 退出码、输出)用等宽带框的样式,与 AI 的话分开 —— 输出可被远端控制。
import { useEffect, useState } from "react";
import { Loader2 } from "lucide-react";
import { Badge, Button } from "@/components/ui";
import { useAiStore, type RunRecord } from "@/stores/ai";

const MAX_LINES = 8;

export function RunCard({ run }: { run: RunRecord }) {
  const cancelRun = useAiStore((s) => s.cancelRun);
  const retryRun = useAiStore((s) => s.retryRun);
  const [open, setOpen] = useState(false);
  const [elapsed, setElapsed] = useState(0);

  useEffect(() => {
    if (run.state !== "running") return;
    const t0 = Date.now();
    setElapsed(0);
    const timer = setInterval(() => setElapsed(Math.floor((Date.now() - t0) / 1000)), 1000);
    return () => clearInterval(timer);
  }, [run.id, run.state]);

  const r = run.result;
  // 复用分步卡片的状态边框:成功绿、失败红、停止/未收集降灰
  const tone =
    run.state === "running" ? "running"
    : run.state === "done" ? (r?.exitCode === 0 && r.endedBy === "exit" ? "ok" : "failed")
    : run.state === "error" ? "failed"
    : "skipped";
  const out = r?.output ?? "";
  const tail = out.split("\n");
  // 折叠时显示末尾几行:报错多在最后
  const shown = open || tail.length <= MAX_LINES ? out : tail.slice(-MAX_LINES).join("\n");

  return (
    <div className={`card agent-step run-card is-${tone}`}>
      <pre className="agent-cmd">{run.command}</pre>

      {run.state === "running" && (
        <div className="row gap-6 t-muted fs-sm">
          <Loader2 size={13} className="spin" />
          运行中,等待结果…{elapsed > 0 && `${elapsed}s`}
          <span className="grow" />
          <Button variant="ghost" size="sm" className="slim" onClick={() => cancelRun(run.id)}>
            停止收集
          </Button>
        </div>
      )}
      {run.state === "running" && elapsed >= 10 && (
        <p className="t-faint fs-xs">要中断命令请在终端按 Ctrl-C,结果仍会交给 AI 分析。</p>
      )}

      {run.state === "cancelled" && <p className="t-faint fs-sm">已停止收集,命令可能仍在终端里运行。</p>}
      {run.state === "fallback" && (
        <p className="t-faint fs-sm">命令已写入终端。这台主机的 shell 不支持收集结果,AI 看不到输出。</p>
      )}
      {run.state === "error" && (
        <>
          <p className="t-danger fs-sm">{run.error ?? "执行出错"}</p>
          {run.busy && (
            <div className="row gap-8">
              <Button variant="secondary" size="sm" onClick={() => void retryRun(run.id)}>
                终端已空闲,重试
              </Button>
            </div>
          )}
        </>
      )}

      {run.state === "done" && r && (
        <>
          <div className="row gap-6 wrap">
            <Badge color={r.exitCode === 0 ? "success" : "danger"}>退出码 {r.exitCode}</Badge>
            {r.truncated && <Badge color="warning">输出已截断</Badge>}
            {r.endedBy === "timeout" && <Badge color="warning">等待超时</Badge>}
            {r.endedBy === "interrupted" && <Badge color="warning">已中断</Badge>}
          </div>
          {out.trim() ? <pre className="agent-out">{shown}</pre> : <p className="t-faint fs-sm">没有输出</p>}
          {tail.length > MAX_LINES && (
            <Button variant="ghost" size="sm" className="slim" onClick={() => setOpen((v) => !v)}>
              {open ? "收起" : `展开全部 ${tail.length} 行`}
            </Button>
          )}
        </>
      )}
    </div>
  );
}
