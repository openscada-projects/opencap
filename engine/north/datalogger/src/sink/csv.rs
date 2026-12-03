//! CSV files (`docs/spec/data-logger.md` section 6): `<table>.csv` is the current file; a full or old one is renamed
//! atomically to `<table>-<UTC start>.csv`. After a batch the data is flushed to disk and then `.state.json` (the last
//! outbox row and how long each current file is) is replaced atomically; after a crash, what lies beyond that length is
//! cut off and written again. A file this writer does not know is never cut or overwritten: it is renamed aside.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::info;

use super::{blocking, Entry, Sink, SinkError};
use crate::record::Cell;

const STATE_FILE: &str = ".state.json";
const STAMP: &str = "%Y%m%dT%H%M%SZ";

#[derive(Debug, Clone, Copy)]
pub struct Rotation {
    pub max_bytes: u64,
    /// 0: size only.
    pub max_age_s: i64,
    /// Rotated files kept per table; 0: all.
    pub keep_files: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileState {
    bytes: u64,
    /// Unix seconds at which the file was started.
    started: i64,
    header: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct State {
    writer: String,
    last_id: i64,
    files: BTreeMap<String, FileState>,
}

pub struct Writer {
    dir: PathBuf,
    rotation: Rotation,
    /// `None`: read from disk (and repair the files) before the next use.
    state: Option<State>,
    clock: fn() -> DateTime<Utc>,
}

/// One CSV line (RFC 4180 quoting), with its newline.
pub fn line<'a>(cells: impl IntoIterator<Item = Option<&'a str>>) -> String {
    let mut out = String::new();
    for (i, cell) in cells.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match cell {
            // an empty text is written as "" so that it differs from NULL
            Some(c) if c.is_empty() || c.contains([',', '"', '\n', '\r']) => {
                out.push('"');
                out.push_str(&c.replace('"', "\"\""));
                out.push('"');
            }
            Some(c) => out.push_str(c),
            None => {}
        }
    }
    out.push('\n');
    out
}

fn cells(row: &[Cell]) -> String {
    line(row.iter().map(|c| c.as_deref()))
}

fn io(what: &Path, e: std::io::Error) -> SinkError {
    SinkError::Unavailable(format!("{}: {e}", what.display()))
}

fn sync_dir(dir: &Path) {
    // makes renames durable where the platform allows opening a directory
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

impl Writer {
    fn current(&self, table: &str) -> PathBuf {
        self.dir.join(format!("{table}.csv"))
    }

    fn save(&self, state: &State) -> Result<(), SinkError> {
        let path = self.dir.join(STATE_FILE);
        let tmp = self.dir.join(format!("{STATE_FILE}.tmp"));
        let text = serde_json::to_vec(state).map_err(|e| SinkError::Unavailable(e.to_string()))?;
        let mut f = File::create(&tmp).map_err(|e| io(&tmp, e))?;
        f.write_all(&text).and_then(|()| f.sync_all()).map_err(|e| io(&tmp, e))?;
        fs::rename(&tmp, &path).map_err(|e| io(&path, e))?;
        sync_dir(&self.dir);
        Ok(())
    }

    /// The state on disk, with the current files cut back to it.
    fn load(&self) -> Result<State, SinkError> {
        fs::create_dir_all(&self.dir).map_err(|e| io(&self.dir, e))?;
        let path = self.dir.join(STATE_FILE);
        let mut state: State = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| SinkError::Unavailable(format!("{}: {e}; move it away to start over", path.display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(io(&path, e)),
        };
        let mut gone = Vec::new();
        for (table, f) in &state.files {
            let current = self.current(table);
            match fs::metadata(&current) {
                Ok(m) if m.len() > f.bytes => {
                    let file = OpenOptions::new().write(true).open(&current).map_err(|e| io(&current, e))?;
                    file.set_len(f.bytes).and_then(|()| file.sync_all()).map_err(|e| io(&current, e))?;
                }
                Ok(m) if m.len() == f.bytes => {}
                // shorter than recorded, or gone: somebody else touched it
                Ok(_) => gone.push(table.clone()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => gone.push(table.clone()),
                Err(e) => return Err(io(&current, e)),
            }
        }
        for table in gone {
            state.files.remove(&table);
        }
        Ok(state)
    }

    /// A name for a finished file that nothing has.
    fn finished_name(&self, table: &str, started: i64) -> PathBuf {
        let stamp = DateTime::from_timestamp(started, 0).unwrap_or_default().format(STAMP);
        let mut path = self.dir.join(format!("{table}-{stamp}.csv"));
        let mut n = 1;
        while path.exists() {
            n += 1;
            path = self.dir.join(format!("{table}-{stamp}-{n}.csv"));
        }
        path
    }

    fn rename_aside(&self, table: &str, started: i64) -> Result<(), SinkError> {
        let current = self.current(table);
        if !current.exists() {
            return Ok(());
        }
        let to = self.finished_name(table, started);
        fs::rename(&current, &to).map_err(|e| io(&current, e))?;
        sync_dir(&self.dir);
        info!(file = %to.display(), "logger.rotated");
        self.prune(table)
    }

    /// Finish the current file of `table`. The state is saved first, so that the rows in the finished file count as
    /// written whatever happens next.
    fn rotate(&self, state: &mut State, table: &str) -> Result<(), SinkError> {
        self.save(state)?;
        let Some(f) = state.files.remove(table) else { return Ok(()) };
        self.rename_aside(table, f.started)
    }

    fn prune(&self, table: &str) -> Result<(), SinkError> {
        if self.rotation.keep_files == 0 {
            return Ok(());
        }
        let prefix = format!("{table}-");
        // (start, number) of every finished file of this table; table names hold no '-'
        let mut found: Vec<(String, u32, PathBuf)> = fs::read_dir(&self.dir)
            .map_err(|e| io(&self.dir, e))?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let rest = name.strip_prefix(&prefix)?.strip_suffix(".csv")?;
                let (stamp, n) = match rest.split_once('-') {
                    Some((s, n)) => (s, n.parse().ok()?),
                    None => (rest, 1),
                };
                (stamp.len() == 16 && stamp.ends_with('Z')).then(|| (stamp.to_string(), n, entry.path()))
            })
            .collect();
        found.sort();
        let excess = found.len().saturating_sub(self.rotation.keep_files);
        for (_, _, path) in found.into_iter().take(excess) {
            fs::remove_file(&path).map_err(|e| io(&path, e))?;
        }
        Ok(())
    }

    fn too_old(&self, f: &FileState) -> bool {
        self.rotation.max_age_s > 0 && (self.clock)().timestamp() - f.started >= self.rotation.max_age_s
    }

    fn append(&mut self, state: &mut State, writer: &str, entries: &[Entry]) -> Result<(), SinkError> {
        if state.writer != writer {
            state.writer = writer.to_string();
            state.last_id = 0;
        }
        let mut open: BTreeMap<String, File> = BTreeMap::new();
        let mut touched = BTreeSet::new();
        for e in entries {
            if e.id <= state.last_id {
                continue;
            }
            let table = e.record.table.clone();
            let header = line(e.record.columns.iter().map(|c| Some(c.name.as_str())));
            let finished = state
                .files
                .get(&table)
                .is_some_and(|f| f.header != header || f.bytes >= self.rotation.max_bytes || self.too_old(f));
            if finished {
                if let Some(file) = open.remove(&table) {
                    file.sync_all().map_err(|e| io(&self.current(&table), e))?;
                }
                touched.remove(&table);
                self.rotate(state, &table)?;
            }
            let current = self.current(&table);
            if !state.files.contains_key(&table) {
                let started = (self.clock)().timestamp();
                self.rename_aside(&table, started)?; // a file nothing recorded: kept, under another name
                let mut file = File::create_new(&current).map_err(|e| io(&current, e))?;
                file.write_all(header.as_bytes()).map_err(|e| io(&current, e))?;
                state.files.insert(table.clone(), FileState { bytes: header.len() as u64, started, header });
                open.insert(table.clone(), file);
            }
            if !open.contains_key(&table) {
                let file = OpenOptions::new().append(true).open(&current).map_err(|e| io(&current, e))?;
                open.insert(table.clone(), file);
            }
            let text: String = e.record.rows.iter().map(|r| cells(r)).collect();
            let (Some(file), Some(f)) = (open.get_mut(&table), state.files.get_mut(&table)) else { continue };
            file.write_all(text.as_bytes()).map_err(|e| io(&current, e))?;
            f.bytes += text.len() as u64;
            state.last_id = e.id;
            touched.insert(table);
        }
        for table in touched {
            if let Some(file) = open.get(&table) {
                file.sync_all().map_err(|e| io(&self.current(&table), e))?;
            }
        }
        self.save(state)
    }

    fn write(&mut self, writer: &str, entries: &[Entry]) -> Result<(), SinkError> {
        let mut state = match self.state.take() {
            Some(s) => s,
            None => self.load()?,
        };
        // on a failure the state stays unset: the next try reads the disk again and cuts the files back
        self.append(&mut state, writer, entries)?;
        self.state = Some(state);
        Ok(())
    }

    /// Rotate files that are old although nothing new arrives.
    fn age(&mut self) -> Result<(), SinkError> {
        let Some(mut state) = self.state.take() else { return Ok(()) };
        let old: Vec<String> = state
            .files
            .iter()
            .filter(|(_, f)| self.too_old(f) && f.bytes > f.header.len() as u64)
            .map(|(t, _)| t.clone())
            .collect();
        for table in &old {
            self.rotate(&mut state, table)?;
        }
        if !old.is_empty() {
            self.save(&state)?;
        }
        self.state = Some(state);
        Ok(())
    }
}

pub struct CsvSink(Option<Writer>);

impl CsvSink {
    pub fn new(dir: PathBuf, rotation: Rotation) -> Self {
        Self::with_clock(dir, rotation, Utc::now)
    }

    /// Time from somewhere else (tests).
    pub fn with_clock(dir: PathBuf, rotation: Rotation, clock: fn() -> DateTime<Utc>) -> Self {
        Self(Some(Writer { dir, rotation, state: None, clock }))
    }
}

#[async_trait]
impl Sink for CsvSink {
    async fn write(&mut self, writer: &str, entries: &[Entry]) -> Result<(), SinkError> {
        let (writer, entries) = (writer.to_string(), entries.to_vec());
        blocking(&mut self.0, move |w| w.write(&writer, &entries)).await
    }

    async fn idle(&mut self) -> Result<(), SinkError> {
        blocking(&mut self.0, Writer::age).await
    }
}
