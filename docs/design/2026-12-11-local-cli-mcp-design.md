# 本地 CLI / MCP 桥接设计

日期:2026-12-11
状态:草稿,待确认
来源:GitHub issue xltxb/KiteTerm#72。宣传文案:「Claude Code、Codex 和 OpenCode 可以通过本地 CLI
      使用已经保存的主机和活动会话,不必另外配置一套 SSH 密钥」「复用已有主机和密钥」
      「读取当前会话与屏幕」「命令仍由桌面端确认执行」。目前代码里没有任何对外接口。

## 目标

桌面端开一个**仅本机、仅当前用户**可访问的接口(下称「桥」),配一个随安装包分发的 `kite` 命令行
工具。外部编码 agent 通过 `kite mcp`(MCP stdio server)或 `kite` 子命令:

1. 列出已保存的主机(不含任何凭据)与已连接的会话;
2. 读取某个会话的屏幕 / 最近输出;
3. 在某个会话里执行命令:只读命令自动执行,其余在**桌面端**弹窗批准后执行。

SSH 连接、私钥、known_hosts 校验全部留在桌面端,外部工具拿到的只是「对一个已打开会话的受控操作」。

## 非目标

- **不导出凭据**。私钥、密码、设备密钥、同步主密钥永不经桥离开进程;没有「取私钥」「取连接参数后自己连」这类接口。
- **首版不允许外部工具新开 SSH 会话**,只能用用户已经连上的(理由见第三节)。
- 不支持本地终端会话(`kind = "local"`):外部 agent 本来就跑在本机,有自己的 shell;且 `local.rs`
  本就不处理 `Ctl::AgentStep`(`desktop/src-tauri/src/local.rs` 第 152 行附近直接忽略)。
- 不做跨机器访问:不监听 TCP,不提供远程配对。
- 不改 cmdguard 的判定规则,不为外部客户端放宽任何一条。
- 不做 SFTP / 端口转发 / 监控的外部接口(后续可按同样框架加)。

## 已定决策(提案)

| 决策 | 取值 | 理由 |
|---|---|---|
| 传输 | macOS Unix socket(目录 0700、文件 0600)+ 对端 uid 校验;Windows 命名管道 + 显式 DACL | 与 issue 一致;补上了 Windows 默认 DACL 过宽的问题 |
| 认证 | CLI 发起配对、桌面端弹窗确认(双方显示同一个 6 位比对码),下发长期令牌;桌面端只存哈希 | 比「桌面显示一次性码、用户抄到 CLI」少一步手抄,比对码挡住并发的恶意配对请求 |
| 入口 | 单一二进制 `kite`,`kite mcp` 是子命令 | 只签名/公证一个文件;MCP 只是 stdio 适配层 |
| 桌面 ↔ CLI 协议 | JSON-RPC 2.0,换行分隔的 JSON,跑在 socket / 管道上 | 与 MCP 同构,调试可直接 `nc -U` |
| 只读判定 | 原样复用 `cmdguard::judge`,且**只看本地判定**(外部客户端没有「AI 声明只读」这一票) | 见第一节威胁模型 |
| 执行通道 | 复用 `agent::exec_step` → `Ctl::AgentStep` 注入当前终端,沿用哨兵 + nonce | 与 AI 分步执行同一条路,外部 agent 的每个动作都在用户终端里留痕 |
| 读屏 | 前端 xterm buffer 经 IPC 回传(不在后端加环形缓冲) | 见第五节取舍 |
| 审批 | 桌面端统一审批弹窗,命令原文由**后端**保存,前端只回 批准/拒绝 + 审批 id | 防止审批时看到的命令与执行的命令不一致 |
| 功能开关 | 新增产品开关 `cliBridge`,与 `ai` 取与;本机设置里另有总开关,默认关 | 见第七节 |

## 一、威胁模型:与「AI 分步执行」有何不同

README「AI 分步执行」一段与 `desktop/src-tauri/src/cmdguard.rs` 的前提是:**自动执行的输出会发给
AI 服务商**(`judge` 里那句「涉及密钥、凭据、环境变量或命令历史,输出会发给 AI 服务商」,
`touches_secret` 注释 #29)。KiteTerm 自己拼 prompt、自己控制发给谁。桥接场景有五点不同:

1. **调用方不再是 KiteTerm 自己的 AI。** `exec_step` 里 `may_auto = local_ro && ai_readonly`,AI 那一票
   只能让执行更保守。外部客户端可以是任何持有令牌的同用户进程,不一定是 AI,它的「只读」声明
   没有任何意义。桥一律以 `judge(command) == Verdict::ReadOnly` 作为唯一的自动执行条件。
2. **数据去向更远、更不可控。** 输出先到本机另一个程序,再由它发给**它自己的**模型服务商
   (Anthropic / OpenAI / 用户在 OpenCode 里配的任意服务商),而且常会**明文落盘**(这些工具都会在
   本地保存会话记录)。所以 `touches_secret` 那组「读密钥/凭据/历史要批准」的规则在这里**更**必要,
   不能放宽。
3. **外泄通道变了。** cmdguard 把 `ping`/`dig`/`nslookup` 移出自动执行,一个理由是 AI 读到的东西
   可以被拼进域名经 DNS 带出去。外部 agent 自己就有本机网络,读到的内容本来就「出去了」——
   这条理由在桥上弱化;但这些命令是**从服务器的网络位置**发起的(能触达内网),仍需批准。规则不变。
4. **用户的注意力不在 KiteTerm 上。** 用户在另一个终端里和 Claude Code 对话,审批弹窗出现在
   KiteTerm 窗口。风险是「习惯性点批准」。对策:弹窗写明客户端名、主机、命令原文,破坏性命令沿用
   `isRisky`(`desktop/src/lib/riskyCommand.ts`)要点两次(同 `AgentStepCard.tsx` 的 `armed`);
   窗口在后台时调用 `request_user_attention`(Tauri 窗口 API,待核实具体名)。
5. **读屏是新面。** 现有 AI 对话已经会把 `getTerminalContext`(`desktop/src/stores/session.ts`)取到的
   最近 80 行发给服务商,但那是用户点了发送。`read_screen` 由外部程序随时发起,且屏幕内容不经
   cmdguard —— 用户十分钟前 `cat` 过的 `.env` 还在回滚里。处理见第五节。

**同机其他用户**:socket 目录 0700 + 对端 uid 校验(macOS `getpeereid`,tokio 的 `UnixStream::peer_cred`)、
Windows DACL 只授当前用户 SID,接不进来。**同用户的其他进程**:能连上 socket,挡它们的是令牌;
但同用户恶意程序也能读 CLI 存的令牌。这与它能读 `~/.ssh/id_*` 同级 —— 桥不把边界变得更差,
而且令牌被盗的最坏后果是「读屏 + 跑只读白名单命令」,写操作仍要用户在桌面端点头。这一点要在文档和
设置页如实写明,不宣传成「防恶意软件」。

**凭据确认**(`desktop/src-tauri/src/vault.rs`、`ssh.rs`):私钥以设备密钥加密存 SQLite,只在
`ssh::connect_host_full` 里经 `vault.decrypt(&db.get_key_private_enc(..))` 解开后直接交给
`authenticate_publickey`;主机密码**根本不落库**,只作为 `Option<String>` 在连接循环里留在内存供重连。
桥的处理函数只拿 `SessionManager` 与 `Db` 的主机元数据,不持有 `Vault`;代码评审时以「桥模块不 `use
crate::vault`」作为可检查的约束。

## 二、传输与认证

### 端点

| 平台 | 端点 | 保护 |
|---|---|---|
| macOS | `<app_data_dir>/bridge/kite.sock`(即 `~/Library/Application Support/com.kiteterm.app/bridge/kite.sock`) | 目录 0700、socket 0600;accept 后校验对端 uid == 本进程 uid,不等即断 |
| Windows | `\\.\pipe\kiteterm-bridge-<当前用户 SID 的短哈希>` | `ServerOptions::first_pipe_instance(true)`(防抢注)、`reject_remote_clients(true)`;创建时传显式安全描述符,只授当前用户 SID(**默认 DACL 给 Everyone 读权限,必须改**) |

- macOS 路径长度约 70 字节,低于 `sun_path` 104 字节上限;启动时若残留旧 socket 文件,先尝试连接,
  连不上才删除重建(防止两个 KiteTerm 实例互相踩)。
- CLI 找端点:同样的规则推导,另支持 `KITE_BRIDGE` 环境变量覆盖(仅测试用)。
- 桥只在「设置 → 外部工具」总开关打开**且**功能开关允许时监听;关闭即停止监听并断开所有连接。

### 配对

```
用户在终端执行: kite pair --name "Claude Code"
  CLI → pair.request {name, cliVersion}        (此时无令牌)
  桌面端: 生成 6 位比对码,弹窗:
     「Claude Code」请求访问 KiteTerm
     请求进程: /usr/local/bin/kite (pid 4312)   ← 由 peer pid 查得,仅供参考
     比对码: 482 913    —— 请确认与命令行显示的一致
     允许后,它可以:查看主机列表与已连接会话、读取会话屏幕、执行只读命令;
     其他命令每次都会在这里请你批准。屏幕与命令输出会交给该工具及其 AI 服务商。
     [拒绝] [允许]
  CLI 同时打印: 比对码 482 913,请在 KiteTerm 中确认
  允许 → 桌面端生成 32 字节随机令牌,返回给 CLI;库里只存 SHA-256(令牌)
```

- 同一时刻只受理一个待确认的配对请求,60 秒无人处理自动拒绝;拒绝后 10 秒内的新请求直接拒(防刷弹窗)。
- 首次配对弹窗即是隐私告知(第五节),文案必须包含「交给该工具及其 AI 服务商」。
- 为什么不选「桌面显示一次性码 → 用户输进 CLI」:`kite mcp` 由 Claude Code 等以 stdio 启动,
  不能交互,配对本来就得单独跑 `kite pair`;既然有交互终端,让 CLI 发起、桌面确认少一次手抄,
  比对码保证用户批的是自己这一次请求。两种都安全,属体验取舍。

### 令牌存储与撤销

- 桌面端:新表 `bridge_clients(id, name, token_hash, created_at, last_used_at, revoked_at)`。
  **不进云同步**(令牌只对这台机器有意义),`sync.rs` 的同步范围不加这一项。
- CLI:按 profile 存,默认 profile 名 `default`,`kite pair --profile codex` 可为不同工具分别配对。
  存 macOS 钥匙串 / Windows 凭据管理器(`keyring` crate,service `com.kiteterm.cli`),不可用时回退
  `~/.config/kite/tokens.json`(0600)。与桌面端 `KITE_NO_KEYCHAIN` 同理,提供 `KITE_CLI_NO_KEYCHAIN=1`。
- 「设置 → 外部工具」列出已配对客户端:名称、配对时间、最后使用时间、当前是否在线;可单个撤销,
  撤销立即断开该客户端的现有连接。另有「撤销全部」。
- 多客户端:每个配对一条记录,互不影响;同时在线数不设上限(并发控制在会话层做,见第四节)。
- 握手:连接后第一条必须是 `hello {token, cliVersion, protocol: 1}`,失败一次即断开;
  同一连接内不允许换令牌。版本不兼容返回 `PROTOCOL_MISMATCH` 并提示升级。

## 三、协议

### 进程结构

```
Claude Code / Codex / OpenCode
   │ stdio (MCP)
   ▼
kite mcp  ──JSON-RPC over socket/pipe──▶  KiteTerm 桌面进程(bridge 模块)
kite hosts / sessions / screen / run     ──同上──▶      │
                                                         ├─ SessionManager / Db(只读主机元数据)
                                                         ├─ agent::exec_step(执行)
                                                         └─ 前端(读屏、审批弹窗)经 Tauri 事件 + 命令
```

- `kite` 是一个新 crate(建议 `desktop/kite-cli/`),与桌面端共享一个只含协议类型的小 crate
  (`desktop/kite-bridge-proto/`)。目前 `desktop/src-tauri` 是独立 Cargo 包,需改成 workspace 或用 path 依赖。
- MCP 层可用官方 Rust SDK `rmcp`(crate 名与版本**待核实**),或手写 `initialize` / `tools/list` /
  `tools/call` 三个方法(子集很小)。倾向先手写,少一个大依赖。
- 桌面端新模块 `desktop/src-tauri/src/bridge/`:`listener.rs`(平台端点)、`auth.rs`(配对与令牌)、
  `rpc.rs`(方法分发)、`screen.rs`(向前端要屏幕)、`approval.rs`(审批挂起表)。在 `lib.rs` 的
  `setup` 里与 `monitor::spawn_monitor_loop` 等并列启动。

### 方法与 MCP 工具

MCP 工具名与 JSON-RPC 方法一一对应。所有输出都是 JSON;MCP 侧作为 `text` 内容返回 JSON 字符串。

**`list_hosts`**(RPC `hosts.list`)
```jsonc
// 输入
{ "query": "string?"  /* 按名称/地址/标签模糊过滤 */ }
// 输出
{ "hosts": [ { "id": "h_…", "name": "prod-web-1", "addr": "10.0.1.5", "port": 22,
               "user": "deploy", "group": "生产", "tags": ["web"],
               "auth": "key" | "password",            // 只说方式,不说是哪把钥匙
               "sessions": ["s_…"] } ] }              // 该主机当前已连接的 SSH 会话
```
取自 `Db::list_hosts` / `Db::list_groups`。`models::Host` 的 `key_id` 不输出(不是秘密,但外部用不上,少给为宜)。

**`list_sessions`**(RPC `sessions.list`)
```jsonc
// 输入 {}
// 输出
{ "sessions": [ { "id": "s_…", "hostId": "h_…", "hostName": "prod-web-1", "user": "deploy",
                  "addr": "10.0.1.5", "state": "connected", "cols": 120, "rows": 32,
                  "active": true,            // 是否是用户当前看着的标签
                  "busy": "agent" | "external" | null } ] }
```
取自 `SessionManager::list()`,过滤掉 `kind == "local"`。`active` 由前端上报当前活动会话。

**`read_screen`**(RPC `screen.read`)
```jsonc
// 输入
{ "session": "s_… | 主机名", "scrollback": 0 /* 额外回滚行数,0–2000,默认 0 */ }
// 输出
{ "session": "s_…", "host": "prod-web-1", "cols": 120, "rows": 32,
  "alternate": false,          // 是否处于全屏程序(vim/less/top)的备用缓冲
  "cursor": { "row": 31, "col": 14 },
  "lines": ["…", "…"],         // 可见区 + 请求的回滚,已去尾随空白
  "redacted": 0 }              // 被脱敏的行数(第五节)
```

**`run_command`**(RPC `command.run`)
```jsonc
// 输入
{ "session": "s_… | 主机名", "command": "systemctl status nginx",
  "reason": "string?",          // 给用户看的说明,审批弹窗里以「客户端说明」标注,与命令原文分开显示
  "timeoutSec": 120 }           // 只对需批准的命令生效:等批准 + 执行的总上限,默认 120,最大 600
// 输出
{ "verdict": "readonly" | "approved",
  "exitCode": 0, "endedBy": "exit" | "timeout" | "interrupted",   // 即 agent::StepEnd
  "output": "…", "truncated": false }
// 错误(JSON-RPC error.data.code)
// APPROVAL_DENIED | APPROVAL_TIMEOUT | SESSION_BUSY | SESSION_NOT_FOUND | SESSION_AMBIGUOUS
// | TERMINAL_NOT_IDLE | SHELL_UNSUPPORTED | BRIDGE_DISABLED | UNAUTHORIZED
```

另有不暴露给 MCP 的 RPC:`pair.request`、`hello`、`bridge.status`(`kite status` 用)。

## 四、会话选择

- `session` 参数接受会话 id(来自 `list_sessions`),或主机名 / 主机 id。按主机解析时:恰好一个已连接
  会话 → 用它;零个 → `SESSION_NOT_FOUND`(错误信息提示「请先在 KiteTerm 中连接该主机」);多个 →
  `SESSION_AMBIGUOUS`,错误数据里列出候选 id。不做「取第一个」这种猜测,猜错就是在错的机器上执行。
- 不支持省略 `session` 默认用活动标签:用户切标签页后,外部 agent 的下一条命令会跑到另一台机器上 ——
  与 AI 分步执行「任务绑定会话」同一理由。
- **首版不允许新开 SSH 会话。** 理由:(1) 新开连接等于让外部 agent 能扇出到主机列表里的每一台机器,
  而用户「连上了哪台」本身就是一道天然的授权范围;(2) 密码主机要弹密码框、首次连接要 TOFU 确认、
  指纹变更要用户「信任新指纹」,这些都必须人在场;(3) 会凭空冒出新标签页,用户难以察觉。
  后续可加 `open_session`,每次需在桌面端批准(弹窗写明主机),作为单独 issue。

## 五、读取屏幕

### 屏幕从哪里来

现状:后端**没有**任何输出缓存。`ssh.rs` 会话主循环把 `ChannelMsg::Data` 直接 `emit_data` 成
`term://data` 事件(base64)发给前端,顺带写录制(`recorder.rs`,仅在录制时、写文件);`AgentGate`
只在一步执行期间用 `EndProbe` 攒字节(上限 256KB)。前端 `stores/session.ts` 里每个会话一个 xterm
`Terminal`(`terminals` Map,`scrollback: 10_000`),`getTerminalContext` 已经演示了从 `buffer.active`
逐行 `translateToString` 取文本。

| 方案 | 优点 | 缺点 |
|---|---|---|
| A. 后端加环形缓冲(原始字节) | 不依赖前端;窗口不在也能读 | 原始字节不是「屏幕」:光标移动、清屏、进度条覆盖、备用缓冲都得重新解释 —— 剥 ANSI(`agent::clean_output` 那种)对 shell 输出够用,对 `top`/`vim` 是乱码;要正确就得在后端再养一个终端模拟器(如 `vt100` crate,**待核实**),与 xterm 双份状态,resize 也要同步 |
| B. 前端 xterm buffer 经 IPC 回传 | 与用户看到的完全一致;零新状态;`getTerminalContext` 已有现成写法;能报告 `alternate` 与光标 | 依赖 WebView 存活(应用退出则桥也停,问题不大);一次往返多几毫秒 |

**选 B。** 流程:桥 `emit("bridge://screen-request", {reqId, sessionId, scrollback})` → 前端从
`terminals.get(id)` 取 buffer → 调新命令 `bridge_screen_reply(reqId, payload)` → 后端按 `reqId` 唤醒等待者;
2 秒超时返回 `SCREEN_UNAVAILABLE`。抽一个纯函数 `readScreen(term, scrollback)` 放 `desktop/src/lib/`,
`getTerminalContext` 可改为复用它。

`run_command` 的输出**不走**这条路:它沿用 `EndProbe` 在后端截取、`clean_output` 清理,与 AI 分步执行一致。

### 隐私

- 首次配对弹窗明确告知(第二节文案)。设置页「外部工具」顶部常驻同一句说明。
- **读屏许可**(待产品决定,见末节):建议默认「每个会话首次读取时在桌面端确认一次,该会话断开前有效」;
  设置里可改为「始终允许」。理由:屏幕内容不经 cmdguard,最可能带出秘密的恰恰是读屏。
- **尽力脱敏**(明确标注「不是安全边界」):整段 `-----BEGIN … PRIVATE KEY-----` 块、常见令牌格式
  (如 `AKIA` 开头的 AWS 访问密钥、`ghp_` 开头的 GitHub 令牌)替换为 `[已隐藏]`,计入 `redacted`。
  密码提示行本身(`[sudo] password for x:`)无需处理 —— 终端关回显,密码不在屏幕上。
  不做基于关键字(`password=`)的整行删除:误伤高、给人虚假安全感。
- 默认只给可见区,回滚需显式请求,上限 2000 行。每次读屏在会话标签上闪一下指示,并记入活动日志。

## 六、命令执行

### 流程

```
command.run(session, command)
  → 解析会话;kind=local / 未连接 → 错误
  → 首次在该会话执行时跑 agent::check_shell(复用 SHELL_PROBE,非 POSIX shell 报 SHELL_UNSUPPORTED)
  → 前端空闲检查(见下)
  → judge(command)
      ReadOnly        → exec_step(…, ai_readonly=true, approved=false)   // 自动,30s 超时
      NeedsApproval(r)→ 后端登记审批 {id, clientName, sessionId, host, command, reason, r}
                        → emit bridge://approval-request → 前端弹窗
                        → 批准:exec_step(…, ai_readonly=false, approved=true)
                        → 拒绝 / 超时:APPROVAL_DENIED / APPROVAL_TIMEOUT
  → 记活动日志,返回 AgentStepResult 中的 output / exitCode / truncated / endedBy
```

复用点(均已核实存在):`cmdguard::judge` 与 `Verdict`;`agent::exec_step`(内部生成 8 位 nonce、
`wrap_command` 包装、经 `Ctl::AgentStep` 交给会话主循环、`clean_output` 清理);`AgentGate` 的等待 /
残留状态机与 30 秒 `AUTO_STEP_TIMEOUT`;`agent::check_shell`;`agent::send_gate_control` 发
`Ctl::AgentCancel` / `Ctl::AgentReset`。`exec_step` 本身不需要改:`approved=true` 由**后端审批表**
在用户点批准后传入,桥的 RPC 入参里没有 `approved` 字段,外部客户端无从伪造。

### 审批弹窗

与 AI 分步执行「共用同一套只读判定与审批 UI」的落法:判定完全共用;UI 上抽出 `AgentStepCard.tsx` 里
「命令原文框 + 破坏性二次确认(`isRisky` + `armed`)」为共享组件 `CommandApproval`,任务面板与桥的
全局弹窗都用它。弹窗(应用级模态,不在右栏 —— 用户此时可能在任何屏幕):

```
┌ 外部工具请求执行命令 ─────────────────────┐
│ 来自:Claude Code(配对于 12-11)          │ ← 机器记的:配对时登记的名称
│ 主机:deploy@prod-web-1  会话 #2           │
│ ┌──────────────────────────────────────┐ │
│ │ sudo systemctl restart nginx         │ │ ← 命令原文,等宽
│ └──────────────────────────────────────┘ │
│ 需批准原因:不在只读白名单内               │ ← judge 的 reason
│ 客户端说明:「重启以加载新配置」           │ ← 外部给的 reason,明确标注出处
│ 将在该会话的终端里执行,输出会返回给 Claude Code │
│             [拒绝]  [批准执行]            │
└──────────────────────────────────────────┘
```

- 「来自」显示的是**配对记录里的名称**,不是本次请求自报的名字。
- 多个审批排队,一次只弹一个;排队中的在角标显示数量。
- 审批等待默认 120 秒(`timeoutSec`),超时自动拒绝并关闭弹窗。
- 窗口在后台时请求用户注意;不做系统通知里直接点批准(看不到完整命令原文)。

### 超时

- 只读自动步骤:沿用 `AUTO_STEP_TIMEOUT` 30 秒,超时 `endedBy: "timeout"`,会话转入残留状态。
- 批准的步骤:AI 分步执行里不设上限(用户盯着);桥上用 `timeoutSec` 作总上限,到点调用
  `send_gate_control(.., Ctl::AgentCancel(step_id))` 放弃等待,返回已收到的输出与 `endedBy: "interrupted"`。
  命令可能仍在远端运行,与现有语义一致 —— 不自动补发 Ctrl-C。
- MCP 客户端断开或取消调用(MCP 的 `notifications/cancelled`)同样触发 `AgentCancel`。
- 残留状态的解除仍只靠:迟到的哨兵 / 自动步骤遇 Ctrl-C / 用户确认「终端已空闲」。桥**不提供** reset
  方法 —— 判断终端是否空闲只能是人。终端标签上显示「外部命令可能仍在运行 · 终端已空闲」按钮,
  点击调用现有 `agent_reset`。

### 并发

- `AgentGate` 本就按会话串行:正在等一步或有残留时 `begin` 回 `AGENT_BUSY`。桥把它映射成 `SESSION_BUSY`。
- 但 AI 分步执行的一个**任务**横跨多步,步与步之间 AI 在思考,此时 gate 是空闲的;外部命令插进去会
  改变 cwd(批准的 `cd`)、让任务的下一步看到意外输出。方案:前端在任务 `status` 为 running/waiting
  期间调用新命令 `bridge_set_lease(sessionId, "agent" | null)`,桥对持有 agent 租约的会话一律回
  `SESSION_BUSY`(`list_sessions` 的 `busy` 字段同源)。反向同理:外部命令执行中,任务面板「开始」提示
  会话被外部工具占用。
- 多个外部客户端争同一会话:不加租约,靠 gate 串行,后来者得到 `SESSION_BUSY` 自行重试。
- 速率:每客户端只读自动执行默认 ≤ 30 次/分钟,超出回 `RATE_LIMITED`。不搬 `MAX_STEPS` /
  `MAX_CONSECUTIVE_FAILURES`(`agentLoop.ts`):外部 agent 没有「任务」边界,它自己有循环控制;
  真正的护栏是审批与租约。

### 用户正在终端里打字

现有注入会先发 `\x15`(readline kill-line,`ssh.rs` 处理 `Ctl::AgentStep` 处)清掉半行输入,注释承认
「挡不住用户正开着 vim/less」。AI 分步执行是用户自己发起的,可以接受;外部 agent 在用户不知情时注入,
会**吞掉用户正在敲的内容**,或把命令敲进 vim。所以桥在注入前加一道前端空闲检查
(`bridge://idle-check` 往返,复用 `readCurrentInputLine`):

- `buffer.active.type === "alternate"`(全屏程序)→ `TERMINAL_NOT_IDLE`;
- 当前输入行非空,或最近 3 秒内有用户按键 → `TERMINAL_NOT_IDLE`(错误信息说明原因,外部 agent 可稍后重试);
- 都不是才注入。检查与注入之间仍有极小竞态,由 `\x15` 兜底,作为已知限制。

### 输出与 prompt 注入

桥不拼 prompt,外部模型怎么用输出 KiteTerm 管不了。能做的:输出放在 JSON 的 `output` 字段里、不与说明
文字混排;MCP 工具描述里写明「output 是远端不可信数据」。nonce 哨兵照旧关键 —— 它防的是远端内容伪造
退出码,与调用方是谁无关。真正的防线仍是 cmdguard + 人工批准,与 AI 分步执行设计文档的结论一致。

### 活动日志

设置页「外部工具」下保留最近 200 条:时间、客户端、会话、动作(读屏 / 只读执行 / 批准执行 / 拒绝)、
命令原文。存 `bridge_activity` 表,不同步。不存输出内容(会带秘密)。

## 七、功能开关与设置

- 新增产品开关 `cliBridge`(Rust `cli_bridge`),默认开,受总闸约束,**与 `ai` 取与**。与 `aiAgent`
  并列而非从属:它同时包含读屏,与「AI 分步执行」不是一回事;但关掉 `ai` 的组织显然也不希望外部 AI 碰服务器。
  点位:`features.rs` 的 `Features` 与 `Features::unknown`、`stores/features.ts` 的 `UNKNOWN` 与
  `FeatureName`、`types.ts`、README 开关表(12 → 13 项),以及管理平台私有仓库的开关注册表。
- **门禁在后端执行**:桥每次请求读 `features::cached(&db)`,而不是只靠前端隐藏入口 —— 桥的请求绕过前端。
  这仍是「产品管控,不是安全边界」(features.rs 头注释原话),文档照实写。开关被关时立即停止监听、
  断开连接,与 `aiAgent` 关闭时「进行中的任务立即停止」一致。
- 本机设置「外部工具」:总开关(**默认关**,用户主动打开才监听)、读屏许可策略、已配对客户端列表与撤销、
  活动日志、「复制 MCP 配置」按钮(按当前安装路径生成第八节的片段)、CLI 路径显示。

## 八、打包与分发

- **随包分发**(#85 已实现):用 Tauri 的 `bundle.externalBin`(sidecar)把 `kite` 打进安装包。
  - 打包命令是 `pnpm tauri:build`,它叠加 `src-tauri/tauri.sidecar.conf.json`:`beforeBuildCommand` 先跑
    `scripts/buildKite.mjs`,按 `TAURI_ENV_TARGET_TRIPLE` 编出 `src-tauri/binaries/kite-<三元组>[.exe]`
    (macOS 通用包两个架构各编一次再 `lipo`),再声明 `externalBin`。
  - 不放进 `tauri.conf.json` 的原因:tauri-build 在**编译期**要求 sidecar 文件存在,放进去会让干净检出里的 `cargo test` 失败。
  - 打包后 `kite` 在主程序旁边:macOS `KiteTerm.app/Contents/MacOS/kite`,Windows 安装目录 `kite.exe`,
    Linux deb 为 `/usr/bin/kite`。桌面端运行时按「当前可执行文件的同级目录」找它。
  - 签名:Tauri 打包时会连同 sidecar 一起签名(macOS 带 hardened runtime 并公证,Windows 代码签名),
    前提是配好各自的签名身份 / 证书;**尚未**在 macOS / Windows 真机上核实。
- **PATH**:设置页「安装命令行工具」(macOS / Linux)在 `~/.local/bin/kite` 建指向当前 `kite` 的软链,不需管理员;
  已有指向旧位置的软链会被原子替换,同名普通文件不覆盖;该目录不在 PATH 里时提示怎么加。Windows 首版不改 PATH。
  **MCP 配置一律推荐写绝对路径**,不依赖 PATH(GUI 启动的工具常拿不到 shell 的 PATH)。
  设置页「MCP 配置」按当前 `kite` 的实际路径生成下面三家的片段,可一键复制。
- CLI 与桌面端版本:握手带 `protocol` 版本号;CLI 随 App 一起升级,正常不会错配。

### 各工具配置示例(2026-12-12 核实)

核实方式:在容器里装了 Claude Code 2.1.346、Codex 0.177.3、OpenCode(`opencode-ai` 1.19.6),
用各自的 `mcp add` 写入配置;Claude Code 与 OpenCode 的 `mcp list` 都能启动 `kite mcp` 并显示已连接;
另用官方 MCP TypeScript SDK 客户端走通 initialize / tools/list / tools/call / ping。超时与协议细节来自三者源码、
CHANGELOG 与对假服务端的抓包。**尚未**在有模型的真实会话里完成一次只读执行与一次审批执行(需要 API key 与桌面端)。

**超时要调大**:三家都**不会**因进度通知延长超时,而需批准的命令最长等 600 秒(`timeoutSec`)。超时后客户端会发
`notifications/cancelled`,`kite mcp` 随即断开那次调用,桌面端关闭审批弹窗,不会有命令在背后执行。

Claude Code(`-s local|user|project`,默认 local;project 写入项目根 `.mcp.json`,需信任该目录并批准后才连接):
```bash
claude mcp add kiteterm -- /Applications/KiteTerm.app/Contents/MacOS/kite mcp
```
```json
{ "mcpServers": { "kiteterm": { "type": "stdio", "command": "/Applications/KiteTerm.app/Contents/MacOS/kite", "args": ["mcp"], "timeout": 600000 } } }
```
- 工具调用超时:每个服务端的 `"timeout"`(毫秒),或环境变量 `MCP_TOOL_TIMEOUT`(毫秒)。默认值没有确认(实测 75 秒的调用能成功;
  托管环境可能另设为 60 秒)。

Codex(`~/.codex/config.toml`,也可 `codex mcp add kiteterm -- <路径> mcp`):
```toml
[mcp_servers.kiteterm]
command = "/Applications/KiteTerm.app/Contents/MacOS/kite"
args = ["mcp"]
tool_timeout_sec = 600
```
- 默认工具超时 300 秒、启动超时 30 秒。`codex exec`(非交互)里没有 `readOnlyHint` 的工具会被 Codex 自己拒绝,
  `run_command` 在交互模式下使用。

OpenCode(项目 `opencode.json`;`opencode mcp add kiteterm -- <路径> mcp` 会写成当前版本的格式):
```jsonc
// 当前格式(v2)
{ "mcp": { "servers": { "kiteterm": { "type": "local", "command": ["/Applications/KiteTerm.app/Contents/MacOS/kite", "mcp"] } } } }
// 旧格式(v1,仍被接受并自动转换)
{ "mcp": { "kiteterm": { "type": "local", "command": ["/Applications/KiteTerm.app/Contents/MacOS/kite", "mcp"], "enabled": true } } }
```
- v2 默认执行超时 12 小时,不用改。v1 默认 60 秒但会因进度通知延长,`kite mcp` 等待期间每 15 秒发一次进度;
  v1 里**不要**写数字 `timeout`,它会同时卡住启动、列工具和执行。

Windows 下把路径换成安装目录里的 `kite.exe`(实际落点随 #85 打包核实)。多个工具分别配对时追加
`--profile`(如 `"args": ["mcp", "--profile", "codex"]`),先用 `kite pair --name Codex --profile codex` 配对。

**新协议探测**:三家连接时都会先发 2026-07-28 版的 `server/discover`。`kite mcp` 对未知方法回 `-32601`(id 原样带回),
客户端据此立即回落到 `initialize`,不会白等。`initialize` 支持 2025-11-25 / 2025-06-18 / 2025-03-26 / 2024-11-05。
原先设想的「立即返回 pending + `await_approval` 轮询」暂不需要:调大客户端超时即可。

## 九、测试策略

**单元测试(Rust,`cargo test --lib`)**
- 配对:比对码生成、并发配对拒绝、60 秒过期、拒绝后冷却;令牌只存哈希、撤销后 `hello` 失败。
- RPC 分发:未握手调用被拒;入参里夹带 `approved: true` 被忽略(反序列化用 `deny_unknown_fields`);
  功能开关关闭时全部方法回 `BRIDGE_DISABLED`。
- 会话解析:id / 主机名命中、零个、多个、local 会话被过滤。
- 审批表:批准后执行的是**登记时**的命令原文;超时自动拒;重复回复同一审批 id 无效。
- 「需批准」路由:用 cmdguard 现有测试里的逃逸样例(`need("…")` 那组)批量断言都进审批而非自动执行。
- 速率限制、租约冲突(`SESSION_BUSY`)。
- 端点权限:macOS 上断言目录 0700、socket 0600;对端 uid 不符被拒(可用 `cfg(unix)` 测试)。

**单元测试(前端,`pnpm test`)**
- `readScreen(term, scrollback)`:可见区、回滚、备用缓冲、尾随空白、脱敏计数。可用 xterm headless 或桩对象。
- 空闲检查:输入行非空 / 备用缓冲 / 最近按键 三种拒绝。
- 审批组件的破坏性二次确认沿用现有用例写法。

**集成测试**
- 桥端到端:测试里起桥监听临时目录下的 socket(`test_support::temp_dir`),用 `kite-bridge-proto`
  的客户端完成配对 → 列主机 → 错误路径。
- 执行链路:`test_support::spawn_ssh_server` 目前只实现了密码认证、direct-tcpip 与 tcpip-forward,
  **没有 pty / shell 处理**。需给测试服务端加 `pty_request` + `shell_request`,把 channel 接到本机
  `/bin/sh -i`(仅 unix CI),才能真实跑通「注入 → 哨兵 → 退出码」与超时 / 残留。这项扩展同时让
  AI 分步执行获得端到端测试,值得单独做。
- 读屏与审批需要前端,难以在 cargo 里测:后端用假前端(测试里订阅事件并自动回复)覆盖往返与超时;
  真实 UI 走手工验收清单。
- `kite mcp`:用脚本以 stdio 发 `initialize` / `tools/list` / `tools/call`,对接一个假桥,校验 schema。

## 十、分阶段落地

| # | 步骤 | 验收标准 |
|---|---|---|
| 1 | 协议 crate + 桌面端监听与配对(无业务方法) | `kite pair` 弹窗、比对码一致、允许后 `kite status` 显示已连接;撤销后立即失败;macOS 权限 0700/0600 与 uid 校验、Windows DACL 与 `first_pipe_instance` 有测试或手工验证记录;设置页总开关默认关 |
| 2 | `list_hosts` / `list_sessions` + `kite` 对应子命令 + `cliBridge` 开关 | 输出无任何凭据字段(测试断言 JSON 不含 `key`/`password` 键);local 会话不出现;开关关闭时 `BRIDGE_DISABLED` 且停止监听;README 开关表更新 |
| 3 | `read_screen`:前端 `readScreen` 抽取、事件往返、脱敏、首次读屏确认 | 与屏幕所见逐行一致(含 vim 备用缓冲标记);2 秒超时;PEM 私钥块被替换;读屏许可策略按设置生效;活动日志有记录 |
| 4 | `run_command` 只读路径 + 空闲检查 + 租约 | 白名单命令自动执行并返回正确退出码;所有 cmdguard 逃逸样例进入「需批准」而非执行;用户输入行非空 / vim 中返回 `TERMINAL_NOT_IDLE`;agent 任务进行中返回 `SESSION_BUSY` |
| 5 | 审批弹窗 + 批准路径 + 超时/取消 | 弹窗显示配对名称、主机、命令原文、判定原因;破坏性命令需点两次;拒绝 / 120 秒超时正确返回;客户端断开触发 `AgentCancel`、终端标签出现「终端已空闲」入口 |
| 6 | `kite mcp` | Claude Code / Codex / OpenCode 各自按第八节配置后能列出工具并完成一次只读执行与一次审批执行(手工验收记录,配置写法核实后回填本文) |
| 7 | 打包分发 | macOS dmg 与 Windows msi/nsis 安装后 sidecar 存在、已签名;「复制 MCP 配置」生成的路径正确;macOS「安装命令行工具」软链可用 |
| 8(可选,可与 4 并行) | 测试 SSH 服务端加 pty/shell,补执行链路端到端测试 | `cargo test` 在 Linux CI 上跑通注入→哨兵→退出码、30 秒超时转残留、Ctrl-C 解除 |

## 十一、风险

- **审批疲劳。** 外部 agent 调用频率远高于人,写操作弹窗多了用户会无脑点。缓解:弹窗信息完整、破坏性二次确认、
  速率限制;不提供「本会话内总是允许」类选项(若产品要,见待决问题)。
- **令牌被同用户恶意程序窃取。** 后果限于读屏与只读白名单命令。文案如实,不夸大。
- **读屏泄露。** 回滚里可能有用户自己 `cat` 过的秘密;脱敏只是尽力而为。
- **注入干扰用户。** 空闲检查有竞态;用户在 `ssh` 里再跳一层、或切进了非 POSIX shell(`check_shell` 只看登录 shell)时哨兵可能等不到,靠超时兜底。
- **哨兵受 shell 配置干扰、命令进 shell 历史** —— 与 AI 分步执行设计文档「风险与遗留」相同,外部调用频率更高,历史稀释更明显。
- **MCP 客户端超时**可能短于人工审批时间,需实测(见第八节备选方案)。
- **Windows 命名管道安全描述符**需要 unsafe 调用(tokio 的 `create_with_security_attributes_raw`,待核实),是本方案里最容易写错的一处,需专门评审。

## 待产品负责人决定

1. **总开关默认值**:本设计默认关(用户主动开)。宣传「开箱即用」可能希望默认开。
2. **功能开关归属**:新增 `cliBridge` 并与 `ai` 取与,还是并入 `aiAgent`(少一个开关,但粒度变粗)?
3. **读屏许可**:「每会话首次确认」(建议)/「配对即全允许」/「每次确认」?
4. **只读命令是否也可配置为「每次都要批准」**(严格模式),给对令牌窃取更敏感的用户?
5. **是否允许外部工具新开 SSH 会话**(首版不允许;后续是否做「每次批准」版)。
6. **是否提供「本会话内此客户端总是允许」**的批准选项(提效但放大审批疲劳与 prompt 注入后果)。
7. **是否支持本地终端会话**(首版不支持)。
8. **配对方式**:CLI 发起 + 桌面确认比对码(建议),还是桌面生成一次性码、用户输入 CLI?
9. **macOS 是否把 `kite` 装进 `/usr/local/bin`**(需管理员授权)还是只放 `~/.local/bin` / 只给绝对路径。
10. **管理平台侧**:新开关需要私有仓库同步改注册表与控制台,排期由谁跟。
