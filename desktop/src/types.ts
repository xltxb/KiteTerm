// 领域类型 — 与 src-tauri SQLite 模型及 IPC 契约一一对应(见《KiteTerm 产品与开发文档》3.3)

import type { Proc } from "@/lib/procs";

export type Screen =
  | "terminal"
  | "hosts"
  | "transfer"
  | "forwards"
  | "certs"
  | "monitor"
  | "keys"
  | "snippets"
  | "sync"
  | "teams"
  | "settings";

export interface HostGroup {
  id: string;
  name: string;
  sort: number;
}

export interface Host {
  id: string;
  name: string;
  addr: string;
  port: number;
  user: string;
  groupId: string;
  tags: string[];
  keyId: string | null;
  lastConnectedAt: string | null;
  /** 实时延迟(ms),由后端探测事件更新;null = 未知 */
  latencyMs: number | null;
  /** 所属空间:personal 或 team:{tid}(旧后端没有此字段,按个人处理) */
  space?: string;
  /** 绑定的 NodeWarden 保险库条目 ID;null = 不使用保险库 */
  vaultItemId?: string | null;
}

export interface SshKey {
  id: string;
  name: string;
  algo: "ed25519" | "rsa4096";
  fingerprint: string;
  publicKey: string;
  syncEnabled: boolean;
  createdAt: string;
  /** 使用该密钥的主机数(派生字段) */
  usedByHosts: number;
  space?: string;
}

export interface Snippet {
  id: string;
  name: string;
  command: string;
  tags: string[];
  useCount: number;
  updatedAt: string;
  space?: string;
}

export type ForwardType = "L" | "R" | "D";

export interface ForwardRule {
  id: string;
  type: ForwardType;
  localPort: number;
  /** 目标 host:port;D 类为空 */
  target: string;
  viaHostId: string;
  enabled: boolean;
  bytesUp: number;
  bytesDown: number;
}

export interface CertInfo {
  id: string;
  domains: string[];
  challenge: "http" | "dns";
  ca: "letsencrypt" | "zerossl";
  hostId: string;
  deployPath: string;
  reloadCmd: string;
  notAfter: number;
  autoRenew: boolean;
  state: "active" | "expiring" | "error";
  ownerDeviceId: string;
  createdAt: string;
}

export interface IssueRequest {
  domains: string[];
  challenge: "http" | "dns";
  ca: "letsencrypt" | "zerossl";
  hostId: string;
  deployPath: string;
  reloadCmd: string;
}

export interface CertProgress {
  certId: string;
  step: number;
  state: "running" | "ok" | "error";
  label: string;
  error?: string;
}

export interface CertDnsRecord {
  certId: string;
  name: string;
  value: string;
}

export interface Recording {
  id: string;
  sessionHost: string;
  name: string;
  durationMs: number;
  startedAt: string;
  syncEnabled: boolean;
}

export type SessionState = "connecting" | "connected" | "disconnected";

export interface SessionInfo {
  id: string;
  hostId: string;
  hostName: string;
  user: string;
  addr: string;
  port: number;
  state: SessionState;
  latencyMs: number | null;
  cipher: string;
  cols: number;
  rows: number;
  recording: boolean;
  recordingSince: number | null;
  kind: "ssh" | "local";
}

export interface FileEntry {
  name: string;
  isDir: boolean;
  size: number;
  modified: string;
}

/** 远程编辑读出的文本 (#71) */
export interface RemoteText {
  content: string;
  size: number;
  /** 打开时内容的 SHA-256,保存时据此判断远端有没有被改过 */
  hash: string;
}

export type SaveOutcome =
  | { kind: "saved"; hash: string; size: number }
  | { kind: "conflict"; size: number };

export type TransferState = "queued" | "running" | "done" | "failed";

export interface TransferJob {
  id: string;
  direction: "upload" | "download";
  name: string;
  localPath: string;
  remotePath: string;
  sessionId: string;
  progress: number; // 0-100
  rateBps: number;
  state: TransferState;
  error: string | null;
  elapsedMs: number;
  protocol: "sftp" | "zmodem";
}

export interface MonitorSample {
  hostId: string;
  hostName: string;
  online: boolean;
  uptime: string;
  cpu: number;
  mem: number;
  disk: number;
  load: string;
  netUp: string;
  netDown: string;
  /** 占用最高的进程(按 CPU 降序);远端 ps 不可用时为空 */
  procs: Proc[];
}

export interface SyncConfig {
  endpoint: string;
  bucket: string;
  region: string;
  accessKey: string;
  /** 是否已配置 secret(secret 本身不回传前端) */
  hasSecret: boolean;
  /** 是否已设置主密码(派生密钥已缓存) */
  hasMasterKey: boolean;
  scopes: { hosts: boolean; keys: boolean; snippets: boolean; settings: boolean; recordings: boolean; certs: boolean };
}

/** AI 模型配置(密钥不回传前端) */
export interface AiProvider {
  id: string;
  name: string;
  /** anthropic | openai | ollama —— 决定请求哪种接口 */
  protocol: "anthropic" | "openai" | "ollama";
  baseUrl: string;
  model: string;
  hasKey: boolean;
}

export interface AiSettings {
  providers: AiProvider[];
  activeId: string | null;
}

/** AI 协助场景 */
export type AiMode = "chat" | "explain" | "command" | "summary" | "agent";

/** AI 分步执行:一步的结果 */
export interface AgentStepResult {
  /** 是否未经批准就自动执行了 */
  autoRan: boolean;
  verdict: "readonly" | "needs_approval";
  /** 需批准时的原因,给用户看 */
  reason: string;
  output: string;
  exitCode: number;
  /** 输出超了上限、前半截被丢掉了 —— 界面要标出来,别让人以为这就是全部 */
  truncated: boolean;
  /** 这一步怎么结束的。timeout / interrupted 时退出码(-1 / 130)只是占位 */
  endedBy: "exit" | "timeout" | "interrupted";
}

/** 管理平台账户 */
/** 管理平台下发的功能开关。
 *
 *  `enforced` 是门禁总闸(平台的 KITE_FEATURE_GATING),false 时下面三项恒为 true。
 *  `known=false` 表示从未成功拉到过 —— 此时按未启用门禁处理,不限制任何功能。 */
export interface Features {
  /** 注册策略:open | invite | closed。与门禁总闸无关,始终由平台准入政策决定 */
  registration: string;
  /** 平台是否启用了功能门禁 */
  enforced: boolean;
  login: boolean;
  sync: boolean;
  ai: boolean;
  /** 平台下发,安全策略仅提示 */
  keySync: boolean;
  recordingSync: boolean;
  aiCommand: boolean;
  aiDiagnose: boolean;
  aiSummary: boolean;
  /** Agent 能执行命令,与前三项「生成文本给人看」性质不同,单独可禁 */
  aiAgent: boolean;
  /** 本机接口(kite 命令行 / MCP),与 ai 取与 */
  cliBridge: boolean;
  /** 团队空间(默认关;旧平台不下发时按关处理) */
  teamVault: boolean;
  emailVerify: boolean;
  totpRequired: boolean;
  multiDevice: boolean;
  /** 口令规则随开关一起下发 */
  passwordMinLength: number;
  passwordRule: string;
  known: boolean;
}

export interface AccountInfo {
  id: string;
  email: string;
  /** 平台是否放开该账户的云同步 */
  syncEnabled: boolean;
  emailVerified: boolean;
  totpEnabled: boolean;
  /** 平台强制 2FA 且本账户尚未绑定 —— 同步会被拒,界面要引导绑定 */
  totpSetupRequired: boolean;
}

export interface TotpSetup {
  secret: string;
  otpauthUrl: string;
}

export interface SyncStatus {
  configured: boolean;
  syncing: boolean;
  lastSyncAt: string | null;
  /** 本机 device_id(后端直给)。devices 来自桶内 manifest,首次同步成功前不含本机 */
  deviceId: string;
  devices: SyncDevice[];
}

/** 团队页的一行成员 */
export interface TeamMember {
  uid: string;
  /** pending:已申请加入、等待管理员确认 */
  role: "admin" | "member" | "readonly" | "pending";
  fp: string;
  safetyCode: string;
  pending: boolean;
  /** 带了邀请链接证明(管理员同步时自动确认);没有的须人工核对安全码 */
  hasProof: boolean;
  /** 平台上的身份指纹与本机记录的不一致 */
  fpChanged: boolean;
}

export interface IdentityInfo {
  fingerprint: string;
  /** 12 组 5 位数字 */
  safetyCode: string;
}

export interface SyncDevice {
  id: string;
  name: string;
  kind: "laptop" | "desktop" | "phone" | "tablet";
  lastSeenAt: string;
  current: boolean;
}

export interface AppSettings {
  theme: "dark" | "light";
  terminalFont: string;
  terminalFontSize: number;
  cursorBlink: boolean;
  restoreSessions: boolean;
  autoReconnect: boolean;
  confirmOnQuit: boolean;
  /** 终端里直接输入白话时,自动转交 AI 生成命令 */
  naturalLanguageInput: boolean;
  /** 终端输出高亮:给无颜色的提示符、标签、IP、数字叠色 */
  outputHighlight: boolean;
  /** zmodem 下载目录;为空时取系统 Downloads */
  downloadDir: string;
}

export const DEFAULT_SETTINGS: AppSettings = {
  theme: "dark",
  terminalFont: "JetBrains Mono",
  terminalFontSize: 13,
  cursorBlink: true,
  restoreSessions: true,
  autoReconnect: true,
  confirmOnQuit: false,
  naturalLanguageInput: true,
  outputHighlight: true,
  downloadDir: "",
};

/** 本机接口(kite 命令行 / MCP)的监听状态 (#79) */
export interface BridgeStatus {
  enabled: boolean;
  listening: boolean;
  /** 管理平台关闭了 cliBridge 或 ai:此时即使打开也不监听 */
  blocked: boolean;
  endpoint: string;
  /** 启动监听失败的原因 */
  error: string | null;
  /** 读屏许可:每个会话首次确认(默认)/ 始终允许 (#81) */
  screenPolicy: "ask" | "always";
}

/** 随包分发的 kite 命令行 (#85) */
export interface BridgeCliInfo {
  /** kite 的绝对路径,写进 MCP 配置 */
  path: string;
  /** 该路径上是否真有 kite(开发版没构建时为 false) */
  exists: boolean;
  os: "macos" | "windows" | "linux" | string;
  /** 「安装命令行工具」建的软链位置;Windows 为 null */
  linkPath: string | null;
  linked: boolean;
  linkDirOnPath: boolean;
}

/** 外部工具活动日志 (#81):不存屏幕或命令输出 */
export interface BridgeActivity {
  id: number;
  at: string;
  clientId: string;
  clientName: string;
  sessionId: string;
  hostName: string;
  /** screen_read | screen_denied */
  action: string;
  detail: string;
}

/** 已配对的外部工具 (#79) */
export interface BridgeClient {
  id: string;
  name: string;
  createdAt: string;
  lastUsedAt: string | null;
  online: boolean;
}

/** NodeWarden 保险库状态 */
export interface NodeWardenStatus {
  configured: boolean;
  unlocked: boolean;
  serverUrl?: string | null;
  email?: string | null;
}

/** 保险库条目(账号密码或 SSH 私钥) */
export interface VaultItem {
  id: string;
  name: string;
  kind: "login" | "sshKey";
  username?: string | null;
}
