/** 设置页「复制 MCP 配置」(#85):按 kite 的实际路径生成 Claude Code / Codex / OpenCode 的配置。
 *
 *  - 路径一律写绝对路径:GUI 启动的工具常拿不到 shell 的 PATH。
 *  - 三家都不会因进度通知延长工具超时,而需批准的命令最长等 600 秒,所以 Claude Code、Codex 都把超时调到 600 秒;
 *    OpenCode 用旧格式(新旧版本都接受),不写数字 timeout(旧版会把它同时用在启动、列工具和执行上)。
 *  - 写法核实过程见 docs/design/2026-12-11-local-cli-mcp-design.md 第八节。 */

export type McpClient = "claude" | "codex" | "opencode";

export const MCP_CLIENTS: { id: McpClient; label: string }[] = [
  { id: "claude", label: "Claude Code" },
  { id: "codex", label: "Codex" },
  { id: "opencode", label: "OpenCode" },
];

/** 与需批准命令的最长等待(600 秒)一致 */
export const MCP_TIMEOUT_SEC = 600;

const NAME = "kiteterm";

/** POSIX shell 单引号转义 */
export function shellQuote(s: string): string {
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

/** TOML 基本字符串 */
function tomlString(s: string): string {
  // JSON 字符串的转义规则是 TOML 基本字符串的子集
  return JSON.stringify(s);
}

function args(profile?: string): string[] {
  return profile && profile !== "default" ? ["mcp", "--profile", profile] : ["mcp"];
}

export function mcpConfig(client: McpClient, kitePath: string, os: string, profile?: string): { text: string; hint: string } {
  const a = args(profile);
  if (client === "claude") {
    const server = { type: "stdio", command: kitePath, args: a, timeout: MCP_TIMEOUT_SEC * 1000 };
    if (os === "windows") {
      return {
        text: JSON.stringify({ mcpServers: { [NAME]: server } }, null, 2),
        hint: "写进项目根目录的 .mcp.json(首次使用需在 Claude Code 里批准),或合并进 ~/.claude.json 的 mcpServers",
      };
    }
    return {
      text: `claude mcp add-json -s user ${NAME} ${shellQuote(JSON.stringify(server))}`,
      hint: "在终端运行;-s user 表示所有项目都可用。已含 600 秒工具超时",
    };
  }
  if (client === "codex") {
    return {
      text: [
        `[mcp_servers.${NAME}]`,
        `command = ${tomlString(kitePath)}`,
        `args = [${a.map(tomlString).join(", ")}]`,
        `tool_timeout_sec = ${MCP_TIMEOUT_SEC}`,
      ].join("\n"),
      hint: "追加到 ~/.codex/config.toml",
    };
  }
  return {
    text: JSON.stringify({ mcp: { [NAME]: { type: "local", command: [kitePath, ...a], enabled: true } } }, null, 2),
    hint: "合并进项目的 opencode.json(或全局 ~/.config/opencode/opencode.json)",
  };
}
