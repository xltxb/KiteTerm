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

/// 借用也是存储:同一个存储可以交给需要按值持有的调用方
impl<T: ObjectStore> ObjectStore for &T {
    fn get(&self, key: &str)
        -> impl Future<Output = Result<Option<(Vec<u8>, Option<String>)>, StoreError>> + Send {
        (**self).get(key)
    }
    fn put(&self, key: &str, data: Vec<u8>, cond: PutCond)
        -> impl Future<Output = Result<(), StoreError>> + Send {
        (**self).put(key, data, cond)
    }
    fn list(&self, prefix: &str) -> impl Future<Output = Result<Vec<ObjectMeta>, StoreError>> + Send {
        (**self).list(prefix)
    }
    fn delete(&self, key: &str) -> impl Future<Output = Result<(), StoreError>> + Send {
        (**self).delete(key)
    }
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

// ---------------------------------------------------------------- 预签名 + reqwest

/// 预签名 URL 的有效期:只用于马上发出的这一个请求
const PRESIGN_SECS: u32 = 300;

/// 另一种 S3 实现(#107):rust-s3 只在本地生成 SigV4 预签名 URL(不联网),请求由 reqwest 发出。
///
/// 为什么需要:rust-s3 的 tokio 后端用 `rustls-native-certs` 读系统证书库建根证书,iOS / Android
/// 上读出来是空的,所有 S3 请求 TLS 握手失败。reqwest 的 `rustls-tls` 用编进二进制的
/// webpki 根证书,不依赖系统证书库。条件头(If-Match / If-None-Match)不进签名,S3 照样认。
pub struct PresignedS3Store {
    bucket: Box<s3::Bucket>,
    http: reqwest::Client,
}

impl PresignedS3Store {
    pub fn new(bucket: Box<s3::Bucket>) -> Result<Self, StoreError> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| StoreError::Other(format!("HTTP 客户端初始化失败: {e}")))?;
        Ok(Self { bucket, http })
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<(u16, reqwest::header::HeaderMap, Vec<u8>), StoreError> {
        let resp = req.send().await.map_err(|e| StoreError::Other(format!("请求失败: {e}")))?;
        let code = resp.status().as_u16();
        let headers = resp.headers().clone();
        let body = resp.bytes().await.map_err(|e| StoreError::Other(format!("读取响应失败: {e}")))?;
        Ok((code, headers, body.to_vec()))
    }
}

fn presign_err(e: s3::error::S3Error) -> StoreError {
    StoreError::Other(format!("预签名失败: {e}"))
}

impl ObjectStore for PresignedS3Store {
    async fn get(&self, key: &str) -> Result<Option<(Vec<u8>, Option<String>)>, StoreError> {
        let url = self.bucket.presign_get(key, PRESIGN_SECS, None).await.map_err(presign_err)?;
        let (code, headers, body) = self.send(self.http.get(url)).await?;
        match code {
            200 => {
                let etag = headers.get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(String::from);
                Ok(Some((body, etag)))
            }
            404 => Ok(None),
            c => Err(status_err(c, &String::from_utf8_lossy(&body), false)),
        }
    }

    async fn put(&self, key: &str, data: Vec<u8>, cond: PutCond) -> Result<(), StoreError> {
        let url = self.bucket.presign_put(key, PRESIGN_SECS, None, None).await.map_err(presign_err)?;
        let mut req = self.http.put(url).body(data);
        match &cond {
            PutCond::IfMatch(tag) => req = req.header(reqwest::header::IF_MATCH, tag.as_str()),
            PutCond::IfNoneMatch => req = req.header(reqwest::header::IF_NONE_MATCH, "*"),
            PutCond::None => {}
        }
        let (code, _, body) = self.send(req).await?;
        match code {
            200..=299 => Ok(()),
            c => Err(status_err(c, &String::from_utf8_lossy(&body), cond != PutCond::None)),
        }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>, StoreError> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut q = std::collections::HashMap::new();
            q.insert("list-type".to_string(), "2".to_string());
            q.insert("prefix".to_string(), prefix.to_string());
            if let Some(t) = &token {
                q.insert("continuation-token".to_string(), t.clone());
            }
            let url = self.bucket.presign_get("/", PRESIGN_SECS, Some(q)).await.map_err(presign_err)?;
            let (code, _, body) = self.send(self.http.get(url)).await?;
            if code != 200 {
                return Err(status_err(code, &String::from_utf8_lossy(&body), false));
            }
            let page: s3::serde_types::ListBucketResult =
                quick_xml::de::from_str(&String::from_utf8_lossy(&body))
                    .map_err(|e| StoreError::Other(format!("列举结果解析失败: {e}")))?;
            out.extend(page.contents.into_iter().map(|o| ObjectMeta { key: o.key, last_modified: o.last_modified }));
            match (page.is_truncated, page.next_continuation_token) {
                (true, Some(t)) => token = Some(t),
                _ => return Ok(out),
            }
        }
    }

    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        let url = self.bucket.presign_delete(key, PRESIGN_SECS).await.map_err(presign_err)?;
        let (code, _, body) = self.send(self.http.delete(url)).await?;
        match code {
            200..=299 | 404 => Ok(()),
            c => Err(status_err(c, &String::from_utf8_lossy(&body), false)),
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
    /// 绕过条件直接放入一个对象(测试里模拟别的设备的写入)
    pub fn insert_raw(&self, key: &str, data: Vec<u8>) {
        let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.objs.lock().unwrap().insert(
            key.to_string(),
            Obj { data, etag: format!("\"{n}\""), last_modified: chrono::Utc::now().to_rfc3339() },
        );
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

/// #107:预签名 + reqwest 的 S3 实现。用一个记录请求、按路由回包的本地 HTTP 服务验证。
#[cfg(test)]
mod presigned_tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Debug, Clone)]
    struct Req {
        method: String,
        path: String,
        query: HashMap<String, String>,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    type Handler = Arc<dyn Fn(&Req) -> (u16, Vec<(String, String)>, String) + Send + Sync>;

    fn pct_decode(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(if b[i] == b'+' { b' ' } else { b[i] });
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }

    async fn serve(h: Handler) -> (String, Arc<StdMutex<Vec<Req>>>) {
        let log = Arc::new(StdMutex::new(Vec::new()));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let log2 = log.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else { return };
                let (h, log) = (h.clone(), log2.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 8192];
                    let (head, body) = loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 { return; }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                            let len = head.lines().find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().unwrap_or(0))
                            }).unwrap_or(0);
                            while buf.len() < pos + 4 + len {
                                let n = sock.read(&mut tmp).await.unwrap_or(0);
                                if n == 0 { break; }
                                buf.extend_from_slice(&tmp[..n]);
                            }
                            break (head, buf[pos + 4..].to_vec());
                        }
                    };
                    let mut lines = head.lines();
                    let first: Vec<&str> = lines.next().unwrap().split(' ').collect();
                    let (path, qs) = first[1].split_once('?').unwrap_or((first[1], ""));
                    let query = qs.split('&').filter(|p| !p.is_empty()).map(|p| {
                        let (k, v) = p.split_once('=').unwrap_or((p, ""));
                        (pct_decode(k), pct_decode(v))
                    }).collect();
                    let headers = lines.filter_map(|l| l.split_once(':'))
                        .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string())).collect();
                    let req = Req { method: first[0].into(), path: pct_decode(path), query, headers, body };
                    let (status, hs, body) = h(&req);
                    log.lock().unwrap().push(req);
                    let mut resp = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
                    for (k, v) in hs { resp.push_str(&format!("{k}: {v}\r\n")); }
                    resp.push_str("\r\n");
                    resp.push_str(&body);
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), log)
    }

    fn store(endpoint: &str, token: Option<&str>) -> PresignedS3Store {
        let region = s3::Region::Custom { region: "us-east-1".into(), endpoint: endpoint.into() };
        let creds = s3::creds::Credentials::new(Some("AKID"), Some("SECRET"), token, token, None).unwrap();
        PresignedS3Store::new(s3::Bucket::new("bkt", region, creds).unwrap().with_path_style()).unwrap()
    }

    fn signed(r: &Req) {
        assert!(r.query.contains_key("X-Amz-Signature"), "缺签名:{r:?}");
        assert!(r.query.get("X-Amz-Credential").is_some_and(|c| c.starts_with("AKID/")), "{r:?}");
    }

    #[tokio::test]
    async fn put_带签名_带条件头_发出原始内容() {
        let (ep, log) = serve(Arc::new(|_| (200, vec![], String::new()))).await;
        let s = store(&ep, None);
        s.put("users/u1/oplog/d/0000000001.bin", b"\x00cipher".to_vec(), PutCond::IfMatch("\"e7\"".into())).await.unwrap();
        s.put("users/u1/manifest.json", b"m".to_vec(), PutCond::IfNoneMatch).await.unwrap();
        s.put("users/u1/x", b"y".to_vec(), PutCond::None).await.unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log[0].method, "PUT");
        assert_eq!(log[0].path, "/bkt/users/u1/oplog/d/0000000001.bin");
        assert_eq!(log[0].body, b"\x00cipher");
        assert_eq!(log[0].headers.get("if-match").map(String::as_str), Some("\"e7\""));
        assert_eq!(log[1].headers.get("if-none-match").map(String::as_str), Some("*"));
        assert!(!log[2].headers.contains_key("if-match") && !log[2].headers.contains_key("if-none-match"));
        for r in log.iter() { signed(r); }
    }

    #[tokio::test]
    async fn put_状态码解读() {
        for (code, cond, want) in [
            (412u16, PutCond::IfNoneMatch, "pre"),
            (501, PutCond::IfMatch("\"a\"".into()), "unsup"),
            (403, PutCond::None, "other"),
            (400, PutCond::None, "other"),
        ] {
            let (ep, _) = serve(Arc::new(move |_| (code, vec![], "<Error/>".into()))).await;
            let r = store(&ep, None).put("k", b"x".to_vec(), cond).await;
            match (want, r) {
                ("pre", Err(StoreError::Precondition)) | ("unsup", Err(StoreError::Unsupported)) | ("other", Err(StoreError::Other(_))) => {}
                (w, r) => panic!("{code}: 期望 {w},得到 {r:?}"),
            }
        }
    }

    #[tokio::test]
    async fn get_200带etag_404为不存在_500报错() {
        let (ep, log) = serve(Arc::new(|r: &Req| match r.path.as_str() {
            "/bkt/a" => (200, vec![("ETag".into(), "\"e1\"".into())], "hello".into()),
            "/bkt/missing" => (404, vec![], "<Error/>".into()),
            _ => (500, vec![], "boom".into()),
        })).await;
        let s = store(&ep, None);
        let (b, etag) = s.get("a").await.unwrap().unwrap();
        assert_eq!((b.as_slice(), etag.as_deref()), (&b"hello"[..], Some("\"e1\"")));
        assert!(s.get("missing").await.unwrap().is_none());
        assert!(matches!(s.get("other").await, Err(StoreError::Other(_))));
        let log = log.lock().unwrap();
        assert_eq!(log[0].method, "GET");
        signed(&log[0]);
    }

    #[tokio::test]
    async fn list_翻页并带前缀() {
        let (ep, log) = serve(Arc::new(|r: &Req| {
            let page2 = r.query.get("continuation-token").map(String::as_str) == Some("tok/2");
            let body = if page2 {
                r#"<?xml version="1.0"?><ListBucketResult><Name>bkt</Name><IsTruncated>false</IsTruncated>
                <Contents><Key>users/u1/oplog/b/2.bin</Key><LastModified>2026-12-01T00:00:02.000Z</LastModified><Size>3</Size></Contents>
                </ListBucketResult>"#
            } else {
                r#"<?xml version="1.0"?><ListBucketResult><Name>bkt</Name><IsTruncated>true</IsTruncated>
                <NextContinuationToken>tok/2</NextContinuationToken>
                <Contents><Key>users/u1/oplog/a/1.bin</Key><LastModified>2026-12-01T00:00:01.000Z</LastModified><Size>3</Size></Contents>
                </ListBucketResult>"#
            };
            (200, vec![], body.into())
        })).await;
        let got = store(&ep, None).list("users/u1/oplog/").await.unwrap();
        let keys: Vec<_> = got.iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, vec!["users/u1/oplog/a/1.bin", "users/u1/oplog/b/2.bin"]);
        assert_eq!(got[0].last_modified, "2026-12-01T00:00:01.000Z");
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2);
        for r in log.iter() {
            assert_eq!(r.method, "GET");
            assert_eq!(r.path, "/bkt/");
            assert_eq!(r.query.get("list-type").map(String::as_str), Some("2"));
            assert_eq!(r.query.get("prefix").map(String::as_str), Some("users/u1/oplog/"));
            signed(r);
        }
        assert!(!log[0].query.contains_key("continuation-token"));
    }

    #[tokio::test]
    async fn list_非200报错() {
        let (ep, _) = serve(Arc::new(|_| (403, vec![], "<Error/>".into()))).await;
        match store(&ep, None).list("p/").await {
            Err(StoreError::Other(m)) => assert!(m.contains("403"), "应报出状态码而不是解析错误:{m}"),
            r => panic!("{r:?}"),
        }
    }

    #[tokio::test]
    async fn delete_用_delete_方法且404算成功() {
        let (ep, log) = serve(Arc::new(|r: &Req| if r.path == "/bkt/gone" { (404, vec![], String::new()) } else { (204, vec![], String::new()) })).await;
        let s = store(&ep, None);
        s.delete("k").await.unwrap();
        s.delete("gone").await.unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log[0].method, "DELETE");
        assert_eq!(log[0].path, "/bkt/k");
        signed(&log[0]);
        let (ep, _) = serve(Arc::new(|_| (403, vec![], String::new()))).await;
        assert!(store(&ep, None).delete("k").await.is_err());
    }

    #[tokio::test]
    async fn 临时凭据带上_session_token() {
        let (ep, log) = serve(Arc::new(|_| (200, vec![], String::new()))).await;
        store(&ep, Some("STS-TOKEN")).put("k", b"x".to_vec(), PutCond::None).await.unwrap();
        assert_eq!(log.lock().unwrap()[0].query.get("X-Amz-Security-Token").map(String::as_str), Some("STS-TOKEN"));
    }
}
