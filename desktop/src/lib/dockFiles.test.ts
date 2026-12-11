/** 终端右栏「文件」「监控」页签的纯逻辑 (#70)。 */
import {
  dockTarget, joinRemote, parentRemote, crumbs, baseName,
  uploadRequests, downloadRequest, sampleFor,
} from "./dockFiles.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) { console.error("FAIL: " + msg); failed++; }
}
const eq = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

// ---- 跟随哪台主机:只跟当前标签页,且必须是已连接的 SSH 会话 ----
const ssh = { id: "s1", hostId: "h1", hostName: "web-1", kind: "ssh" as const, state: "connected" as const };
check(eq(dockTarget(ssh), { ok: true, sessionId: "s1", hostId: "h1", hostName: "web-1" }), "已连接 SSH 会话");
check(dockTarget(null).ok === false && (dockTarget(null) as { reason: string }).reason === "none", "没有会话");
check((dockTarget({ ...ssh, kind: "local" }) as { reason: string }).reason === "local", "本地终端不支持");
check((dockTarget({ ...ssh, state: "reconnecting" }) as { reason: string }).reason === "disconnected", "未连接");

// ---- 远端路径 ----
check(joinRemote("/", "etc") === "/etc", "根目录下拼接不出现 //");
check(joinRemote("/var/log/", "nginx") === "/var/log/nginx", "去掉结尾斜杠");
check(joinRemote("/srv", "a b") === "/srv/a b", "保留空格");
check(parentRemote("/var/log") === "/var", "上一级");
check(parentRemote("/var") === "/", "到根");
check(parentRemote("/") === "/", "根的上一级还是根");
check(parentRemote("/var/log/") === "/var", "结尾斜杠");
check(eq(crumbs("/var/log"), [{ name: "/", path: "/" }, { name: "var", path: "/var" }, { name: "log", path: "/var/log" }]), "面包屑");
check(eq(crumbs("/"), [{ name: "/", path: "/" }]), "根的面包屑");

// ---- 本地文件名:macOS 与 Windows 路径 ----
check(baseName("/Users/me/a.txt") === "a.txt", "posix 路径");
check(baseName("C:\\Users\\me\\b.log") === "b.log", "Windows 路径");
check(baseName("C:\\dir/mixed\\c") === "c", "混用分隔符");

// ---- 传输请求 ----
check(eq(uploadRequests("s1", "/srv", ["/tmp/a.txt", "D:\\x\\b.bin"]), [
  { sessionId: "s1", direction: "upload", name: "a.txt", localPath: "/tmp/a.txt", remotePath: "/srv/a.txt" },
  { sessionId: "s1", direction: "upload", name: "b.bin", localPath: "D:\\x\\b.bin", remotePath: "/srv/b.bin" },
]), "上传到当前远端目录");
check(eq(uploadRequests("s1", "/", ["/tmp/a"]).map((r) => r.remotePath), ["/a"]), "上传到根目录");
check(eq(downloadRequest("s1", "/etc", "hosts", "/Users/me/Downloads"), {
  sessionId: "s1", direction: "download", name: "hosts", localPath: "/Users/me/Downloads/hosts", remotePath: "/etc/hosts",
}), "下载到选定的本地目录");
check(downloadRequest("s1", "/etc", "hosts", "C:\\Users\\me\\").localPath === "C:\\Users\\me\\hosts", "本地目录已带分隔符时不重复");
check(downloadRequest("s1", "/etc", "hosts", "C:\\Users\\me").localPath === "C:\\Users\\me\\hosts", "Windows 本地目录用反斜杠");

// ---- 监控:取当前主机的采样 ----
const samples = [{ hostId: "h0" }, { hostId: "h1" }];
check(sampleFor(samples, "h1") === samples[1], "按主机取采样");
check(sampleFor(samples, "h9") === null, "没有采样");

if (failed) {
  console.error(`dockFiles: ${failed} 项失败`);
  process.exit(1);
}
console.log("dockFiles: 全部通过");
