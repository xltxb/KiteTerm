//! 已配对客户端表 `bridge_clients`。只存令牌哈希;**不进云同步**(令牌只对这台机器有意义)。

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::db::Db;
use crate::error::Result;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BridgeClient {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

pub fn insert(db: &Db, name: &str, token_hash: &str) -> Result<BridgeClient> {
    let c = BridgeClient {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        last_used_at: None,
    };
    let conn = db.conn.lock().unwrap();
    conn.execute(
        "INSERT INTO bridge_clients (id, name, token_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![c.id, c.name, token_hash, c.created_at],
    )?;
    Ok(c)
}

/// 按令牌哈希找未撤销的客户端
pub fn find_active(db: &Db, token_hash: &str) -> Result<Option<BridgeClient>> {
    let conn = db.conn.lock().unwrap();
    Ok(conn
        .query_row(
            "SELECT id, name, created_at, last_used_at FROM bridge_clients
             WHERE token_hash = ?1 AND revoked_at IS NULL",
            [token_hash],
            row,
        )
        .optional()?)
}

pub fn touch(db: &Db, id: &str) -> Result<()> {
    let conn = db.conn.lock().unwrap();
    conn.execute(
        "UPDATE bridge_clients SET last_used_at = ?2 WHERE id = ?1",
        params![id, chrono::Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<BridgeClient> {
    Ok(BridgeClient { id: r.get(0)?, name: r.get(1)?, created_at: r.get(2)?, last_used_at: r.get(3)? })
}

/// 未撤销的客户端,按配对时间排序
pub fn list(db: &Db) -> Result<Vec<BridgeClient>> {
    let conn = db.conn.lock().unwrap();
    let mut stmt = conn.prepare(
        "SELECT id, name, created_at, last_used_at FROM bridge_clients
         WHERE revoked_at IS NULL ORDER BY created_at, rowid",
    )?;
    let rows = stmt.query_map([], row)?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// 撤销;返回是否确有一条未撤销记录被撤销
pub fn revoke(db: &Db, id: &str) -> Result<bool> {
    let conn = db.conn.lock().unwrap();
    let n = conn.execute(
        "UPDATE bridge_clients SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
        params![id, chrono::Utc::now().to_rfc3339()],
    )?;
    Ok(n > 0)
}

/// 撤销全部,返回被撤销的 id
pub fn revoke_all(db: &Db) -> Result<Vec<String>> {
    let ids: Vec<String> = list(db)?.into_iter().map(|c| c.id).collect();
    for id in &ids {
        revoke(db, id)?;
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;

    fn db() -> Db {
        Db::open(temp_dir("bridge-store")).unwrap()
    }

    #[test]
    fn 插入后能按哈希找到_未知哈希找不到() {
        let db = db();
        let c = insert(&db, "Claude Code", "h1").unwrap();
        assert_eq!(c.name, "Claude Code");
        assert!(c.last_used_at.is_none());
        assert_eq!(find_active(&db, "h1").unwrap().unwrap().id, c.id);
        assert!(find_active(&db, "h2").unwrap().is_none());
    }

    #[test]
    fn 撤销后找不到也不在列表里() {
        let db = db();
        let a = insert(&db, "a", "ha").unwrap();
        let b = insert(&db, "b", "hb").unwrap();
        assert!(revoke(&db, &a.id).unwrap());
        assert!(!revoke(&db, &a.id).unwrap(), "重复撤销返回 false");
        assert!(find_active(&db, "ha").unwrap().is_none());
        let ids: Vec<_> = list(&db).unwrap().into_iter().map(|c| c.id).collect();
        assert_eq!(ids, vec![b.id.clone()]);
        assert_eq!(revoke_all(&db).unwrap(), vec![b.id]);
        assert!(list(&db).unwrap().is_empty());
        assert!(revoke_all(&db).unwrap().is_empty());
    }

    #[test]
    fn touch_记录最后使用时间() {
        let db = db();
        let a = insert(&db, "a", "ha").unwrap();
        touch(&db, &a.id).unwrap();
        assert!(find_active(&db, "ha").unwrap().unwrap().last_used_at.is_some());
    }

    #[test]
    fn 表不在同步范围内() {
        // sync.rs 只同步列出的实体;确保没人把 bridge_clients 加进去
        let src = include_str!("../sync.rs");
        assert!(!src.contains("bridge_clients"));
    }
}
