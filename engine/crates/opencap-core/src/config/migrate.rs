//! `opencap-engine config migrate` and `POST /api/v1/project/migrate`: write a project v2 (`project.json` +
//! `node.yaml`) from a v1 layout (ADR-0013). Streams (RFC 0006) live in a project v2, so a v1 installation needs this
//! to use them.
//!
//! The v1 layering (`overrides.yaml`, `devices_map.yaml`, `serial_ports`) is applied once, here, and the result is
//! written as `project.json`; `poller.yaml` becomes `node.yaml` unchanged (comments kept). The load-time steps that
//! stay in the loader for both layouts (default topics, unmapped serial devices, warnings) are not applied here, so a
//! topic left to its default still follows `mqtt.topic_prefix`.
//!
//! **Refuses unless sure.** Before anything is written the two new files are loaded from a scratch directory and must
//! give the same channels, devices and node settings as the v1 load; otherwise nothing is written. The directory must
//! be a v1 one (no `project.json`), have a `devices.json` and no leftover `.bak` that a move would overwrite. Then
//! `node.yaml` and `project.json` are written (project last: until it exists the directory still loads as v1) and the
//! v1 files are moved, not deleted, to `<name>.bak`, so they stop producing "ignored" warnings and can be moved back.
//! A move that fails undoes the ones before it and removes the new files.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value as Json};

use super::audit::{Actor, AuditLog, Change};
use super::config_revision;
use super::loader::{
    is_v2, load_config, load_devices, load_v1, load_v1_layered, ConfigError, LoadedConfig, DEVICES_FILE, MAP_FILE,
    OVERRIDES_FILE, POLLER_FILE,
};
pub use super::loader::{NODE_FILE, PROJECT_FILE};
use super::models::ProjectV2;
use super::reader::without_nulls;
use super::writer::{check_if_match, write_files};
use super::writes::devices_json_text;

const NODE_HEADER: &str = "# node.yaml (project v2): this node's settings, the fields poller.yaml had.\n# Written by `opencap-engine config migrate`.\n";
/// The v1 files, in the order they are moved.
pub const V1_FILES: [&str; 4] = [POLLER_FILE, DEVICES_FILE, MAP_FILE, OVERRIDES_FILE];

#[derive(Debug, PartialEq)]
pub struct MigrationError {
    /// 404 nothing to migrate, 409 already v2 or a leftover in the way, 422 the migrated project would not run the
    /// same, 500 a write failed.
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn refuse(status: u16, message: impl Into<String>) -> MigrationError {
    MigrationError { status, message: message.into() }
}

fn from_config(e: ConfigError) -> MigrationError {
    refuse(422, format!("the v1 config does not load: {e}"))
}

/// Everything [`apply`] would write, verified.
pub struct Migration {
    pub dir: PathBuf,
    pub project: ProjectV2,
    pub project_text: String,
    pub node_text: String,
    /// What the v1 layout loads to now.
    pub v1: LoadedConfig,
    /// What the files that would be written load to (equal channels and node).
    pub v2: LoadedConfig,
    /// The v1 files that exist and would be moved: `(name, backup name)`.
    pub moves: Vec<(String, String)>,
}

impl Migration {
    pub fn counts(&self) -> (usize, usize, usize) {
        let devices: usize = self.project.channels.iter().map(|c| c.devices.len()).sum();
        let tags: usize = self.project.channels.iter().flat_map(|c| c.devices.iter()).map(|d| d.tags.len()).sum();
        (self.project.channels.len(), devices, tags)
    }

    /// The report both the CLI and the API show.
    pub fn report(&self, applied: bool) -> Json {
        let (channels, devices, tags) = self.counts();
        let mut files: Vec<Json> = vec![
            json!({"file": NODE_FILE, "action": "create", "bytes": self.node_text.len(), "from": POLLER_FILE}),
            json!({"file": PROJECT_FILE, "action": "create", "bytes": self.project_text.len(),
                   "from": "devices.json with devices_map.yaml and overrides.yaml applied"}),
        ];
        files.extend(self.moves.iter().map(|(from, to)| json!({"file": from, "action": "move", "to": to})));
        json!({"ok": true, "dry_run": !applied, "applied": applied,
               "summary": {"channels": channels, "devices": devices, "tags": tags, "excluded": self.project.excluded.len()},
               "files": files,
               "v1_warnings": self.v1.warnings, "v2_warnings": self.v2.warnings,
               "same_result": "the new files load to the same channels, devices and node settings as the v1 layout"})
    }
}

/// Differences that would make the migration change what runs; empty when equal.
fn compare(v1: &LoadedConfig, v2: &LoadedConfig) -> Vec<String> {
    let mut problems = Vec::new();
    if v1.poller != v2.poller {
        problems.push("node settings differ from poller.yaml".to_string());
    }
    let names = |l: &LoadedConfig| l.channels.iter().map(|c| (c.name.clone(), c.enabled)).collect::<Vec<_>>();
    if names(v1) != names(v2) {
        problems.push(format!("channels differ: {:?} vs {:?}", names(v1), names(v2)));
    }
    let devs = |l: &LoadedConfig| l.devices().cloned().collect::<Vec<_>>();
    let (old, new) = (devs(v1), devs(v2));
    let ids = |v: &[super::models::Device]| v.iter().map(|d| d.id.clone()).collect::<Vec<_>>();
    if ids(&old) != ids(&new) {
        let (a, b) = (ids(&old), ids(&new));
        let mut diff: Vec<String> =
            a.iter().filter(|x| !b.contains(x)).chain(b.iter().filter(|x| !a.contains(x))).cloned().collect();
        diff.sort();
        problems.push(format!("device ids differ: {diff:?}"));
    } else {
        for (a, b) in old.iter().zip(&new) {
            if a != b {
                problems.push(format!("device {:?} differs", a.id));
            }
        }
    }
    if v1.excluded != v2.excluded {
        problems.push("excluded devices differ".to_string());
    }
    problems
}

fn backup_name(dir: &Path, name: &str) -> String {
    let mut n = 1;
    loop {
        let candidate = if n == 1 { format!("{name}.bak") } else { format!("{name}.bak.{n}") };
        if !dir.join(&candidate).exists() {
            return candidate;
        }
        n += 1;
    }
}

/// Everything `apply` would write, verified; writes nothing.
pub fn plan(dir: &Path) -> Result<Migration, MigrationError> {
    if is_v2(dir) {
        return Err(refuse(409, format!("{PROJECT_FILE} exists: this is already a project v2")));
    }
    if !dir.join(DEVICES_FILE).exists() {
        return Err(refuse(404, format!("{DEVICES_FILE} not found: nothing to migrate")));
    }
    let v1 = load_v1(dir).map_err(from_config)?;
    let layered = load_v1_layered(dir).map_err(from_config)?;
    let source = load_devices(&dir.join(DEVICES_FILE)).map_err(from_config)?;
    let project = ProjectV2 {
        derived: Vec::new(),
        version: 2,
        revision: 1,
        generated_from: source.generated_from.clone(),
        generated_at: source.generated_at.clone(),
        name: None,
        title: String::new(),
        channels: layered.channels,
        excluded: layered.excluded,
        streams: Vec::new(),
    };
    let doc = without_nulls(serde_json::to_value(&project).map_err(|e| refuse(500, e.to_string()))?);
    let project_text = devices_json_text(&doc);
    let poller = dir.join(POLLER_FILE);
    let node_text = if poller.exists() {
        fs::read_to_string(&poller).map_err(|e| refuse(500, format!("cannot read {POLLER_FILE}: {e}")))?
    } else {
        format!("{NODE_HEADER}{{}}\n")
    };
    // the two files as they would be written must load to what v1 loads to
    let probe = std::env::temp_dir().join(format!(
        "opencap-migrate-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())
    ));
    let v2 = (|| {
        fs::create_dir_all(&probe).map_err(|e| refuse(500, e.to_string()))?;
        fs::write(probe.join(PROJECT_FILE), &project_text).map_err(|e| refuse(500, e.to_string()))?;
        fs::write(probe.join(NODE_FILE), &node_text).map_err(|e| refuse(500, e.to_string()))?;
        load_config(&probe).map_err(|e| refuse(422, format!("the migrated project does not load: {e}")))
    })();
    let _ = fs::remove_dir_all(&probe);
    let v2 = v2?;
    let problems = compare(&v1, &v2);
    if !problems.is_empty() {
        return Err(refuse(
            422,
            format!("the migrated project would change what runs, nothing was written: {}", problems.join("; ")),
        ));
    }
    let moves =
        V1_FILES.iter().filter(|n| dir.join(n).exists()).map(|n| (n.to_string(), backup_name(dir, n))).collect();
    Ok(Migration { dir: dir.to_path_buf(), project, project_text, node_text, v1, v2, moves })
}

/// Write `node.yaml`, then `project.json`, then move the v1 files to their `.bak`. Undoes everything when a step
/// fails.
pub fn apply(m: &Migration) -> Result<(), MigrationError> {
    let dir = &m.dir;
    if is_v2(dir) {
        return Err(refuse(409, format!("{PROJECT_FILE} appeared meanwhile: not overwritten")));
    }
    if dir.join(NODE_FILE).exists() {
        return Err(refuse(
            409,
            format!("{NODE_FILE} exists beside a v1 layout: move it away first (it would be overwritten)"),
        ));
    }
    let undo = |moved: &[(String, String)], created: &[&str]| {
        for (from, to) in moved.iter().rev() {
            let _ = fs::rename(dir.join(to), dir.join(from));
        }
        for f in created {
            let _ = fs::remove_file(dir.join(f));
        }
    };
    write_files(dir, &[(NODE_FILE, &m.node_text)]).map_err(|e| refuse(500, e.message()))?;
    if let Err(e) = write_files(dir, &[(PROJECT_FILE, &m.project_text)]) {
        undo(&[], &[NODE_FILE]);
        return Err(refuse(500, e.message()));
    }
    let mut moved: Vec<(String, String)> = Vec::new();
    for (from, to) in &m.moves {
        if let Err(e) = fs::rename(dir.join(from), dir.join(to)) {
            undo(&moved, &[PROJECT_FILE, NODE_FILE]);
            return Err(refuse(500, format!("could not move {from} to {to}: {e}; nothing was changed")));
        }
        moved.push((from.clone(), to.clone()));
    }
    Ok(())
}

/// The API's migrate: `dry_run` returns the report; otherwise the `If-Match` revision is checked, the files are
/// written and moved, and the change is audited (an unaudited migration is undone).
pub fn migrate_with_audit(
    dir: &Path,
    audit: &AuditLog,
    actor: &Actor,
    dry_run: bool,
    if_match: Option<&str>,
) -> Result<(Json, String), MigrationError> {
    let m = plan(dir)?;
    if dry_run {
        return Ok((m.report(false), config_revision(dir)));
    }
    let current = config_revision(dir);
    check_if_match(if_match, &current).map_err(|e| refuse(e.status(), e.message()))?;
    apply(&m)?;
    let revision = config_revision(dir);
    let mut files = vec![NODE_FILE.to_string(), PROJECT_FILE.to_string()];
    files.extend(m.moves.iter().map(|(_, to)| to.clone()));
    let entry = Change {
        action: "project.migrate".into(),
        target: "v1 -> v2".into(),
        revision: Some(revision.clone()),
        files: Some(files),
        changes: Some(vec![
            json!({"path": "", "old": {"layout": "v1", "files": m.moves.iter().map(|(f, _)| f).collect::<Vec<_>>()},
                                  "new": {"layout": "v2", "files": [PROJECT_FILE, NODE_FILE]}}),
        ]),
        detail: None,
    };
    if let Err(e) = audit.record(actor, &entry) {
        // an unaudited change is not made: move everything back
        for (from, to) in m.moves.iter().rev() {
            let _ = fs::rename(dir.join(to), dir.join(from));
        }
        for f in [PROJECT_FILE, NODE_FILE] {
            let _ = fs::remove_file(dir.join(f));
        }
        return Err(refuse(503, format!("the audit log cannot be written, so the change was not made: {e}")));
    }
    Ok((m.report(true), revision))
}
