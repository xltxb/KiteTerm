//! 与桌面端的连接:一次连接、按序请求。

use std::io;
use std::path::Path;

use kite_bridge_proto::endpoint::Io;
use kite_bridge_proto::frame::{read_frame, write_frame, MAX_FRAME};
use kite_bridge_proto::msg::{Request, Response, RpcError};
use serde_json::Value;
use tokio::io::{BufReader, ReadHalf, WriteHalf};

#[derive(Debug)]
pub enum CallError {
    /// 连接断开或读写失败
    Io(io::Error),
    /// 桌面端返回的错误
    Rpc(RpcError),
}

impl From<io::Error> for CallError {
    fn from(e: io::Error) -> Self {
        CallError::Io(e)
    }
}

pub struct Client {
    r: BufReader<ReadHalf<Box<dyn Io>>>,
    w: WriteHalf<Box<dyn Io>>,
    next: u64,
}

impl Client {
    pub async fn connect(endpoint: &Path) -> io::Result<Self> {
        let io = kite_bridge_proto::endpoint::connect(endpoint).await?;
        let (r, w) = tokio::io::split(io);
        Ok(Self { r: BufReader::new(r), w, next: 1 })
    }

    /// 发请求、读对应响应
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, CallError> {
        let id = self.next;
        self.next += 1;
        write_frame(&mut self.w, &Request::new(id, method, params)).await?;
        let resp: Response = read_frame(&mut self.r, MAX_FRAME)
            .await?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "KiteTerm 关闭了连接"))?;
        if resp.id != id {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "响应与请求不对应").into());
        }
        resp.into_result().map_err(CallError::Rpc)
    }
}
