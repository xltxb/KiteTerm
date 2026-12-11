//! 换行分隔的 JSON 分帧。每帧一行 JSON;单帧超过上限即报错(对端可能是恶意进程,不能无限缓冲)。

use std::io;

use serde::{de::DeserializeOwned, Serialize};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

/// 单帧上限。读屏结果最大的一帧也远小于此。
pub const MAX_FRAME: usize = 4 * 1024 * 1024;

/// 写一帧(序列化 + `\n` + flush)
pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
    let mut line = serde_json::to_vec(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    line.push(b'\n');
    w.write_all(&line).await?;
    w.flush().await
}

/// 读一帧。对端正常关闭返回 `Ok(None)`;超长、非 UTF-8、JSON 不合法都是 `InvalidData`。
pub async fn read_frame<R: AsyncBufRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
    max: usize,
) -> io::Result<Option<T>> {
    let mut buf = Vec::new();
    loop {
        let avail = r.fill_buf().await?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "帧不完整:对端在换行前断开"));
        }
        let (take, done) = match avail.iter().position(|&c| c == b'\n') {
            Some(i) => (i, true),
            None => (avail.len(), false),
        };
        if buf.len() + take > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "帧过长"));
        }
        buf.extend_from_slice(&avail[..take]);
        r.consume(if done { take + 1 } else { take });
        if done {
            break;
        }
    }
    serde_json::from_slice(&buf)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::Request;
    use serde_json::json;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn 写入再读出是同一条消息() {
        let mut buf = Vec::new();
        let a = Request::new(1, "hello", json!({"token": "t"}));
        let b = Request::new(2, "ping", json!(null));
        write_frame(&mut buf, &a).await.unwrap();
        write_frame(&mut buf, &b).await.unwrap();
        assert_eq!(buf.iter().filter(|&&c| c == b'\n').count(), 2, "每条消息一行");
        let mut r = BufReader::new(&buf[..]);
        assert_eq!(read_frame::<_, Request>(&mut r, MAX_FRAME).await.unwrap(), Some(a));
        assert_eq!(read_frame::<_, Request>(&mut r, MAX_FRAME).await.unwrap(), Some(b));
        assert_eq!(read_frame::<_, Request>(&mut r, MAX_FRAME).await.unwrap(), None, "EOF 返回 None");
    }

    #[tokio::test]
    async fn 超长帧报错而不是无限缓冲() {
        let line = format!("{{\"x\":\"{}\"}}\n", "a".repeat(100));
        let mut r = BufReader::new(line.as_bytes());
        let e = read_frame::<_, serde_json::Value>(&mut r, 50).await.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn 恰好等于上限的帧可以读() {
        let line = "{\"x\":1}\n"; // 7 字节 + 换行
        let mut r = BufReader::new(line.as_bytes());
        let v = read_frame::<_, serde_json::Value>(&mut r, 7).await.unwrap();
        assert_eq!(v, Some(json!({"x": 1})));
    }

    #[tokio::test]
    async fn 比上限多一个字节就报错() {
        let line = "{\"x\":12}\n"; // 8 字节 + 换行
        let mut r = BufReader::new(line.as_bytes());
        let e = read_frame::<_, serde_json::Value>(&mut r, 7).await.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn 没有换行就断开算不完整帧() {
        let mut r = BufReader::new(&b"{\"x\":1}"[..]);
        let e = read_frame::<_, serde_json::Value>(&mut r, MAX_FRAME).await.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn 非法_json_报_invalid_data() {
        let mut r = BufReader::new(&b"not json\n"[..]);
        let e = read_frame::<_, serde_json::Value>(&mut r, MAX_FRAME).await.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn 错误码按种类映射() {
        use crate::msg::{kind, RpcError, Response};
        assert_eq!(RpcError::new(kind::METHOD_NOT_FOUND, "x").code, -32601);
        assert_eq!(RpcError::new(kind::BAD_REQUEST, "x").code, -32600);
        assert_eq!(RpcError::new(kind::UNAUTHORIZED, "x").code, -32000);
        let r = Response::err(3, RpcError::new(kind::UNAUTHORIZED, "no"));
        let s = serde_json::to_value(&r).unwrap();
        assert_eq!(s["error"]["data"]["kind"], "UNAUTHORIZED");
        assert!(s.get("result").is_none());
        assert_eq!(r.into_result().unwrap_err().kind(), "UNAUTHORIZED");
    }
}
