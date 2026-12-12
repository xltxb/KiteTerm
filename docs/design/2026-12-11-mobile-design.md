# 移动端(手机 / 平板)设计

日期:2026-12-11
状态:草稿,待确认
来源:GitHub issue xltxb/KiteTerm#74 —— 宣传文案「跨设备继续:桌面完成主要工作,手机和平板负责临时检查与应急连接」。
      issue 给出的方向:技术路线在 Tauri 2 移动端 / 原生 / React Native 中选;MVP 建议「登录并解锁 Vault 后查看主机、
      一键 SSH 连接、基础终端(含 Ctrl/Esc/Tab/方向键栏)、监控概览」;生物识别解锁;设备丢失后从设备列表远程吊销。

## 目标

让已经在桌面端配好主机与密钥的用户,在手机 / 平板上登录同一账户、经云同步拿到主机与密钥后,
**几步之内连上一台服务器看一眼或救个火**:看监控、敲几条命令、重启个服务。

## 非目标

- 不做桌面端的功能对等。移动端是「应急连接器」,不是第二个工作台。
- 不在移动端做主机 / 密钥的**新建与编辑**(MVP 内):数据源头仍是桌面端,移动端只读消费同步结果。
- 不做本地终端(iOS / Android 都没有可供用户使用的本机 shell,且 iOS 禁止应用 fork 子进程)。
- 不做常驻后台的长连接(iOS 不允许,见「连接生命周期」)。
- 不做 Web 版本 —— README「形态」一节已明确无 Web 版,移动端同样由本地 Rust 核心提供能力。

## 现状调研

### 一、Rust 依赖逐项评估(`desktop/src-tauri/Cargo.toml` + `Cargo.lock`)

结论列:✅ 可直接用 / 🔧 需改配置或替换 / ❌ 移动端不可用或不需要 / ❓ 待核实。

| 依赖(Cargo.toml 写法 → Cargo.lock 实际版本) | 用途 | iOS | Android | 说明 |
|---|---|---|---|---|
| `tauri = "2"` → 2.11.5 | 壳 | ✅ | ✅ | `lib.rs` 已有 `#[cfg_attr(mobile, tauri::mobile_entry_point)]`(模板自带),入口形态已就绪;`tauri.conf.json` 只有桌面 bundle 目标与 `minWidth: 980`,需加移动端配置 |
| `tauri-plugin-dialog = "2"` → 2.7.2 | 原生确认框、选文件/目录 | ✅ | ✅ | 插件源码自带 `ios/`、`android/` 目录,README 平台表 iOS/Android 均为 ✓。但「选目录」(`lib/dialog.ts:56` 的 `directory: true`)在移动端语义不同 ❓ |
| `russh = "0.63"` → 0.63.1 | SSH | 🔧 | 🔧 | 默认 feature 为 `["flate2", "aws-lc-rs", "rsa"]`,Cargo.lock 中 russh 直接依赖 `aws-lc-rs 1.18.0` → `aws-lc-sys 0.44.0`(C/汇编,需 cmake + Xcode / NDK 交叉编译)。russh 另提供 `ring` feature,可 `default-features = false, features = ["ring", "flate2", "rsa"]` 换掉 ❓(ring 后端是否覆盖现用的全部 kex / cipher,需跑 `ssh_check` 对比协商结果) |
| `russh-sftp = "2"` → 2.4.0 | SFTP | ✅ | ✅ | 纯 Rust,依赖 tokio / bytes,无 C 代码 |
| `ssh-key = 0.7.0-rc.11`(features getrandom) | 密钥解析 | ✅ | ✅ | 纯 Rust |
| `portable-pty = "0.9"` → 0.9.0 | 本地终端(`local.rs`) | ❌ | ❌ | 移动端不需要;依赖 `nix`/`libc`/`serial2`,iOS 上即便能编过也不能起子进程。需 `#[cfg(desktop)]` 隔离 |
| `keyring = "3"`(features `apple-native`, `windows-native`)→ 3.6.3 | 设备密钥存储(`vault.rs:37`) | 🔧 | ❌ | **iOS**:keyring 源码 `lib.rs:282-288` 在 `target_os = "ios"` + `apple-native` 下有 `ios` 模块(Keychain generic password),能用,但**不带生物识别访问控制**。**Android**:keyring 没有 Android 后端,落到 `mock`(内存凭据,进程退出即丢)。`Vault::open` 第 3 分支「全新生成并写入 Keychain」在 mock 上 `set_password` 会成功,于是**每次启动都生成一把新设备密钥,上次加密的数据全部解不开** —— 这是必须先处理的坑,见「安全」 |
| `rusqlite = "0.40", features = ["bundled"]` → 0.40.2 / libsqlite3-sys 0.38.2 | 本地库 | ✅ | ✅ | 已是 bundled,SQLite C 源码随 cc 编译;Xcode / NDK 工具链下属常规路径 |
| `tokio = "1", features = ["full"]` → 1.53.1 | 异步运行时 | ✅ | ✅ | `full` 里 `process`/`signal` 在移动端用不上但不影响编译 |
| `reqwest = "0.12"`(`rustls-tls`, `json`)→ 0.12.28 | 平台 API / AI 请求(`account.rs:61`) | ✅ | ✅ | `rustls-tls` = `rustls-tls-webpki-roots`,根证书编进二进制,不依赖系统证书库 |
| `rust-s3 = "0.35"`(`tokio-rustls-tls`)→ 0.35.1 | 云同步 S3 | ❌ | ❌ | **阻断项**。`rust-s3/src/request/tokio_backend.rs:84` 用 `rustls_native_certs::load_native_certs()` 建根证书库;依赖的 `rustls-native-certs 0.6.3` 在「unix 且非 macOS」分支只靠 `openssl_probe` 找 `cert_file`,找不到返回空列表(`src/unix.rs`)。iOS / Android 都走这一支 → 根证书库为空 → **所有 S3 请求 TLS 握手失败**。须替换(见「代码组织」) |
| `instant-acme 0.8.5` / `rcgen 0.14` / `x509-parser 0.18` / `rustls-pki-types` | ACME 证书(`acme.rs`) | ❌ | ❌ | 移动端不做证书功能(见前端取舍)。另:`instant-acme`、`rcgen`、`x509-parser` 也都拉 `aws-lc-rs`,隔离掉它们是去掉 aws-lc-sys 的前提之一 |
| `dirs = "6"` → 6.0.0 | 主目录 / 下载目录 | 🔧 | 🔧 | 应用数据目录已走 Tauri 的 `app.path().app_data_dir()`(`lib.rs`),不受影响。但 `commands.rs:344`、`sftp.rs:100`、`ssh.rs:975`(ZMODEM 下载目录 `download_dir().or_else(home_dir)`)在移动端返回值不可用 ❓,需改走 Tauri path API 或应用沙盒目录 |
| `whoami = "1"` → 1.6.1 | 用户名 / 主机名 | 🔧 | 🔧 | `sync.rs:735` 用 `whoami::fallible::hostname()` 作为设备列表里的设备名;移动端拿到的值 ❓(iOS 16+ 起应用读不到用户自定义设备名),需改为用户可编辑的设备名 |
| `chacha20poly1305` / `argon2` / `sha2` / `bip39` / `zeroize` / `rand` / `uuid` / `base64` / `chrono` / `serde*` / `url` / `http` | 加密与工具 | ✅ | ✅ | 纯 Rust |

小结:SSH、SFTP、加密、SQLite、平台 API 这条主链可在移动端编译运行;**两处必须动**:
Android 的设备密钥存储(keyring 无后端)、云同步的 S3 TLS 根证书(两端都空)。
另有 aws-lc-sys 交叉编译这一构建风险,可通过 russh 切 `ring` + 隔离 ACME 依赖整体绕开。

### 二、Tauri 配置与 capability

- `capabilities/default.json` 只授权了 `core:default`、窗口拖拽 / 光标位置类(`core:window:allow-start-dragging` 等,
  为 `titleBarStyle: "Overlay"` 自绘标题栏服务)与 `dialog:allow-confirm/message/open`。移动端需一份独立 capability
  (Tauri 2 支持按平台拆 capability 文件 ❓ 具体字段待核实),去掉窗口类权限,加上生物识别 / 剪贴板等插件权限。
- 没有托盘、全局快捷键、updater 插件,无需剥离。
- 未用 `tauri-plugin-fs`(Cargo.toml 无此依赖;registry 里的 `tauri-plugin-fs-2.5.1` 是 dialog 的传递依赖)。

### 三、业务逻辑与 `tauri::AppHandle` 的耦合程度

用 `grep "AppHandle\|tauri::"` 统计:`commands.rs` 99 处(本就是 Tauri 命令层)、`ssh.rs` 11、`sftp.rs` 8、
`forward.rs` 7、`acme.rs` 7、`lib.rs` 7、`sync.rs` 2、`monitor.rs` 2、`local.rs` 2;
`db.rs`、`vault.rs`、`account.rs`、`features.rs`、`agent.rs`、`cmdguard.rs`、`ai.rs`、`rewrap.rs` 为 0。

耦合几乎全是「**发事件**」这一种:

- `ssh.rs:178-191` 的 `emit_state` / `emit_data` / `emit_line` 是 `app.emit("session://state" | "term://data", …)` 的薄包装;
  `run_session`(会话主循环含断线重连)把 `AppHandle` 一路传进去只为调这三个函数。
- `sftp.rs:125` `emit_job` → `transfer://progress`;`monitor.rs:219` → `monitor://samples`;
  `sync.rs:672` `sync_now` 只用 `app.emit("sync://state")`,真正干活的 `sync_once(db, vault)`(`sync.rs:694`)无 Tauri 依赖,
  注释写明「无 UI 依赖的一次完整推拉(集成测试亦复用)」。
- `forward.rs:286` 注释:「从 `start_forward` 拆出来,是因为那边要 `AppHandle`,端到端测试拿不到」—— 项目已在按需剥离。
- `examples/ssh_check.rs` 直接用 `kite_term_lib::{db::Db, ssh, vault::Vault}` 调 `ssh::connect_host` 跑真实 SSH,
  证明连接、认证、known_hosts 这层已不依赖 Tauri。

结论:**不必先拆 core crate**。若走 Tauri 2 移动端,同一个 crate 加 `cfg(desktop)` / `cfg(mobile)` 即可(Tauri 2 的 build 脚本
提供这两个 cfg)。只有在选择原生 / React Native 路线时,才需要把 `ssh.rs` 的三个 emit 函数抽成一个 `EventSink` trait,
再拆出无 Tauri 依赖的 `kite-core` crate 用 UniFFI 之类导出 —— 工作量集中在 `ssh.rs`、`sftp.rs`、`monitor.rs` 的事件出口。

### 四、前端现状

- **布局断点**:`lib/breakpoint.ts` 只有三档 `wide(>=1180) / narrow(1040~1180) / tight(<1040)`,注释写明
  「tauri.conf.json 的 minWidth 是 980,所以 tight 是最窄的一档」。侧栏 228px、右栏 284px 固定宽度不参与压缩;
  最窄档的处理是「折叠侧栏 + 收起右栏」。即**现有布局没有为 < 980px 设计过**,手机宽度(360~430pt)下侧栏折叠后
  仍占一列图标栏,终端只剩 40 列左右。移动端需要新增 `compact` 档(< 768),侧栏变底部 Tab 栏、右栏变全屏抽屉。
- **xterm 初始化**(`stores/session.ts:117`):`fontSize: 13`、`lineHeight: 1.2`、`scrollback: 10_000`,
  `XtermPane.tsx:21` 加载 `WebglAddon`。键盘处理只有 `attachCustomKeyEventHandler` 里的 Windows 复制粘贴(`lib/terminalKeys.ts`)。
- **IPC 层**:`ipc/api.ts` 定义 `KiteIpc` 接口(注释「唯一实现为 Tauri」),`ipc/tauri.ts` 实现。`@tauri-apps/*` 只在
  `ipc/tauri.ts`、`lib/dialog.ts`、`stores/certs.ts`、`screens/CertsScreen.tsx`、`screens/terminal/useDropUpload.ts` 五处出现,隔离良好。
- **一处 UI 文案与实现不符**:`screens/KeysScreen.tsx:130` 写着「解锁方式:Touch ID」,但代码里并没有任何生物识别逻辑
  (`vault.rs:2` 注释仍是 `TODO: 迁移到系统 Keychain(生物识别解锁)`)。移动端做生物识别时应一并修正桌面端这句文案。

xterm.js 在移动 WebView 上的已知问题(业界常见,需在可行性验证里逐条复现 ❓):

| 问题 | 表现 | 对策 |
|---|---|---|
| 软键盘 | xterm 靠隐藏 `textarea` 收键,iOS WKWebView 需用户手势才能 focus;键盘弹出时 visual viewport 缩小但 layout viewport 不变,终端被键盘盖住 | 监听 `visualViewport.resize` 重新 fit;点终端区域显式 `term.focus()` |
| IME / 联想输入 | Android Gboard 等以 composition 事件整词提交,易出现重复字符、退格删不掉;自动纠错 / 自动大写会改写命令 | textarea 设 `autocapitalize="off" autocorrect="off" spellcheck="false"`;必要时自建输入框(见「终端交互」) |
| 选择与复制 | 长按触发系统文字选择而非 xterm 选区;canvas / WebGL 渲染下系统选择抓不到文字 | 自定义长按进入「选择模式」,用 xterm `select()` API + 浮动「复制」按钮 |
| 触摸滚动 | xterm 5.x 的触摸滚动对 scrollback 支持有限;在 alternate screen(vim / less / top)里滑动应转成方向键或鼠标滚轮序列 | 自己处理 touch 事件:普通屏滚 scrollback,alternate screen 发 `\x1b[A/B` 或 SGR 鼠标滚轮 |
| WebGL | 部分 Android WebView / 低端机 WebGL 上下文易丢失 | `webglcontextlost` 时回退 canvas / DOM 渲染器 |

### 五、同步与设备(README F7,`sync.rs` / `account.rs` / `vault.rs`)

现有密钥层次(均出自代码):

- **设备密钥**:32 字节,存系统 Keychain(`com.kiteterm.app` / `device-key`),不可用时回退 `device.key` 0600 文件。
  本地 SQLite 里的私钥、平台令牌(`account.rs` 的 `account_token_enc`)、主密钥都用它加密。**启动即自动读取,当前没有「锁定 / 解锁」概念**。
- **主密钥**:`sync.rs:103-118`,主密码经 `Argon2::default()` 派生,盐为 `vela-sync:users/{account.id}` ——
  **同账户各设备输入同一主密码即派生同一主密钥**,经设备密钥加密存 kv(`KV_MK`)。另可由 BIP39 24 词恢复短语重建(`sync.rs:267`)。
- **同步数据**:oplog 与快照逐条以主密钥 + AAD 加密;key / cert 实体出网前把设备密钥层换成明文再整体主密钥加密(`sync.rs:293-344`)。
  所以新设备只要拿到主密钥,就能解开同步来的私钥,再用**自己的**设备密钥重新落库。

设备列表与吊销的真实状况:

- 设备列表存在**主密钥加密的 manifest** 里(`sync.rs:734-780`),每次同步把本机条目 `retain` 后重新 `push`;
  `kind` **写死为 `"laptop"`**(`sync.rs:758`),设备名取主机名。`DeviceCard.tsx` 虽然有 `phone` 图标分支,但目前不会出现。
- (写文档时)前端 `DeviceCard.tsx` **只读展示**,没有删除 / 吊销按钮;Rust 侧没有吊销命令。#112 已补上客户端,见「设备丢失与远程吊销」。
- 平台侧唯一相关能力是安全策略 `multi_device`(`features.rs:64`,README:「关闭时登录成功即吊销该用户其余设备已持有的令牌」)——
  这是「全部踢掉」,不是「吊销指定设备」。平台代码在独立私有仓库,是否有按设备的令牌表 ❓ 待核实。
- 由于 manifest 对平台是密文(零知识),**平台不知道有哪些设备**;要做远程吊销,平台必须另有一张「令牌 ↔ 设备 ID」的明文表。

结论:**issue 里的「设备丢失后远程吊销」目前不存在,需新建**,方案见「安全 · 设备丢失」。

## 技术路线比较

| | A. Tauri 2 移动端 | B. 原生 Swift + Kotlin | C. React Native |
|---|---|---|---|
| Rust 核心复用 | 同 crate 直接用,`cfg(mobile)` 隔离 | 拆 core crate + UniFFI 生成 Swift/Kotlin 绑定 | 拆 core crate + uniffi-bindgen-react-native / JSI 桥 ❓ |
| React 前端复用 | 高:stores、ipc、lib、theme、部分组件 | 0,两端各写一遍 UI | 中:zustand store、lib 纯逻辑可搬;组件需重写(无 DOM) |
| 终端渲染 | xterm.js(现有)在 WKWebView / Android WebView 中 | SwiftTerm / Termux terminal-view 等原生库,体验最好 | 无成熟方案,通常仍要嵌 WebView 跑 xterm.js |
| 软键盘 / IME | 受限于 WebView,问题最多(见上表) | 完全可控 | 同 A(嵌 WebView 时) |
| 生物识别 / Keystore | 官方插件 + 少量自写 Swift/Kotlin 插件 | 原生直接调 | 社区库 |
| 团队成本 | 一套代码,一人可推进 | 两套 UI + 一套绑定 | 一套 JS UI + 绑定 + 终端仍需 WebView |
| 平板 / 外接键盘 | WebView 支持 keydown,够用 | 最好 | 中 |

**推荐 A:Tauri 2 移动端。** 理由:

1. 移动端定位是「应急连接」,终端体验做到「能用」即可;A 是唯一几乎零成本复用全部 Rust 核心 + 大部分 React 状态层的路线。
2. 耦合调研显示 Rust 侧只需 `cfg` 隔离,不必先做 crate 拆分重构。
3. A 的最大风险(xterm.js 在移动 WebView 的输入体验)可以在第一步可行性验证里**用一周时间证伪**;若证伪失败,退路是
   「Tauri 壳 + 原生终端视图插件」或转 B,此时 Rust 核心的 `EventSink` 抽象工作不会白做。

复用估算(按模块,行数取自 `wc -l`):

| 模块(行数) | 复用度 | 说明 |
|---|---|---|
| `ssh.rs`(1613)| ~90% | 去掉 ZMODEM 下载目录与拖拽上传分支;重连逻辑原样复用 |
| `sftp.rs`(358)/ `russh-sftp` | ~80% | MVP 只读浏览可选;本地路径需改沙盒目录 |
| `monitor.rs`(356)| 100% | |
| `db.rs`(1402)/ `models.rs`(369)| 100% | |
| `vault.rs`(227)| ~60% | 设备密钥存储需新增 Android Keystore / 带生物识别的 iOS Keychain 后端 |
| `sync.rs`(1216)/ `account.rs`(423)/ `features.rs`(128)| ~85% | S3 客户端 TLS 需替换;设备名 / kind 需可配 |
| `agent.rs` / `cmdguard.rs` / `ai.rs`(~3700)| 编进去但 MVP 不暴露 | |
| `local.rs` / `forward.rs` / `acme.rs` / `zmodem/` / `recorder.rs` / `remote_edit.rs` | 0%(cfg 掉) | |
| 前端 `stores/`(1170)/ `lib/`(1175)/ `ipc/`(380)/ `theme/` | ~85% | `session.ts` 的键盘处理需扩展 |
| 前端 `components/`(984)| ~50% | ui.tsx 基础组件、monitor 可用;AI 面板不用 |
| 前端 `screens/` + `app/`(~2270)| ~25% | Hosts、Monitor、Sync 卡片可改造;布局与终端屏需移动版 |

## 代码组织

- **单仓,不改名 `desktop/`**。Tauri 2 的移动端工程由 `tauri ios init` / `tauri android init` 生成在
  `src-tauri/gen/apple`、`src-tauri/gen/android` 下,与桌面共用 `src-tauri/` 与前端。改名 `desktop/` → `app/` 会动到
  README、根 `package.json` 命令转发与全部文档引用,收益不足,**不建议**。
- 不新增独立 `mobile/` 前端工程;移动端 UI 作为同一前端的另一套布局,入口按平台判断(`@tauri-apps/plugin-os` ❓ 或编译期常量)。
  移动专属组件放 `desktop/src/mobile/`。若后续目录名造成困扰,再单独讨论改名。
- Rust 侧:
  - Cargo feature 或 target cfg 隔离:`portable-pty`、`instant-acme`、`rcgen`、`x509-parser`、`rustls-pki-types` 改为
    `[target.'cfg(not(any(target_os = "ios", target_os = "android")))'.dependencies]`;`local`、`acme`、`forward`、`zmodem`、
    `recorder`、`remote_edit` 模块与对应命令加 `#[cfg(desktop)]`。
  - russh 切 `ring` 后端(全平台统一,避免两套 kex 行为)—— 需先验证桌面端协商结果不变。
  - `rust-s3` 的 TLS:优先评估改用 reqwest(webpki-roots)+ 自行 SigV4 签名,或 rust-s3 其他 TLS feature ❓;两条都要在真机跑 `sync_check` 验证。
  - `vault.rs` 抽 `DeviceKeyStore` trait:桌面 = keyring;iOS = 带 `kSecAccessControl` 的 Keychain 项;Android = Keystore 包裹的密钥(经 Kotlin 插件)。
- 暂不拆 core crate(理由见调研三)。

## MVP 范围

1. **登录 + 引导**:登录平台账户(复用 `account.rs`,含 TOTP)→ 输入主密码或 24 词恢复短语 → 首次全量拉取(新设备走「纯快照秒级引导」,README F7)。
2. **解锁**:冷启动 / 回前台超过阈值时要求 Face ID / 指纹 / 设备密码,通过后才读设备密钥。
3. **主机列表**:分组 + 搜索 + 延迟点(复用 30s TCP 探测),只读。
4. **一键连接**:密钥认证;密码主机弹输入框;TOFU 指纹确认与变更告警与桌面一致。
5. **终端**:单会话全屏 + 最多 N 个会话切换(N 待定,建议 3);辅助按键栏;断线自动重连;回前台自动重连。
6. **监控概览**:当前会话主机的 CPU / 内存 / 磁盘 / 负载 + 前 5 进程(复用右栏「监控」页签的数据与 `monitor.rs`)。
7. **片段**:只读列表,一键发送到终端(桌面 F6 的子集,成本极低,应急场景常用)。
8. **设备**:同步页的设备列表显示本机为 phone / tablet;远程吊销见下文(依赖平台改动,可能顺延到 MVP+1)。

各屏保留 / 隐藏建议:

| 屏幕 / 能力 | 建议 | 理由 |
|---|---|---|
| 主机 | 保留(只读) | 核心入口 |
| 终端 | 保留(精简) | 核心 |
| 监控 | 保留(概览) | issue 明确要求;纯读、移动端友好 |
| 片段 | 保留(只读) | 小屏敲长命令痛苦,片段价值最高 |
| 同步 / 账户 | 保留(登录、主密码、设备列表、恢复短语) | 引导必须 |
| 设置 | 保留子集(主题、字号、自动重连) | |
| 密钥 | 隐藏 | 生成 / 导入在桌面做;移动端只消费同步来的私钥 |
| SFTP 传输 | 隐藏(MVP)| 移动端文件系统是沙盒,双栏传输意义小;后续可做「只读浏览远端 + 单文件下载分享」 |
| 远程编辑 | 隐藏 | 小屏编辑代码体验差,改配置可在终端里用 vi |
| 端口转发 | 隐藏 | iOS 后台即挂起,监听端口无法稳定提供服务;使用场景(本机浏览器访问内网)在手机上罕见 |
| ZMODEM | 隐藏 | 依赖文件选择 / 保存目录与拖拽,移动端无对应交互;检测到 `rz/sz` 时打一行提示即可 |
| 本地终端 | 隐藏 | 平台不允许 |
| 证书 ACME | 隐藏 | 签发 / 续期是长流程 + 续期守护常驻,移动端无法保证运行;证书仍会随同步到达,只是不展示 |
| 会话录制 | 隐藏(MVP)| 状态栏 REC 与回放器在小屏收益低;回放可作后续 |
| AI 协助 / 分步执行 | 隐藏(MVP)| 能力已在 Rust 内,但 UI(右栏 284px 面板)需重做;建议作为 MVP+1 的亮点(「白话 → 命令」在软键盘上价值反而更大) |
| 输入镜像 | 隐藏 | 多会话并发不是移动场景 |
| 命令面板 ⌘K | 隐藏(外接键盘时可开)| |

## 终端交互

- **辅助按键栏**:贴在软键盘上沿,一行可横滑:`Esc` `Tab` `Ctrl`(粘滞:点一次对下一个键生效,长按锁定)`Alt` `↑` `↓` `←` `→` `|` `/` `-` `~`
  `Home` `End` `PgUp` `PgDn`;第二页放 `F1–F12`。按键直接映射为终端序列写入 `ipc.writeSession`,不经过 IME。
  Ctrl 粘滞时,下一个软键盘字符 `c` 转为 `\x03`,在 `term.onData` 之前拦截(扩展 `lib/terminalKeys.ts`,保持纯函数可在 node 测试)。
- **手势**:单击 = 聚焦并弹键盘;双指捏合 = 字号缩放(8~24,落设置 `terminalFontSize`,缩放结束才 `fit` 以免频繁 resize 远端 PTY);
  单指上下滑 = 滚动 scrollback / alternate screen 下发方向键;长按 = 进入选择模式;双指左右滑 = 切会话。
- **输入框模式(可选开关)**:在按键栏上方放一个原生 `<input>`,整行编辑后回车发送 —— 绕开 IME 与自动纠错问题,
  也天然契合「白话识别」;代价是无法用于 vim 等全屏程序,所以只是可切换的辅助模式。
- **横竖屏**:都支持。竖屏约 45~50 列,横屏约 90~100 列(按 13px 字宽 7.8px 估算,待真机实测);旋转后防抖 300ms 再 `fit` + `resize`。
- **外接键盘**(iPad 妙控 / 蓝牙键盘):检测到硬件键盘时隐藏按键栏;Ctrl / Alt / 方向键直接由 keydown 处理(WebView 可收到 ❓,iPadOS 上需验证 Cmd 组合是否被系统截获)。
- **平板**:≥ 768pt 宽时采用接近桌面 `tight` 档的双栏(主机列表 + 终端),右栏监控以抽屉呈现。是否支持 iPad 分屏 / Stage Manager 见待决问题。

## 安全

### 生物识别与主密钥的关系

现有设计里只有设备密钥在本地「开门」,主密钥被设备密钥加密存 kv。移动端**不改变这个层次**,只把设备密钥的读取加上生物识别闸:

- **iOS**:设备密钥存 Keychain,属性 `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` + `SecAccessControl(.biometryCurrentSet)`
  (或 `.userPresence` 允许回退设备密码)。读取时系统弹 Face ID,失败拿不到密钥。`ThisDeviceOnly` 保证不进 iCloud 备份 / 不迁移到新机。
- **Android**:Keystore 中生成一把 AES-GCM 包装密钥,`setUserAuthenticationRequired(true)` + `setInvalidatedByBiometricEnrollment(true)`,
  用它包装 32 字节设备密钥,密文存应用私有目录;解锁时经 BiometricPrompt 拿 `Cipher` 解包。有 StrongBox 时优先。
- 实现:keyring 无法表达这些访问控制,需写一个 Tauri 移动端插件(Swift + Kotlin)。官方 `tauri-plugin-biometric` 只提供「验证一下」❓,
  不把密钥绑定到生物识别,**仅弹框不等于安全**,不能单独使用。
- 新录入指纹 / 面容后密钥失效 → 回退为「输入主密码重新派生主密钥 + 重新拉同步」,本地库可视为缓存重建。
- **主密码永不落盘**,也不存进 Keychain;生物识别解锁的是设备密钥,不是主密码。
- 解锁超时:回前台超过 N 分钟(建议默认 5,可设)需重新验证;验证前不渲染主机列表与终端缓冲区。

### 截屏 / 后台快照 / 剪贴板

- iOS 多任务切换快照:`applicationWillResignActive` 时盖一层遮罩视图;Android:终端与密钥相关页设 `FLAG_SECURE`
  (同时禁止截屏与录屏)。是否全局禁止截屏作为设置项,默认「仅遮挡后台快照」—— 用户应急时可能需要截图发给同事。
- 剪贴板:复制终端内容后 60 秒自动清除(若剪贴板仍是我们写入的内容);iOS 用 `UIPasteboard` 的 `localOnly` + `expirationDate`
  避免经通用剪贴板同步到 Mac ❓(需经插件调原生 API)。粘贴沿用现有多行粘贴护栏(`lib/paste.ts`)。
- 屏幕上不显示主密码、恢复短语的明文输入回显;恢复短语展示页同样 `FLAG_SECURE`。

### 设备丢失与远程吊销

需三件事,前两件依赖平台(独立私有仓库)改动:

1. **平台按设备发令牌**:登录时客户端上报 `device_id` 与设备名,平台记录「令牌 ↔ 设备」;新增「列出我的设备」「吊销某设备」接口。
   这会让平台知道设备数量与名称(不含任何同步内容),需产品确认是否接受这点元数据暴露。
2. **吊销生效**:被吊销设备的令牌失效 → 拿不到新的 STS 凭据;已下发的 STS 凭据最多 1 小时后过期(README F7)。
3. **本地数据**:丢失的手机上主密钥与私钥仍以设备密钥加密存在本机,受生物识别 / 设备密码保护;客户端下次联网发现令牌被吊销时,
   主动清空本地库与 Keychain 项(尽力而为,对方断网则无效)。
4. **可选:主密钥轮换**。若怀疑主密码 / 主密钥已泄露,吊销设备不够,需在其他设备上「更换主密码 → 全量重加密快照」。
   现有代码没有这个流程(主密钥由「主密码 + 账户 ID」确定性派生,换密码 = 换主密钥 = 旧 oplog 全部解不开,需配合压实)。列为后续。

**平台接口约定(#112 客户端已按此实现,平台侧待做)**:

| 接口 | 请求 | 响应 |
|---|---|---|
| 登录 / 注册 | 请求体新增 `deviceId`、`deviceName`、`deviceKind`(`laptop`/`desktop`/`phone`/`tablet`) | 不变;平台记录「令牌 ↔ 设备」 |
| `GET /api/devices` | Bearer 令牌 | `[{deviceId, name, kind, lastSeenAt, current}]`,`lastSeenAt` 可为 null,`current` 标出发起请求的设备 |
| `POST /api/devices/{deviceId}/revoke` | Bearer 令牌;`deviceId` 只含字母数字 `-` `_` | 204;吊销自己的设备应拒绝(客户端已本地拦截,本机下线走「退出登录」) |
| 被吊销设备的任何鉴权请求 | — | 401 `{"error":{"code":"DEVICE_REVOKED","message":"…"}}` |

客户端行为:
- 设备接口返回 404 视为旧平台,界面显示「管理平台尚不支持远程吊销设备」,不报错。
- 任何鉴权请求(账户、同步凭据、团队、设备)收到 `DEVICE_REVOKED` 时清空本地库所有表、删除录制目录、换新的设备 id,然后提示并重载界面;普通 401 仍只是「请重新登录」,不清数据。
- 设备密钥留在钥匙串里 —— 它加密的数据已全部删除,留着无害,也省得移动端钥匙串删不干净时报错。

同时修正 manifest 中写死的 `kind: "laptop"`,让手机 / 平板上报 `phone` / `tablet`,设备名由用户填写。

### 新设备引导方式

- **主密码**(现有能力,MVP 采用):登录后输入主密码,Argon2 派生(移动端耗时需实测 ❓,`Argon2::default()` 为 19 MiB / 2 轮,问题不大)。
- **恢复短语**(现有能力):24 词手输,作为忘记主密码的兜底。
- **扫码配对**(新能力,MVP+1):桌面端显示二维码(前端已有 `qrcode` 依赖,用于 TOTP),内容为一次性公钥;手机扫码后
  双方 X25519 协商,桌面把主密钥加密发给手机(经平台中转一个短时信道或局域网)。省去在手机上敲长主密码,
  但引入新协议,需单独设计评审,不进 MVP。

## 连接生命周期

| 场景 | iOS | Android | 处理 |
|---|---|---|---|
| 切到后台 | 约数秒后进程被挂起,socket 不再收发;一段时间后服务器侧 keepalive 超时断开。可用 `beginBackgroundTask` 争取约 30 秒 ❓ | 可启动**前台服务**(常驻通知「KiteTerm 有 N 个 SSH 会话」)保持连接;Android 14+ 需声明前台服务类型(如 `dataSync` / `specialUse`)❓ | iOS:接受断开,回前台自动重连;Android:MVP 用前台服务保活,设置里可关 |
| 锁屏 | 同后台 | 前台服务下保持 | 同上 |
| Wi-Fi ↔ 蜂窝 | 本地 IP 变化,TCP 连接必断(SSH 无连接迁移) | 同 | 监听网络变化事件,主动断开并立即重连,而不是等 keepalive 超时 |
| 回前台 | | | 检查会话状态;若为 `Broken` 直接走重连,不等退避 |

复用现有重连:`ssh.rs:591-640` 已有完整的「`should_reconnect` → 状态置 `connecting` → 1/2/4/8/8s 退避 5 次 → 原会话 ID 换新 handle + 新 shell channel」,
`keepalive_interval: 15s`(`ssh.rs:248`)。移动端需要的改动:

- 新增一个外部触发「立即重连」的 `Ctl` 变体(当前重连只在读循环检测到断开后启动,退避等待里只监听 `Ctl::Close`),
  供「回前台」「网络切换」事件调用,跳过退避直接尝试。
- 重连成功后 shell 是**新的**:远端状态(cwd、正在跑的程序)已丢失,这与桌面一致;建议在终端打印一行提示,
  并在设置里推荐用户在远端使用 tmux / screen(可做成连接时自动 `tmux new -A -s kite` 的主机级选项,后续)。
- iOS 挂起期间退避计时器也被冻结,回前台时可能正处在「第 3 次退避等待」中 —— 立即重连事件要能打断它。
- 待评估:mosh 协议天然适合移动网络,但需要远端装 mosh-server 且 russh 不支持,不进 MVP,列为长期选项。

## 分发

- **签名**:iOS 需 Apple Developer Program(年费)、Distribution 证书与 Provisioning Profile;Android 需上传密钥 + Play App Signing。
  CI 侧需在 macOS runner 上做 iOS 构建。现有 `identifier: "com.kiteterm.app"` 可沿用为 bundle id ❓(需确认未被占用)。
- **内测**:iOS TestFlight(内部测试 100 人免审,外部测试需 Beta 审核);Android Play 内部测试轨道,或直接发 APK 给小范围用户。
- **审核风险**(终端类应用常见):
  - Apple 2.5.2「应用不得下载、安装或执行改变功能的代码」:SSH 客户端执行的是**远端**命令,已有 Termius、Blink、Prompt 等先例,
    一般可过;但审核员可能要求提供可登录的测试服务器与账号 —— 需准备一台演示主机和演示账户。
  - 需要账号才能用的应用,审核要求提供演示账号;且若应用支持注册,Apple 要求应用内提供**删除账户**入口(5.1.1(v))—— 现在平台是否有删除账户接口 ❓,需确认。
  - 加密出口合规:使用了非豁免加密(XChaCha20、SSH),需在 App Store Connect 回答出口合规问题(通常可声明属豁免类)❓。
  - 隐私清单(PrivacyInfo.xcprivacy)与「必需理由 API」声明;Google Play 数据安全表单。
  - Android 前台服务类型声明若与实际用途不符会被 Play 拒,需如实选择并说明。
  - 若 AI 功能上线移动端:需说明第三方 AI 服务的数据流向。
  - 若收费:iOS 内解锁功能必须走 IAP,不能引导外部支付。

## 测试策略

- **Rust 单测**:现有 `cargo test --lib` 在桌面照跑;新增 `cfg(mobile)` 分支的纯逻辑(设备名、立即重连状态机)写成平台无关函数测试。
- **交叉编译 CI**:`cargo build --target aarch64-apple-ios` / `aarch64-linux-android` 进 CI,防止桌面改动引入移动端不能编译的依赖(如再次拉入 aws-lc-sys)。
- **集成自检**:`examples/ssh_check`、`sync_check` 增加「在 iOS 模拟器 / Android 模拟器内由一个隐藏调试命令触发」的入口,
  验证 TLS 根证书、Keychain / Keystore、SQLite 路径在真实沙盒内工作。
- **前端**:按键栏映射、Ctrl 粘滞、手势判定、`compact` 断点写进 `lib/` 纯函数,并入 `pnpm test`。
- **真机矩阵**(手动):iPhone(最新 + 最老支持版本)、iPad + 外接键盘、Android 高端机 + 一台低端 WebView 机;
  输入法覆盖系统键盘、Gboard、搜狗 / 讯飞(中文 IME 是 xterm 问题高发区)。
- **场景脚本**:后台 10 秒 / 2 分钟后回前台、Wi-Fi 切蜂窝、飞行模式开关、锁屏、来电打断、旋转、捏合缩放、vim / htop / less 内操作。

## 分阶段落地计划

| # | 步骤 | 验收标准 |
|---|---|---|
| 1 | **最小可行性验证**(分支内,不合并):`tauri ios init` / `android init`,cfg 掉 `local`/`acme`/`zmodem`/`forward`,russh 切 `ring`;在 iOS 模拟器 + Android 模拟器(各一台真机更好)上用硬编码主机跑通 russh 密钥认证 + xterm.js 渲染 + 软键盘输入 | 两端都能连上测试服务器,`ls`、`top`、`vim` 可见可操作;记录中文 IME、键盘遮挡、选择复制的实测问题清单;给出「继续 A / 改道」结论 |
| 2 | 构建收敛:依赖按 target 隔离、移动端 capability、交叉编译进 CI;确认桌面端 russh 切 ring 后协商结果不变 | 桌面 `cargo test` 与 `ssh_check` 通过;CI 产出 iOS / Android 调试包 |
| 3 | 设备密钥存储:`DeviceKeyStore` trait + iOS(生物识别访问控制)+ Android Keystore 插件;修掉 Android 落 mock 的问题 | 冷启动重开 10 次数据均可解密;更换指纹后走主密码恢复路径;`rewrap_check` 在桌面仍通过 |
| 4 | 同步可用:替换 S3 TLS 方案;登录 → 主密码 / 恢复短语 → 快照引导;manifest 上报 `phone`/`tablet` 与用户设备名 | 模拟器内 `sync_check` 等价流程通过;手机能拿到桌面的主机与私钥并连接 |
| 5 | 移动布局:`compact` 断点、底部 Tab(主机 / 终端 / 监控 / 片段 / 我的)、主机列表与搜索、密码 / TOFU 对话 | 360pt 宽 iPhone SE 与 6.7 寸机上无横向溢出;主机→连接 ≤ 2 次点击 |
| 6 | 终端交互:按键栏、Ctrl 粘滞、手势、字号缩放、横竖屏、外接键盘、选择复制 | 场景脚本中终端相关项全部通过;按键映射单测进 `pnpm test` |
| 7 | 生命周期:回前台 / 网络切换立即重连、Android 前台服务、iOS 后台快照遮罩、解锁超时 | 场景脚本中生命周期项全部通过;重连后终端有提示行 |
| 8 | 监控概览 + 片段只读 + 设置子集 | 与桌面数据一致;片段一键发送 |
| 9 | 远程吊销(依赖平台):平台按设备令牌 + 吊销接口;客户端设备列表加「吊销」;被吊销端清空本地数据 | A 设备吊销 B 后,B 在 1 小时内拿不到同步凭据,下次联网自清 |
| 10 | 分发:隐私清单、演示服务器与账号、删除账户入口、TestFlight / Play 内测 | 通过 TestFlight Beta 审核与 Play 内部测试轨道 |

## 风险与待决问题

### 技术风险

| 风险 | 影响 | 缓解 |
|---|---|---|
| xterm.js 在移动 WebView 的 IME / 选择体验不可接受 | 路线 A 核心体验崩 | 第 1 步专门验证;退路:输入框模式、或原生终端视图插件 |
| russh `ring` 后端算法覆盖不足 | 部分服务器连不上 | 第 1/2 步对比协商;不行则保留 aws-lc-rs 并解决交叉编译(aws-lc-sys 官方支持 iOS / Android 目标 ❓) |
| rust-s3 TLS 替换工作量 | 同步延期 | 先做 reqwest + SigV4 原型;同步不通时 MVP 退化为「手机上手动添加主机」也不可接受,故列为关键路径 |
| Android keyring 落 mock(已确认) | 数据每次重启丢失 | 第 3 步必做,未完成前不得发内测 |
| iOS 后台断连 | 「应急」场景被打断 | 回前台秒级重连 + 推荐 tmux |
| 平台需改造才能吊销 | 吊销延期 | 拆为独立步骤 9,不阻塞前 8 步 |
| 审核被拒(2.5.2 / 演示账号 / 删除账户) | 上架延期 | 提前准备材料,先走 TestFlight |

### 待产品负责人决定

1. **先做 iOS 还是 Android?**(或同时)iOS 后台限制更严、审核更慢;Android 碎片化与 IME 问题更多、但有前台服务可保活。
2. **是否支持平板专门布局与 iPad 分屏 / Stage Manager?** 影响布局工作量约 +30%。
3. **是否收费 / 如何收费?** iOS 内付费必须走 IAP;与桌面端授权体系如何打通。
4. **MVP 是否允许在手机上新建 / 编辑主机?** 本文建议只读;若允许,会产生移动端发起的 oplog,需完整同步测试。
5. **AI 协助是否进 MVP?** 白话 → 命令在软键盘上价值高,但 UI 需重做。
6. **远程吊销是否接受平台持有「设备名 + 设备 ID」明文元数据?** 这是对「平台零知识」的有限松动。
7. **Android 默认是否开前台服务保活?** 常驻通知对部分用户是打扰。
8. **截屏策略**:默认只遮挡后台快照,还是全局禁止截屏?
9. **扫码配对是否值得做?** 需新协议设计与评审。
10. **Bundle ID 与应用名**:沿用 `com.kiteterm.app` 与「KiteTerm」,还是移动端单独命名。

### 待核实清单(第 1 步一并验证)

- russh `ring` feature 支持的 kex / cipher / MAC 与现用 aws-lc-rs 是否一致;
- aws-lc-sys 0.44 对 `aarch64-apple-ios`、`aarch64-linux-android` 的交叉编译要求;
- Tauri 2 capability 按平台拆分的写法;`@tauri-apps/plugin-os` 判平台;
- `tauri-plugin-dialog` 移动端对「选目录」的支持;官方 biometric、barcode-scanner、clipboard 插件的平台覆盖与 API 边界;
- `whoami::fallible::hostname()`、`dirs::home_dir()` / `download_dir()` 在 iOS / Android 的返回值;
- iOS `beginBackgroundTask` 实际可用时长、Android 14+ 前台服务类型选择;
- iPadOS WebView 能否收到外接键盘的 Ctrl / Cmd 组合;
- 平台是否已有按设备令牌表与删除账户接口(私有仓库)。
