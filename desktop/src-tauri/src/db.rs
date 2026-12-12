use std::path::PathBuf;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::Result;
use crate::models::*;

pub struct Db {
    pub conn: Mutex<Connection>,
    pub data_dir: PathBuf,
}

/// certs 表完整行(含 pem/私钥等敏感字段,仅后端使用,不对外暴露)
#[derive(Debug, Clone)]
pub struct CertRow {
    pub id: String,
    pub domains: Vec<String>,
    pub challenge: String,
    pub ca: String,
    pub host_id: String,
    pub deploy_path: String,
    pub reload_cmd: String,
    pub not_after: i64,
    pub auto_renew: bool,
    pub state: String,
    pub account_key_enc: Option<Vec<u8>>,
    pub cert_pem: Option<String>,
    pub chain_pem: Option<String>,
    /// 证书私钥 PEM,经 vault 加密后落库(供重新部署到同主机/其他主机)
    pub key_pem_enc: Option<Vec<u8>>,
    /// 负责自动续期的设备(本机 device_id);空串表示尚未归属,启动时由本机认领
    pub owner_device_id: String,
    pub created_at: String,
}

/// 证书里经设备密钥加密的那几列(设备密钥迁移用,不含其余业务字段)
#[derive(Debug, Clone)]
pub struct CertSecrets {
    pub id: String,
    pub account_key_enc: Option<Vec<u8>>,
    pub key_pem_enc: Option<Vec<u8>>,
}

/// 本地变更日志条目(增量同步用)
#[derive(Debug, Clone)]
pub struct OplogRow {
    pub seq: i64,
    pub entity: String,
    pub entity_id: String,
    pub op: String,
    pub payload: Option<String>,
    pub lamport: i64,
    pub created_at: String,
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()
}

fn uid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn group_payload(name: &str) -> String {
    serde_json::json!({ "name": name }).to_string()
}

/// 幂等补列。`open()` 里只有 `CREATE TABLE IF NOT EXISTS`,改建表语句对存量库无效,
/// 已建好的表要加列只能走这里。table/column/decl 均为代码内字面量,不接受外部输入。
fn add_column_if_missing(conn: &Connection, table: &str, column: &str, decl: &str) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let exists = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .any(|c| c.map(|name| name == column).unwrap_or(false));
    drop(stmt);
    if !exists {
        conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"), [])?;
    }
    Ok(())
}

/// 个人空间的 space 取值。团队空间为 `team:<团队 id>`。
pub const PERSONAL: &str = "personal";

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let found = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .any(|c| c.map(|name| name == column).unwrap_or(false));
    Ok(found)
}

/// #95:按空间区分数据。实体表与 oplog 补 space 列(老数据落 personal);
/// sync_versions / sync_cursors 的主键要带上 space,SQLite 改不了主键,只能建新表搬数据。
/// 整体在一个事务里,中途失败不会留下半迁移的库;已迁移过的库直接跳过,可重复执行。
fn migrate_spaces(conn: &Connection) -> Result<()> {
    for t in ["hosts", "keys", "snippets", "groups", "oplog"] {
        add_column_if_missing(conn, t, "space", "TEXT NOT NULL DEFAULT 'personal'")?;
    }
    if has_column(conn, "sync_versions", "space")? && has_column(conn, "sync_cursors", "space")? {
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let r = (|| -> Result<()> {
        if !has_column(conn, "sync_versions", "space")? {
            conn.execute_batch(
                r#"
                CREATE TABLE sync_versions_v2 (
                    space TEXT NOT NULL DEFAULT 'personal',
                    entity TEXT NOT NULL, entity_id TEXT NOT NULL,
                    lamport INTEGER NOT NULL, device_id TEXT NOT NULL, op TEXT NOT NULL,
                    PRIMARY KEY (space, entity, entity_id)
                );
                INSERT INTO sync_versions_v2 (space, entity, entity_id, lamport, device_id, op)
                    SELECT 'personal', entity, entity_id, lamport, device_id, op FROM sync_versions;
                DROP TABLE sync_versions;
                ALTER TABLE sync_versions_v2 RENAME TO sync_versions;
                "#,
            )?;
        }
        if !has_column(conn, "sync_cursors", "space")? {
            conn.execute_batch(
                r#"
                CREATE TABLE sync_cursors_v2 (
                    space TEXT NOT NULL DEFAULT 'personal',
                    device_id TEXT NOT NULL, last_seq INTEGER NOT NULL,
                    PRIMARY KEY (space, device_id)
                );
                INSERT INTO sync_cursors_v2 (space, device_id, last_seq)
                    SELECT 'personal', device_id, last_seq FROM sync_cursors;
                DROP TABLE sync_cursors;
                ALTER TABLE sync_cursors_v2 RENAME TO sync_cursors;
                "#,
            )?;
        }
        Ok(())
    })();
    match r {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

impl Db {
    pub fn open(data_dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&data_dir)?;
        let conn = Connection::open(data_dir.join("kite.db"))?;
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            CREATE TABLE IF NOT EXISTS groups (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, sort INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS hosts (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, addr TEXT NOT NULL,
                port INTEGER NOT NULL DEFAULT 22, user TEXT NOT NULL,
                group_id TEXT NOT NULL, tags TEXT NOT NULL DEFAULT '[]',
                key_id TEXT, last_connected_at TEXT, sort INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS keys (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, algo TEXT NOT NULL,
                fingerprint TEXT NOT NULL, public_key TEXT NOT NULL,
                private_key_enc BLOB NOT NULL,
                sync_enabled INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS snippets (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, command TEXT NOT NULL,
                tags TEXT NOT NULL DEFAULT '[]', use_count INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS forwards (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, local_port INTEGER NOT NULL,
                target TEXT NOT NULL DEFAULT '', via_host_id TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 0,
                bytes_up INTEGER NOT NULL DEFAULT 0, bytes_down INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS recordings (
                id TEXT PRIMARY KEY, session_host TEXT NOT NULL, name TEXT NOT NULL,
                path TEXT NOT NULL, duration_ms INTEGER NOT NULL DEFAULT 0,
                started_at TEXT NOT NULL, sync_enabled INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS kv (
                key TEXT PRIMARY KEY, value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS known_hosts (
                host_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, first_seen TEXT NOT NULL
            );
            -- 增量同步:本地变更日志(payload 本地存明文 — 本地库中实体表本就是明文,
            -- 端到端加密发生在推送时;与文档 3.3 的 payload_enc 差异见 sync.rs 注释)
            CREATE TABLE IF NOT EXISTS oplog (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                entity TEXT NOT NULL, entity_id TEXT NOT NULL,
                op TEXT NOT NULL, payload TEXT,
                lamport INTEGER NOT NULL, created_at TEXT NOT NULL
            );
            -- 每台远端设备已拉取到的 seq 游标
            CREATE TABLE IF NOT EXISTS sync_cursors (
                space TEXT NOT NULL DEFAULT 'personal',
                device_id TEXT NOT NULL, last_seq INTEGER NOT NULL,
                PRIMARY KEY (space, device_id)
            );
            -- 实体级版本(LWW 依据):最后一次变更的 lamport 与来源设备
            CREATE TABLE IF NOT EXISTS sync_versions (
                space TEXT NOT NULL DEFAULT 'personal',
                entity TEXT NOT NULL, entity_id TEXT NOT NULL,
                lamport INTEGER NOT NULL, device_id TEXT NOT NULL, op TEXT NOT NULL,
                PRIMARY KEY (space, entity, entity_id)
            );
            -- 本机桥(kite 命令行 / MCP)已配对客户端:只存令牌哈希,不进云同步
            CREATE TABLE IF NOT EXISTS bridge_clients (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE,
                created_at TEXT NOT NULL, last_used_at TEXT, revoked_at TEXT
            );
            -- 本机桥活动日志:只留最近 200 条,不存屏幕/命令输出,不进云同步
            CREATE TABLE IF NOT EXISTS bridge_activity (
                id INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL,
                client_id TEXT NOT NULL, client_name TEXT NOT NULL,
                session_id TEXT NOT NULL, host_name TEXT NOT NULL,
                action TEXT NOT NULL, detail TEXT NOT NULL DEFAULT ''
            );
            -- ACME 证书:domains 以 JSON 文本存取(仿 hosts.tags);account_key_enc/cert_pem/chain_pem 为敏感列
            CREATE TABLE IF NOT EXISTS certs (
                id TEXT PRIMARY KEY, domains TEXT NOT NULL DEFAULT '[]',
                challenge TEXT NOT NULL, ca TEXT NOT NULL, host_id TEXT NOT NULL,
                deploy_path TEXT NOT NULL DEFAULT '', reload_cmd TEXT NOT NULL DEFAULT '',
                not_after INTEGER NOT NULL DEFAULT 0, auto_renew INTEGER NOT NULL DEFAULT 1,
                state TEXT NOT NULL DEFAULT 'active',
                account_key_enc BLOB, cert_pem TEXT, chain_pem TEXT, key_pem_enc BLOB,
                owner_device_id TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL
            );
            "#,
        )?;
        add_column_if_missing(&conn, "certs", "owner_device_id", "TEXT NOT NULL DEFAULT ''")?;
        migrate_spaces(&conn)?;
        let db = Self { conn: Mutex::new(conn), data_dir };
        db.seed_groups()?;
        db.ensure_device_id()?;
        db.claim_unowned_certs()?;
        Ok(db)
    }

    fn ensure_device_id(&self) -> Result<()> {
        if self.kv_get("device_id")?.is_none() {
            self.kv_set("device_id", &uid())?;
        }
        Ok(())
    }

    pub fn device_id(&self) -> String {
        self.kv_get("device_id").ok().flatten().unwrap_or_default()
    }

    /// 存量证书(补列后归属为空)认领本机。远端同步来的证书带着原归属,不受影响。
    fn claim_unowned_certs(&self) -> Result<()> {
        let device = self.device_id();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE certs SET owner_device_id = ?1 WHERE owner_device_id = ''",
            [device],
        )?;
        Ok(())
    }

    fn seed_groups(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM groups", [], |r| r.get(0))?;
        if n == 0 {
            for (i, name) in ["生产 PRODUCTION", "数据 DATA", "个人 PERSONAL"].iter().enumerate() {
                conn.execute(
                    "INSERT INTO groups (id, name, sort) VALUES (?1, ?2, ?3)",
                    params![uid(), name, i as i64],
                )?;
            }
        }
        Ok(())
    }

    // ---- kv ----
    pub fn kv_get(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn kv_del(&self, key: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM kv WHERE key = ?1", [key])?;
        Ok(())
    }

    /// 按前缀列出 kv 的键(设备密钥迁移时用来找出所有 `ai_key_*` 密文)
    pub fn kv_keys_with_prefix(&self, prefix: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT key FROM kv WHERE key LIKE ?1 || '%'")?;
        let rows = stmt.query_map([prefix], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn kv_set(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    // ---- groups ----
    pub fn list_groups(&self) -> Result<Vec<HostGroup>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, name, sort FROM groups WHERE space = 'personal' ORDER BY sort")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(HostGroup { id: r.get(0)?, name: r.get(1)?, sort: r.get(2)? })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// 新建分组(同名幂等)。同步用分组名做 entity_id,跨设备天然一致。
    pub fn create_group(&self, name: &str) -> Result<HostGroup> {
        let name = name.trim();
        if name.is_empty() {
            return Err(crate::error::AppError("分组名不能为空".into()));
        }
        if let Some(g) = self.list_groups()?.into_iter().find(|g| g.name == name) {
            return Ok(g);
        }
        let id = uid();
        {
            let conn = self.conn.lock().unwrap();
            let max_sort: i64 =
                conn.query_row("SELECT COALESCE(MAX(sort),0) FROM groups", [], |r| r.get(0))?;
            conn.execute(
                "INSERT INTO groups (id, name, sort) VALUES (?1, ?2, ?3)",
                params![id, name, max_sort + 1],
            )?;
        }
        self.oplog_append("group", name, "put", Some(group_payload(name)))?;
        self.list_groups()?
            .into_iter()
            .find(|g| g.id == id)
            .ok_or_else(|| crate::error::AppError("分组创建后读取失败".into()))
    }

    pub fn rename_group(&self, id: &str, new_name: &str) -> Result<()> {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return Err(crate::error::AppError("分组名不能为空".into()));
        }
        let groups = self.list_groups()?;
        let old = groups
            .iter()
            .find(|g| g.id == id)
            .ok_or_else(|| crate::error::AppError("分组不存在".into()))?;
        if old.name == new_name {
            return Ok(());
        }
        if groups.iter().any(|g| g.name == new_name) {
            return Err(crate::error::AppError(format!("已存在同名分组:{new_name}")));
        }
        let old_name = old.name.clone();
        {
            let conn = self.conn.lock().unwrap();
            conn.execute("UPDATE groups SET name = ?2 WHERE id = ?1", params![id, new_name])?;
        }
        // 顺序要紧:对端按 seq 依次应用,必须先建新组、再迁主机,最后才删空的旧组
        // ——否则删旧组时对端主机仍在其中,删除会被跳过而残留空分组
        self.oplog_append("group", new_name, "put", Some(group_payload(new_name)))?;
        for h in self.list_hosts()?.into_iter().filter(|h| h.group_id == id) {
            let payload = self.host_payload(&h)?;
            self.oplog_append("host", &h.id, "put", Some(payload))?;
        }
        self.oplog_append("group", &old_name, "del", None)?;
        Ok(())
    }

    /// 删除分组:组内主机迁到另一分组(不删主机);至少保留一个分组
    pub fn delete_group(&self, id: &str) -> Result<()> {
        let groups = self.list_groups()?;
        if groups.len() <= 1 {
            return Err(crate::error::AppError("至少保留一个分组".into()));
        }
        let target = groups
            .iter()
            .find(|g| g.id == id)
            .ok_or_else(|| crate::error::AppError("分组不存在".into()))?;
        let name = target.name.clone();
        let fallback = groups
            .iter()
            .find(|g| g.id != id)
            .expect("至少两个分组")
            .id
            .clone();
        let moved: Vec<String> = self
            .list_hosts()?
            .into_iter()
            .filter(|h| h.group_id == id)
            .map(|h| h.id)
            .collect();
        {
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "UPDATE hosts SET group_id = ?2 WHERE group_id = ?1",
                params![id, fallback],
            )?;
            conn.execute("DELETE FROM groups WHERE id = ?1", [id])?;
        }
        // 同 rename:先让对端把主机迁走,分组变空后删除才会生效
        let hosts = self.list_hosts()?;
        for host_id in moved {
            if let Some(h) = hosts.iter().find(|h| h.id == host_id) {
                let payload = self.host_payload(h)?;
                self.oplog_append("host", &h.id, "put", Some(payload))?;
            }
        }
        self.oplog_append("group", &name, "del", None)?;
        Ok(())
    }

    // ---- hosts ----
    pub fn list_hosts(&self) -> Result<Vec<Host>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, addr, port, user, group_id, tags, key_id, last_connected_at
             FROM hosts ORDER BY sort, name",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let tags: String = r.get(6)?;
                Ok(Host {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    addr: r.get(2)?,
                    port: r.get::<_, i64>(3)? as u16,
                    user: r.get(4)?,
                    group_id: r.get(5)?,
                    tags: serde_json::from_str(&tags).unwrap_or_default(),
                    key_id: r.get(7)?,
                    last_connected_at: r.get(8)?,
                    latency_ms: None,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_host(&self, id: &str) -> Result<Host> {
        self.list_hosts()?
            .into_iter()
            .find(|h| h.id == id)
            .ok_or_else(|| format!("主机不存在: {id}").into())
    }

    pub fn save_host(&self, input: HostInput) -> Result<Host> {
        let id = input.id.clone().unwrap_or_else(uid);
        let exists = input.id.is_some();
        let conn = self.conn.lock().unwrap();
        if exists {
            conn.execute(
                "UPDATE hosts SET name=?2, addr=COALESCE(?3, addr), port=COALESCE(?4, port),
                 user=COALESCE(?5, user), group_id=COALESCE(?6, group_id),
                 tags=COALESCE(?7, tags), key_id=?8, updated_at=?9 WHERE id=?1",
                params![
                    id,
                    input.name,
                    input.addr,
                    input.port.map(|p| p as i64),
                    input.user,
                    input.group_id,
                    input.tags.map(|t| serde_json::to_string(&t).unwrap()),
                    input.key_id,
                    now()
                ],
            )?;
        } else {
            let default_group: String = conn.query_row(
                "SELECT id FROM groups ORDER BY sort LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            conn.execute(
                "INSERT INTO hosts (id, name, addr, port, user, group_id, tags, key_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    id,
                    input.name,
                    input.addr.unwrap_or_default(),
                    input.port.unwrap_or(22) as i64,
                    input.user.unwrap_or_else(|| "root".into()),
                    input.group_id.unwrap_or(default_group),
                    serde_json::to_string(&input.tags.unwrap_or_default()).unwrap(),
                    input.key_id,
                    now()
                ],
            )?;
        }
        drop(conn);
        let host = self.get_host(&id)?;
        let payload = self.host_payload(&host)?;
        self.oplog_append("host", &id, "put", Some(payload))?;
        Ok(host)
    }

    pub fn delete_host(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM hosts WHERE id = ?1", [id])?;
        drop(conn);
        self.oplog_append("host", id, "del", None)?;
        Ok(())
    }

    pub fn touch_host_connected(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE hosts SET last_connected_at = ?2 WHERE id = ?1",
            params![id, now()],
        )?;
        Ok(())
    }

    // ---- keys ----
    pub fn list_keys(&self) -> Result<Vec<SshKeyMeta>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT k.id, k.name, k.algo, k.fingerprint, k.public_key, k.sync_enabled, k.created_at,
                    (SELECT COUNT(*) FROM hosts h WHERE h.key_id = k.id)
             FROM keys k ORDER BY k.created_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SshKeyMeta {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    algo: r.get(2)?,
                    fingerprint: r.get(3)?,
                    public_key: r.get(4)?,
                    sync_enabled: r.get::<_, i64>(5)? != 0,
                    created_at: r.get(6)?,
                    used_by_hosts: r.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn insert_key(
        &self,
        name: &str,
        algo: &str,
        fingerprint: &str,
        public_key: &str,
        private_key_enc: &[u8],
    ) -> Result<String> {
        let id = uid();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO keys (id, name, algo, fingerprint, public_key, private_key_enc, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![id, name, algo, fingerprint, public_key, private_key_enc, now()],
        )?;
        Ok(id)
    }

    pub fn get_key_private_enc(&self, id: &str) -> Result<Vec<u8>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT private_key_enc FROM keys WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?)
    }

    /// 只换私钥密文,不动其它列 —— 设备密钥迁移时重新加密用
    pub fn set_key_private_enc(&self, id: &str, blob: &[u8]) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE keys SET private_key_enc = ?2 WHERE id = ?1", params![id, blob])?;
        Ok(())
    }

    pub fn get_key_public(&self, id: &str) -> Result<String> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("SELECT public_key FROM keys WHERE id = ?1", [id], |r| r.get(0))?)
    }

    pub fn set_key_sync(&self, id: &str, enabled: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE keys SET sync_enabled = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, enabled as i64, now()],
        )?;
        drop(conn);
        // 加入同步集 → put;移出(仅本地)→ 墓碑,其他设备删除该密钥
        if enabled {
            let payload = self.key_payload(id)?;
            self.oplog_append("key", id, "put", Some(payload))?;
        } else {
            self.oplog_append("key", id, "del", None)?;
        }
        Ok(())
    }

    pub fn delete_key(&self, id: &str) -> Result<()> {
        let was_synced = self.list_keys()?.iter().any(|k| k.id == id && k.sync_enabled);
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM keys WHERE id = ?1", [id])?;
        conn.execute("UPDATE hosts SET key_id = NULL WHERE key_id = ?1", [id])?;
        drop(conn);
        if was_synced {
            self.oplog_append("key", id, "del", None)?;
        }
        Ok(())
    }

    // ---- snippets ----
    pub fn list_snippets(&self) -> Result<Vec<Snippet>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, command, tags, use_count, updated_at FROM snippets ORDER BY use_count DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let tags: String = r.get(3)?;
                Ok(Snippet {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    command: r.get(2)?,
                    tags: serde_json::from_str(&tags).unwrap_or_default(),
                    use_count: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn save_snippet(&self, input: SnippetInput) -> Result<Snippet> {
        let id = input.id.clone().unwrap_or_else(uid);
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO snippets (id, name, command, tags, use_count, updated_at)
             VALUES (?1, ?2, ?3, ?4, 0, ?5)
             ON CONFLICT(id) DO UPDATE SET name=?2, command=?3, tags=?4, updated_at=?5",
            params![
                id,
                input.name,
                input.command,
                serde_json::to_string(&input.tags.unwrap_or_default()).unwrap(),
                now()
            ],
        )?;
        drop(conn);
        let saved = self
            .list_snippets()?
            .into_iter()
            .find(|s| s.id == id)
            .expect("snippet just saved");
        self.oplog_append("snippet", &id, "put", Some(serde_json::to_string(&saved)?))?;
        Ok(saved)
    }

    pub fn bump_snippet(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE snippets SET use_count = use_count + 1 WHERE id = ?1", [id])?;
        drop(conn);
        if let Some(s) = self.list_snippets()?.into_iter().find(|s| s.id == id) {
            self.oplog_append("snippet", id, "put", Some(serde_json::to_string(&s)?))?;
        }
        Ok(())
    }

    pub fn delete_snippet(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM snippets WHERE id = ?1", [id])?;
        drop(conn);
        self.oplog_append("snippet", id, "del", None)?;
        Ok(())
    }

    // ---- forwards ----
    pub fn list_forwards(&self) -> Result<Vec<ForwardRule>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, kind, local_port, target, via_host_id, enabled, bytes_up, bytes_down
             FROM forwards ORDER BY updated_at",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ForwardRule {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    local_port: r.get::<_, i64>(2)? as u16,
                    target: r.get(3)?,
                    via_host_id: r.get(4)?,
                    enabled: r.get::<_, i64>(5)? != 0,
                    bytes_up: r.get::<_, i64>(6)? as u64,
                    bytes_down: r.get::<_, i64>(7)? as u64,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn insert_forward(&self, input: &ForwardInput) -> Result<ForwardRule> {
        let id = uid();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO forwards (id, kind, local_port, target, via_host_id, enabled, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)",
            params![id, input.kind, input.local_port as i64, input.target, input.via_host_id, now()],
        )?;
        drop(conn);
        let saved = self
            .list_forwards()?
            .into_iter()
            .find(|f| f.id == id)
            .expect("forward just saved");
        self.oplog_append("forward", &id, "put", Some(serde_json::to_string(&saved)?))?;
        Ok(saved)
    }

    pub fn set_forward_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE forwards SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, enabled as i64, now()],
        )?;
        drop(conn);
        if let Some(f) = self.list_forwards()?.into_iter().find(|f| f.id == id) {
            self.oplog_append("forward", id, "put", Some(serde_json::to_string(&f)?))?;
        }
        Ok(())
    }

    pub fn add_forward_traffic(&self, id: &str, up: u64, down: u64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE forwards SET bytes_up = bytes_up + ?2, bytes_down = bytes_down + ?3 WHERE id = ?1",
            params![id, up as i64, down as i64],
        )?;
        Ok(())
    }

    pub fn delete_forward(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM forwards WHERE id = ?1", [id])?;
        drop(conn);
        self.oplog_append("forward", id, "del", None)?;
        Ok(())
    }

    // ---- certs(ACME 证书)----
    pub fn list_certs(&self) -> Result<Vec<CertInfo>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, domains, challenge, ca, host_id, deploy_path, reload_cmd,
                    not_after, auto_renew, state, owner_device_id, created_at
             FROM certs ORDER BY created_at",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let domains: String = r.get(1)?;
                Ok(CertInfo {
                    id: r.get(0)?,
                    domains: serde_json::from_str(&domains).unwrap_or_default(),
                    challenge: r.get(2)?,
                    ca: r.get(3)?,
                    host_id: r.get(4)?,
                    deploy_path: r.get(5)?,
                    reload_cmd: r.get(6)?,
                    not_after: r.get(7)?,
                    auto_renew: r.get::<_, i64>(8)? != 0,
                    state: r.get(9)?,
                    owner_device_id: r.get(10)?,
                    created_at: r.get(11)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_cert_full(&self, id: &str) -> Result<CertRow> {
        let conn = self.conn.lock().unwrap();
        let row = conn.query_row(
            "SELECT id, domains, challenge, ca, host_id, deploy_path, reload_cmd,
                    not_after, auto_renew, state, account_key_enc, cert_pem, chain_pem, key_pem_enc, owner_device_id, created_at
             FROM certs WHERE id = ?1",
            [id],
            |r| {
                let domains: String = r.get(1)?;
                Ok(CertRow {
                    id: r.get(0)?,
                    domains: serde_json::from_str(&domains).unwrap_or_default(),
                    challenge: r.get(2)?,
                    ca: r.get(3)?,
                    host_id: r.get(4)?,
                    deploy_path: r.get(5)?,
                    reload_cmd: r.get(6)?,
                    not_after: r.get(7)?,
                    auto_renew: r.get::<_, i64>(8)? != 0,
                    state: r.get(9)?,
                    account_key_enc: r.get(10)?,
                    cert_pem: r.get(11)?,
                    chain_pem: r.get(12)?,
                    key_pem_enc: r.get(13)?,
                    owner_device_id: r.get(14)?,
                    created_at: r.get(15)?,
                })
            },
        )?;
        Ok(row)
    }

    pub fn upsert_cert_raw(&self, row: &CertRow) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO certs (id, domains, challenge, ca, host_id, deploy_path, reload_cmd,
                                 not_after, auto_renew, state, account_key_enc, cert_pem, chain_pem, key_pem_enc, owner_device_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(id) DO UPDATE SET
                domains=?2, challenge=?3, ca=?4, host_id=?5, deploy_path=?6, reload_cmd=?7,
                not_after=?8, auto_renew=?9, state=?10, account_key_enc=?11, cert_pem=?12, chain_pem=?13, key_pem_enc=?14, owner_device_id=?15",
            params![
                row.id,
                serde_json::to_string(&row.domains).unwrap(),
                row.challenge,
                row.ca,
                row.host_id,
                row.deploy_path,
                row.reload_cmd,
                row.not_after,
                row.auto_renew as i64,
                row.state,
                row.account_key_enc,
                row.cert_pem,
                row.chain_pem,
                row.key_pem_enc,
                row.owner_device_id,
                row.created_at,
            ],
        )?;
        Ok(())
    }

    /// 写入证书并记录同步变更。远端条目落库请用 `upsert_cert_raw`,避免回环。
    pub fn upsert_cert(&self, row: &CertRow) -> Result<()> {
        self.upsert_cert_raw(row)?;
        let payload = self.cert_payload(&row.id)?;
        self.oplog_append("cert", &row.id, "put", Some(payload))?;
        Ok(())
    }

    pub fn delete_cert(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM certs WHERE id = ?1", [id])?;
        drop(conn);
        self.oplog_append("cert", id, "del", None)?;
        Ok(())
    }

    /// 取出各证书经设备密钥加密的列 —— 设备密钥迁移时重新加密用
    pub fn list_cert_secrets(&self) -> Result<Vec<CertSecrets>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, account_key_enc, key_pem_enc FROM certs")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CertSecrets {
                    id: r.get(0)?,
                    account_key_enc: r.get(1)?,
                    key_pem_enc: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// 只换这两列密文,不动其它列 —— 设备密钥迁移时重新加密用
    pub fn set_cert_secrets(&self, s: &CertSecrets) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE certs SET account_key_enc = ?2, key_pem_enc = ?3 WHERE id = ?1",
            params![s.id, s.account_key_enc, s.key_pem_enc],
        )?;
        Ok(())
    }

    // ---- oplog(增量同步,文档 3.5)----

    /// 记录一次本地变更:lamport 递增、写 oplog、更新实体版本
    pub fn oplog_append(
        &self,
        entity: &str,
        entity_id: &str,
        op: &str,
        payload: Option<String>,
    ) -> Result<i64> {
        self.oplog_append_in(PERSONAL, entity, entity_id, op, payload)
    }

    /// 同 [`Self::oplog_append`],但记在指定空间(lamport 时钟全机共用)
    pub fn oplog_append_in(
        &self,
        space: &str,
        entity: &str,
        entity_id: &str,
        op: &str,
        payload: Option<String>,
    ) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        let lamport: i64 = conn
            .query_row("SELECT value FROM kv WHERE key = 'lamport'", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
            + 1;
        conn.execute(
            "INSERT INTO kv (key, value) VALUES ('lamport', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            [lamport.to_string()],
        )?;
        let device: String = conn
            .query_row("SELECT value FROM kv WHERE key = 'device_id'", [], |r| r.get(0))
            .optional()?
            .unwrap_or_default();
        conn.execute(
            "INSERT INTO oplog (entity, entity_id, op, payload, lamport, created_at, space)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![entity, entity_id, op, payload, lamport, now(), space],
        )?;
        conn.execute(
            "INSERT INTO sync_versions (entity, entity_id, lamport, device_id, op, space)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(space, entity, entity_id) DO UPDATE SET lamport=?3, device_id=?4, op=?5",
            params![entity, entity_id, lamport, device, op, space],
        )?;
        Ok(lamport)
    }

    pub fn oplog_after(&self, seq: i64) -> Result<Vec<OplogRow>> {
        self.oplog_after_in(PERSONAL, seq)
    }

    /// 指定空间里 seq 之后的本地变更(seq 全局递增,各空间各自断档)
    pub fn oplog_after_in(&self, space: &str, seq: i64) -> Result<Vec<OplogRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT seq, entity, entity_id, op, payload, lamport, created_at
             FROM oplog WHERE seq > ?1 AND space = ?2 ORDER BY seq",
        )?;
        let rows = stmt
            .query_map(params![seq, space], |r| {
                Ok(OplogRow {
                    seq: r.get(0)?,
                    entity: r.get(1)?,
                    entity_id: r.get(2)?,
                    op: r.get(3)?,
                    payload: r.get(4)?,
                    lamport: r.get(5)?,
                    created_at: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn cursor_get(&self, device_id: &str) -> Result<i64> {
        self.cursor_get_in(PERSONAL, device_id)
    }

    pub fn cursor_get_in(&self, space: &str, device_id: &str) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT last_seq FROM sync_cursors WHERE space = ?1 AND device_id = ?2",
                params![space, device_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    pub fn cursor_set(&self, device_id: &str, seq: i64) -> Result<()> {
        self.cursor_set_in(PERSONAL, device_id, seq)
    }

    pub fn cursor_set_in(&self, space: &str, device_id: &str, seq: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sync_cursors (space, device_id, last_seq) VALUES (?1, ?2, ?3)
             ON CONFLICT(space, device_id) DO UPDATE SET last_seq = ?3",
            params![space, device_id, seq],
        )?;
        Ok(())
    }

    /// LWW 判定:远端条目是否应当应用(lamport 更大,持平比 device_id);
    /// 应用则同步记录新版本并推进本地 lamport 时钟
    pub fn version_accept_remote(
        &self,
        entity: &str,
        entity_id: &str,
        lamport: i64,
        device_id: &str,
        op: &str,
    ) -> Result<bool> {
        self.version_accept_remote_in(PERSONAL, entity, entity_id, lamport, device_id, op)
    }

    /// 同 [`Self::version_accept_remote`],版本按空间各自记录
    pub fn version_accept_remote_in(
        &self,
        space: &str,
        entity: &str,
        entity_id: &str,
        lamport: i64,
        device_id: &str,
        op: &str,
    ) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let cur: Option<(i64, String)> = conn
            .query_row(
                "SELECT lamport, device_id FROM sync_versions
                 WHERE space = ?1 AND entity = ?2 AND entity_id = ?3",
                params![space, entity, entity_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let accept = match cur {
            None => true,
            Some((l, d)) => (lamport, device_id) > (l, d.as_str()),
        };
        if accept {
            conn.execute(
                "INSERT INTO sync_versions (entity, entity_id, lamport, device_id, op, space)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(space, entity, entity_id) DO UPDATE SET lamport=?3, device_id=?4, op=?5",
                params![entity, entity_id, lamport, device_id, op, space],
            )?;
            // lamport 时钟对齐:local = max(local, remote)
            let local: i64 = conn
                .query_row("SELECT value FROM kv WHERE key = 'lamport'", [], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            if lamport > local {
                conn.execute(
                    "INSERT INTO kv (key, value) VALUES ('lamport', ?1)
                     ON CONFLICT(key) DO UPDATE SET value = ?1",
                    [lamport.to_string()],
                )?;
            }
        }
        Ok(accept)
    }

    /// 当前 lamport 时钟值
    pub fn lamport_now(&self) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT value FROM kv WHERE key = 'lamport'", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    /// 全量实体版本(压实快照用):entity, entity_id, lamport, device_id, op
    pub fn list_sync_versions(&self) -> Result<Vec<(String, String, i64, String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT entity, entity_id, lamport, device_id, op FROM sync_versions
             WHERE space = 'personal' ORDER BY entity, entity_id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// 首次同步:为存量实体合成 put 条目,保证老数据也能进入 oplog 流
    pub fn bootstrap_oplog(&self) -> Result<()> {
        if self.kv_get("oplog_bootstrapped")?.is_none() {
            for h in self.list_hosts()? {
                let payload = self.host_payload(&h)?;
                self.oplog_append("host", &h.id.clone(), "put", Some(payload))?;
            }
            for s in self.list_snippets()? {
                self.oplog_append("snippet", &s.id.clone(), "put", Some(serde_json::to_string(&s)?))?;
            }
            for f in self.list_forwards()? {
                self.oplog_append("forward", &f.id.clone(), "put", Some(serde_json::to_string(&f)?))?;
            }
            for k in self.list_keys()? {
                if k.sync_enabled {
                    let payload = self.key_payload(&k.id)?;
                    self.oplog_append("key", &k.id, "put", Some(payload))?;
                }
            }
            self.kv_set("oplog_bootstrapped", "1")?;
        }
        // cert 是后加的实体:存量库的 oplog_bootstrapped 早已是 "1",上面那段永不再跑,
        // 存量证书就一条 oplog 都产不出。所以单给 cert 一把钥匙补一次(新装库仍只跑一次)。
        if self.kv_get("oplog_bootstrapped_cert")?.is_none() {
            for c in self.list_certs()? {
                let payload = self.cert_payload(&c.id)?;
                self.oplog_append("cert", &c.id, "put", Some(payload))?;
            }
            self.kv_set("oplog_bootstrapped_cert", "1")?;
        }
        Ok(())
    }

    /// host 实体的 oplog payload:实体 + 分组名(跨设备按名映射分组)
    pub fn host_payload(&self, h: &Host) -> Result<String> {
        let group_name = self
            .list_groups()?
            .into_iter()
            .find(|g| g.id == h.group_id)
            .map(|g| g.name)
            .unwrap_or_default();
        Ok(serde_json::to_string(&serde_json::json!({ "host": h, "groupName": group_name }))?)
    }

    /// key 实体的 oplog payload:元数据 + 设备密钥加密的私钥(推送时换主密钥加密)
    pub fn key_payload(&self, key_id: &str) -> Result<String> {
        use base64::Engine;
        let meta = self
            .list_keys()?
            .into_iter()
            .find(|k| k.id == key_id)
            .ok_or_else(|| crate::error::AppError(format!("密钥不存在: {key_id}")))?;
        let enc = self.get_key_private_enc(key_id)?;
        Ok(serde_json::to_string(&serde_json::json!({
            "meta": meta,
            "privateDevEnc": base64::engine::general_purpose::STANDARD.encode(enc),
        }))?)
    }

    /// cert 实体的 oplog payload:元数据 + 设备密钥加密的两列(推送时换主密钥加密)
    pub fn cert_payload(&self, cert_id: &str) -> Result<String> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let row = self.get_cert_full(cert_id)?;
        Ok(serde_json::to_string(&serde_json::json!({
            "meta": {
                "id": row.id,
                "domains": row.domains,
                "challenge": row.challenge,
                "ca": row.ca,
                "hostId": row.host_id,
                "deployPath": row.deploy_path,
                "reloadCmd": row.reload_cmd,
                "notAfter": row.not_after,
                "autoRenew": row.auto_renew,
                "state": row.state,
                "ownerDeviceId": row.owner_device_id,
                "createdAt": row.created_at,
            },
            "certPem": row.cert_pem,
            "chainPem": row.chain_pem,
            "accountKeyDevEnc": row.account_key_enc.as_ref().map(|b| b64.encode(b)),
            "keyPemDevEnc": row.key_pem_enc.as_ref().map(|b| b64.encode(b)),
        }))?)
    }

    /// 按名取或建分组(应用远端 host 时用)
    pub fn group_by_name_or_create(&self, name: &str) -> Result<String> {
        if name.is_empty() {
            let conn = self.conn.lock().unwrap();
            return Ok(conn.query_row(
                "SELECT id FROM groups WHERE space = 'personal' ORDER BY sort LIMIT 1",
                [],
                |r| r.get(0),
            )?);
        }
        if let Some(g) = self.list_groups()?.into_iter().find(|g| g.name == name) {
            return Ok(g.id);
        }
        let id = uid();
        let conn = self.conn.lock().unwrap();
        let max_sort: i64 = conn.query_row("SELECT COALESCE(MAX(sort),0) FROM groups", [], |r| r.get(0))?;
        conn.execute(
            "INSERT INTO groups (id, name, sort) VALUES (?1, ?2, ?3)",
            params![id, name, max_sort + 1],
        )?;
        Ok(id)
    }

    // ---- 远端条目应用(不追加 oplog,不递增 lamport)----

    pub fn upsert_host_raw(&self, h: &Host) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO hosts (id, name, addr, port, user, group_id, tags, key_id, last_connected_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET name=?2, addr=?3, port=?4, user=?5, group_id=?6, tags=?7, key_id=?8",
            params![
                h.id, h.name, h.addr, h.port as i64, h.user, h.group_id,
                serde_json::to_string(&h.tags).unwrap(), h.key_id, h.last_connected_at, now()
            ],
        )?;
        Ok(())
    }

    pub fn upsert_snippet_raw(&self, s: &Snippet) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO snippets (id, name, command, tags, use_count, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET name=?2, command=?3, tags=?4, use_count=?5, updated_at=?6",
            params![s.id, s.name, s.command, serde_json::to_string(&s.tags).unwrap(), s.use_count, s.updated_at],
        )?;
        Ok(())
    }

    pub fn upsert_forward_raw(&self, f: &ForwardRule) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO forwards (id, kind, local_port, target, via_host_id, enabled, bytes_up, bytes_down, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, ?7)
             ON CONFLICT(id) DO UPDATE SET kind=?2, local_port=?3, target=?4, via_host_id=?5, enabled=?6, updated_at=?7",
            params![f.id, f.kind, f.local_port as i64, f.target, f.via_host_id, f.enabled as i64, now()],
        )?;
        Ok(())
    }

    /// 应用远端密钥:同 id 覆盖;同指纹不同 id 视为已存在,跳过
    pub fn upsert_key_raw(&self, meta: &SshKeyMeta, private_key_enc: &[u8]) -> Result<()> {
        let existing = self.list_keys()?;
        if existing.iter().any(|k| k.fingerprint == meta.fingerprint && k.id != meta.id) {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO keys (id, name, algo, fingerprint, public_key, private_key_enc, sync_enabled, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET name=?2, algo=?3, fingerprint=?4, public_key=?5, private_key_enc=?6, sync_enabled=1, updated_at=?8",
            params![meta.id, meta.name, meta.algo, meta.fingerprint, meta.public_key, private_key_enc, meta.created_at, now()],
        )?;
        Ok(())
    }

    pub fn delete_entity_raw(&self, entity: &str, entity_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        match entity {
            "host" => { conn.execute("DELETE FROM hosts WHERE id = ?1", [entity_id])?; }
            "snippet" => { conn.execute("DELETE FROM snippets WHERE id = ?1", [entity_id])?; }
            "forward" => { conn.execute("DELETE FROM forwards WHERE id = ?1", [entity_id])?; }
            "key" => {
                conn.execute("DELETE FROM keys WHERE id = ?1", [entity_id])?;
                conn.execute("UPDATE hosts SET key_id = NULL WHERE key_id = ?1", [entity_id])?;
            }
            "cert" => { conn.execute("DELETE FROM certs WHERE id = ?1", [entity_id])?; }
            // 分组以名字为 entity_id;仅删空分组,避免把本机仍在用的分组删掉
            "group" => {
                conn.execute(
                    "DELETE FROM groups WHERE name = ?1 AND space = 'personal'
                     AND id NOT IN (SELECT DISTINCT group_id FROM hosts)
                     AND (SELECT COUNT(*) FROM groups WHERE space = 'personal') > 1",
                    [entity_id],
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    // ---- known_hosts(TOFU 指纹)----
    pub fn known_host_fingerprint(&self, host_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT fingerprint FROM known_hosts WHERE host_id = ?1",
                [host_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn record_known_host(&self, host_id: &str, fingerprint: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO known_hosts (host_id, fingerprint, first_seen) VALUES (?1, ?2, ?3)
             ON CONFLICT(host_id) DO UPDATE SET fingerprint = ?2, first_seen = ?3",
            params![host_id, fingerprint, now()],
        )?;
        Ok(())
    }

    pub fn forget_known_host(&self, host_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM known_hosts WHERE host_id = ?1", [host_id])?;
        Ok(())
    }

    // ---- recordings ----
    pub fn list_recordings(&self) -> Result<Vec<Recording>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_host, name, duration_ms, started_at, sync_enabled
             FROM recordings ORDER BY started_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Recording {
                    id: r.get(0)?,
                    session_host: r.get(1)?,
                    name: r.get(2)?,
                    duration_ms: r.get::<_, i64>(3)? as u64,
                    started_at: r.get(4)?,
                    sync_enabled: r.get::<_, i64>(5)? != 0,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_recording_path(&self, id: &str) -> Result<String> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("SELECT path FROM recordings WHERE id = ?1", [id], |r| r.get(0))?)
    }

    pub fn insert_recording(&self, session_host: &str, name: &str, path: &str, duration_ms: u64) -> Result<String> {
        let id = uid();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO recordings (id, session_host, name, path, duration_ms, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, session_host, name, path, duration_ms as i64, now()],
        )?;
        Ok(id)
    }

    pub fn set_recording_sync(&self, id: &str, enabled: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE recordings SET sync_enabled = ?2 WHERE id = ?1", params![id, enabled as i64])?;
        Ok(())
    }

    pub fn recording_exists(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("SELECT 1 FROM recordings WHERE id = ?1", [id], |_| Ok(())).optional()?.is_some())
    }

    /// 从云端拉下来的录制:沿用远端 id,标记为已同步
    pub fn insert_recording_with_id(&self, id: &str, session_host: &str, name: &str, path: &str, duration_ms: u64, started_at: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO recordings (id, session_host, name, path, duration_ms, started_at, sync_enabled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)",
            params![id, session_host, name, path, duration_ms as i64, started_at],
        )?;
        Ok(())
    }

    /// (id, path, sync_enabled) —— 同步上传用
    pub fn recording_paths(&self) -> Result<Vec<(String, String, bool)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, path, sync_enabled FROM recordings")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("kite-db-test").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn add_column_is_idempotent_and_keeps_rows() {
        let db = Db::open(scratch("addcol")).unwrap();
        db.upsert_cert(&CertRow {
            id: "c1".into(),
            domains: vec!["a.example.com".into()],
            challenge: "http-01".into(),
            ca: "letsencrypt".into(),
            host_id: "h1".into(),
            deploy_path: "/etc/ssl".into(),
            reload_cmd: "nginx -s reload".into(),
            not_after: 0,
            auto_renew: true,
            state: "active".into(),
            account_key_enc: None,
            cert_pem: None,
            chain_pem: None,
            key_pem_enc: None,
            owner_device_id: "dev-a".into(),
            created_at: "2026-09-20".into(),
        })
        .unwrap();

        // 再跑两次补列:不应报错,不应丢行,不应重置已有值
        let conn = db.conn.lock().unwrap();
        add_column_if_missing(&conn, "certs", "owner_device_id", "TEXT NOT NULL DEFAULT ''").unwrap();
        add_column_if_missing(&conn, "certs", "owner_device_id", "TEXT NOT NULL DEFAULT ''").unwrap();
        drop(conn);

        let row = db.get_cert_full("c1").unwrap();
        assert_eq!(row.owner_device_id, "dev-a", "补列不应覆盖已有归属");
        assert_eq!(db.list_certs().unwrap().len(), 1, "补列不应丢行");
    }

    #[test]
    fn existing_certs_claim_this_device_on_open() {
        let dir = scratch("claim");
        let db = Db::open(dir.clone()).unwrap();
        // 直接写一条归属为空的行,模拟补列后的存量证书
        db.upsert_cert(&CertRow {
            id: "old".into(),
            domains: vec!["old.example.com".into()],
            challenge: "http-01".into(),
            ca: "letsencrypt".into(),
            host_id: "h1".into(),
            deploy_path: "/etc/ssl".into(),
            reload_cmd: "nginx -s reload".into(),
            not_after: 0,
            auto_renew: true,
            state: "active".into(),
            account_key_enc: None,
            cert_pem: None,
            chain_pem: None,
            key_pem_enc: None,
            owner_device_id: "".into(),
            created_at: "2026-09-20".into(),
        })
        .unwrap();
        drop(db);

        let db = Db::open(dir).unwrap();
        let owner = db.get_cert_full("old").unwrap().owner_device_id;
        assert!(!owner.is_empty(), "重开后存量证书应认领本机归属");
        assert_eq!(owner, db.device_id());
    }

    fn sample_cert(id: &str, owner: &str) -> CertRow {
        CertRow {
            id: id.into(),
            domains: vec!["a.example.com".into()],
            challenge: "http-01".into(),
            ca: "letsencrypt".into(),
            host_id: "h1".into(),
            deploy_path: "/etc/ssl".into(),
            reload_cmd: "nginx -s reload".into(),
            not_after: 0,
            auto_renew: true,
            state: "active".into(),
            account_key_enc: Some(b"acct-cipher".to_vec()),
            cert_pem: Some("LEAF".into()),
            chain_pem: Some("CHAIN".into()),
            key_pem_enc: Some(b"key-cipher".to_vec()),
            owner_device_id: owner.into(),
            created_at: "2026-09-20".into(),
        }
    }

    #[test]
    fn cert_writes_go_through_oplog_but_raw_does_not() {
        let db = Db::open(scratch("certoplog")).unwrap();

        db.upsert_cert(&sample_cert("c1", "dev-a")).unwrap();
        let ops = db.oplog_after(0).unwrap();
        let put = ops.iter().find(|o| o.entity == "cert" && o.entity_id == "c1");
        assert!(put.is_some(), "upsert_cert 应写出 cert 的 put 条目");
        assert_eq!(put.unwrap().op, "put");

        let before = db.oplog_after(0).unwrap().len();
        db.upsert_cert_raw(&sample_cert("c2", "dev-b")).unwrap();
        assert_eq!(db.oplog_after(0).unwrap().len(), before, "_raw 不得写 oplog");

        db.delete_cert("c1").unwrap();
        let ops = db.oplog_after(0).unwrap();
        assert!(
            ops.iter().any(|o| o.entity == "cert" && o.entity_id == "c1" && o.op == "del"),
            "delete_cert 应写出墓碑"
        );

        db.delete_entity_raw("cert", "c2").unwrap();
        assert!(db.get_cert_full("c2").is_err(), "delete_entity_raw 应真的删掉证书");
    }

    /// 存量库(此前同步过,oplog_bootstrapped 已是 "1")升级后,证书必须仍被补发一次。
    /// sync_check 的四台设备都是全新 temp dir,测不出这条,这里是唯一防线。
    #[test]
    fn bootstrap_backfills_certs_on_already_bootstrapped_db() {
        let db = Db::open(scratch("certbootstrap")).unwrap();
        // 模拟存量库:早已 bootstrap 过,且已有一条证书(_raw 写入,不产 oplog)
        db.kv_set("oplog_bootstrapped", "1").unwrap();
        db.upsert_cert_raw(&sample_cert("old", "dev-a")).unwrap();
        assert!(db.oplog_after(0).unwrap().is_empty(), "前置条件:此时不应有任何 oplog 条目");

        db.bootstrap_oplog().unwrap();
        let ops = db.oplog_after(0).unwrap();
        assert!(
            ops.iter().any(|o| o.entity == "cert" && o.entity_id == "old" && o.op == "put"),
            "存量库升级后 bootstrap_oplog 应为存量证书补发 put 条目"
        );

        // 第二次调用不得重复补发
        let n = ops.len();
        db.bootstrap_oplog().unwrap();
        assert_eq!(db.oplog_after(0).unwrap().len(), n, "cert bootstrap 只能跑一次");
    }
}

/// #95:按空间区分的本地库迁移。老库(无 space 列、旧主键)打开后数据全在 personal,
/// 游标与版本不丢,重复打开幂等;团队空间的版本 / 游标 / oplog 与个人互不干扰。
#[cfg(test)]
mod space_tests {
    use super::*;
    use std::path::Path;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kite-space-test/{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 造一个升级前的老库:旧表结构 + 一些同步状态
    fn old_db(dir: &Path) {
        let c = Connection::open(dir.join("kite.db")).unwrap();
        c.execute_batch(
            r#"
            CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE groups (id TEXT PRIMARY KEY, name TEXT NOT NULL, sort INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE hosts (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, addr TEXT NOT NULL,
                port INTEGER NOT NULL DEFAULT 22, user TEXT NOT NULL,
                group_id TEXT NOT NULL, tags TEXT NOT NULL DEFAULT '[]',
                key_id TEXT, last_connected_at TEXT, sort INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE snippets (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, command TEXT NOT NULL,
                tags TEXT NOT NULL DEFAULT '[]', use_count INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE oplog (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                entity TEXT NOT NULL, entity_id TEXT NOT NULL,
                op TEXT NOT NULL, payload TEXT,
                lamport INTEGER NOT NULL, created_at TEXT NOT NULL
            );
            CREATE TABLE sync_cursors (device_id TEXT PRIMARY KEY, last_seq INTEGER NOT NULL);
            CREATE TABLE sync_versions (
                entity TEXT NOT NULL, entity_id TEXT NOT NULL,
                lamport INTEGER NOT NULL, device_id TEXT NOT NULL, op TEXT NOT NULL,
                PRIMARY KEY (entity, entity_id)
            );
            INSERT INTO kv VALUES ('device_id', 'dev-me'), ('lamport', '7');
            INSERT INTO groups VALUES ('g1', '生产 PRODUCTION', 0);
            INSERT INTO hosts (id, name, addr, user, group_id, updated_at) VALUES ('h1', 'web', '10.0.0.1', 'root', 'g1', 'x');
            INSERT INTO snippets (id, name, command, updated_at) VALUES ('s1', 'df', 'df -h', 'x');
            INSERT INTO oplog (entity, entity_id, op, payload, lamport, created_at) VALUES ('snippet', 's1', 'put', '{}', 7, 'x');
            INSERT INTO sync_cursors VALUES ('dev-other', 42);
            INSERT INTO sync_versions VALUES ('host', 'h1', 5, 'dev-other', 'put');
            "#,
        )
        .unwrap();
    }

    fn col_values(db: &Db, table: &str) -> Vec<String> {
        let c = db.conn.lock().unwrap();
        let mut st = c.prepare(&format!("SELECT space FROM {table}")).unwrap();
        st.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|v| v.unwrap()).collect()
    }

    #[test]
    fn 老库升级后数据全在个人空间_游标版本不丢() {
        let dir = tmp("upgrade");
        old_db(&dir);
        let db = Db::open(dir.clone()).unwrap();
        for t in ["hosts", "snippets", "groups", "oplog", "sync_cursors", "sync_versions"] {
            let v = col_values(&db, t);
            assert!(!v.is_empty() && v.iter().all(|s| s == "personal"), "{t}: {v:?}");
        }
        assert_eq!(db.cursor_get("dev-other").unwrap(), 42);
        // 老版本 lamport 5 仍在:更旧的远端条目被拒,更新的接受
        assert!(!db.version_accept_remote("host", "h1", 4, "dev-other", "put").unwrap());
        assert!(db.version_accept_remote("host", "h1", 6, "dev-other", "put").unwrap());
        assert_eq!(db.oplog_after(0).unwrap().len(), 1);
        assert_eq!(db.list_hosts().unwrap().len(), 1);
    }

    #[test]
    fn 重复打开幂等() {
        let dir = tmp("idem");
        old_db(&dir);
        drop(Db::open(dir.clone()).unwrap());
        let db = Db::open(dir.clone()).unwrap();
        assert_eq!(db.cursor_get("dev-other").unwrap(), 42);
        assert_eq!(col_values(&db, "sync_versions").len(), 1);
        assert_eq!(col_values(&db, "sync_cursors").len(), 1);
        drop(db);
        // 全新库也能直接打开两次
        let fresh = tmp("idem-fresh");
        drop(Db::open(fresh.clone()).unwrap());
        Db::open(fresh).unwrap();
    }

    #[test]
    fn 团队空间的版本与个人互不干扰() {
        let db = Db::open(tmp("versions")).unwrap();
        assert!(db.version_accept_remote_in("team:t1", "host", "h1", 10, "d", "put").unwrap());
        // 同一 entity_id 在个人空间仍是全新的
        assert!(db.version_accept_remote("host", "h1", 1, "d", "put").unwrap());
        assert!(!db.version_accept_remote_in("team:t1", "host", "h1", 9, "d", "put").unwrap());
        assert!(!db.version_accept_remote("host", "h1", 1, "d", "put").unwrap());
        assert_eq!(db.list_sync_versions().unwrap().len(), 1, "快照只取个人空间");
    }

    #[test]
    fn 团队空间的游标与个人互不干扰() {
        let db = Db::open(tmp("cursors")).unwrap();
        db.cursor_set("dev-a", 5).unwrap();
        db.cursor_set_in("team:t1", "u1/dev-a", 9).unwrap();
        db.cursor_set_in("team:t1", "dev-a", 3).unwrap();
        assert_eq!(db.cursor_get("dev-a").unwrap(), 5);
        assert_eq!(db.cursor_get_in("team:t1", "dev-a").unwrap(), 3);
        assert_eq!(db.cursor_get_in("team:t1", "u1/dev-a").unwrap(), 9);
        assert_eq!(db.cursor_get_in("team:t2", "dev-a").unwrap(), 0);
    }

    #[test]
    fn 个人推送只取个人空间的_oplog() {
        let db = Db::open(tmp("oplog")).unwrap();
        db.oplog_append("snippet", "s1", "put", Some("{}".into())).unwrap();
        db.oplog_append_in("team:t1", "snippet", "s2", "put", Some("{}".into())).unwrap();
        let mine: Vec<String> = db.oplog_after(0).unwrap().into_iter().map(|r| r.entity_id).collect();
        assert_eq!(mine, vec!["s1"]);
        let team: Vec<String> = db.oplog_after_in("team:t1", 0).unwrap().into_iter().map(|r| r.entity_id).collect();
        assert_eq!(team, vec!["s2"]);
        // 团队条目的版本记在团队空间
        assert!(!db.version_accept_remote_in("team:t1", "snippet", "s2", 1, "zz", "put").unwrap());
        assert!(db.version_accept_remote("snippet", "s2", 1, "zz", "put").unwrap());
    }

    #[test]
    fn 按名找分组只在个人空间里找() {
        let db = Db::open(tmp("groups")).unwrap();
        {
            let c = db.conn.lock().unwrap();
            c.execute("INSERT INTO groups (id, name, sort, space) VALUES ('tg', '团队组', 9, 'team:t1')", []).unwrap();
        }
        let id = db.group_by_name_or_create("团队组").unwrap();
        assert_ne!(id, "tg", "团队的同名分组不是个人分组");
        assert_eq!(db.group_by_name_or_create("团队组").unwrap(), id);
    }
}
