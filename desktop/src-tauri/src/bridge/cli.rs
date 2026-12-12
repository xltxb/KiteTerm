//! 随包分发的 `kite` 命令行 (#85):定位、给 MCP 配置用的绝对路径、macOS「安装命令行工具」软链。
//!
//! 打包时 `kite` 作为 sidecar 放在主程序旁边(macOS `KiteTerm.app/Contents/MacOS/kite`,
//! Windows 安装目录 `kite.exe`),所以运行时按「当前可执行文件的同级目录」找它。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::Result;

/// 设置页显示用
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CliInfo {
    /// `kite` 的绝对路径(写进 MCP 配置)
    pub path: String,
    /// 该路径上是否真有 `kite`(开发版没构建 sidecar 时为 false)
    pub exists: bool,
    /// `macos` / `windows` / `linux`
    pub os: String,
    /// 「安装命令行工具」会建的软链;Windows 为 None(首版不改 PATH)
    pub link_path: Option<String>,
    /// 软链已存在且指向当前的 `kite`
    pub linked: bool,
    /// 软链所在目录是否在 PATH 里
    pub link_dir_on_path: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Installed {
    Created,
    AlreadyLinked,
    Replaced,
}

/// 主程序旁边的 `kite`
pub fn kite_path(exe: &Path, exe_suffix: &str) -> PathBuf {
    exe.with_file_name(format!("kite{exe_suffix}"))
}

/// `dir` 是否在 PATH 里(忽略末尾的 `/`)
pub fn dir_on_path(dir: &Path, path_env: Option<&OsStr>) -> bool {
    let Some(p) = path_env else { return false };
    // Path 的比较按分量进行,`/a/b/` 与 `/a/b` 相同
    std::env::split_paths(p).any(|d| !d.as_os_str().is_empty() && d == dir)
}

/// 软链位置:`~/.local/bin/kite`
pub fn link_path(home: &Path) -> PathBuf {
    home.join(".local").join("bin").join("kite")
}

pub fn info(exe: &Path, home: Option<&Path>, path_env: Option<&OsStr>) -> CliInfo {
    let path = kite_path(exe, std::env::consts::EXE_SUFFIX);
    let link = if cfg!(windows) { None } else { home.map(link_path) };
    let linked = link.as_deref().and_then(|l| std::fs::read_link(l).ok()).is_some_and(|t| t == path);
    let link_dir_on_path = link.as_deref().and_then(Path::parent).is_some_and(|d| dir_on_path(d, path_env));
    CliInfo {
        exists: path.is_file(),
        path: path.to_string_lossy().into_owned(),
        os: std::env::consts::OS.to_string(),
        link_path: link.map(|l| l.to_string_lossy().into_owned()),
        linked,
        link_dir_on_path,
    }
}

/// 当前进程的状态
pub fn current() -> Result<CliInfo> {
    let exe = std::env::current_exe()?;
    Ok(info(&exe, dirs::home_dir().as_deref(), std::env::var_os("PATH").as_deref()))
}

/// 在 `link` 建指向 `target` 的软链;已有同名普通文件时不覆盖
#[cfg(unix)]
pub fn install(target: &Path, link: &Path) -> Result<Installed> {
    if !target.is_file() {
        return Err(format!("找不到 kite({}):开发版需要先构建命令行工具", target.display()).into());
    }
    let existed = match std::fs::symlink_metadata(link) {
        Ok(m) if m.file_type().is_symlink() => {
            if std::fs::read_link(link)? == target {
                return Ok(Installed::AlreadyLinked);
            }
            true
        }
        Ok(_) => return Err(format!("{} 已存在且不是 KiteTerm 建的软链,没有覆盖", link.display()).into()),
        Err(_) => false,
    };
    let dir = link.parent().ok_or("软链路径不合法")?;
    std::fs::create_dir_all(dir)?;
    // 先建临时软链再原子替换,不会出现「旧的删了、新的没建」的中间状态
    let tmp = dir.join(format!(".kite.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp)?;
    if let Err(e) = std::fs::rename(&tmp, link) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(if existed { Installed::Replaced } else { Installed::Created })
}

/// 安装到当前用户的 `~/.local/bin/kite`
#[cfg(unix)]
pub fn install_current() -> Result<CliInfo> {
    let exe = std::env::current_exe()?;
    let home = dirs::home_dir().ok_or("找不到用户主目录")?;
    install(&kite_path(&exe, ""), &link_path(&home))?;
    current()
}

#[cfg(not(unix))]
pub fn install_current() -> Result<CliInfo> {
    Err("Windows 版暂不提供安装到 PATH,请在 MCP 配置里使用完整路径".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;
    use std::ffi::OsString;

    fn fake_kite(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join("kite");
        std::fs::write(&p, b"#!/bin/sh\n").unwrap();
        p
    }

    #[test]
    fn kite_在主程序旁边() {
        assert_eq!(
            kite_path(Path::new("/Applications/KiteTerm.app/Contents/MacOS/KiteTerm"), ""),
            PathBuf::from("/Applications/KiteTerm.app/Contents/MacOS/kite")
        );
        assert_eq!(
            kite_path(Path::new("/opt/kt/kite-term"), ".exe"),
            PathBuf::from("/opt/kt/kite.exe"),
            "Windows 带 .exe 后缀"
        );
    }

    #[test]
    fn 判断目录是否在_path_里() {
        let p = OsString::from("/usr/bin:/home/u/.local/bin/:/bin");
        assert!(dir_on_path(Path::new("/home/u/.local/bin"), Some(&p)), "末尾的 / 不影响");
        assert!(dir_on_path(Path::new("/usr/bin"), Some(&p)));
        assert!(!dir_on_path(Path::new("/home/u/.local"), Some(&p)), "只算完全相同的目录");
        assert!(!dir_on_path(Path::new("/home/u/.local/bin"), Some(&OsString::from("/usr/bin"))));
        assert!(!dir_on_path(Path::new("/usr/bin"), None));
        assert!(!dir_on_path(Path::new("/usr/bin"), Some(&OsString::new())));
    }

    #[test]
    fn 安装_建软链_重复安装无事_指向旧位置时替换() {
        let d = temp_dir("cli-install");
        let target = fake_kite(&d.join("app"));
        let link = link_path(&d.join("home"));

        assert_eq!(install(&target, &link).unwrap(), Installed::Created, "目录不存在时一并创建");
        assert_eq!(std::fs::read_link(&link).unwrap(), target);
        assert_eq!(install(&target, &link).unwrap(), Installed::AlreadyLinked);

        // 指向旧安装位置(包括已不存在的路径)时换成当前的
        let old = d.join("old/kite");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&old, &link).unwrap();
        assert_eq!(install(&target, &link).unwrap(), Installed::Replaced);
        assert_eq!(std::fs::read_link(&link).unwrap(), target);
        let leftovers: Vec<_> = std::fs::read_dir(link.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(leftovers, vec![OsString::from("kite")], "替换时不留临时文件");
    }

    #[test]
    fn 安装_同名普通文件不覆盖() {
        let d = temp_dir("cli-install-file");
        let target = fake_kite(&d.join("app"));
        let link = link_path(&d.join("home"));
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::fs::write(&link, b"user's own kite").unwrap();
        let e = install(&target, &link).unwrap_err();
        assert!(e.0.contains("已存在"), "{e}");
        assert_eq!(std::fs::read(&link).unwrap(), b"user's own kite");
    }

    #[test]
    fn 安装_找不到_kite_时报错_不建软链() {
        let d = temp_dir("cli-install-missing");
        let link = link_path(&d.join("home"));
        let e = install(&d.join("app/kite"), &link).unwrap_err();
        assert!(e.0.contains("kite"), "{e}");
        assert!(std::fs::symlink_metadata(&link).is_err());
    }

    #[test]
    fn 状态_路径_是否存在_软链与_path() {
        let d = temp_dir("cli-info");
        let exe = d.join("app/KiteTerm");
        let home = d.join("home");
        let bin = home.join(".local/bin");
        let path_env = OsString::from(format!("/usr/bin:{}", bin.display()));

        let i = info(&exe, Some(&home), Some(&path_env));
        assert_eq!(i.path, d.join("app/kite").to_string_lossy());
        assert!(!i.exists, "还没有 kite");
        assert_eq!(i.link_path.as_deref(), Some(bin.join("kite").to_string_lossy().as_ref()));
        assert!(!i.linked);
        assert!(i.link_dir_on_path);
        assert_eq!(i.os, std::env::consts::OS);

        let target = fake_kite(&d.join("app"));
        install(&target, &bin.join("kite")).unwrap();
        let i = info(&exe, Some(&home), Some(&OsString::from("/usr/bin")));
        assert!(i.exists && i.linked, "{i:?}");
        assert!(!i.link_dir_on_path);

        // 软链指向别处:不算已安装
        std::fs::remove_file(bin.join("kite")).unwrap();
        std::os::unix::fs::symlink(d.join("old/kite"), bin.join("kite")).unwrap();
        assert!(!info(&exe, Some(&home), None).linked);

        // 不知道 home:不提供软链
        let i = info(&exe, None, None);
        assert_eq!(i.link_path, None);
        assert!(!i.linked);
    }
}
