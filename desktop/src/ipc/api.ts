import type { PlatformDevice } from "@/lib/devices";
import type {
  AccountInfo,
  AgentStepResult,
  AiMode,
  AiProvider,
  AiSettings,
  AppSettings,
  BridgeActivity,
  BridgeClient,
  BridgeStatus,
  CertDnsRecord,
  CertInfo,
  CertProgress,
  FileEntry,
  ForwardRule,
  ForwardType,
  Features,
  Host,
  HostGroup,
  IssueRequest,
  MonitorSample,
  Recording,
  RemoteText,
  SaveOutcome,
  SessionInfo,
  Snippet,
  SshKey,
  SyncConfig,
  IdentityInfo,
  SyncDevice,
  SyncStatus,
  TotpSetup,
  TransferJob,
} from "@/types";

export type TeamRole = "admin" | "member" | "readonly";

export type Unsubscribe = () => void;

/** 前端 ↔ Rust 核心的 IPC 契约(《开发文档》2.5)。唯一实现为 Tauri(桌面端)。 */
export interface KiteIpc {
  // ---- hosts ----
  listGroups(): Promise<HostGroup[]>;
  /** 新建分组(同名幂等) */
  createGroup(name: string): Promise<HostGroup>;
  renameGroup(id: string, name: string): Promise<void>;
  /** 删除分组:组内主机迁到其他分组;至少保留一个分组 */
  deleteGroup(id: string): Promise<void>;
  listHosts(): Promise<Host[]>;
  saveHost(host: Partial<Host> & { name: string }): Promise<Host>;
  deleteHost(id: string): Promise<void>;

  // ---- keys ----
  listKeys(): Promise<SshKey[]>;
  generateKey(name: string, algo: "ed25519" | "rsa4096"): Promise<SshKey>;
  importKey(name: string, pem: string): Promise<SshKey>;
  getPublicKey(id: string): Promise<string>;
  setKeySync(id: string, enabled: boolean): Promise<void>;
  deleteKey(id: string): Promise<void>;

  // ---- snippets ----
  listSnippets(): Promise<Snippet[]>;
  saveSnippet(s: Partial<Snippet> & { name: string; command: string }): Promise<Snippet>;
  bumpSnippet(id: string): Promise<void>;
  deleteSnippet(id: string): Promise<void>;

  // ---- forwards ----
  listForwards(): Promise<ForwardRule[]>;
  createForward(rule: {
    type: ForwardType;
    localPort: number;
    target: string;
    viaHostId: string;
  }, password?: string): Promise<ForwardRule>;
  /** password 仅在经由主机未配置密钥时需要:只在规则运行期间保存在内存里,供断线重连 */
  toggleForward(id: string, enabled: boolean, password?: string): Promise<void>;
  deleteForward(id: string): Promise<void>;
  onForwardStats(cb: (rules: ForwardRule[]) => void): Unsubscribe;

  // ---- certs(SSL 证书 / ACME)----
  certList(): Promise<CertInfo[]>;
  certIssue(req: IssueRequest): Promise<CertInfo>;
  /** DNS 挑战:用户在 DNS 服务商处添加记录后调用,触发校验 */
  certDnsConfirm(id: string): Promise<void>;
  certRenew(id: string): Promise<CertInfo>;
  certRevoke(id: string): Promise<void>;
  /** 部署证书到目标主机(写文件 + 执行 reloadCmd) */
  certDeploy(id: string, hostId: string): Promise<void>;
  /** 返回证书链 PEM 原文 */
  certDownloadChain(id: string): Promise<string>;
  onCertProgress(cb: (p: CertProgress) => void): Unsubscribe;
  onCertDnsRecord(cb: (r: CertDnsRecord) => void): Unsubscribe;

  // ---- sessions / terminal ----
  /** password 仅在主机未配置密钥时需要;错误消息含 PASSWORD_REQUIRED / HOSTKEY_CHANGED 标记 */
  openSession(hostId: string, password?: string): Promise<SessionInfo>;
  /** 打开本地终端(本机默认 shell) */
  openLocalSession(): Promise<SessionInfo>;
  /** 主机密钥指纹变更后用户确认信任(清除旧记录,下次连接重新 TOFU) */
  trustHostKey(hostId: string): Promise<void>;
  writeSession(id: string, data: string): Promise<void>;
  resizeSession(id: string, cols: number, rows: number): Promise<void>;
  closeSession(id: string): Promise<void>;
  /** 回前台 / 网络恢复:正在退避等待的会话立即重连 (#110) */
  reconnectNow(id: string): Promise<void>;
  onSessionData(cb: (id: string, data: string) => void): Unsubscribe;
  onSessionState(cb: (info: SessionInfo) => void): Unsubscribe;

  // ---- sftp / transfer ----
  sftpList(sessionId: string, path: string): Promise<FileEntry[]>;
  /** 远程编辑 (#71):读出 5 MB 以内的 UTF-8 文本 */
  sftpReadText(sessionId: string, path: string): Promise<RemoteText>;
  /** 写回;远端在编辑期间被改过且未 force 时返回 conflict,不写入 */
  sftpWriteText(sessionId: string, path: string, content: string, expectedHash: string, force: boolean): Promise<SaveOutcome>;
  localList(path: string): Promise<FileEntry[]>;
  localHome(): Promise<string>;
  enqueueTransfer(req: {
    sessionId: string;
    direction: "upload" | "download";
    localPath: string;
    remotePath: string;
    name: string;
  }): Promise<TransferJob>;
  listTransfers(): Promise<TransferJob[]>;
  retryTransfer(id: string): Promise<void>;
  onTransferProgress(cb: (job: TransferJob) => void): Unsubscribe;

  // ---- zmodem(rz/sz 直连,不经 SFTP)----
  /** 用户在弹出的多选文件框里选中的本地路径;空数组表示用户取消 */
  zmodemSendFiles(sessionId: string, paths: string[]): Promise<void>;
  zmodemCancel(sessionId: string): Promise<void>;
  /** 远端跑 rz 时触发,前端需弹多选文件框并回传选择结果 */
  onZmodemPickFiles(cb: (sessionId: string) => void): Unsubscribe;
  /** 用户为 sz 下载选中的保存目录;null 表示用户取消(后端会中止远端 sz) */
  zmodemReceiveInto(sessionId: string, dir: string | null): Promise<void>;
  /** 远端跑 sz 时触发,前端需弹目录选择框(默认目录由后端按设置解析)并回传结果 */
  onZmodemPickDir(cb: (sessionId: string, defaultDir: string) => void): Unsubscribe;
  /** 拖文件到 SSH 终端:后端自动向远端敲 rz,并把这些文件作为发送列表(仿 Xshell) */
  zmodemDropUpload(sessionId: string, paths: string[]): Promise<void>;

  // ---- 本机接口(kite 命令行 / MCP)#79 ----
  bridgeStatus(): Promise<BridgeStatus>;
  /** 本机总开关;默认关 */
  bridgeSetEnabled(enabled: boolean): Promise<BridgeStatus>;
  bridgeClients(): Promise<BridgeClient[]>;
  /** 撤销后该客户端的令牌立即失效,现有连接立即断开 */
  bridgeRevoke(id: string): Promise<boolean>;
  bridgeRevokeAll(): Promise<void>;
  /** 回应配对弹窗;请求已超时/取消时返回 false */
  bridgePairRespond(id: string, approve: boolean): Promise<boolean>;
  /** 上报当前活动标签,供外部工具的 list_sessions 标出 active */
  bridgeSetActiveSession(id: string | null): Promise<void>;
  onBridgePairRequest(cb: (p: import("@/lib/bridgePair").PairPrompt) => void): Unsubscribe;
  onBridgePairClosed(cb: (id: string) => void): Unsubscribe;
  onBridgeClientsChanged(cb: () => void): Unsubscribe;
  // 读屏 #81
  /** 回传屏幕(snapshot 与 error 二选一);后端已超时返回 false */
  bridgeScreenReply(
    reqId: string,
    snapshot: import("@/lib/readScreen").ScreenSnapshot | null,
    error: string | null,
  ): Promise<boolean>;
  bridgeScreenConsentRespond(id: string, allow: boolean): Promise<boolean>;
  bridgeSetScreenPolicy(policy: "ask" | "always"): Promise<BridgeStatus>;
  bridgeActivity(): Promise<BridgeActivity[]>;
  /** 随包分发的 kite 的路径与软链状态 (#85) */
  bridgeCliInfo(): Promise<import("@/types").BridgeCliInfo>;
  /** macOS / Linux:在 ~/.local/bin/kite 建软链 */
  bridgeInstallCli(): Promise<import("@/types").BridgeCliInfo>;
  /** 空闲检查应答:error 为 null 表示终端空闲 */
  bridgeIdleReply(reqId: string, error: string | null): Promise<unknown>;
  /** 上报 AI 分步任务占用会话(外部工具这时不能在该会话执行命令) */
  bridgeSetLease(sessionId: string, on: boolean): Promise<void>;
  /** 审批弹窗的回复:只有审批 id,执行的是后端登记时的命令原文 */
  bridgeApprovalRespond(id: string, approve: boolean): Promise<boolean>;
  onBridgeApprovalRequest(cb: (p: import("@/lib/bridgeApproval").ApprovalPrompt) => void): Unsubscribe;
  onBridgeApprovalClosed(cb: (id: string) => void): Unsubscribe;
  /** 外部命令被放弃等待,可能还在运行 */
  onBridgeTerminalStale(cb: (sessionId: string) => void): Unsubscribe;
  onBridgeIdleCheck(cb: (r: import("@/lib/bridgeIdle").IdleRequest) => void): Unsubscribe;
  onBridgeScreenRequest(cb: (r: import("@/lib/bridgeScreen").ScreenRequest) => void): Unsubscribe;
  onBridgeScreenConsent(cb: (p: import("@/lib/bridgePair").ConsentPrompt) => void): Unsubscribe;
  onBridgeScreenConsentClosed(cb: (id: string) => void): Unsubscribe;
  onBridgeActivityChanged(cb: () => void): Unsubscribe;

  // ---- recording ----
  startRecording(sessionId: string): Promise<void>;
  stopRecording(sessionId: string): Promise<Recording>;
  listRecordings(): Promise<Recording[]>;
  /** 返回 asciicast v2 原文(首行 header,随后事件行) */
  readRecording(id: string): Promise<string>;
  setRecordingSync(id: string, enabled: boolean): Promise<void>;

  // ---- host latency ----
  onHostLatency(cb: (latency: Record<string, number | null>) => void): Unsubscribe;

  // ---- monitor ----
  monitorSamples(): Promise<MonitorSample[]>;
  onMonitor(cb: (samples: MonitorSample[]) => void): Unsubscribe;

  // ---- sync(S3 凭据由管理平台下发,本地仅配置分项开关与主密码)----
  getSyncStatus(): Promise<SyncStatus>;
  /** 本机在设备列表里的名字(空串恢复默认)与类型;不传表示不改 */
  /** 本机身份密钥的指纹与安全码;还没有身份时为 null */
  identityInfo(): Promise<IdentityInfo | null>;
  setSyncDeviceLabel(name?: string, kind?: SyncDevice["kind"]): Promise<void>;

  // ---- 团队空间(#73;平台 teamVault 开关打开时才可用)----
  teamList(): Promise<import("@/lib/spaces").TeamRow[]>;
  /** 各团队空间的分组 */
  teamGroups(): Promise<(HostGroup & { space: string })[]>;
  /** 上次团队同步的错误 [tid, 错误];tid 为空表示整体失败 */
  teamSyncErrors(): Promise<[string, string][]>;
  teamCreate(name: string): Promise<import("@/lib/spaces").TeamRow>;
  /** 生成邀请链接(含邀请密钥,只经聊天工具发送) */
  teamInvite(tid: string, role: TeamRole): Promise<string>;
  teamJoin(link: string): Promise<import("@/lib/spaces").TeamRow>;
  teamRoster(tid: string): Promise<import("@/types").TeamMember[]>;
  teamConfirmMember(tid: string, uid: string, role: TeamRole): Promise<void>;
  teamRemoveMember(tid: string, uid: string): Promise<void>;
  /** 移动主机 / 密钥 / 片段的归属,返回新 id */
  teamMoveEntity(entity: "host" | "key" | "snippet", id: string, target: string): Promise<string>;
  getSyncConfig(): Promise<SyncConfig>;
  saveSyncConfig(cfg: SyncConfig & { secretKey?: string; masterPassword?: string }): Promise<void>;
  syncNow(): Promise<void>;
  onSyncState(cb: (s: SyncStatus) => void): Unsubscribe;
  /** 主密钥的 BIP39 24 词恢复短语(需已设置主密码) */
  syncRecoveryPhrase(): Promise<string>;
  /** 用恢复短语重建主密钥(忘记主密码时) */
  syncRestoreMaster(phrase: string): Promise<void>;

  // ---- 账户(管理平台)----
  /** 平台注册策略:open 开放 / invite 需邀请码 / closed 关闭 */
  // ---- 功能开关(管理平台下发,客户端缓存)----
  /** 读缓存,不发网络请求 */
  featuresGet(): Promise<Features>;
  /** 向平台拉一次并刷新缓存;平台不可达时沿用缓存 */
  featuresRefresh(): Promise<Features>;

  accountRegisterPolicy(): Promise<{ mode: string; passwordMinLength: number; passwordRule: string }>;
  /** 注册成功即完成登录(平台直接签发令牌) */
  accountRegister(email: string, password: string, inviteCode?: string): Promise<AccountInfo>;
  accountLogin(email: string, password: string, totp?: string): Promise<AccountInfo>;
  accountLogout(): Promise<void>;
  accountCurrent(): Promise<AccountInfo | null>;
  /** 提交邮箱验证码;成功后返回刷新后的账户信息 */
  accountVerifyEmail(code: string): Promise<AccountInfo>;
  /** 重新发送邮箱验证码 */
  accountResendVerification(): Promise<void>;
  /** 生成 TOTP 密钥与 otpauth URL(供二维码展示) */
  accountTotpSetup(): Promise<TotpSetup>;
  /** 校验验证码后正式启用 TOTP */
  accountTotpEnable(code: string): Promise<AccountInfo>;
  /** 校验验证码后关闭 TOTP */
  accountTotpDisable(code: string): Promise<AccountInfo>;
  /** 向平台核对一次账户状态(GET /api/me);令牌失效抛 LOGIN_REQUIRED */
  accountRefresh(): Promise<AccountInfo>;
  /** 登录过本账户的设备 (#112);旧平台抛 UNSUPPORTED */
  devicesList(): Promise<PlatformDevice[]>;
  devicesRevoke(deviceId: string): Promise<void>;

  // ---- settings ----
  getSettings(): Promise<AppSettings>;
  saveSettings(s: AppSettings): Promise<void>;

  // ---- AI 助手(多模型可选,按协议请求不同接口)----
  aiGetSettings(): Promise<AiSettings>;
  /** 新增或更新模型;apiKey 省略表示保持原密钥,传空串表示清除 */
  aiSaveProvider(provider: Omit<AiProvider, "hasKey"> & { hasKey?: boolean }, apiKey?: string): Promise<AiSettings>;
  aiDeleteProvider(id: string): Promise<AiSettings>;
  aiSetActive(id: string): Promise<AiSettings>;
  /** messages 为完整对话历史;terminalContext 为当前会话最近输出;mode 决定协助场景 */
  aiAsk(
    messages: { role: "user" | "assistant"; content: string }[],
    terminalContext: string,
    mode?: AiMode,
  ): Promise<string>;
  /** AI 分步执行:注入一条命令并等它跑完这一步 */
  agentExec(
    sessionId: string,
    /** 前端步骤 id,停止时的作废靠它认出是哪一步 */
    stepId: string,
    command: string,
    aiReadonly: boolean,
    approved: boolean,
  ): Promise<AgentStepResult>;
  /** AI 分步执行:任务面板点了停止,后端作废 stepId 那一步 */
  agentCancel(sessionId: string, stepId: string): Promise<void>;
  /** AI 分步执行:用户确认终端已空闲,后端清掉等待与残留 */
  agentReset(sessionId: string): Promise<void>;
  /** AI 分步执行:起任务前确认远端登录 shell 是 POSIX 系,不是就 reject */
  agentCheckShell(sessionId: string): Promise<void>;

  // ---- NodeWarden 凭据源 ----
  nodewardenStatus(): Promise<import("@/types").NodeWardenStatus>;
  nodewardenLogin(serverUrl: string, email: string, password: string, totp?: string): Promise<import("@/types").NodeWardenStatus>;
  nodewardenUnlock(password: string): Promise<import("@/types").NodeWardenStatus>;
  nodewardenLock(): Promise<void>;
  nodewardenLogout(): Promise<void>;
  nodewardenListItems(query: string): Promise<import("@/types").VaultItem[]>;
  /** 因保险库锁定而挂起的后台连接数变化 */
  onNodewardenPending(cb: (count: number) => void): Unsubscribe;
  onNodewardenLocked(cb: () => void): Unsubscribe;
  onNodewardenUnlocked(cb: () => void): Unsubscribe;

  // ---- 会话恢复 / 退出 ----
  restoreTargets(): Promise<string[]>;
  appQuit(): Promise<void>;
  onCloseRequested(cb: (activeSessions: number) => void): Unsubscribe;
}

/** 是否运行在桌面外壳内。仅用于启动守卫 —— 应用不提供浏览器运行形态。 */
export function inDesktopShell(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}
