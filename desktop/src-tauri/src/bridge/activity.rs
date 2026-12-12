//! 本机桥活动日志 `bridge_activity`:读屏、拒绝读屏(后续加执行命令)。
//!
//! 只留最近 [`KEEP`] 条;**不存屏幕或命令输出**(会带秘密);**不进云同步**。

use rusqlite::params;
use serde::Serialize;

use crate::db::Db;
use crate::error::Result;

pub const KEEP: usize = 200;

pub const ACT_SCREEN_READ: &str = "screen_read";
pub const ACT_SCREEN_DENIED: &str = "screen_denied";
/// 外部工具按只读白名单自动执行了一条命令(详情:命令原文与退出码,不含输出)
pub const ACT_COMMAND_RUN: &str = "command_run";
pub const ACT_COMMAND_APPROVED: &str = "command_approved";
pub const ACT_COMMAND_DENIED: &str = "command_denied";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Activity {
    pub id: i64,
    pub at: String,
    pub client_id: String,
    pub client_name: String,
    pub session_id: String,
    pub host_name: String,
    pub action: String,
    pub detail: String,
}

/// 一条日志的内容(id 与时间由 [`log`] 填)
pub struct Entry<'a> {
    pub client_id: &'a str,
    pub client_name: &'a str,
    pub session_id: &'a str,
    pub host_name: &'a str,
    pub action: &'a str,
    pub detail: &'a str,
}

pub fn log(db: &Db, e: &Entry) -> Result<()> {
    let conn = db.conn.lock().unwrap();
    conn.execute(
        "INSERT INTO bridge_activity (at, client_id, client_name, session_id, host_name, action, detail)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![chrono::Utc::now().to_rfc3339(), e.client_id, e.client_name, e.session_id, e.host_name, e.action, e.detail],
    )?;
    conn.execute(
        "DELETE FROM bridge_activity WHERE id NOT IN (SELECT id FROM bridge_activity ORDER BY id DESC LIMIT ?1)",
        [KEEP as i64],
    )?;
    Ok(())
}

/// 最新的在前
pub fn list(db: &Db) -> Result<Vec<Activity>> {
    let conn = db.conn.lock().unwrap();
    let mut stmt = conn.prepare(
        "SELECT id, at, client_id, client_name, session_id, host_name, action, detail
         FROM bridge_activity ORDER BY id DESC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Activity {
                id: r.get(0)?,
                at: r.get(1)?,
                client_id: r.get(2)?,
                client_name: r.get(3)?,
                session_id: r.get(4)?,
                host_name: r.get(5)?,
                action: r.get(6)?,
                detail: r.get(7)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;

    fn e<'a>(action: &'a str, detail: &'a str) -> Entry<'a> {
        Entry { client_id: "c1", client_name: "Claude Code", session_id: "s1", host_name: "web", action, detail }
    }

    #[test]
    fn 记录后按时间倒序列出() {
        let db = Db::open(temp_dir("bridge-activity")).unwrap();
        log(&db, &e(ACT_SCREEN_READ, "可见区")).unwrap();
        log(&db, &e(ACT_SCREEN_DENIED, "")).unwrap();
        let l = list(&db).unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].action.as_str(), l[1].action.as_str()), (ACT_SCREEN_DENIED, ACT_SCREEN_READ));
        assert_eq!(
            (l[1].client_id.as_str(), l[1].client_name.as_str(), l[1].session_id.as_str(), l[1].host_name.as_str(), l[1].detail.as_str()),
            ("c1", "Claude Code", "s1", "web", "可见区")
        );
        assert!(chrono::DateTime::parse_from_rfc3339(&l[0].at).is_ok(), "{}", l[0].at);
    }

    #[test]
    fn 只保留最近_200_条() {
        let db = Db::open(temp_dir("bridge-activity")).unwrap();
        for i in 0..KEEP + 5 {
            log(&db, &e(ACT_SCREEN_READ, &i.to_string())).unwrap();
        }
        let l = list(&db).unwrap();
        assert_eq!(l.len(), KEEP);
        assert_eq!(l[0].detail, (KEEP + 4).to_string());
        assert_eq!(l[KEEP - 1].detail, "5", "最早的 5 条被删掉");
    }
}
