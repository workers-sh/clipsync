//! Settings file, first-run token and "start at login".

use crate::proto;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub token: String,
    pub id: String,
    /// Received files older than this are deleted; 0 keeps them forever.
    pub keep_hours: u64,
    pub skip_sensitive: bool,
}

pub fn home() -> PathBuf {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map_or_else(|| ".".into(), PathBuf::from)
}

/// The name goes into "key=value" lines and over the network.
pub fn id_is_ok(id: &str) -> bool {
    (1..=64).contains(&id.len()) && !id.chars().any(|c| c.is_control() || c == '=')
}

/// The folder with our settings.
pub fn dir() -> PathBuf {
    let base = if cfg!(target_os = "windows") {
        env::var_os("APPDATA").map_or_else(home, PathBuf::from)
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support")
    } else {
        env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map_or_else(|| home().join(".config"), PathBuf::from)
    };
    base.join("clipsync")
}

/// The folder with the clip history, which stays on this computer.
#[cfg(target_os = "windows")]
pub fn history_dir() -> PathBuf {
    env::var_os("LOCALAPPDATA").map_or_else(dir, |d| PathBuf::from(d).join("clipsync")).join("history")
}

fn path() -> PathBuf {
    dir().join("config")
}

impl Config {
    /// Missing values get defaults: a random token and an id unique to this computer.
    fn parse(text: &str) -> Self {
        let get = |key: &str| {
            text.lines()
                .filter_map(|l| l.split_once('='))
                .find(|(k, _)| k.trim() == key)
                .map(|(_, v)| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        Self {
            token: get("token").unwrap_or_else(|| proto::hex(&proto::random::<16>())),
            id: get("id").unwrap_or_else(|| {
                format!("desktop-{}-{}", env::consts::OS, proto::hex(&proto::random::<3>()))
            }),
            keep_hours: get("keep_hours").and_then(|v| v.parse().ok()).unwrap_or(24),
            skip_sensitive: get("skip_sensitive").as_deref() == Some("true"),
        }
    }

    fn render(&self) -> String {
        format!(
            "token={}\nid={}\nkeep_hours={}\nskip_sensitive={}\n",
            self.token, self.id, self.keep_hours, self.skip_sensitive
        )
    }

    pub fn load() -> io::Result<Self> {
        match fs::read_to_string(path()) {
            Ok(text) => Ok(Self::parse(&text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::parse("")),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        let path = path();
        let dir = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let tmp = dir.join("config.tmp");
        write_private(&tmp, self.render().as_bytes())?;
        fs::rename(tmp, path)
    }
}

fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let _ = fs::remove_file(path);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    io::Write::write_all(&mut opts.open(path)?, data)
}

// MARK: - Start at login

#[cfg(target_os = "windows")]
pub mod autostart {
    use std::process::Command;
    use std::{env, io};

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

    fn reg(args: &[&str]) -> io::Result<bool> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = Command::new("reg").args(args).creation_flags(CREATE_NO_WINDOW).output()?;
        Ok(out.status.success())
    }

    pub fn is_on() -> bool {
        reg(&["query", KEY, "/v", "ClipSync"]).unwrap_or(false)
    }

    pub fn set(on: bool) -> io::Result<()> {
        let ok = if on {
            let cmd = format!("\"{}\" --background", env::current_exe()?.display());
            reg(&["add", KEY, "/v", "ClipSync", "/t", "REG_SZ", "/d", &cmd, "/f"])?
        } else {
            !is_on() || reg(&["delete", KEY, "/v", "ClipSync", "/f"])?
        };
        if ok { Ok(()) } else { Err(io::Error::other("reg.exe failed")) }
    }
}

#[cfg(not(target_os = "windows"))]
pub mod autostart {
    use super::home;
    use std::path::PathBuf;
    use std::{env, fs, io};

    fn entry() -> PathBuf {
        if cfg!(target_os = "macos") {
            home().join("Library/LaunchAgents/sh.workers.clipsync.plist")
        } else {
            env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map_or_else(|| home().join(".config"), PathBuf::from)
                .join("autostart/clipsync.desktop")
        }
    }

    pub(super) fn render(exe: &str) -> String {
        if cfg!(target_os = "macos") {
            let exe = exe.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>sh.workers.clipsync</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>--background</string></array>
  <key>RunAtLoad</key><true/>
</dict></plist>
"#
            )
        } else {
            // Desktop Entry quoting: the value is unescaped once, then the quoted argument.
            let mut quoted = String::new();
            for c in exe.chars() {
                match c {
                    '\\' => quoted.push_str(r"\\\\"),
                    '"' | '`' | '$' => {
                        quoted.push_str(r"\\");
                        quoted.push(c);
                    }
                    '%' => quoted.push_str("%%"),
                    _ => quoted.push(c),
                }
            }
            format!("[Desktop Entry]\nType=Application\nName=ClipSync\nExec=\"{quoted}\" --background\n")
        }
    }

    pub fn is_on() -> bool {
        entry().exists()
    }

    pub fn set(on: bool) -> io::Result<()> {
        let path = entry();
        if on {
            fs::create_dir_all(path.parent().expect("entry has a parent"))?;
            fs::write(path, render(&env::current_exe()?.to_string_lossy()))
        } else if path.exists() {
            fs::remove_file(path)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trip_and_defaults() {
        let c = Config::parse("");
        assert!(proto::token_problem(&c.token).is_none());
        assert_eq!((c.keep_hours, c.skip_sensitive), (24, false));
        assert_ne!(c.id, Config::parse("").id);
        let c = Config { keep_hours: 0, skip_sensitive: true, ..c };
        assert_eq!(Config::parse(&c.render()), c);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn autostart_quotes_the_path() {
        assert!(autostart::render("/a b/50%/x").contains("Exec=\"/a b/50%%/x\" --background\n"));
    }
}
