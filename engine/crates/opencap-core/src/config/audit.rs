//! The audit log (G7, RFC 0002): one JSON line per accepted change, append-only, fsynced.
//! Configuration writes use it now; the PLC write audit uses the same file later. Shape of a
//! line (as the Python engine's): `ts`, `who`, `role`, `via`, `action`, `target`, then
//! optionally `revision`, `files`, `changes`, `detail`. A refused change is not logged (nothing
//! changed). The file rotates to `<name>.1` at [`MAX_BYTES`]; reads cover both, newest first.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Utc;
use serde_json::{json, Map, Value};

pub const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Who made a change: the token's name and role, and `via` (`api` or `ui`).
#[derive(Debug, Clone)]
pub struct Actor {
    pub who: String,
    pub role: String,
    pub via: String,
}

/// The facts of one change beyond who and when.
#[derive(Debug, Clone, Default)]
pub struct Change {
    pub action: String,
    pub target: String,
    pub revision: Option<String>,
    pub files: Option<Vec<String>>,
    pub changes: Option<Vec<Value>>,
    pub detail: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    /// A prefix: `device` matches `device.update`.
    pub action: Option<String>,
    pub who: Option<String>,
    /// A substring of the target.
    pub target: Option<String>,
}

pub struct AuditLog {
    path: Option<PathBuf>,
    lock: Mutex<()>,
}

impl AuditLog {
    /// `None`: nothing is kept (entries are still built and returned).
    pub fn new(path: Option<PathBuf>) -> Self {
        Self { path, lock: Mutex::new(()) }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Append one line and return it. An error means the line is not on disk: the caller must
    /// not report the change as done.
    pub fn record(&self, actor: &Actor, c: &Change) -> std::io::Result<Value> {
        let mut e = Map::new();
        e.insert("ts".into(), Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string().into());
        e.insert("who".into(), actor.who.clone().into());
        e.insert("role".into(), actor.role.clone().into());
        e.insert("via".into(), actor.via.clone().into());
        e.insert("action".into(), c.action.clone().into());
        e.insert("target".into(), c.target.clone().into());
        if let Some(r) = &c.revision {
            e.insert("revision".into(), r.clone().into());
        }
        if let Some(f) = &c.files {
            e.insert("files".into(), json!(f));
        }
        if let Some(ch) = &c.changes {
            e.insert("changes".into(), json!(ch));
        }
        if let Some(d) = &c.detail {
            e.insert("detail".into(), d.clone());
        }
        let entry = Value::Object(e);
        let Some(path) = &self.path else { return Ok(entry) };
        let line = format!("{entry}\n");
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        if fs::metadata(path).is_ok_and(|m| m.len() + line.len() as u64 > MAX_BYTES) {
            fs::rename(path, rotated(path))?;
        }
        let mut f = OpenOptions::new().create(true).append(true).open(path)?;
        f.write_all(line.as_bytes())?;
        f.sync_all()?;
        Ok(entry)
    }

    /// Newest first.
    pub fn tail(&self, limit: usize, offset: usize, filter: &AuditFilter) -> Vec<Value> {
        let Some(path) = &self.path else { return Vec::new() };
        let mut out = Vec::new();
        let mut skipped = 0;
        for p in [path.clone(), rotated(path)] {
            for line in lines_reversed(&p) {
                let Ok(e) = serde_json::from_str::<Value>(&line) else { continue };
                let s = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("");
                if filter.action.as_deref().is_some_and(|a| !s("action").starts_with(a))
                    || filter.who.as_deref().is_some_and(|w| s("who") != w)
                    || filter.target.as_deref().is_some_and(|t| !s("target").contains(t))
                {
                    continue;
                }
                if skipped < offset {
                    skipped += 1;
                    continue;
                }
                out.push(e);
                if out.len() >= limit {
                    return out;
                }
            }
        }
        out
    }
}

fn rotated(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".1");
    path.with_file_name(name)
}

/// The file's non-empty lines, last first, read in blocks.
fn lines_reversed(path: &Path) -> Vec<String> {
    // Walk back in 64 KiB blocks, collecting whole lines; the caller stops early through the
    // limit, but the lines of one file are small enough to hold (at most MAX_BYTES).
    let Ok(mut f) = fs::File::open(path) else { return Vec::new() };
    let Ok(len) = f.seek(SeekFrom::End(0)) else { return Vec::new() };
    let mut buf = Vec::with_capacity(len as usize);
    if f.seek(SeekFrom::Start(0)).is_err() || f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    buf.split(|b| *b == b'\n')
        .rev()
        .filter(|l| !l.iter().all(u8::is_ascii_whitespace))
        .map(|l| String::from_utf8_lossy(l).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actor(who: &str) -> Actor {
        Actor { who: who.into(), role: "admin".into(), via: "api".into() }
    }

    fn change(action: &str, target: &str) -> Change {
        Change { action: action.into(), target: target.into(), ..Default::default() }
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("opencap-audit-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn lines_are_appended_and_read_newest_first_with_filters_and_paging() {
        let d = dir("tail");
        let log = AuditLog::new(Some(d.join("data/audit.jsonl")));
        let mut c = change("device.update", "Site 001/PUMP");
        c.revision = Some("abc".into());
        c.files = Some(vec!["devices.json".into()]);
        log.record(&actor("alice"), &c).unwrap();
        log.record(&actor("bob"), &change("channel.create", "Site 002")).unwrap();
        log.record(&actor("alice"), &change("device.delete", "Site 001/OLD")).unwrap();
        let all = log.tail(10, 0, &AuditFilter::default());
        let actions: Vec<_> = all.iter().map(|e| e["action"].as_str().unwrap()).collect();
        assert_eq!(actions, ["device.delete", "channel.create", "device.update"]);
        assert_eq!(all[2]["revision"], "abc");
        assert_eq!(all[2]["files"][0], "devices.json");
        let dev = log.tail(10, 0, &AuditFilter { action: Some("device".into()), ..Default::default() });
        assert_eq!(dev.len(), 2);
        let by = log.tail(10, 0, &AuditFilter { who: Some("bob".into()), ..Default::default() });
        assert_eq!(by[0]["target"], "Site 002");
        let tg = log.tail(10, 0, &AuditFilter { target: Some("OLD".into()), ..Default::default() });
        assert_eq!(tg.len(), 1);
        let page = log.tail(1, 1, &AuditFilter::default());
        assert_eq!(page[0]["action"], "channel.create");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rotates_and_reads_both_files_and_no_path_keeps_nothing() {
        let d = dir("rot");
        fs::create_dir_all(&d).unwrap();
        let p = d.join("audit.jsonl");
        let big = "x".repeat(MAX_BYTES as usize - 10);
        fs::write(&p, format!("{{\"action\":\"old\",\"pad\":\"{big}\"}}\n")).unwrap();
        let log = AuditLog::new(Some(p.clone()));
        log.record(&actor("a"), &change("new", "t")).unwrap();
        assert!(rotated(&p).exists());
        let all = log.tail(10, 0, &AuditFilter::default());
        assert_eq!((all[0]["action"].as_str(), all[1]["action"].as_str()), (Some("new"), Some("old")));
        assert!(AuditLog::new(None).tail(10, 0, &AuditFilter::default()).is_empty());
        assert_eq!(AuditLog::new(None).record(&actor("a"), &change("x", "y")).unwrap()["who"], "a");
        fs::remove_dir_all(&d).unwrap();
    }
}
