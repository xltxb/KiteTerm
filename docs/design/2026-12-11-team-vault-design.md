# Vault 团队空间设计

日期:2026-12-11
状态:草稿,待确认
来源:GitHub issue xltxb/KiteTerm#73「Vault 个人与团队空间」。宣传文案四条里「一处保存主机与密钥」
      「客户端加密后再同步」已由 F7 云同步实现;「个人与团队空间分开管理」没有对应能力 ——
      现在同步只按单个用户存储(`users/{id}/*`),主密钥也只属于个人。

> 管理平台在独立私有仓库,本文对平台只写**接口约定**(HTTP API 草案)与必须满足的约束,
> 不涉及平台内部实现。凡写「平台须……」处,都需要平台仓库单独评审。

## 目标

在现有个人空间之外加「团队空间」:一个团队有自己的加密数据流,成员之间共享主机、SSH 密钥与片段;
加密仍在客户端完成,平台继续零知识;成员可加入、改角色、被移除,移除后团队密钥轮换。

## 非目标

- **不做服务器密码保存**。文案里的「密码」目前在代码里并不存在:`screens/hosts/PasswordModal.tsx`
  是连接时临时输入,`db.rs` 的 `hosts` 表没有密码列。团队空间只覆盖已有实体,密码保存另开 issue。
- 不做团队内的细粒度 ACL(按主机/分组授权)。权限单位是整个团队空间。
- 不防「合法成员导出明文」。能解密就能复制,见威胁模型。
- 不做团队空间的录制、证书、端口转发、设置同步(理由见「数据模型」)。
- 不做跨团队移动(团队 A → 团队 B 需先移回个人)。
- 不改个人空间的密钥层次与桶内格式:老客户端、老数据零迁移。

## 已定决策(待确认)

| 决策 | 取值 | 理由 |
|---|---|---|
| 团队密钥分发 | 每成员一份封装(X25519 sealed box) | 同 issue 方向;平台只存密文信封 |
| 身份密钥 | 每用户一对长期密钥(X25519 加密 + Ed25519 签名),私钥由个人主密钥保护并随个人空间同步 | 新设备凭主密码/恢复短语即可恢复,不需要旧设备在线 |
| 防平台替换公钥 | 邀请链接带「带外秘密」做绑定证明 + 指纹固定(TOFU)+ 可选人工核对安全码 | 纯 TOFU 挡不住首次替换;纯人工核对体验太差。见「身份密钥」 |
| 轮换后旧数据 | **强制压实**:新密钥重建快照、删除旧 oplog(而不是惰性迁移) | 复用 `maybe_compact` 机制;团队数据量小(KB~MB 级);稳态只有一个密钥版本 |
| 存储前缀 | `teams/{tid}/*`,oplog 再按 `{uid}/{device}` 分前缀 | 写权限可由 STS 按成员收敛到自己的前缀,作者归属由平台强制 |
| 凭据 | 按空间分别申请 STS(`/api/sync/credentials?space=…`) | 单份 session policy 有长度上限,团队一多就塞不下;一空间一凭据也更好撤销 |
| 无 STS 的存储 | 团队空间**不可用** | 共享凭据(README F7 的回退路径)无法做成员隔离,被移除成员仍能读写 |
| 实体归属移动 | 复制为**新 entity_id** + 原空间墓碑 | 避免跨空间共用 `sync_versions` 行导致的 LWW 串扰 |
| 平台开关 | 新增第 13 项 `team_vault`(产品开关,默认关) | 与 `key_sync` 同类;强约束仍在服务端(不下发团队凭据) |

## 现状(代码核实)

| 位置 | 现有行为 | 与本设计的关系 |
|---|---|---|
| `sync.rs` `save_config` | 主密码经 Argon2id 派生主密钥,盐 `vela-sync:users/{id}`;以设备密钥加密存 kv `sync_mk_enc` | 身份私钥用这把主密钥保护 |
| `sync.rs` `master_cipher` / `seal` / `unseal` | XChaCha20-Poly1305,blob = `nonce(24) ‖ ct`,**AAD = 完整对象路径**(含 `users/{id}` 前缀) | 团队对象沿用;路径天然绑定团队 id,另加密钥版本 |
| `sync.rs` `oplog_object_key` | `{prefix}/oplog/{device}/{seq:010}.bin` | 团队改为 `{prefix}/oplog/{uid}/{device}/…` |
| `sync.rs` `sync_once` | push(`KV_PUSHED`)→ manifest(If-Match / If-None-Match,412/409 重试 3 次,501/400 **降级无条件覆盖**)→ `pull_snapshot` → 按 `db.cursor_get` 增量 pull → `sync_recordings` → `maybe_compact` | 抽成「按空间执行一遍」;团队 manifest **禁止降级** |
| `sync.rs` `WireOp` / `apply_wire` / `precheck_wire` / `build_snapshot` / `pull_snapshot` | 实体级 LWW(`db.version_accept_remote`,lamport 决胜、持平比 device_id),删除为墓碑 | 复用;`precheck_wire` 增加空间隔离校验 |
| `sync.rs` `recovery_phrase` / `restore_master_from_phrase` | BIP39 24 词 = 主密钥熵 | 身份私钥随主密钥一起可恢复,无需新短语 |
| `vault.rs` `Vault::open` / `encrypt` / `decrypt` | 设备密钥存系统 Keychain(`com.kiteterm.app` / `device-key`),回退 0600 文件 | 本地缓存的身份私钥、团队密钥都用它加密落 kv |
| `rewrap.rs` `KV_ENCRYPTED` / `KV_AI_KEY_PREFIX` | 设备密钥迁移时扫描的 kv 密文清单;注释要求「新增 vault.encrypt 落库必须登记」 | 新增 `identity_sk_enc` 与 `team_key_` 前缀必须登记 |
| `account.rs` `sync_credentials` | `GET /api/sync/credentials` → `PlatformCreds{endpoint,bucket,region,access_key,secret_key,session_token,prefix,path_style}`;session policy 由平台生成,客户端只用 `prefix` | 加 `space` 参数;返回体扩展 |
| `account.rs` `authed_post` / `api_error` | Bearer 令牌 + `{error:{code,message}}` 错误体 | 团队接口沿用同一约定 |
| `db.rs` 表结构 | `hosts`/`keys`/`snippets`/`groups` 无归属列;`sync_cursors(device_id PK)`;`sync_versions(PK entity, entity_id)`;`oplog` 无空间列;分组跨设备**按名字**映射(`group_by_name_or_create`) | 需迁移,见「数据模型」 |
| `db.rs` `add_column_if_missing` | 幂等补列(证书同步时引入) | 加 `space` 列用它;改主键的表需新建表迁移 |
| 实体间引用 | `hosts.key_id`、`forwards.via_host_id`、`certs.host_id` | 跨空间引用需约束 |
| `features.rs` `Features` | 12 项开关,`#[serde(default = "default_true")]` 兼容旧平台 | 加 `team_vault`,默认值取 `false` |
| 测试 | `sync.rs` 内单测只测纯函数;端到端是 `examples/sync_check.rs`,需真实 MinIO(19000)+ 平台(8787);**没有 S3 测试替身**,`sync_once` 直接用 `s3::Bucket` | 第一步先抽存储接口 + 内存实现 |

## 一、威胁模型

角色与能力(✔ 能,✘ 不能,△ 有条件):

| 角色 | 读团队明文 | 改团队数据 | 读他人个人空间 | 说明 |
|---|---|---|---|---|
| 平台运营方 / 平台被攻破 | ✘ | ✘(可删、可回滚、可拒服) | ✘ | 能看到元数据:团队名、成员邮箱与角色、对象数量/大小/时间、哪个成员何时写入。替换公钥攻击见下 |
| 平台被攻破 + 替换公钥 | △ 仅在新成员加入时,且邀请证明与指纹核对都被绕过 | △ | ✘ | 主要防线是邀请秘密走带外渠道 |
| 恶意成员(member/admin) | ✔ 全部,含 SSH 私钥 | ✔ 可改/删任意团队实体 | ✘ | 写入只能落在自己前缀,作者可追溯(平台审计 + 路径) |
| 只读成员 | ✔ 全部,含 SSH 私钥 | ✘(平台不给写权限) | ✘ | **只读只约束写入,不约束读取** |
| 账号被盗(无主密码/设备) | ✘ | ✘ | ✘ | 拿到令牌只能下载密文;想换身份公钥会触发指纹变更告警 |
| 设备被盗(已解锁) | ✔ 该设备可见的一切 | ✔ | 仅本人 | 与个人空间现状相同 |
| 被移除成员 | △ 移除前已同步的全部明文;移除后的新数据 ✘ | ✘(轮换后被拒) | ✘ | 见下 |

必须在产品与文档里明说的事实:

1. **移除成员后,该成员本地已同步的明文无法收回。** 它的数据库、SSH 私钥、旧版本团队密钥都在它自己的
   磁盘上。客户端在发现自己被移除时会删除本地团队数据(见「数据模型」),但这是**配合性**清理,
   改过的客户端可以不执行。被移除者曾经能用的 SSH 私钥应视为泄露,管理员需在目标服务器上更换。
   界面在「移除成员」确认框里要列出该团队的密钥数量并给出这句提示。
2. 轮换保护的是**移除之后写入**的数据。STS 凭据在有效期内(现为 1h)仍可用,窗口内被移除者还能读到
   新的密文对象,但没有新密钥解不开;窗口内它用旧密钥写入的对象会被其他客户端拒收(见「轮换」)。
3. 平台能做的破坏:删除/回滚桶对象、拒绝服务、伪造成员名单。伪造的名单最多让某账号拿到密文;
   没有管理员签名的信封就拿不到团队密钥。回滚由客户端固定「已见最大密钥版本」检测。
4. 成员间没有逐条签名:同一团队的成员彼此能改对方写的实体,这是「共享」的本义;作者追溯靠
   STS 前缀(平台强制)而不是密码学签名。逐条 Ed25519 签名列为后续可选项。

## 二、身份密钥

### 生成与保护

- 每个用户一份 32 字节随机种子 `identity_seed`,经 HKDF-SHA256 派生两把密钥:
  `info="kiteterm/id/x25519"` → X25519 私钥(收团队密钥信封);`info="kiteterm/id/ed25519"` →
  Ed25519 私钥(管理员签信封与团队 manifest)。新增依赖 `x25519-dalek`、`ed25519-dalek`、`hkdf`
  (现 `Cargo.toml` 只有 `chacha20poly1305`/`argon2`/`sha2`,没有非对称原语)。
- 远端:`users/{uid}/identity.bin` = `seal(master_cipher, seed_json, aad=对象路径)`,与个人 manifest
  同一层次。主密码或恢复短语能恢复主密钥 ⇒ 就能恢复身份,**不引入第二份恢复短语**。
- 本地:kv `identity_sk_enc` = `vault.encrypt(seed)`;**必须登记进 `rewrap.rs` `KV_ENCRYPTED`**。
- 首次生成的竞态:两台设备同时生成时,用 `If-None-Match: *` 写 `identity.bin`,失败方重读并采用赢家;
  生成后才向平台发布公钥。
- 指纹 `fp = SHA-256("kt-id-v1" ‖ x25519_pub ‖ ed25519_pub)`;展示为 12 组 5 位数字的「安全码」
  (取前 200 bit),便于电话/当面念。

### 发布与防中间人

平台保存 `{uid → x25519_pub, ed25519_pub, fp, selfSig}`(`selfSig` 是 Ed25519 对两把公钥的自签,
只证明两把公钥属于同一私钥持有者,不证明属于某个人)。平台替换公钥是唯一能让它拿到团队密钥的途径,
方案按强度递减组合:

| 方案 | 挡得住 | 代价 | 采用 |
|---|---|---|---|
| A. 邀请链接带外秘密 | 平台在加入时替换新成员公钥 | 链接须经平台以外渠道(IM、当面)送达 | ✔ 默认 |
| B. 指纹固定(TOFU) | 加入**之后**的替换 | 首次仍需信任 | ✔ 总是开 |
| C. 人工核对安全码 | 任何替换 | 双方要另找渠道对一串数字 | ✔ 可选;A 不可用时强制 |
| D. 透明日志 / 第三方 PKI | 全部 | 需要平台外的基础设施 | ✘ 不做 |

A 的做法:管理员客户端生成 32 字节 `invite_secret`,只把它的用途标识交给平台;邀请链接
`kiteterm://join?team={tid}&code={code}#s={invite_secret}&a={admin_fp前 20 位}` 中 `#` 之后的部分
**从不发给平台**。被邀请者加入时提交 `proof = HMAC-SHA256(invite_secret, "kt-join|{tid}|{uid}|{fp}")`;
管理员客户端在封装前校验 proof(`invite_secret` 存在团队 manifest 里,任一管理员都能校验)。同时被邀请者
用链接里的 `a=` 核对邀请人指纹,防止平台冒充管理员发一个它自己知道的团队密钥给新人
(那样新人写入的数据平台就能读)。

平台发邮件邀请时链接经过平台,A 失效 → 该成员标记「未核对」,管理员必须走 C 才能封装。

B 的做法:客户端把见过的成员指纹固定在本地表 `team_pins`;平台返回的指纹与固定值不同 →
停止为该成员封装、界面红色告警「成员身份密钥已变更」,需管理员重新核对(C)后手动接受。
用户自己重置身份(丢了主密码和短语)走同一流程。

## 三、团队密钥与轮换

### 桶内布局

```
teams/{tid}/manifest.json                     团队 manifest(当前团队密钥加密 + 管理员签名;If-Match)
teams/{tid}/keyring/{ver}-{kid}/{uid}.bin     团队密钥信封,一成员一份
teams/{tid}/oplog/{uid}/{device}/{seq}.bin    逐条密文(带密钥版本头)
teams/{tid}/snapshot/{lamport:020}.bin        压实快照(带密钥版本头)
```

`kid` 是 8 字节随机值:两个管理员并发轮换到同一个 `ver` 时信封路径不会互相覆盖,最终以 manifest
里写定的 `(ver, kid)` 为准,输家的信封成为孤儿,下次压实清理。

### 信封格式

```json
{ "v": 1, "alg": "x25519-hkdf-sha256-xchacha20poly1305",
  "ver": 3, "kid": "…", "recipient": "{uid}", "recipientFp": "…",
  "epk": "<临时公钥 b64>", "ct": "<nonce‖密文 b64>",
  "wrappedBy": "{admin uid}", "sig": "<管理员 Ed25519 对以上全部字段的规范化 JSON 的签名>" }
```

`KEK = HKDF-SHA256(ikm = X25519(esk, recipient_pub), salt = epk ‖ recipient_pub,
info = "kt-team-key|" + 对象路径)`;`ct` 用 KEK 加密 32 字节团队密钥,AAD 为对象路径。
接收方校验:`recipientFp` 等于自己;`sig` 的签名者在本地固定的管理员集合里(首个来自邀请链接 `a=`,
之后来自已验证的 manifest);`ver` 不小于本地已见最大版本。

### 团队 manifest

```json
{ "tid": "…", "ver": 3, "kid": "…", "liveVersions": [3],
  "members": [ { "uid": "…", "role": "admin|member|readonly", "fp": "…", "verified": true } ],
  "invites": [ { "code": "…", "secret": "…", "role": "member", "expiresAt": "…" } ],
  "exportPolicy": "allow|deny", "updatedAt": "…", "signedBy": "{uid}", "sig": "…" }
```

整体 `seal(团队密钥 ver, …, aad=路径+"|kv=3")`,写入走现有 manifest 的 If-Match 循环。
**与个人 manifest 的两处不同**:解密失败不能 `unwrap_or_default()` 当空清单(会让管理员覆盖掉别人的
名册);存储不支持条件写(501/400)时**报错而不降级**。这是团队名册的密码学真相源;平台的成员表是
访问控制真相源,两者不一致时客户端以 manifest 为准并提示管理员(例如平台有、manifest 无 = 待封装)。

### 密文格式与 AAD

个人空间保持原格式(`nonce ‖ ct`,AAD = 路径),零迁移。团队对象加 5 字节头:

```
"T" ‖ ver(u32 BE) ‖ nonce(24) ‖ ct        AAD = 对象路径 ‖ "|kv=" ‖ ver
```

对象路径已含 `teams/{tid}` 和 `{uid}/{device}`,故 AAD 同时绑定团队、作者前缀与密钥版本:
把 A 团队的对象挪到 B 团队、或把旧版本密文改个头冒充新版本,都会解密失败。

### 成员加入

1. 管理员在客户端生成 `invite_secret`,调平台建邀请,把链接发给对方;同时把 invite 写进 manifest。
2. 被邀请者(已登录、已设主密码、已有身份密钥)打开链接 → 调平台 join,提交 proof → 平台把它记为
   `pending_key`,先不下发团队凭据。
3. 任一管理员客户端在下次同步时看到 `pending_key` 成员:校验 proof 或已人工核对 → 为其写
   `liveVersions` 中每个版本的信封 → 更新 manifest(If-Match)→ 调平台 `activate`。
4. 新成员拉到信封 → 解出团队密钥(vault 加密存 kv `team_key_{tid}_{ver}`)→ 拉快照引导。

管理员不在线时新成员一直是「等待管理员确认」—— 这是零知识的必然代价,界面要说清楚。

### 成员移除与轮换

顺序:**先平台撤权,再客户端轮换**。

1. 管理员调平台 `DELETE member` → 平台立即停止向其签发该团队 STS,团队标记 `rotationPending`。
2. 同一管理员客户端(或任一在线管理员)执行轮换:读 manifest(带 etag)→ 生成 `K(ver+1)` 与新 `kid`
   → 为剩余成员写信封 → 条件写新 manifest(名册已去掉该成员,`liveVersions=[ver, ver+1]`)。
   412 则重读:若别人已轮换到 `ver+1`,放弃自己的密钥,改用对方的。
3. **强制压实**:用新密钥从本地全量状态 `build_snapshot`,写新快照,删除所有已应用的旧 oplog 与旧快照
   → `liveVersions=[ver+1]` → 调平台 `rotation/complete`。
4. 其他成员同步时看到新 manifest,拉新信封,之后只用新版本写入。

接收规则(所有客户端):只应用**当前名册成员前缀**下的 oplog;已移除成员前缀里游标之后的对象一律跳过。
这堵住了「STS 残余窗口里被移除者用旧密钥写入」。本地永不接受版本号回退的 manifest。

重加密范围比较:

| 方案 | 优点 | 缺点 |
|---|---|---|
| **强制压实(采用)** | 复用 `build_snapshot`/`maybe_compact`;稳态单一版本;新成员只需一个版本的信封;泄露的旧密钥 + 将来桶泄露不能读到现存对象 | 轮换要求管理员设备拥有完整团队状态(压实本来就这样要求);轮换时一次性上传整个快照 |
| 新数据新密钥 + 旧数据惰性迁移 | 轮换瞬间开销小 | 旧版本密钥要永久保留并分发给新成员;对被移除者几乎无额外保护(旧数据它本来就有明文);多版本并存让每条读路径都要选钥 |

团队数据只有主机/密钥/片段,量级与个人空间相同,一次全量快照的上传成本可忽略,故选前者。
轮换期间仍在途的旧版本 oplog(其他成员在第 2~3 步之间写入)保留在 `liveVersions` 里,下次压实收口。

### 多管理员并发

所有对 `manifest.json` 的写(加人、改角色、轮换、改导出策略)走 If-Match 循环;每次重试都在**重新读到的**
名册上重算,而不是重放自己的旧决定。信封路径带 `kid`,不存在覆盖。平台侧的成员表变更用普通的
数据库事务,两边不需要分布式事务:客户端把平台状态当「意图」,manifest 当「已生效」。

## 四、同步格式

把 `sync_once` 的主体抽成 `sync_space(db, vault, space: &SpaceCtx)`,对个人空间与每个已激活团队各跑一遍
(个人先跑:身份私钥在个人空间里)。`SpaceCtx` 携带:空间 id(`personal` / `team:{tid}`)、对象前缀、
cipher 选择器(个人 = `master_cipher`,团队 = 按版本取团队密钥)、本设备 oplog 前缀、是否可写、
是否负责压实。

| 部件 | 个人空间(现状不变) | 团队空间 |
|---|---|---|
| oplog 路径 | `users/{uid}/oplog/{device}/…` | `teams/{tid}/oplog/{uid}/{device}/…`(`oplog_object_key` 加一段) |
| manifest | 设备清单,允许降级 | 名册 + 密钥版本,禁止降级、解不开即报错 |
| 快照 | 任意设备 `maybe_compact` | 仅管理员设备压实(只有管理员有删除他人前缀的权限) |
| 游标 | `sync_cursors` 按 device | 按 `(space, "{uid}/{device}")` |
| 已推送 | kv `sync_pushed_seq` | kv `sync_pushed_seq:team:{tid}`;push 循环只取 `space` 匹配的 oplog 行 |
| 快照已见 | kv `sync_snapshot_seen` | kv `sync_snapshot_seen:team:{tid}` |
| 录制 | `sync_recordings` | 不跑 |
| 范围开关 | `scope_allows` | 同一套 `scope_allows`(含 `key_sync` 平台开关);团队 `exportPolicy` 不影响同步,只管导出按钮 |

`precheck_wire` 新增**空间隔离校验**:远端条目的 `entity_id` 若在本地属于另一个空间,永久拒收(不记版本、不应用,但游标照常前移 ——
与 `precheck_wire` 现有「格式坏 → 不推游标、下轮重试」不同,这类条目重试也不会变好)。否则恶意成员猜中/得知某人个人主机的 uuid,就能经团队流覆盖或墓碑掉它。

## 五、数据模型

### SQLite 迁移

| 表 | 改动 | 方式 |
|---|---|---|
| `hosts` / `keys` / `snippets` / `groups` | 加 `space TEXT NOT NULL DEFAULT 'personal'` | `add_column_if_missing`,存量全部是个人 |
| `oplog` | 加 `space TEXT NOT NULL DEFAULT 'personal'` | 同上;`oplog_append` 增参数 |
| `sync_versions` | 主键改为 `(space, entity, entity_id)` | 新建 `sync_versions_v2`,`INSERT … SELECT 'personal', …`,改名;kv `schema_sync_v2` 记一次性完成 |
| `sync_cursors` | 主键改为 `(space, device_id)` | 同上 |
| 新表 `teams` | `tid, name, role, ver, status(pending_key/active/removed), export_policy` | 平台列表 + manifest 的本地缓存 |
| 新表 `team_pins` | `tid, uid, fp, verified, first_seen` | 指纹固定 |
| kv | `identity_sk_enc`、`team_key_{tid}_{ver}` | 后者以前缀登记进 `rewrap.rs`(仿 `KV_AI_KEY_PREFIX`) |

`groups` 现按名字跨设备映射(`group_by_name_or_create`、`delete_entity_raw` 里 `group` 以名为 id),
加空间后改为 `(space, name)` 唯一,团队的「生产环境」与个人的「生产环境」是两个分组。
`Host` / `SshKeyMeta` / `Snippet` 结构体加 `space: String`(serde 默认 `personal`),前端类型同步。
**`space` 不进 WireOp payload**:它由条目所在的流决定,`apply_wire` 落库时写入,防止条目自称属于别的空间。

哪些实体能进团队:

| 实体 | 团队空间 | 理由 |
|---|---|---|
| host、group、key、snippet | ✔ | issue 要求 |
| forward | ✘ 个人 | 本地端口是个人机器上的事;可引用团队主机 |
| cert | ✘ 个人(第一期) | `owner_device_id` 续期归属是按设备设计的,跨用户另需设计 |
| settings、recording | ✘ | 个人偏好 / 体积大且含会话内容 |

引用约束:团队实体只能引用**同一团队**的实体(团队主机的 `key_id` 只能是同团队密钥或空);
个人实体可以引用团队实体(个人转发经团队主机)。团队被移除时,指向它的个人引用置空。

### 移动归属

移动 = 在目标空间以**新 entity_id** 写 `put`,在源空间写 `del` 墓碑,一次本地事务完成;
同时改写本地引用(`forwards.via_host_id`、`certs.host_id`、`hosts.key_id`)并为改写过的实体追加 oplog。
不复用原 id 的原因:`sync_versions` 即使按空间分开,同一 id 在两个流里各有一条版本线,其他设备先后
收到哪条取决于同步顺序,容易出现「团队里删了、个人里又复活」。

- **个人 → 团队**:相当于把明文交给全体团队成员(含只读成员),不可撤回。主机引用了个人密钥时,
  弹窗三选一:一并移入团队 / 复制一份到团队 / 不带密钥(团队成员需自配)。
- **团队 → 个人**:需 member 及以上;团队里被墓碑,但**其他成员本地早已有副本**,界面要说这句。
  只读成员没有「移出」,只有「复制到个人」(本地复制,不改团队)。

### 被移除 / 退出团队

客户端拿到平台 `403 TEAM_NOT_MEMBER` 或团队列表里不再有它:删除本地该空间全部实体、团队密钥与游标,
清理引用,`teams.status=removed`,提示一次。再次重申:这是配合性清理,不是安全保证。

## 六、权限

| 能力 | admin | member | readonly | 客户端执行 | 平台执行 |
|---|---|---|---|---|---|
| 解密读取 | ✔ | ✔ | ✔ | — | 读 STS(`teams/{tid}/*` GetObject/List) |
| 增删改实体 | ✔ | ✔ | ✘ | 只读空间不生成 oplog、UI 置灰 | 写 STS 仅限 `oplog/{uid}/*` |
| 压实 / 写快照 / 删他人 oplog | ✔ | ✘ | ✘ | 只有管理员跑团队压实 | 写删 `snapshot/*`、`oplog/*` |
| 写 manifest / keyring | ✔ | ✘ | ✘ | 管理员签名 | 仅管理员 STS 可写 |
| 邀请 / 移除 / 改角色 | ✔ | ✘ | ✘ | — | API 鉴权 |
| 导出团队私钥 | 按策略 | 按策略 | 按策略 | `exportPolicy=deny` 时隐藏导出按钮 | 无法执行 |

两点必须写进帮助文档:

- **只读成员拿到团队密钥就能解密全部内容,含 SSH 私钥。**「只读」由平台的 STS 写权限保证,
  只约束写入;它的客户端被改过也写不进去,但读取在设计上就无法约束。
- **「禁止导出私钥」只是界面层的劝阻。** 成员客户端要用私钥做 SSH 认证,就必须在本机拿到明文;
  改过的客户端或内存转储都能拿到。真正的「用而不见」需要跳板机 / SSH CA / 代理签名,不在本期。

最后一个管理员不能被移除或降级(平台拒绝 `409 LAST_ADMIN`);团队删除只能由管理员发起,平台删除
`teams/{tid}/*` 并撤销全部凭据。

## 七、平台接口约定(草案)

约定与现有接口一致:Bearer 令牌;错误体 `{error:{code,message}}`(`account.rs` `api_error` 已解析);
字段 camelCase;所有团队接口受 `team_vault` 开关、`email_verify`、`totp_required` 约束。

```
PUT  /api/me/identity                 {x25519Pub, ed25519Pub, fp, selfSig}
     → 200 {fp}     已存在且不同 → 409 IDENTITY_EXISTS(重置需带 {reset:true} 且要求 TOTP/邮箱验证码,写审计)
GET  /api/teams/{tid}/identities      → [{uid, email, x25519Pub, ed25519Pub, fp, updatedAt}]

GET  /api/teams                       → [{tid, name, role, status, keyVersion, rotationPending, memberCount}]
POST /api/teams                       {name} → 201 {tid, name, role:"admin"}   超额 → 403 TEAM_QUOTA
PATCH  /api/teams/{tid}               {name} → 200
DELETE /api/teams/{tid}               → 204(删除桶前缀,撤销凭据)

GET  /api/teams/{tid}/members         → [{uid, email, role, status: pending_key|active, joinedAt, fp, proof?}]
PATCH  /api/teams/{tid}/members/{uid} {role} → 200    409 LAST_ADMIN
DELETE /api/teams/{tid}/members/{uid} → 200 {rotationPending:true}
POST /api/teams/{tid}/members/{uid}/activate {keyVersion} → 200   (管理员封装完成后调用)
POST /api/teams/leave/{tid}           → 204

POST /api/teams/{tid}/invites         {role, email?, expiresInHours, maxUses} → 201 {code, expiresAt}
     (invite_secret 不上送;带 email 时平台发信,链接里没有 #s=,成员标记 unverified)
GET  /api/teams/{tid}/invites         → [{code, role, uses, maxUses, expiresAt, revoked}]
DELETE /api/teams/{tid}/invites/{code}
POST /api/teams/join                  {code, proof?} → 200 {tid, name, status:"pending_key"}
     403 INVITE_INVALID / INVITE_EXPIRED;409 IDENTITY_MISSING(须先发布身份公钥)

POST /api/teams/{tid}/rotation/complete {keyVersion, kid} → 200   (清除 rotationPending,写审计)

GET  /api/sync/credentials?space=personal | team:{tid}
     → PlatformCreds + {space, readPrefix, writePrefixes: [...], expiresAt}
     403 TEAM_NOT_MEMBER / TEAM_PENDING_KEY;501 STS_REQUIRED(存储不支持 STS 时团队空间一律拒绝)

GET  /api/teams/{tid}/audit?cursor=   → {items:[{at, actorUid, action, target, meta}], next}
```

STS session policy(平台生成,示意):

| 角色 | Allow |
|---|---|
| readonly | `s3:GetObject` on `teams/{tid}/*`;`s3:ListBucket` with prefix `teams/{tid}/` |
| member | 上述 + `s3:PutObject` on `teams/{tid}/oplog/{uid}/*` |
| admin | `s3:GetObject/PutObject/DeleteObject` on `teams/{tid}/*` |

团队凭据有效期建议缩到 15 分钟(个人仍 1h),缩小移除后的残余窗口。不带 `space` 参数时行为与现状
完全相同(返回个人凭据),老客户端不受影响。客户端须校验返回的 `prefix` 等于预期的 `teams/{tid}`。

审计事件(平台能看到的都记,看不到内容):团队创建/改名/删除、邀请创建/撤销/使用、加入、激活、
角色变更、移除、退出、身份公钥发布/重置、轮换开始/完成、团队凭据签发(按 uid、角色)。
桶访问日志若可得,按 STS 会话关联到 uid。

## 八、界面

- **侧栏新增「团队」页**(`screens/TeamsScreen.tsx` + `stores/teams.ts`,`team_vault` 关时隐藏):
  团队列表(名称、我的角色、成员数、密钥版本);详情页三个卡片 ——
  成员(角色下拉、移除、「待你确认」成员带 proof 状态与安全码核对按钮、指纹变更红色告警)、
  邀请(生成链接并复制、有效期、次数、撤销;生成时提示「请通过聊天工具发送,不要经邮件转发」)、
  设置(改名、导出策略、删除团队、审计日志列表)。
- **同步页**(`SyncScreen.tsx`):`EncryptionCard` 下加「身份密钥」卡,显示本人安全码;
  `DeviceCard` 不变(团队不需要设备清单)。`stores/sync.ts` 的 `syncNow` 仍是一次调用,后端遍历空间;
  `sync://state` 事件增加 `spaces: [{space, ok, error?}]`,单个团队失败不影响个人空间。
- **主机/密钥/片段列表**:顶部空间筛选(全部 / 个人 / 各团队);行上团队徽标(团队名缩写);
  只读空间的行编辑入口置灰并悬浮提示「只读成员」。分组按空间分节显示。
- **移动归属**:`HostModal` 加「归属」下拉;改变归属时弹确认框:
  个人→团队写明「团队 N 名成员(含只读)将能看到该主机{和私钥},移出后无法收回」;
  团队→个人写明「其他成员本地仍保留副本」。批量移动走列表多选。
- **轮换提示**:`rotationPending` 时团队页与主机列表顶部黄条「成员已移除,正在轮换团队密钥」;
  管理员端带「立即轮换」按钮;轮换完成前编辑照常可用(数据会在压实时用新密钥重写)。
  非管理员长时间(>24h)看到 pending,提示联系管理员上线。
- **加入流程**:打开 `kiteterm://join` 链接 → 若未登录/未设主密码先引导 → 展示团队名与邀请人安全码前段
  → 「等待管理员确认」状态页。

## 九、测试策略

现状:`sync.rs` 的单测只覆盖 `scope_allows`、证书 payload 往返等纯函数;端到端 `examples/sync_check.rs`
依赖本地 MinIO(127.0.0.1:19000)与平台(127.0.0.1:8787),**没有 S3 测试替身**。

1. **存储抽象**:为 `sync_once` 用到的 5 个操作(get、put、带条件 put、list、delete)定义 `ObjectStore`
   trait,`s3::Bucket` 一个实现,`MemStore`(HashMap + 自增 etag,能模拟 412 与 501)一个实现。
   这让多设备、多成员的同步测试能在 `cargo test --lib` 里跑,不需要外部服务。
2. **加密单测**(纯函数):信封封装/解封往返;错收件人、改 `ver`、改路径、换 `kid`、伪造签名均失败;
   带版本头密文换路径/换版本失败;HKDF 派生确定性(固定种子的向量);安全码格式;manifest 版本回退被拒。
3. **同步单测(MemStore)**:两成员互同步;只读成员不产生写入;空间隔离校验(团队条目撞个人 uuid 被拒);
   移除后其前缀新对象被跳过;两管理员并发轮换收敛到同一 `(ver,kid)`;轮换后新成员只凭新版本信封能
   从快照引导;团队 manifest 遇 501 报错而非降级;移动归属后两台设备结果一致、引用被改写。
4. **迁移单测**:旧库(无 `space` 列、旧主键)打开后数据全在 personal,游标/版本不丢,二次打开幂等。
5. **`rewrap_check`** 增加 `identity_sk_enc` 与 `team_key_*` 两类,确认迁移覆盖。
6. **`sync_check` 加团队步骤**(需平台实现接口):A 建团队 → 邀请 B(member)、C(readonly)→ A 封装 →
   三方同步 → C 写入被 STS 拒 → 移除 B → 轮换 → B 读新对象失败、A/C 正常 → STS 跨团队访问被拒。

## 十、分阶段落地

| # | 归属 | 内容 | 验收标准 |
|---|---|---|---|
| 1 | 客户端 | `ObjectStore` 抽象 + `MemStore`;`sync_once` 改为 `sync_space(personal)`,行为不变 | 现有 `sync_check` 十二步全过;新增 MemStore 两设备同步单测通过 |
| 2 | 客户端 | 本地迁移:`space` 列、`sync_versions`/`sync_cursors` 新主键、按空间分组、`oplog_append` 带空间 | 迁移单测通过;老库升级后个人同步与升级前逐字节一致(同步一次桶内无新对象) |
| 3 | 平台 | `PUT /api/me/identity`、`GET …/identities`、`team_vault` 开关 | 接口契约测试;重复发布不同公钥返回 409;重置写审计 |
| 4 | 客户端 | 身份密钥:生成、`identity.bin`、rewrap 登记、安全码展示与发布 | 两台设备同账户得到同一指纹;凭恢复短语在新设备恢复出同一指纹;`rewrap_check` 通过 |
| 5 | 客户端 | 加密原语:信封、带版本密文、manifest 签名校验(纯函数,未接 UI) | 第九节第 2 条全部单测通过 |
| 6 | 平台 | 团队/成员/邀请/激活/审计 CRUD;按空间 STS(三种角色策略);`STS_REQUIRED` | 契约测试;MinIO 上验证 readonly 不能 Put、member 不能写他人前缀、跨团队不能 List |
| 7 | 客户端 | 团队空间同步:建团队、加入、封装、按空间 push/pull/快照、空间隔离校验、只读执行 | MemStore 多成员单测;`sync_check` 团队步骤前四步通过 |
| 8 | 客户端 | 移除与轮换:强制压实、并发轮换、名册外前缀过滤、本地清理、指纹变更告警 | 第九节第 3 条轮换相关单测;`sync_check` 移除步骤通过 |
| 9 | 客户端 | 前端:团队页、身份卡、列表空间筛选与徽标、移动归属、轮换黄条、join 深链 | 手测清单走通;`pnpm test` 新增空间筛选纯逻辑用例 |
| 10 | 双方 | 灰度:`team_vault` 默认关,内部账户开;README F7 与开关表更新 | 内部团队 2 周无数据错乱;文档更新合入 |

1、2、5 不依赖平台,可先行;3 与 6 可与客户端并行,用 Python mock 平台(仿 `features_check` 的测试平台)联调。

## 风险与遗留

- **压实期间的大快照上传**:团队主机上千台时快照仍在 MB 级,可接受;若将来团队空间放录制则需重议。
- **管理员长期离线**:新成员卡在 pending、轮换卡在 pending。缓解:多管理员;团队页显示「最后在线管理员」。
- **lamport 时钟全局共享**:一个团队里时钟跑得快的成员会把所有人的 lamport 抬高,只影响 LWW 决胜不影响
  正确性,但恶意成员可用极大 lamport 让自己的写入永远获胜 —— 与现有个人空间同性质,审计可追溯。
- **深链注册**:`kiteterm://` scheme 需在 Tauri 配置里注册,macOS / Windows 行为差异待验证。
- **`sync.rs` 文件头注释过时**:仍写「manifest 明文、压实为后续版本」,实现已完成;拆分时顺手更正。
- **个人主密码更换**:现 `save_config` 直接以新密码派生新主密钥,不重写桶内旧对象;身份私钥随之
  不可读的问题与现有个人数据相同,本设计不改变,但要在身份卡上提示「更换主密码前先记下恢复短语」。

## 待产品负责人决定

1. **是否允许成员导出团队私钥**,默认值是什么(建议默认 `deny`,并接受它只是界面劝阻)。
2. **团队数量与人数上限**(建议起步:每用户可建 3 个团队,每团队 20 人),超限是硬拒还是引导升级。
3. **计费**:团队空间是否付费功能;存储配额按团队还是按创建者计;被移除成员的历史对象是否计入。
4. **邮件邀请**是否开放:开放则这批成员必须人工核对安全码,否则平台理论上可中间人。
5. **被移除后的本地数据**:默认自动删除,还是保留为只读个人副本(后者更友好,但与「移除」直觉相悖)。
6. **团队名是否对平台明文**:明文便于管理控制台与审计,加密则平台连团队名都看不到。
7. **证书是否进入团队空间**(本期不做);以及服务器密码保存是否另立需求,以兑现文案中的「密码」。
8. **最后一个管理员注销账户**时团队如何处理(冻结 / 删除 / 平台指派 —— 平台指派无法恢复数据)。
