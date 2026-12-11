//! SFTP 远程编辑 (#71):读出远端文本文件,改完写回。
//!
//! - 只编辑 5 MB 以内的 UTF-8 文本;目录、二进制、其他编码一律拒绝,免得改坏
//! - 保存前重新读一遍远端内容,与打开时的 SHA-256 比对:被别人改过就报冲突、不覆盖,
//!   由用户决定重新加载或强制覆盖(修改时间只到秒、大小也可能不变,所以按内容比)
//! - 原地截断写入,文件的权限、属主、硬链接都不变

use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::error::{AppError, Result};

pub const MAX_EDIT_BYTES: u64 = 5 * 1024 * 1024;
/// 前多少字节里出现 NUL 就当二进制
const BINARY_SNIFF: usize = 8192;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteText {
    pub content: String,
    pub size: u64,
    /// 打开时内容的 SHA-256(十六进制),保存时用来判断远端有没有被改过
    pub hash: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SaveOutcome {
    /// 已写入;`hash` 是新内容的指纹,下次保存拿它比对
    Saved { hash: String, size: u64 },
    /// 远端在编辑期间被改过,没有写入
    Conflict { size: u64 },
}

fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn too_big(size: u64) -> AppError {
    AppError(format!("文件 {:.1} MB,超过 5 MB 不支持在线编辑,请下载后修改", size as f64 / 1024.0 / 1024.0))
}

pub async fn read_text(sftp: &SftpSession, path: &str) -> Result<RemoteText> {
    let meta = sftp.metadata(path).await.map_err(|e| AppError(format!("读取 {path} 失败: {e}")))?;
    if meta.is_dir() {
        return Err(AppError(format!("{path} 是目录")));
    }
    if meta.len() > MAX_EDIT_BYTES {
        return Err(too_big(meta.len()));
    }
    let bytes = sftp.read(path).await.map_err(|e| AppError(format!("读取 {path} 失败: {e}")))?;
    // 读的过程中文件可能变大
    if bytes.len() as u64 > MAX_EDIT_BYTES {
        return Err(too_big(bytes.len() as u64));
    }
    if bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0) {
        return Err(AppError("看起来是二进制文件,不支持在线编辑".into()));
    }
    let hash = sha256_hex(&bytes);
    let size = bytes.len() as u64;
    let content = String::from_utf8(bytes).map_err(|_| AppError("文件不是 UTF-8 文本(可能是 GBK 等编码),不支持在线编辑".into()))?;
    Ok(RemoteText { content, size, hash })
}

/// 写回远端。`expected_hash` 是打开(或上次保存)时的指纹;`force` 为真时跳过冲突检查
pub async fn write_text(
    sftp: &SftpSession,
    path: &str,
    content: &str,
    expected_hash: &str,
    force: bool,
) -> Result<SaveOutcome> {
    if content.len() as u64 > MAX_EDIT_BYTES {
        return Err(too_big(content.len() as u64));
    }
    // 先确认文件还在:用带 CREATE 的方式打开会替用户把删掉的文件建回来
    if !sftp.try_exists(path).await.unwrap_or(false) {
        return Err(AppError(format!("远端文件 {path} 已不存在,未保存")));
    }
    if !force {
        let current = sftp.read(path).await.map_err(|e| AppError(format!("读取 {path} 失败: {e}")))?;
        if sha256_hex(&current) != expected_hash {
            return Ok(SaveOutcome::Conflict { size: current.len() as u64 });
        }
    }
    let mut f = sftp
        .open_with_flags(path, OpenFlags::WRITE | OpenFlags::TRUNCATE)
        .await
        .map_err(|e| AppError(format!("写入 {path} 失败: {e}")))?;
    f.write_all(content.as_bytes()).await.map_err(|e| AppError(format!("写入 {path} 失败: {e}")))?;
    f.shutdown().await.map_err(|e| AppError(format!("写入 {path} 失败: {e}")))?;
    Ok(SaveOutcome::Saved { hash: sha256_hex(content.as_bytes()), size: content.len() as u64 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{spawn_sftp, temp_dir};
    use std::os::unix::fs::PermissionsExt;

    async fn setup(files: &[(&str, &[u8])]) -> (std::path::PathBuf, russh_sftp::client::SftpSession) {
        let root = temp_dir("edit");
        for (name, body) in files {
            std::fs::write(root.join(name), body).unwrap();
        }
        let sftp = spawn_sftp(root.clone()).await;
        (root, sftp)
    }

    #[tokio::test]
    async fn 读出文本() {
        let (_root, sftp) = setup(&[("a.conf", "listen 80;\n中文\n".as_bytes())]).await;
        let t = read_text(&sftp, "/a.conf").await.unwrap();
        assert_eq!(t.content, "listen 80;\n中文\n");
        assert_eq!(t.size, "listen 80;\n中文\n".len() as u64);
        assert_eq!(t.hash.len(), 64, "SHA-256 十六进制");
    }

    #[tokio::test]
    async fn 拒绝目录_二进制_非_utf8_与过大的文件() {
        let big = vec![b'x'; (MAX_EDIT_BYTES + 1) as usize];
        let (root, sftp) = setup(&[
            ("bin", b"\x7fELF\x00\x01\x02"),
            ("gbk", b"\xc4\xe3\xba\xc3\n"),
            ("big", &big),
        ])
        .await;
        std::fs::create_dir(root.join("dir")).unwrap();
        let err = |r: crate::error::Result<RemoteText>| r.unwrap_err().to_string();
        assert!(err(read_text(&sftp, "/dir").await).contains("目录"));
        assert!(err(read_text(&sftp, "/bin").await).contains("二进制"));
        assert!(err(read_text(&sftp, "/gbk").await).contains("UTF-8"));
        assert!(err(read_text(&sftp, "/big").await).contains("5 MB"));
        assert!(read_text(&sftp, "/missing").await.is_err());
    }

    #[tokio::test]
    async fn 保存写回并保留权限() {
        let (root, sftp) = setup(&[("app.env", b"A=1\nB=2\n")]).await;
        std::fs::set_permissions(root.join("app.env"), std::fs::Permissions::from_mode(0o640)).unwrap();
        let t = read_text(&sftp, "/app.env").await.unwrap();
        let out = write_text(&sftp, "/app.env", "A=1\n", &t.hash, false).await.unwrap();
        // 内容变短也要截断干净,不能残留旧内容的尾巴
        assert_eq!(std::fs::read_to_string(root.join("app.env")).unwrap(), "A=1\n");
        let mode = std::fs::metadata(root.join("app.env")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "权限不变");
        match out {
            SaveOutcome::Saved { hash, size } => {
                assert_eq!(size, 4);
                assert_eq!(hash, read_text(&sftp, "/app.env").await.unwrap().hash, "返回新内容的指纹,供下次保存比对");
            }
            other => panic!("应保存成功:{other:?}"),
        }
    }

    #[tokio::test]
    async fn 远端被改过时不覆盖() {
        let (root, sftp) = setup(&[("n.conf", b"v1\n")]).await;
        let t = read_text(&sftp, "/n.conf").await.unwrap();
        // 编辑期间别人改了文件 —— 大小与修改时间都可能不变,所以按内容比对
        std::fs::write(root.join("n.conf"), b"v2\n").unwrap();
        let out = write_text(&sftp, "/n.conf", "mine\n", &t.hash, false).await.unwrap();
        assert!(matches!(out, SaveOutcome::Conflict { .. }), "{out:?}");
        assert_eq!(std::fs::read_to_string(root.join("n.conf")).unwrap(), "v2\n", "冲突时不写入");
        // 用户确认覆盖
        let out = write_text(&sftp, "/n.conf", "mine\n", &t.hash, true).await.unwrap();
        assert!(matches!(out, SaveOutcome::Saved { .. }));
        assert_eq!(std::fs::read_to_string(root.join("n.conf")).unwrap(), "mine\n");
    }

    #[tokio::test]
    async fn 过大的文件不先下载() {
        let root = temp_dir("edit");
        std::fs::write(root.join("big"), vec![b'x'; (MAX_EDIT_BYTES * 2) as usize]).unwrap();
        let (sftp, served) = crate::test_support::spawn_sftp_counting(root).await;
        assert!(read_text(&sftp, "/big").await.is_err());
        assert_eq!(served.load(std::sync::atomic::Ordering::Relaxed), 0, "按大小直接拒绝,不读内容");
    }

    #[tokio::test]
    async fn 内容变了但长度不变也算冲突() {
        let (root, sftp) = setup(&[("same", b"v1\n")]).await;
        let t = read_text(&sftp, "/same").await.unwrap();
        std::fs::write(root.join("same"), b"v2\n").unwrap();
        let out = write_text(&sftp, "/same", "v3\n", &t.hash, false).await.unwrap();
        assert!(matches!(out, SaveOutcome::Conflict { .. }), "{out:?}");
        assert_eq!(std::fs::read_to_string(root.join("same")).unwrap(), "v2\n");
    }

    #[tokio::test]
    async fn 远端文件已被删除时报错() {
        let (root, sftp) = setup(&[("gone", b"x")]).await;
        let t = read_text(&sftp, "/gone").await.unwrap();
        std::fs::remove_file(root.join("gone")).unwrap();
        let e = write_text(&sftp, "/gone", "y", &t.hash, false).await.unwrap_err().to_string();
        assert!(e.contains("不存在"), "{e}");
        assert!(!root.join("gone").exists(), "不替用户重新创建");
    }

    #[tokio::test]
    async fn 拒绝写入过大的内容() {
        let (_root, sftp) = setup(&[("a", b"x")]).await;
        let t = read_text(&sftp, "/a").await.unwrap();
        let big = "x".repeat((MAX_EDIT_BYTES + 1) as usize);
        assert!(write_text(&sftp, "/a", &big, &t.hash, false).await.is_err());
    }
}
