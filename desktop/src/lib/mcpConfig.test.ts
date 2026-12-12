/** 设置页「复制 MCP 配置」(#85):按 kite 的实际路径生成三家客户端的配置,路径一律写绝对路径。 */
import { execFileSync } from "node:child_process";
import { MCP_CLIENTS, MCP_TIMEOUT_SEC, mcpConfig, shellQuote } from "./mcpConfig.ts";

let failed = 0;
function check(ok: boolean, msg: string) {
  if (!ok) {
    failed++;
    console.error("FAIL:", msg);
  }
}
const eq = (a: unknown, b: unknown, msg: string) => check(JSON.stringify(a) === JSON.stringify(b), `${msg}: ${JSON.stringify(a)} != ${JSON.stringify(b)}`);

const MAC = "/Applications/KiteTerm.app/Contents/MacOS/kite";
const WIN = "C:\\Program Files\\KiteTerm\\kite.exe";
const ODD = "/Users/o'neil/My Apps/KiteTerm.app/Contents/MacOS/kite";

eq(MCP_CLIENTS.map((c) => c.id), ["claude", "codex", "opencode"], "三家客户端");
eq(MCP_TIMEOUT_SEC, 600, "超时与需批准命令的最长等待一致");

// shell 引号:交给真的 sh 解析,拿回的必须是原字符串
for (const s of [MAC, ODD, "a'b", "$HOME `id` \"x\"", ""]) {
  const out = execFileSync("sh", ["-c", `printf %s ${shellQuote(s)}`]).toString();
  eq(out, s, `shellQuote 往返 ${s}`);
}

// Claude Code(macOS / Linux):一条 claude mcp add-json 命令,JSON 里带工具超时(毫秒)
{
  const { text, hint } = mcpConfig("claude", ODD, "macos");
  check(text.startsWith("claude mcp add-json -s user kiteterm "), text);
  const argv = execFileSync("sh", ["-c", `printf '%s\\n' ${text.slice("claude ".length)}`]).toString().trimEnd().split("\n");
  eq(argv.slice(0, 5), ["mcp", "add-json", "-s", "user", "kiteterm"], "命令参数");
  const cfg = JSON.parse(argv[5]);
  eq(cfg, { type: "stdio", command: ODD, args: ["mcp"], timeout: MCP_TIMEOUT_SEC * 1000 }, "Claude Code 服务端配置");
  check(hint.length > 0, "有说明");
}
// Claude Code(Windows):给 .mcp.json 片段,避免 PowerShell 引号问题
{
  const { text, hint } = mcpConfig("claude", WIN, "windows");
  eq(JSON.parse(text), { mcpServers: { kiteterm: { type: "stdio", command: WIN, args: ["mcp"], timeout: 600000 } } }, "Windows 用 JSON 片段");
  check(hint.includes(".mcp.json"), hint);
}

// Codex:TOML,字符串正确转义(Windows 反斜杠)
{
  const { text } = mcpConfig("codex", WIN, "windows");
  check(text.includes("[mcp_servers.kiteterm]"), text);
  check(text.includes('command = "C:\\\\Program Files\\\\KiteTerm\\\\kite.exe"'), text);
  check(text.includes('args = ["mcp"]'), text);
  check(text.includes(`tool_timeout_sec = ${MCP_TIMEOUT_SEC}`), text);
  const q = mcpConfig("codex", '/a"b/kite', "linux").text;
  check(q.includes('command = "/a\\"b/kite"'), `双引号转义:${q}`);
}

// OpenCode:旧格式(新旧版本都接受),不写数字 timeout(旧版会连启动一起卡住)
{
  const cfg = JSON.parse(mcpConfig("opencode", MAC, "macos").text);
  eq(cfg, { mcp: { kiteterm: { type: "local", command: [MAC, "mcp"], enabled: true } } }, "OpenCode 配置");
}

// 非默认配置名:追加 --profile
{
  eq(JSON.parse(mcpConfig("opencode", MAC, "macos", "oc").text).mcp.kiteterm.command, [MAC, "mcp", "--profile", "oc"], "OpenCode profile");
  check(mcpConfig("codex", MAC, "macos", "codex").text.includes('args = ["mcp", "--profile", "codex"]'), "Codex profile");
  eq(JSON.parse(mcpConfig("claude", WIN, "windows", "cc").text).mcpServers.kiteterm.args, ["mcp", "--profile", "cc"], "Claude profile");
  eq(JSON.parse(mcpConfig("opencode", MAC, "macos", "default").text).mcp.kiteterm.command, [MAC, "mcp"], "default 不追加");
}

if (failed) {
  console.error(`mcpConfig: ${failed} 项失败`);
  process.exit(1);
}
console.log("mcpConfig: 全部通过");
