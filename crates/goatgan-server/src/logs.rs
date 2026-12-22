//! The logs the console shows (docs/architecture.md, 10.6): the server's own,
//! from its daily files or, where the service manager keeps them, from
//! memory; and what the last update printed.

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;

use crate::update::remote::Dirs;

/// File names are `goatgan.log.YYYY-MM-DD`.
pub const FILE_PREFIX: &str = "goatgan.log";
/// The name of the log kept in memory.
pub const RECENT: &str = "recent";
/// How much of the end of a log the console gets at once.
pub const TAIL_BYTES: u64 = 512 << 10;
const RECENT_BYTES: usize = 1 << 20;

static DIR: OnceLock<PathBuf> = OnceLock::new();
static LINES: Mutex<Lines> = Mutex::new(Lines {
    events: VecDeque::new(),
    bytes: 0,
});

struct Lines {
    events: VecDeque<Vec<u8>>,
    bytes: usize,
}

/// The server logs to daily files in `dir`.
pub fn set_dir(dir: &Path) {
    let _ = DIR.set(dir.to_path_buf());
}

/// Keeps the newest events in memory, for a server without log files.
#[derive(Clone, Copy)]
pub struct Recent;

impl Write for Recent {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut l = LINES.lock().unwrap_or_else(|e| e.into_inner());
        l.bytes += buf.len();
        l.events.push_back(buf.to_vec());
        while l.bytes > RECENT_BYTES {
            let Some(old) = l.events.pop_front() else {
                break;
            };
            l.bytes -= old.len();
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn recent() -> Vec<u8> {
    let l = LINES.lock().unwrap_or_else(|e| e.into_inner());
    l.events.iter().flatten().copied().collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A day of the server's log.
    Server,
    /// The server's newest log lines since it started, kept in memory.
    Recent,
    /// What the update helper printed.
    Helper,
    /// The Windows installer's log of the last update.
    Installer,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Log {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    /// Unix seconds of the last write.
    pub modified_at: i64,
    #[serde(skip)]
    path: Option<PathBuf>,
}

/// A log's end as text.
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Text {
    pub name: String,
    pub text: String,
    /// The log is longer; `?download=true` gives all of it.
    pub truncated: bool,
}

/// A log's whole content.
pub enum Whole {
    File(std::fs::File),
    Bytes(Vec<u8>),
}

/// A plain file, never a link: the folders may be writable by the service.
fn of_file(path: PathBuf, kind: Kind) -> Option<Log> {
    let m = std::fs::symlink_metadata(&path).ok()?;
    if !m.is_file() {
        return None;
    }
    Some(Log {
        name: path.file_name()?.to_str()?.to_string(),
        kind,
        size: m.len(),
        modified_at: m
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64),
        path: Some(path),
    })
}

/// Every log there is: the server's newest first, then the update's.
pub fn list(data_dir: Option<&Path>) -> Vec<Log> {
    let mut logs: Vec<Log> = Vec::new();
    match DIR.get() {
        Some(dir) => {
            logs.extend(
                std::fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| e.file_name().to_string_lossy().starts_with(FILE_PREFIX))
                    .filter_map(|e| of_file(e.path(), Kind::Server)),
            );
            logs.sort_by(|a, b| b.name.cmp(&a.name));
        }
        None => logs.push(Log {
            name: RECENT.into(),
            kind: Kind::Recent,
            size: recent().len() as u64,
            modified_at: crate::db::now_unix(),
            path: None,
        }),
    }
    if let Some(data) = data_dir {
        let d = Dirs::new(data);
        logs.extend(of_file(d.helper_log(), Kind::Helper));
        logs.extend(of_file(d.msi_log(), Kind::Installer));
    }
    logs
}

/// The log `name` from [`list`]: a name is looked up there and never used as a path.
pub fn find(data_dir: Option<&Path>, name: &str) -> Option<Log> {
    list(data_dir).into_iter().find(|l| l.name == name)
}

impl Log {
    pub fn whole(&self) -> std::io::Result<Whole> {
        Ok(match &self.path {
            Some(p) => Whole::File(std::fs::File::open(p)?),
            None => Whole::Bytes(recent()),
        })
    }

    /// The last [`TAIL_BYTES`], from the start of a line.
    pub fn tail(&self) -> std::io::Result<Text> {
        let (bytes, wide, truncated) = match &self.path {
            None => {
                let all = recent();
                let from = all.len().saturating_sub(TAIL_BYTES as usize);
                (all[from..].to_vec(), false, from > 0)
            }
            Some(p) => {
                let mut f = std::fs::File::open(p)?;
                let len = f.metadata()?.len();
                let mut bom = Vec::new();
                (&mut f).take(2).read_to_end(&mut bom)?;
                let wide = bom == UTF16_BOM;
                // Even, so UTF-16 units stay whole.
                let from = len.saturating_sub(TAIL_BYTES).next_multiple_of(2);
                f.seek(SeekFrom::Start(from))?;
                let mut b = Vec::new();
                f.take(TAIL_BYTES).read_to_end(&mut b)?;
                (b, wide, from > 0)
            }
        };
        let mut text = decode(&bytes, wide);
        if truncated {
            if let Some(i) = text.find('\n') {
                text.drain(..=i);
            }
        }
        Ok(Text {
            name: self.name.clone(),
            text,
            truncated,
        })
    }
}

const UTF16_BOM: [u8; 2] = [0xff, 0xfe];

/// `msiexec` writes UTF-16, everything else UTF-8.
fn decode(b: &[u8], wide: bool) -> String {
    if !wide {
        return String::from_utf8_lossy(b).into_owned();
    }
    let b = b.strip_prefix(&UTF16_BOM).unwrap_or(b);
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&units)
}

/// A whole log file as text.
pub fn read(p: &Path) -> Option<String> {
    let b = std::fs::read(p).ok()?;
    Some(decode(&b, b.starts_with(&UTF16_BOM)))
}
