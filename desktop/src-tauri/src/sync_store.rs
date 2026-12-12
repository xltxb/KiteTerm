//! 同步存储抽象(#94)。
//!
//! `sync_space` 只用到对象存储的五个操作:读、写(可带条件)、列举、删除。抽成 `ObjectStore`
//! 之后,S3 是一个实现,`MemStore`(内存 + 自增 etag)是另一个,多设备 / 多成员的同步逻辑
//! 就能在 `cargo test --lib` 里跑,不需要 MinIO 和平台。

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// 写入条件
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutCond {
    None,
    /// 仅当当前 etag 等于给定值时写入(乐观锁)
    IfMatch(String),
    /// 仅当对象不存在时写入(首建)
    IfNoneMatch,
}

#[derive(Debug)]
pub enum StoreError {
    /// 条件不满足(S3 的 412 / 409):并发写冲突
    Precondition,
    /// 存储不支持条件写(S3 的 501 / 400)
    Unsupported,
    Other(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Precondition => f.write_str("条件写冲突"),
            StoreError::Unsupported => f.write_str("存储不支持条件写"),
            StoreError::Other(m) => f.write_str(m),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ObjectMeta {
    pub key: String,
    /// RFC 3339
    pub last_modified: String,
}

pub trait ObjectStore: Send + Sync {
    /// 不存在返回 `Ok(None)`;存在返回内容与 etag
    fn get(&self, key: &str)
        -> impl Future<Output = Result<Option<(Vec<u8>, Option<String>)>, StoreError>> + Send;
    fn put(&self, key: &str, data: Vec<u8>, cond: PutCond)
        -> impl Future<Output = Result<(), StoreError>> + Send;
    fn list(&self, prefix: &str) -> impl Future<Output = Result<Vec<ObjectMeta>, StoreError>> + Send;
    fn delete(&self, key: &str) -> impl Future<Output = Result<(), StoreError>> + Send;
}

// ---------------------------------------------------------------- S3

/// S3 实现。注意 rust-s3 以 `default-features = false` 引入,没有 `fail-on-err`:
/// 非 2xx 响应**不会**变成 Err,这里必须自己看状态码 —— 否则 403 / 412 会被当成写入成功。
pub struct S3Store(pub Box<s3::Bucket>);

fn s3_err(e: s3::error::S3Error) -> StoreError {
    match e {
        s3::error::S3Error::HttpFailWithBody(code, body) => status_err(code, &body, true),
        other => StoreError::Other(other.to_string()),
    }
}

/// 状态码 → 错误。`conditional` 为假时 400 / 501 不解读为「不支持条件写」。
pub(crate) fn status_err(code: u16, body: &str, conditional: bool) -> StoreError {
    match code {
        412 | 409 if conditional => StoreError::Precondition,
        501 | 400 if conditional => StoreError::Unsupported,
        _ => {
            let body: String = body.chars().take(200).collect();
            StoreError::Other(format!("HTTP {code} {body}"))
        }
    }
}

impl ObjectStore for S3Store {
    async fn get(&self, key: &str) -> Result<Option<(Vec<u8>, Option<String>)>, StoreError> {
        let resp = match self.0.get_object(key).await {
            Ok(r) => r,
            Err(s3::error::S3Error::HttpFailWithBody(404, _)) => return Ok(None),
            Err(e) => return Err(s3_err(e)),
        };
        match resp.status_code() {
            200 => {
                let etag = resp.headers().get("etag").cloned();
                Ok(Some((resp.bytes().to_vec(), etag)))
            }
            404 => Ok(None),
            code => Err(status_err(code, &String::from_utf8_lossy(resp.bytes()), false)),
        }
    }

    async fn put(&self, key: &str, data: Vec<u8>, cond: PutCond) -> Result<(), StoreError> {
        let conditional = cond != PutCond::None;
        let resp = if conditional {
            let mut headers = http::HeaderMap::new();
            match &cond {
                PutCond::IfMatch(tag) => {
                    let v = tag.parse().map_err(|_| StoreError::Other("etag 非法".into()))?;
                    headers.insert(http::header::IF_MATCH, v);
                }
                PutCond::IfNoneMatch => {
                    headers.insert(http::header::IF_NONE_MATCH, http::HeaderValue::from_static("*"));
                }
                PutCond::None => {}
            }
            let b = self
                .0
                .with_extra_headers(headers)
                .map_err(|e| StoreError::Other(format!("构造条件写失败: {e}")))?;
            b.put_object(key, &data).await
        } else {
            self.0.put_object(key, &data).await
        };
        let resp = resp.map_err(s3_err)?;
        match resp.status_code() {
            200..=299 => Ok(()),
            code => Err(status_err(code, &String::from_utf8_lossy(resp.bytes()), conditional)),
        }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>, StoreError> {
        let pages = self.0.list(prefix.to_string(), None).await.map_err(s3_err)?;
        Ok(pages
            .into_iter()
            .flat_map(|p| p.contents)
            .map(|o| ObjectMeta { key: o.key, last_modified: o.last_modified })
            .collect())
    }

    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        let resp = self.0.delete_object(key).await.map_err(s3_err)?;
        match resp.status_code() {
            200..=299 | 404 => Ok(()),
            code => Err(status_err(code, &String::from_utf8_lossy(resp.bytes()), false)),
        }
    }
}

// ---------------------------------------------------------------- 内存实现

struct Obj {
    data: Vec<u8>,
    etag: String,
    last_modified: String,
}

/// 测试用内存存储:自增 etag,可模拟「不支持条件写」与「下一次条件写冲突」。
#[derive(Default)]
pub struct MemStore {
    objs: Mutex<BTreeMap<String, Obj>>,
    seq: AtomicU64,
    cond_unsupported: AtomicBool,
    fail_next_cond: AtomicBool,
}

#[allow(dead_code)]
impl MemStore {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_conditional_unsupported(&self, on: bool) {
        self.cond_unsupported.store(on, Ordering::SeqCst);
    }
    /// 下一次条件写返回冲突(模拟别的设备在读与写之间抢先写入)
    pub fn fail_next_conditional_put(&self) {
        self.fail_next_cond.store(true, Ordering::SeqCst);
    }
    pub fn keys(&self) -> Vec<String> {
        self.objs.lock().unwrap().keys().cloned().collect()
    }
    pub fn raw(&self, key: &str) -> Option<Vec<u8>> {
        self.objs.lock().unwrap().get(key).map(|o| o.data.clone())
    }
}

impl ObjectStore for MemStore {
    async fn get(&self, key: &str) -> Result<Option<(Vec<u8>, Option<String>)>, StoreError> {
        Ok(self.objs.lock().unwrap().get(key).map(|o| (o.data.clone(), Some(o.etag.clone()))))
    }

    async fn put(&self, key: &str, data: Vec<u8>, cond: PutCond) -> Result<(), StoreError> {
        let mut objs = self.objs.lock().unwrap();
        if cond != PutCond::None {
            if self.cond_unsupported.load(Ordering::SeqCst) {
                return Err(StoreError::Unsupported);
            }
            if self.fail_next_cond.swap(false, Ordering::SeqCst) {
                return Err(StoreError::Precondition);
            }
            let ok = match (&cond, objs.get(key)) {
                (PutCond::IfNoneMatch, cur) => cur.is_none(),
                (PutCond::IfMatch(tag), Some(cur)) => &cur.etag == tag,
                (PutCond::IfMatch(_), None) => false,
                (PutCond::None, _) => true,
            };
            if !ok {
                return Err(StoreError::Precondition);
            }
        }
        let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        objs.insert(
            key.to_string(),
            Obj { data, etag: format!("\"{n}\""), last_modified: chrono::Utc::now().to_rfc3339() },
        );
        Ok(())
    }

    async fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>, StoreError> {
        Ok(self
            .objs
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, o)| ObjectMeta { key: k.clone(), last_modified: o.last_modified.clone() })
            .collect())
    }

    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        self.objs.lock().unwrap().remove(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 状态码映射() {
        assert!(matches!(status_err(412, "", true), StoreError::Precondition));
        assert!(matches!(status_err(409, "", true), StoreError::Precondition));
        assert!(matches!(status_err(501, "", true), StoreError::Unsupported));
        assert!(matches!(status_err(400, "", true), StoreError::Unsupported));
        // 非条件写的 400 / 412 是普通错误,403 永远是普通错误
        assert!(matches!(status_err(400, "", false), StoreError::Other(_)));
        assert!(matches!(status_err(412, "", false), StoreError::Other(_)));
        match status_err(403, "AccessDenied", true) {
            StoreError::Other(m) => assert!(m.contains("403") && m.contains("AccessDenied")),
            e => panic!("{e:?}"),
        }
    }
}

/// S3Store 对真实 HTTP 状态码的解读:用一个只会回固定状态码的本地 HTTP 服务。
#[cfg(test)]
mod s3_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// 起一个本地服务:每个请求都回 `status`,body 为 `body`,带 etag。返回端点 URL。
    async fn fake_s3(status: u16, body: &'static str) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    // 读完请求头和 Content-Length 指定的 body
                    loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 { return; }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                            let len = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                                .unwrap_or(0);
                            while buf.len() < pos + 4 + len {
                                let n = sock.read(&mut tmp).await.unwrap_or(0);
                                if n == 0 { break; }
                                buf.extend_from_slice(&tmp[..n]);
                            }
                            break;
                        }
                    }
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nETag: \"e1\"\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn store(endpoint: String) -> S3Store {
        let region = s3::Region::Custom { region: "us-east-1".into(), endpoint };
        let creds = s3::creds::Credentials::new(Some("ak"), Some("sk"), None, None, None).unwrap();
        S3Store(s3::Bucket::new("b", region, creds).unwrap().with_path_style())
    }

    #[tokio::test]
    async fn put_返回403时报错而不是当成功() {
        let s = store(fake_s3(403, "<Error><Code>AccessDenied</Code></Error>").await);
        match s.put("k", b"x".to_vec(), PutCond::None).await {
            Err(StoreError::Other(m)) => assert!(m.contains("403"), "{m}"),
            r => panic!("403 必须报错:{r:?}"),
        }
    }

    #[tokio::test]
    async fn 条件写返回412为冲突_501为不支持() {
        let s = store(fake_s3(412, "").await);
        assert!(matches!(s.put("k", b"x".to_vec(), PutCond::IfNoneMatch).await, Err(StoreError::Precondition)));
        let s = store(fake_s3(501, "").await);
        assert!(matches!(s.put("k", b"x".to_vec(), PutCond::IfMatch("\"e0\"".into())).await, Err(StoreError::Unsupported)));
    }

    #[tokio::test]
    async fn put_成功() {
        let s = store(fake_s3(200, "").await);
        s.put("k", b"x".to_vec(), PutCond::None).await.unwrap();
    }

    #[tokio::test]
    async fn get_404为不存在_200带etag_500报错() {
        let s = store(fake_s3(404, "<Error/>").await);
        assert!(s.get("k").await.unwrap().is_none());
        let s = store(fake_s3(200, "hello").await);
        let (b, etag) = s.get("k").await.unwrap().unwrap();
        assert_eq!(b, b"hello");
        assert_eq!(etag.as_deref(), Some("\"e1\""));
        let s = store(fake_s3(500, "boom").await);
        assert!(matches!(s.get("k").await, Err(StoreError::Other(_))));
    }

    #[tokio::test]
    async fn delete_404视为成功_403报错() {
        store(fake_s3(404, "").await).delete("k").await.unwrap();
        store(fake_s3(204, "").await).delete("k").await.unwrap();
        assert!(store(fake_s3(403, "").await).delete("k").await.is_err());
    }
}
