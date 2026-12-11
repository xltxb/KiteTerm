/** 终端右栏「文件」「监控」页签的纯逻辑 (#70)。
 *
 *  右栏只跟随**当前标签页**的主机,并在页签顶部写明主机名 ——
 *  传输页早先偷偷绑「活跃会话」导致传错机器,这里绑定关系始终显示出来。 */

export interface DockSessionLike {
  id: string;
  hostId: string;
  hostName: string;
  kind: "ssh" | "local";
  state: string;
}

export type DockTarget =
  | { ok: true; sessionId: string; hostId: string; hostName: string }
  | { ok: false; reason: "none" | "local" | "disconnected" };

export function dockTarget(s: DockSessionLike | null | undefined): DockTarget {
  if (!s) return { ok: false, reason: "none" };
  if (s.kind === "local") return { ok: false, reason: "local" };
  if (s.state !== "connected") return { ok: false, reason: "disconnected" };
  return { ok: true, sessionId: s.id, hostId: s.hostId, hostName: s.hostName };
}

export const DOCK_UNAVAILABLE: Record<"none" | "local" | "disconnected", string> = {
  none: "先打开一个 SSH 会话",
  local: "本地终端没有远端文件与监控",
  disconnected: "会话未连接,连上后自动显示",
};

const trimEnd = (p: string) => p.replace(/\/+$/, "");

export function joinRemote(dir: string, name: string): string {
  return trimEnd(dir) + "/" + name;
}

export function parentRemote(dir: string): string {
  const parts = trimEnd(dir).split("/");
  parts.pop();
  return parts.join("/") || "/";
}

export function crumbs(dir: string): { name: string; path: string }[] {
  const out = [{ name: "/", path: "/" }];
  let acc = "";
  for (const part of dir.split("/").filter(Boolean)) {
    acc += "/" + part;
    out.push({ name: part, path: acc });
  }
  return out;
}

/** 本地路径的文件名;macOS 用 /,Windows 用 \(也可能混用) */
export function baseName(localPath: string): string {
  const parts = localPath.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? localPath;
}

export interface TransferRequest {
  sessionId: string;
  direction: "upload" | "download";
  name: string;
  localPath: string;
  remotePath: string;
}

export function uploadRequests(sessionId: string, remoteDir: string, localPaths: string[]): TransferRequest[] {
  return localPaths.map((localPath) => {
    const name = baseName(localPath);
    return { sessionId, direction: "upload", name, localPath, remotePath: joinRemote(remoteDir, name) };
  });
}

export function downloadRequest(sessionId: string, remoteDir: string, name: string, localDir: string): TransferRequest {
  // 选择器返回的目录在 Windows 上用反斜杠,沿用同一种分隔符
  const sep = localDir.includes("\\") && !localDir.includes("/") ? "\\" : "/";
  const base = localDir.endsWith("/") || localDir.endsWith("\\") ? localDir : localDir + sep;
  return { sessionId, direction: "download", name, localPath: base + name, remotePath: joinRemote(remoteDir, name) };
}

export function sampleFor<T extends { hostId: string }>(samples: readonly T[], hostId: string): T | null {
  return samples.find((s) => s.hostId === hostId) ?? null;
}
