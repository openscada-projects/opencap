//! Configuration writes (G7, slices 2 to 4): channels, devices and tags. One change = read `devices.json` under a lock,
//! check `If-Match`, apply the change, validate the result by loading it as the engine would,
//! write the files atomically (`.bak` kept), then record it in the audit log. A change that
//! fails at any step leaves the files as they were. The map, the overrides and
//! imports are later slices; a channel rename and a channel whose devices have map or override
//! entries are refused (409) until the YAML editing exists.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Map, Value as Json};

use super::audit::{Actor, AuditLog, Change};
use super::device_limits;
use super::loader::{from_json, is_v2, load_v1, DEVICES_FILE, MAP_FILE, OVERRIDES_FILE, POLLER_FILE, PROJECT_FILE};
use super::models::{DeviceMap, DeviceMapEntry, DeviceOverride, DevicesFile, Overrides};
use super::writer::{check_if_match, write_files, WriteError};
use super::{config_revision, reader::without_nulls};

/// Why a change was refused or failed, in the shape the API answers with.
#[derive(Debug)]
pub struct WriteFailure {
    pub status: u16,
    pub message: String,
    /// pydantic-style `{"loc": [...], "msg", "type"}` entries (422).
    pub errors: Vec<Json>,
}

impl WriteFailure {
    pub(super) fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), errors: Vec::new() }
    }

    pub(super) fn invalid(message: impl Into<String>, loc: &[&str]) -> Self {
        let message = message.into();
        let errors = vec![json!({"loc": loc, "msg": message, "type": "value_error"})];
        Self { status: 422, message, errors }
    }
}

impl From<WriteError> for WriteFailure {
    fn from(e: WriteError) -> Self {
        Self::new(e.status(), e.message())
    }
}

/// What a change did: the body of the write answer.
#[derive(Debug)]
pub struct Outcome {
    pub action: String,
    pub target: String,
    pub revision: String,
    pub files: Vec<String>,
    pub changes: Vec<Json>,
    pub warnings: Vec<String>,
    pub data: Json,
    /// YAML files whose comments could not be kept (the old text is in `<name>.bak`).
    pub comments_lost: Vec<String>,
}

impl Outcome {
    pub fn body(&self) -> Json {
        let mut o = json!({"ok": true, "action": self.action, "target": self.target, "revision": self.revision,
            "files": self.files, "changes": self.changes, "truncated": 0, "warnings": self.warnings});
        if !self.data.is_null() {
            o["data"] = self.data.clone();
        }
        if !self.comments_lost.is_empty() {
            o["comments_lost"] = json!(self.comments_lost);
        }
        o
    }
}

/// What `tags:generate` does with a tag the device already has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDuplicate {
    /// Refuse the whole change (409), nothing is written.
    Fail,
    /// Keep the existing tag, leave the new one out.
    Skip,
    /// Put the new tag in the old one's place.
    Replace,
}

impl OnDuplicate {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "fail" => Some(Self::Fail),
            "skip" => Some(Self::Skip),
            "replace" => Some(Self::Replace),
            _ => None,
        }
    }
}

/// One proposed tag and what generating it would do.
#[derive(Debug, Clone)]
pub struct GeneratedRow {
    pub tag: Json,
    /// `new`, `replace` (an existing tag of this name would be replaced), `duplicate` (the device has the name
    /// and it is kept, or refused with `on_duplicate: fail`) or `invalid` (the driver cannot plan it).
    pub status: &'static str,
    pub reason: Option<String>,
}

/// The classification of a batch of proposed tags against a device (the dry run of `tags:generate`).
#[derive(Debug)]
pub struct GeneratePreview {
    pub rows: Vec<GeneratedRow>,
    pub revision: String,
}

pub struct ConfigWriter {
    pub(super) dir: PathBuf,
    pub(super) lock: Mutex<()>,
    tag_check: Option<TagCheck>,
    device_check: Option<DeviceCheck>,
}

/// Asks the engine's driver to plan one device (given as JSON): `(tag name, reason)` for each tag it
/// cannot read (an address the driver does not parse, a dtype it cannot serve).
pub type TagCheck = std::sync::Arc<dyn Fn(&Json) -> Vec<(String, String)> + Send + Sync>;

/// Asks the engine's driver whether it accepts a device (given as JSON) at all: `Some(reason)` for parameters it
/// refuses. `None` also for a driver this build does not have.
pub type DeviceCheck = std::sync::Arc<dyn Fn(&Json) -> Option<String> + Send + Sync>;

/// `devices.json` text as the Python engine writes it: indent 2, one tag per line.
pub fn devices_json_text(doc: &Json) -> String {
    let mut doc = doc.clone();
    let mut lines: Vec<String> = Vec::new();
    let nonce = format!("@@{:x}", doc.to_string().len() ^ 0x5bd1_e995);
    if let Some(channels) = doc.get_mut("channels").and_then(Json::as_array_mut) {
        for ch in channels {
            for dev in ch.get_mut("devices").and_then(Json::as_array_mut).into_iter().flatten() {
                if let Some(tags) = dev.get_mut("tags").and_then(Json::as_array_mut) {
                    for tag in tags.iter_mut() {
                        lines.push(tag.to_string());
                        *tag = Json::String(format!("{nonce}:{}@@", lines.len() - 1));
                    }
                }
            }
        }
    }
    let pretty = serde_json::to_string_pretty(&doc).unwrap_or_default();
    // One pass over the text, putting each tag line where its placeholder stands. (A `replacen` per tag copied the
    // whole text once per tag: 22,000 tags of a plant made every write take 14 to 28 s.)
    let marker = format!("\"{nonce}:");
    let mut text = String::with_capacity(pretty.len() + lines.iter().map(String::len).sum::<usize>() + 1);
    let mut rest = pretty.as_str();
    while let Some(pos) = rest.find(&marker) {
        let after = &rest[pos + marker.len()..];
        let line = after
            .find("@@\"")
            .and_then(|end| after[..end].parse::<usize>().ok().map(|i| (i, end)))
            .and_then(|(i, end)| lines.get(i).map(|l| (l, end)));
        match line {
            Some((l, end)) => {
                text.push_str(&rest[..pos]);
                text.push_str(l);
                rest = &after[end + 3..];
            }
            None => {
                // not one of ours (a string of the document that happens to start like the marker): keep it
                text.push_str(&rest[..pos + marker.len()]);
                rest = after;
            }
        }
    }
    text.push_str(rest);
    text.push('\n');
    text
}

/// Does this YAML text have a comment (a `#` that starts a line or follows a space, outside quotes)?
pub(super) fn yaml_has_comments(text: &str) -> bool {
    text.lines().any(|line| {
        let (mut quote, mut prev) = (None::<char>, ' ');
        for c in line.chars() {
            match (quote, c) {
                (None, '\'' | '"') => quote = Some(c),
                (Some(q), c) if c == q => quote = None,
                (None, '#') if prev == ' ' || prev == '\t' => return true,
                _ => {}
            }
            prev = c;
        }
        false
    })
}

/// Every write grant of a devices document: `device id` → its `writes` block, `device id#tag` → its `write` block,
/// plus the names of all devices and tags (to tell a deleted thing from one that lost its grant).
fn grants_of(doc: &Json) -> (std::collections::BTreeMap<String, Json>, std::collections::BTreeSet<String>) {
    let (mut grants, mut names) = (std::collections::BTreeMap::new(), std::collections::BTreeSet::new());
    for dev in
        doc["channels"].as_array().into_iter().flatten().flat_map(|c| c["devices"].as_array().into_iter().flatten())
    {
        let id = dev["id"].as_str().unwrap_or_default().to_string();
        names.insert(id.clone());
        if !dev["writes"].is_null() {
            grants.insert(id.clone(), dev["writes"].clone());
        }
        for tag in dev["tags"].as_array().into_iter().flatten() {
            let key = format!("{id}#{}", tag["name"].as_str().unwrap_or_default());
            names.insert(key.clone());
            if !tag["write"].is_null() {
                grants.insert(key, tag["write"].clone());
            }
        }
    }
    (grants, names)
}

/// RFC 0002 §14.2: no route of the API adds, changes or drops a write grant (`writes` of a device, `write` of a tag):
/// they are set in `project.json` on the node. Deleting a device, tag or channel takes its grants with it.
fn check_grants_unchanged(old: &Json, new: &Json) -> Result<(), WriteFailure> {
    let ((old_g, _), (new_g, new_names)) = (grants_of(old), grants_of(new));
    for (key, grant) in &new_g {
        if old_g.get(key) != Some(grant) {
            return Err(WriteFailure::invalid(
                format!(
                    "{key}: write grants cannot be added or changed through the API; set them in project.json on the node"
                ),
                &["body"],
            ));
        }
    }
    for key in old_g.keys() {
        if !new_g.contains_key(key) && new_names.contains(key) {
            return Err(WriteFailure::invalid(
                format!("{key}: write grants cannot be removed through the API; set them in project.json on the node"),
                &["body"],
            ));
        }
    }
    Ok(())
}

impl ConfigWriter {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), lock: Mutex::new(()), tag_check: None, device_check: None }
    }

    /// Tag writes then run the device's driver planner on the tags they touch (422 with its reason).
    pub fn with_tag_check(mut self, check: TagCheck) -> Self {
        self.tag_check = Some(check);
        self
    }

    /// Device writes then refuse a device whose driver does not accept it (422, field `params`).
    pub fn with_device_check(mut self, check: DeviceCheck) -> Self {
        self.device_check = Some(check);
        self
    }

    /// The settings of a device a write makes or changes (`old` = `None`: a new device) must be ones a device can run
    /// with, and its driver must accept it. `at` is where the device is in the request body. Every fault is reported.
    fn check_device(&self, new: &Json, old: Option<&Json>, channel: &str, at: &[String]) -> Result<(), WriteFailure> {
        let mut faults: Vec<(&str, String)> = device_limits::setting_faults(new, old);
        if old.is_none() {
            if let Some(why) = new["name"].as_str().and_then(device_limits::name_fault) {
                faults.insert(0, ("name", why));
            }
        }
        let driver_input_changed =
            old.is_none_or(|o| ["driver", "params", "host", "port"].iter().any(|k| o.get(k) != new.get(k)));
        if faults.is_empty() && driver_input_changed {
            if let Some(check) = &self.device_check {
                let mut dev = new.clone();
                if let Some(o) = dev.as_object_mut() {
                    o.entry("channel").or_insert_with(|| json!(channel));
                    o.entry("tags").or_insert_with(|| json!([]));
                }
                if let Some(why) = check(&dev) {
                    faults.push(("params", why));
                }
            }
        }
        let old_tags = old.and_then(|o| o["tags"].as_array());
        let mut tag_faults: Vec<(String, String)> = Vec::new();
        for tag in new["tags"].as_array().into_iter().flatten() {
            if old_tags.is_some_and(|t| t.contains(tag)) {
                continue;
            }
            if let Some(why) = device_limits::tag_scan_fault(tag) {
                tag_faults.push((tag["name"].as_str().unwrap_or_default().to_string(), why));
            }
        }
        if faults.is_empty() && tag_faults.is_empty() {
            return Ok(());
        }
        let loc =
            |tail: &[&str]| -> Vec<String> { at.iter().cloned().chain(tail.iter().map(|s| s.to_string())).collect() };
        let mut errors: Vec<Json> =
            faults.iter().map(|(f, m)| json!({"loc": loc(&[f]), "msg": m, "type": "value_error"})).collect();
        errors
            .extend(tag_faults.iter().map(|(n, m)| json!({"loc": loc(&["tags", n]), "msg": m, "type": "value_error"})));
        let message = errors.iter().filter_map(|e| e["msg"].as_str()).collect::<Vec<_>>().join("; ");
        Err(WriteFailure { status: 422, message, errors })
    }

    /// `names` of `dev` (a device object of the new document) must plan without `bad_config`.
    fn check_tags(&self, dev: &Json, channel: &str, names: &[String]) -> Result<(), WriteFailure> {
        let Some(check) = &self.tag_check else { return Ok(()) };
        let mut dev = dev.clone();
        if let Some(o) = dev.as_object_mut() {
            o.entry("channel").or_insert_with(|| json!(channel));
        }
        for (name, reason) in check(&dev) {
            if names.contains(&name) {
                return Err(WriteFailure::invalid(format!("tag {name:?}: {reason}"), &["tags", &name]));
            }
        }
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file the devices document lives in: `devices.json` of a v1 config, `project.json` of a project v2.
    pub(super) fn devices_file(&self) -> &'static str {
        if is_v2(&self.dir) {
            PROJECT_FILE
        } else {
            DEVICES_FILE
        }
    }

    /// The text of `devices_file()` with `dumped` (a validated devices document) in it: a project v2 keeps its other
    /// sections (streams, alarms, ...) and takes the new `channels` and `excluded`.
    pub(super) fn render_devices(&self, dumped: &Json) -> Result<String, WriteFailure> {
        if !is_v2(&self.dir) {
            return Ok(devices_json_text(dumped));
        }
        let mut project = super::stream_edit::read_project(&self.dir)?;
        let Some(o) = project.as_object_mut() else {
            return Err(WriteFailure::new(409, format!("{PROJECT_FILE} is not an object; fix it by hand first")));
        };
        o.insert("channels".into(), dumped["channels"].clone());
        let excluded = dumped["excluded"].as_array().is_some_and(|e| !e.is_empty());
        if excluded || o.contains_key("excluded") {
            o.insert("excluded".into(), dumped["excluded"].clone());
        }
        Ok(devices_json_text(&project))
    }

    pub(super) fn read_devices(&self) -> Result<Json, WriteFailure> {
        if is_v2(&self.dir) {
            // the devices document of a project v2 is its channels (and the devices the import left out)
            let project = super::stream_edit::read_project(&self.dir)?;
            return Ok(json!({
                "version": 1,
                "channels": project.get("channels").cloned().unwrap_or_else(|| json!([])),
                "excluded": project.get("excluded").cloned().unwrap_or_else(|| json!([])),
            }));
        }
        let path = self.dir.join(DEVICES_FILE);
        if !path.exists() {
            return Ok(json!({"version": 1, "channels": [], "excluded": []}));
        }
        let raw = fs::read(&path).map_err(|e| WriteFailure::new(503, format!("cannot read {DEVICES_FILE}: {e}")))?;
        let raw = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&raw);
        serde_json::from_slice(raw)
            .map_err(|e| WriteFailure::new(409, format!("{DEVICES_FILE} is invalid; fix it by hand first: {e}")))
    }

    /// The new document, validated twice: as the model (names, fields) and by loading the whole
    /// directory with it in place of the old one, as the engine would at start-up.
    fn validate(&self, doc: Json) -> Result<(Json, Vec<String>), WriteFailure> {
        let file = self.devices_file();
        let model: DevicesFile = from_json(doc).map_err(|e| WriteFailure::invalid(e, &[file]))?;
        let dumped = without_nulls(serde_json::to_value(&model).map_err(|e| WriteFailure::new(500, e.to_string()))?);
        let warnings = self.probe(&[(file, &self.render_devices(&dumped)?)])?;
        Ok((dumped, warnings))
    }

    /// Load the directory as the engine would, with `texts` in place of those files; returns the load's warnings.
    pub(super) fn probe(&self, texts: &[(&str, &str)]) -> Result<Vec<String>, WriteFailure> {
        if is_v2(&self.dir) {
            let text = match texts.iter().find(|(n, _)| *n == PROJECT_FILE) {
                Some((_, t)) => (*t).to_string(),
                None => fs::read_to_string(self.dir.join(PROJECT_FILE))
                    .map_err(|e| WriteFailure::new(503, format!("cannot read {PROJECT_FILE}: {e}")))?,
            };
            return self.probe_project("channels", &text, "");
        }
        let probe = super::writer::scratch_dir("opencap-probe");
        let result = (|| {
            fs::create_dir_all(&probe).map_err(|e| WriteFailure::new(500, e.to_string()))?;
            for name in [POLLER_FILE, DEVICES_FILE, MAP_FILE, OVERRIDES_FILE] {
                let from = self.dir.join(name);
                if from.exists() && !texts.iter().any(|(n, _)| *n == name) {
                    fs::copy(&from, probe.join(name)).map_err(|e| WriteFailure::new(500, e.to_string()))?;
                }
            }
            for (name, text) in texts {
                fs::write(probe.join(name), text).map_err(|e| WriteFailure::new(500, e.to_string()))?;
            }
            load_v1(&probe).map_err(|e| WriteFailure::invalid(e.to_string(), &[]))
        })();
        let _ = fs::remove_dir_all(&probe);
        Ok(result?.warnings)
    }

    fn run(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        action: &str,
        target: &str,
        if_match: Option<&str>,
        apply: impl FnOnce(&mut Json) -> Result<(Json, Json, Json), WriteFailure>,
    ) -> Result<Outcome, WriteFailure> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = config_revision(&self.dir);
        check_if_match(if_match, &current)?;
        let old_doc = self.read_devices()?;
        let mut doc = old_doc.clone();
        let (before, after, data) = apply(&mut doc)?;
        if is_v2(&self.dir) {
            check_grants_unchanged(&old_doc, &doc)?;
        }
        let (dumped, warnings) = self.validate(doc)?;
        let file = self.devices_file();
        let old_text = fs::read_to_string(self.dir.join(file)).ok();
        let new_text = self.render_devices(&dumped)?;
        if old_text.as_deref() == Some(new_text.as_str()) {
            return Ok(Outcome {
                action: action.into(),
                target: target.into(),
                revision: current,
                files: Vec::new(),
                changes: Vec::new(),
                warnings,
                data,
                comments_lost: Vec::new(),
            });
        }
        write_files(&self.dir, &[(file, &new_text)])?;
        let revision = config_revision(&self.dir);
        let changes = vec![json!({"path": "", "old": before, "new": after})];
        let files = vec![file.to_string()];
        let entry = Change {
            action: action.into(),
            target: target.into(),
            revision: Some(revision.clone()),
            files: Some(files.clone()),
            changes: Some(changes.clone()),
            detail: None,
        };
        if let Err(e) = audit.record(actor, &entry) {
            // an unaudited change is not made: put the old file back
            let restore = old_text.unwrap_or_else(|| devices_json_text(&old_doc));
            let _ = write_files(&self.dir, &[(file, &restore)]);
            return Err(WriteFailure::new(
                503,
                format!("the audit log cannot be written, so the change was not made: {e}"),
            ));
        }
        Ok(Outcome {
            action: action.into(),
            target: target.into(),
            revision,
            files,
            changes,
            warnings,
            data,
            comments_lost: Vec::new(),
        })
    }

    /// One change to `devices_map.yaml` or `overrides.yaml`. `apply` sees the devices document (to check
    /// that a device exists) and the YAML document as a JSON object. The file is written with
    /// `serde_yaml_ng`: comments and layout are not kept, so when the old text had comments the answer and
    /// the audit line carry `comments_lost`, and the old text stays in `<file>.bak`.
    #[allow(clippy::too_many_arguments)] // the audit pair, the file, the target, the precondition and the change
    fn run_yaml(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        file: &'static str,
        action: &str,
        target: &str,
        if_match: Option<&str>,
        apply: impl FnOnce(&mut Json, &mut Map<String, Json>) -> Result<(Json, Json, Json), WriteFailure>,
    ) -> Result<Outcome, WriteFailure> {
        if is_v2(&self.dir) {
            return Err(WriteFailure::new(
                409,
                format!(
                    "a project v2 has no {file}: its values are fields of the device (publish.sub_device_id, the \
                     overrides): change the device with PUT /api/v1/channels/{{channel}}/devices/{{device}}"
                ),
            ));
        }
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = config_revision(&self.dir);
        check_if_match(if_match, &current)?;
        let mut devices = self.read_devices()?;
        let path = self.dir.join(file);
        let old_doc = super::loader::read_yaml(&path)
            .map_err(|e| WriteFailure::new(409, format!("{file} is invalid; fix it by hand first: {e}")))?;
        let old_text = fs::read_to_string(&path).ok();
        let mut doc = old_doc.clone();
        let (before, after, data) = apply(&mut devices, &mut doc)?;
        let value = Json::Object(doc.clone());
        let model_check = if file == MAP_FILE {
            from_json::<DeviceMap>(value.clone()).map(|_| ())
        } else {
            from_json::<Overrides>(value.clone()).and_then(|o| o.validate())
        };
        model_check.map_err(|e| WriteFailure::invalid(e, &[file]))?;
        let new_text = serde_yaml_ng::to_string(&doc).map_err(|e| WriteFailure::new(500, e.to_string()))?;
        let new_text = if doc.is_empty() { String::new() } else { new_text };
        let warnings = self.probe(&[(file, &new_text)])?;
        if doc == old_doc {
            return Ok(Outcome {
                action: action.into(),
                target: target.into(),
                revision: current,
                files: Vec::new(),
                changes: Vec::new(),
                warnings,
                data,
                comments_lost: Vec::new(),
            });
        }
        let has_comments = old_text.as_deref().is_some_and(yaml_has_comments);
        let mut warnings = warnings;
        let comments_lost = if has_comments { vec![file.to_string()] } else { Vec::new() };
        if has_comments {
            warnings.push(format!("{file}: comments could not be kept; the old text is in {file}.bak"));
        }
        write_files(&self.dir, &[(file, &new_text)])?;
        let revision = config_revision(&self.dir);
        let changes = vec![json!({"path": "", "old": before, "new": after})];
        let files = vec![file.to_string()];
        let entry = Change {
            action: action.into(),
            target: target.into(),
            revision: Some(revision.clone()),
            files: Some(files.clone()),
            changes: Some(changes.clone()),
            detail: (!comments_lost.is_empty()).then(|| json!({"comments_lost": comments_lost})),
        };
        if let Err(e) = audit.record(actor, &entry) {
            let restore = old_text.unwrap_or_default();
            let _ = write_files(&self.dir, &[(file, &restore)]);
            return Err(WriteFailure::new(
                503,
                format!("the audit log cannot be written, so the change was not made: {e}"),
            ));
        }
        Ok(Outcome {
            action: action.into(),
            target: target.into(),
            revision,
            files,
            changes,
            warnings,
            data,
            comments_lost,
        })
    }

    /// One change that may touch `devices.json` and, in the same atomic write, `devices_map.yaml` and
    /// `overrides.yaml` (a delete takes the entries that name the deleted thing with it). `apply` edits the
    /// three documents and returns the changes it made (`{path, old, new}`) and the answer's `data`.
    ///
    /// Everything is validated as the engine would load it (the three new texts together), only the files that
    /// changed are written (together: one that fails puts the others back), each keeps `<name>.bak`, and an
    /// audit line that cannot be written puts every file back. A YAML file that had comments is rewritten
    /// without them (the old text is in its `.bak`): `comments_lost` says so.
    #[allow(clippy::type_complexity)] // the three documents and what the change reports
    fn run_all(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        action: &str,
        target: &str,
        if_match: Option<&str>,
        apply: impl FnOnce(
            &mut Json,
            &mut Map<String, Json>,
            &mut Map<String, Json>,
        ) -> Result<(Vec<Json>, Json), WriteFailure>,
    ) -> Result<Outcome, WriteFailure> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = config_revision(&self.dir);
        check_if_match(if_match, &current)?;
        let old_devices = self.read_devices()?;
        let yaml = |file: &str| {
            super::loader::read_yaml(&self.dir.join(file))
                .map_err(|e| WriteFailure::new(409, format!("{file} is invalid; fix it by hand first: {e}")))
        };
        let (old_map, old_ov) = (yaml(MAP_FILE)?, yaml(OVERRIDES_FILE)?);
        let old_text = |file: &str| fs::read_to_string(self.dir.join(file)).ok();
        let dev_file = self.devices_file();
        let (old_dev_text, old_map_text, old_ov_text) =
            (old_text(dev_file), old_text(MAP_FILE), old_text(OVERRIDES_FILE));
        let (mut devices, mut map, mut ov) = (old_devices.clone(), old_map.clone(), old_ov.clone());
        let (changes, data) = apply(&mut devices, &mut map, &mut ov)?;
        if is_v2(&self.dir) {
            check_grants_unchanged(&old_devices, &devices)?;
        }
        // the new documents, as the models know them
        let dumped = without_nulls(
            serde_json::to_value(
                from_json::<DevicesFile>(devices).map_err(|e| WriteFailure::invalid(e, &[DEVICES_FILE]))?,
            )
            .map_err(|e| WriteFailure::new(500, e.to_string()))?,
        );
        from_json::<DeviceMap>(Json::Object(map.clone())).map_err(|e| WriteFailure::invalid(e, &[MAP_FILE]))?;
        from_json::<Overrides>(Json::Object(ov.clone()))
            .and_then(|o| o.validate())
            .map_err(|e| WriteFailure::invalid(e, &[OVERRIDES_FILE]))?;
        let yaml_text = |doc: &Map<String, Json>| -> Result<String, WriteFailure> {
            if doc.is_empty() {
                Ok(String::new())
            } else {
                serde_yaml_ng::to_string(doc).map_err(|e| WriteFailure::new(500, e.to_string()))
            }
        };
        let new_dev_text = self.render_devices(&dumped)?;
        let (new_map_text, new_ov_text) = (yaml_text(&map)?, yaml_text(&ov)?);
        let dev_changed = old_dev_text.as_deref() != Some(new_dev_text.as_str());
        let map_changed = map != old_map;
        let ov_changed = ov != old_ov;
        let mut texts: Vec<(&str, &str)> = Vec::new();
        if dev_changed {
            texts.push((dev_file, &new_dev_text));
        }
        if map_changed {
            texts.push((MAP_FILE, &new_map_text));
        }
        if ov_changed {
            texts.push((OVERRIDES_FILE, &new_ov_text));
        }
        let mut warnings = self.probe(&texts)?;
        if texts.is_empty() {
            return Ok(Outcome {
                action: action.into(),
                target: target.into(),
                revision: current,
                files: Vec::new(),
                changes: Vec::new(),
                warnings,
                data,
                comments_lost: Vec::new(),
            });
        }
        let mut comments_lost = Vec::new();
        for (file, old) in [(MAP_FILE, &old_map_text), (OVERRIDES_FILE, &old_ov_text)] {
            if texts.iter().any(|(f, _)| *f == file) && old.as_deref().is_some_and(yaml_has_comments) {
                comments_lost.push(file.to_string());
                warnings.push(format!("{file}: comments could not be kept; the old text is in {file}.bak"));
            }
        }
        write_files(&self.dir, &texts)?;
        let revision = config_revision(&self.dir);
        let files: Vec<String> = texts.iter().map(|(f, _)| f.to_string()).collect();
        let entry = Change {
            action: action.into(),
            target: target.into(),
            revision: Some(revision.clone()),
            files: Some(files.clone()),
            changes: Some(changes.clone()),
            detail: (!comments_lost.is_empty()).then(|| json!({"comments_lost": comments_lost})),
        };
        if let Err(e) = audit.record(actor, &entry) {
            // an unaudited change is not made: put every file back as it was
            let restore: Vec<(&str, String)> = texts
                .iter()
                .map(|(f, _)| {
                    let old = match *f {
                        MAP_FILE => &old_map_text,
                        OVERRIDES_FILE => &old_ov_text,
                        _ => &old_dev_text,
                    };
                    (
                        *f,
                        old.clone().unwrap_or_else(|| {
                            if *f == dev_file {
                                devices_json_text(&old_devices)
                            } else {
                                String::new()
                            }
                        }),
                    )
                })
                .collect();
            let refs: Vec<(&str, &str)> = restore.iter().map(|(f, t)| (*f, t.as_str())).collect();
            let _ = write_files(&self.dir, &refs);
            return Err(WriteFailure::new(
                503,
                format!("the audit log cannot be written, so the change was not made: {e}"),
            ));
        }
        Ok(Outcome {
            action: action.into(),
            target: target.into(),
            revision,
            files,
            changes,
            warnings,
            data,
            comments_lost,
        })
    }

    fn device_exists(devices: &Json, id: &str) -> bool {
        devices["channels"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|c| c["devices"].as_array().into_iter().flatten())
            .any(|d| d["id"] == json!(id))
    }

    fn section<'a>(doc: &'a mut Map<String, Json>, key: &str) -> &'a mut Map<String, Json> {
        if !doc.get(key).is_some_and(Json::is_object) {
            doc.insert(key.into(), json!({}));
        }
        doc.get_mut(key).and_then(Json::as_object_mut).expect("a section is an object")
    }

    fn strip_nulls(v: Json) -> Json {
        without_nulls(v)
    }

    /// `PUT /map/defaults`: the body replaces `defaults` of `devices_map.yaml`.
    pub fn put_map_defaults(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        body: &Json,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        let defaults = Self::strip_nulls(body.clone());
        if !defaults.is_object() {
            return Err(WriteFailure::invalid("defaults must be a JSON object", &[]));
        }
        self.run_yaml(audit, actor, MAP_FILE, "map.defaults", "defaults", if_match, |_, doc| {
            let before = doc.get("defaults").cloned().unwrap_or_else(|| json!({}));
            doc.insert("defaults".into(), defaults.clone());
            Ok((before, defaults.clone(), defaults.clone()))
        })
    }

    /// `PUT` (replace) or `PATCH` (merge patch, 404 when there is no entry) of one device's map entry.
    pub fn put_map_entry(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        body: &Json,
        partial: bool,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        if !body.is_object() {
            return Err(WriteFailure::invalid("map entry must be a JSON object", &[]));
        }
        let action = if partial { "map.update" } else { "map.put" };
        self.run_yaml(audit, actor, MAP_FILE, action, id, if_match, |devices, doc| {
            if !Self::device_exists(devices, id) {
                return Err(WriteFailure::new(404, format!("unknown device {id:?}")));
            }
            let section = Self::section(doc, "devices");
            let old = section.get(id).cloned();
            if partial && old.is_none() {
                return Err(WriteFailure::new(
                    404,
                    format!("{MAP_FILE} has no entry for {id:?} (use PUT to create it)"),
                ));
            }
            let merged =
                if partial { Self::merge_patch(old.as_ref().unwrap_or(&Json::Null), body) } else { body.clone() };
            let entry = Self::strip_nulls(merged);
            from_json::<DeviceMapEntry>(entry.clone()).map_err(|e| WriteFailure::invalid(e, &[]))?;
            section.insert(id.into(), entry.clone());
            Ok((old.unwrap_or(Json::Null), entry.clone(), entry))
        })
    }

    pub fn delete_map_entry(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        self.run_yaml(audit, actor, MAP_FILE, "map.delete", id, if_match, |_, doc| {
            let removed = Self::section(doc, "devices")
                .remove(id)
                .ok_or_else(|| WriteFailure::new(404, format!("{MAP_FILE} has no entry for {id:?}")))?;
            Ok((removed, Json::Null, Json::Null))
        })
    }

    /// `PUT` (replace) or `PATCH` (merge patch, 404 when there is none) of a device's override.
    pub fn put_device_override(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        body: &Json,
        partial: bool,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        if !body.is_object() {
            return Err(WriteFailure::invalid("override must be a JSON object", &[]));
        }
        let action = if partial { "override.update" } else { "override.put" };
        self.run_yaml(audit, actor, OVERRIDES_FILE, action, id, if_match, |devices, doc| {
            if !Self::device_exists(devices, id) {
                return Err(WriteFailure::new(404, format!("unknown device {id:?}")));
            }
            let section = Self::section(doc, "devices");
            let old = section.get(id).cloned();
            if partial && old.is_none() {
                return Err(WriteFailure::new(
                    404,
                    format!("{OVERRIDES_FILE} has no override for {id:?} (use PUT to create it)"),
                ));
            }
            let merged =
                if partial { Self::merge_patch(old.as_ref().unwrap_or(&Json::Null), body) } else { body.clone() };
            let ov = Self::strip_nulls(merged);
            from_json::<DeviceOverride>(ov.clone()).map_err(|e| WriteFailure::invalid(e, &[]))?;
            section.insert(id.into(), ov.clone());
            Ok((old.unwrap_or(Json::Null), ov.clone(), ov))
        })
    }

    pub fn delete_device_override(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        self.run_yaml(audit, actor, OVERRIDES_FILE, "override.delete", id, if_match, |_, doc| {
            let removed = Self::section(doc, "devices")
                .remove(id)
                .ok_or_else(|| WriteFailure::new(404, format!("{OVERRIDES_FILE} has no override for {id:?}")))?;
            Ok((removed, Json::Null, Json::Null))
        })
    }

    /// `PUT /overrides/channels/{c}`: only `enabled` (a boolean) can be overridden per channel.
    pub fn put_channel_override(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        name: &str,
        body: &Json,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        let obj =
            body.as_object().ok_or_else(|| WriteFailure::invalid("channel override must be a JSON object", &[]))?;
        if let Some(k) = obj.keys().find(|k| k.as_str() != "enabled") {
            return Err(WriteFailure::invalid("only 'enabled' can be overridden per channel", &[k.as_str()]));
        }
        let Some(enabled) = obj.get("enabled").and_then(Json::as_bool) else {
            return Err(WriteFailure::invalid("enabled must be true or false", &["enabled"]));
        };
        self.run_yaml(audit, actor, OVERRIDES_FILE, "override.channel", name, if_match, |devices, doc| {
            let known = devices["channels"].as_array().into_iter().flatten().any(|c| c["name"] == json!(name));
            if !known {
                return Err(WriteFailure::new(404, format!("unknown channel {name:?}")));
            }
            let section = Self::section(doc, "channels");
            let old = section.get(name).cloned();
            let new = json!({"enabled": enabled});
            section.insert(name.into(), new.clone());
            Ok((old.unwrap_or(Json::Null), new.clone(), new))
        })
    }

    pub fn delete_channel_override(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        name: &str,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        self.run_yaml(audit, actor, OVERRIDES_FILE, "override.channel_delete", name, if_match, |_, doc| {
            let removed = Self::section(doc, "channels").remove(name).ok_or_else(|| {
                WriteFailure::new(404, format!("{OVERRIDES_FILE} has no override for channel {name:?}"))
            })?;
            Ok((removed, Json::Null, Json::Null))
        })
    }

    fn channel_name(doc: &Json, ci: usize) -> String {
        doc["channels"][ci]["name"].as_str().unwrap_or_default().to_string()
    }

    fn channels(doc: &mut Json) -> &mut Vec<Json> {
        if !doc["channels"].is_array() {
            doc["channels"] = json!([]);
        }
        doc["channels"].as_array_mut().expect("channels is an array")
    }

    fn name_of(body: &Map<String, Json>) -> Result<String, WriteFailure> {
        match body.get("name").and_then(Json::as_str) {
            Some(n) if n.contains('/') => Err(WriteFailure::invalid(
                "'/' is not allowed in a channel name (device ids are '<channel>/<device>')",
                &["name"],
            )),
            Some(n) if !n.trim().is_empty() => Ok(n.to_string()),
            _ => Err(WriteFailure::invalid("channel name is required", &["name"])),
        }
    }

    fn find_channel<'a>(doc: &'a mut Json, name: &str) -> Result<&'a mut Json, WriteFailure> {
        Self::channels(doc)
            .iter_mut()
            .find(|c| c["name"] == json!(name))
            .ok_or_else(|| WriteFailure::new(404, format!("unknown channel {name:?}")))
    }

    fn device_name(body: &Map<String, Json>) -> Result<String, WriteFailure> {
        match body.get("name").and_then(Json::as_str) {
            Some(n) if n.contains('/') => Err(WriteFailure::invalid(
                "'/' is not allowed in a device name (device ids are '<channel>/<device>')",
                &["name"],
            )),
            Some(n) if !n.trim().is_empty() => Ok(n.to_string()),
            _ => Err(WriteFailure::invalid("device name is required", &["name"])),
        }
    }

    fn non_empty(body: &Map<String, Json>, key: &str) -> Result<(), WriteFailure> {
        match body.get(key).and_then(Json::as_str) {
            Some(v) if v.trim().is_empty() => Err(WriteFailure::invalid(format!("{key} must not be empty"), &[key])),
            _ => Ok(()),
        }
    }

    /// RFC 7386: objects merge, `null` removes a key, anything else replaces.
    fn merge_patch(target: &Json, patch: &Json) -> Json {
        let Some(p) = patch.as_object() else { return patch.clone() };
        let mut out = target.as_object().cloned().unwrap_or_default();
        for (k, v) in p {
            if v.is_null() {
                out.remove(k);
            } else {
                let merged = Self::merge_patch(out.get(k).unwrap_or(&Json::Null), v);
                out.insert(k.clone(), merged);
            }
        }
        Json::Object(out)
    }

    pub fn create_device(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        channel: &str,
        body: &Json,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        let mut dev =
            body.as_object().cloned().ok_or_else(|| WriteFailure::invalid("device must be a JSON object", &[]))?;
        if dev.get("channel").is_some_and(|c| c != &json!(channel)) {
            return Err(WriteFailure::invalid(
                format!("channel comes from the URL: must be {channel:?}"),
                &["channel"],
            ));
        }
        let name = Self::device_name(&dev)?;
        Self::non_empty(&dev, "host")?;
        let id = format!("{channel}/{name}");
        if dev.get("id").is_some_and(|v| v != &json!(id)) {
            return Err(WriteFailure::invalid(format!("the id is derived from channel and name: {id:?}"), &["id"]));
        }
        dev.entry("tags").or_insert_with(|| json!([]));
        dev.insert("id".into(), json!(id));
        dev.insert("channel".into(), json!(channel));
        let dev = Json::Object(dev);
        self.run(audit, actor, "device.create", &id, if_match, |doc| {
            if Self::channels(doc)
                .iter()
                .flat_map(|c| c["devices"].as_array().into_iter().flatten())
                .any(|d| d["id"] == json!(id))
            {
                return Err(WriteFailure::new(409, format!("device {id:?} already exists")));
            }
            let ch = Self::find_channel(doc, channel)?;
            if !ch["devices"].is_array() {
                ch["devices"] = json!([]);
            }
            ch["devices"].as_array_mut().expect("devices is an array").push(dev.clone());
            self.check_device(&dev, None, channel, &[])?;
            // the tags it comes with go through the driver's planner, as a tag write's do (422, field `tags`)
            let names: Vec<String> = dev["tags"]
                .as_array()
                .map(|a| a.iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            self.check_tags(&dev, channel, &names)?;
            Ok((Json::Null, dev.clone(), dev.clone()))
        })
    }

    /// `PUT` (`partial` false: the body replaces the device) or `PATCH` (a merge patch). A change of
    /// name or channel moves the id, so the map and override entries would have to move too: 409 for now.
    pub fn update_device(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        body: &Json,
        partial: bool,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        if !body.is_object() {
            return Err(WriteFailure::invalid("device must be a JSON object", &[]));
        }
        self.run(audit, actor, "device.update", id, if_match, |doc| {
            let (ci, di) = Self::channels(doc)
                .iter()
                .enumerate()
                .find_map(|(ci, c)| {
                    c["devices"].as_array()?.iter().position(|d| d["id"] == json!(id)).map(|di| (ci, di))
                })
                .ok_or_else(|| WriteFailure::new(404, format!("unknown device {id:?}")))?;
            let old = Self::channels(doc)[ci]["devices"][di].clone();
            let mut merged = if partial { Self::merge_patch(&old, body) } else { body.clone() };
            let m = merged.as_object_mut().expect("a merged device is an object");
            if m.get("id").is_some_and(|v| v != &json!(id)) {
                return Err(WriteFailure::invalid(format!("the id is derived from channel and name: {id:?}"), &["id"]));
            }
            m.entry("channel").or_insert_with(|| old["channel"].clone());
            m.entry("name").or_insert_with(|| old["name"].clone());
            m.insert("id".into(), json!(id));
            let name = Self::device_name(m)?;
            Self::non_empty(m, "host")?;
            if m["channel"] != old["channel"] || name != old["name"].as_str().unwrap_or_default() {
                return Err(WriteFailure::new(
                    409,
                    "renaming a device or moving it to another channel is not implemented in the Rust engine yet (it renames the map and override entries too)",
                ));
            }
            if !m.contains_key("tags") {
                m.insert("tags".into(), json!([]));
            }
            let channel = Self::channel_name(doc, ci);
            self.check_device(&merged, Some(&old), &channel, &[])?;
            Self::channels(doc)[ci]["devices"][di] = merged.clone();
            Ok((old, merged.clone(), merged))
        })
    }

    /// Does `overrides.yaml` hold an override for this tag of this device?
    fn tag_override_exists(&self, id: &str, tag: &str) -> bool {
        let ov = super::loader::read_yaml(&self.dir.join(OVERRIDES_FILE)).unwrap_or_default();
        ov.get("devices")
            .and_then(|d| d.get(id))
            .and_then(|d| d.get("tags"))
            .and_then(Json::as_object)
            .is_some_and(|t| t.contains_key(tag))
    }

    /// Where a device is: (channel index, device index).
    fn locate(doc: &mut Json, id: &str) -> Result<(usize, usize), WriteFailure> {
        Self::channels(doc)
            .iter()
            .enumerate()
            .find_map(|(ci, c)| c["devices"].as_array()?.iter().position(|d| d["id"] == json!(id)).map(|di| (ci, di)))
            .ok_or_else(|| WriteFailure::new(404, format!("unknown device {id:?}")))
    }

    fn tag_checked(tag: &Json, at: &[String]) -> Result<(), WriteFailure> {
        let loc = |k: &str| -> Vec<String> { at.iter().cloned().chain([k.to_string()]).collect() };
        let fail = |k: &str, msg: String| {
            let l = loc(k);
            let refs: Vec<&str> = l.iter().map(String::as_str).collect();
            WriteFailure::invalid(msg, &refs)
        };
        let obj = tag.as_object().ok_or_else(|| WriteFailure::invalid("a tag must be a JSON object", &[]))?;
        for key in ["name", "address"] {
            match obj.get(key).and_then(Json::as_str) {
                Some(v) if !v.trim().is_empty() => {}
                Some(_) => return Err(fail(key, format!("{key} must not be empty"))),
                None => return Err(fail(key, format!("{key} is required"))),
            }
        }
        Ok(())
    }

    /// A tag's scan rate, when a write sets or changes it (`old` = `None`: a new tag), cannot be negative.
    fn tag_rate_checked(new: &Json, old: Option<&Json>, at: &[String]) -> Result<(), WriteFailure> {
        if old.is_some_and(|o| o.get("scan_ms") == new.get("scan_ms")) {
            return Ok(());
        }
        match device_limits::tag_scan_fault(new) {
            None => Ok(()),
            Some(why) => {
                let loc: Vec<&str> = at.iter().map(String::as_str).chain(["scan_ms"]).collect();
                Err(WriteFailure::invalid(why, &loc))
            }
        }
    }

    /// `POST /devices/{id}/tags`: one tag (an object) or several (a list). A name the device has is 409.
    pub fn create_tags(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        body: &Json,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        let many = body.is_array();
        let tags: Vec<Json> = match body {
            Json::Array(a) => a.clone(),
            other => vec![other.clone()],
        };
        if tags.is_empty() {
            return Err(WriteFailure::invalid("no tags in the request", &[]));
        }
        for (i, t) in tags.iter().enumerate() {
            let at = if many { vec![i.to_string()] } else { Vec::new() };
            Self::tag_checked(t, &at)?;
            Self::tag_rate_checked(t, None, &at)?;
        }
        let names: Vec<String> = tags.iter().map(|t| t["name"].as_str().unwrap_or_default().to_string()).collect();
        let dupes: Vec<&String> = names.iter().filter(|n| names.iter().filter(|m| m == n).count() > 1).collect();
        if let Some(d) = dupes.first() {
            return Err(WriteFailure::invalid(format!("duplicate tag names in the request: {d:?}"), &["name"]));
        }
        let target =
            if names.len() == 1 { format!("{id}#{}", names[0]) } else { format!("{id} ({} tags)", names.len()) };
        self.run(audit, actor, "tag.create", &target, if_match, |doc| {
            let (ci, di) = Self::locate(doc, id)?;
            let dev = &mut Self::channels(doc)[ci]["devices"][di];
            if !dev["tags"].is_array() {
                dev["tags"] = json!([]);
            }
            let existing = dev["tags"].as_array().expect("tags is an array");
            let clash: Vec<&String> = names.iter().filter(|n| existing.iter().any(|t| t["name"] == json!(n))).collect();
            if !clash.is_empty() {
                return Err(WriteFailure::new(409, format!("device {id:?} already has tag(s) {clash:?}")));
            }
            dev["tags"].as_array_mut().expect("tags is an array").extend(tags.iter().cloned());
            let dev = dev.clone();
            self.check_tags(&dev, &Self::channel_name(doc, ci), &names)?;
            let shown = if many { Json::Array(tags.clone()) } else { tags[0].clone() };
            Ok((Json::Null, shown.clone(), shown))
        })
    }

    /// `PUT` (the body replaces the tag, its name kept unless the body names another) or `PATCH` (merge
    /// patch). A rename moves the tag's override in `overrides.yaml`, which is not implemented: 409 when
    /// there is one.
    #[allow(clippy::too_many_arguments)] // the audit pair, the target, the body and the two flags of one change
    pub fn update_tag(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        tag: &str,
        body: &Json,
        partial: bool,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        if !body.is_object() {
            return Err(WriteFailure::invalid("tag must be a JSON object", &[]));
        }
        let target = format!("{id}#{tag}");
        self.run(audit, actor, "tag.update", &target, if_match, |doc| {
            let (ci, di) = Self::locate(doc, id)?;
            let tags = Self::channels(doc)[ci]["devices"][di]["tags"].as_array().cloned().unwrap_or_default();
            let pos = tags
                .iter()
                .position(|t| t["name"] == json!(tag))
                .ok_or_else(|| WriteFailure::new(404, format!("device {id:?} has no tag {tag:?}")))?;
            let old = tags[pos].clone();
            let mut new = if partial {
                Self::merge_patch(&old, body)
            } else {
                let mut b = body.as_object().cloned().unwrap_or_default();
                b.entry("name").or_insert_with(|| json!(tag));
                Json::Object(b)
            };
            Self::tag_checked(&new, &[])?;
            Self::tag_rate_checked(&new, Some(&old), &[])?;
            let new_name = new["name"].as_str().unwrap_or_default().to_string();
            if new_name != tag {
                if tags.iter().any(|t| t["name"] == json!(new_name)) {
                    return Err(WriteFailure::new(409, format!("device {id:?} already has a tag {new_name:?}")));
                }
                if self.tag_override_exists(id, tag) {
                    return Err(WriteFailure::new(
                        409,
                        format!("tag {tag:?} has an override in overrides.yaml; renaming it is not implemented in the Rust engine yet"),
                    ));
                }
            }
            if let Some(o) = new.as_object_mut() {
                o.retain(|_, v| !v.is_null());
            }
            Self::channels(doc)[ci]["devices"][di]["tags"][pos] = new.clone();
            let dev = Self::channels(doc)[ci]["devices"][di].clone();
            self.check_tags(&dev, &Self::channel_name(doc, ci), &[new_name])?;
            Ok((old, new.clone(), new))
        })
    }

    pub fn delete_tag(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        tag: &str,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        let target = format!("{id}#{tag}");
        self.run_all(audit, actor, "tag.delete", &target, if_match, |doc, _map, ov| {
            let (ci, di) = Self::locate(doc, id)?;
            let tags = Self::channels(doc)[ci]["devices"][di]["tags"].as_array().cloned().unwrap_or_default();
            let pos = tags
                .iter()
                .position(|t| t["name"] == json!(tag))
                .ok_or_else(|| WriteFailure::new(404, format!("device {id:?} has no tag {tag:?}")))?;
            let removed = Self::channels(doc)[ci]["devices"][di]["tags"].as_array_mut().expect("tags").remove(pos);
            let mut changes = vec![json!({"path": "", "old": removed, "new": Json::Null})];
            // the tag's override goes with it
            let dev_ov = ov.get_mut("devices").and_then(Json::as_object_mut).and_then(|d| d.get_mut(id));
            if let Some(tags) = dev_ov.and_then(|d| d.get_mut("tags")).and_then(Json::as_object_mut) {
                if let Some(old) = tags.remove(tag) {
                    changes.push(json!({"path": format!("{OVERRIDES_FILE}: devices.{id}.tags.{tag}"), "old": old, "new": Json::Null}));
                }
                if tags.is_empty() {
                    if let Some(o) = ov.get_mut("devices").and_then(Json::as_object_mut).and_then(|d| d.get_mut(id)).and_then(Json::as_object_mut) {
                        o.remove("tags");
                    }
                }
            }
            Ok((changes, Json::Null))
        })
    }

    /// `DELETE /devices/{id}/tags`, the body a list of tag names: all of them go in one write (and one audit entry),
    /// each with its override. A name the device does not have is 404 and nothing is removed.
    pub fn delete_tags(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        names: &[String],
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        if names.is_empty() {
            return Err(WriteFailure::invalid("no tag names in the request", &[]));
        }
        let mut seen = std::collections::HashSet::new();
        if let Some(d) = names.iter().find(|n| !seen.insert(n.as_str())) {
            return Err(WriteFailure::invalid(format!("duplicate tag names in the request: {d:?}"), &["name"]));
        }
        let target = format!("{id} ({} tags)", names.len());
        self.run_all(audit, actor, "tag.delete", &target, if_match, |doc, _map, ov| {
            let (ci, di) = Self::locate(doc, id)?;
            let tags = Self::channels(doc)[ci]["devices"][di]["tags"].as_array().cloned().unwrap_or_default();
            let missing: Vec<&String> =
                names.iter().filter(|n| !tags.iter().any(|t| t["name"] == json!(n))).collect();
            if !missing.is_empty() {
                return Err(WriteFailure::new(404, format!("device {id:?} has no tag(s) {missing:?}")));
            }
            let (gone, kept): (Vec<Json>, Vec<Json>) =
                tags.into_iter().partition(|t| names.iter().any(|n| t["name"] == json!(n)));
            Self::channels(doc)[ci]["devices"][di]["tags"] = Json::Array(kept);
            let mut changes: Vec<Json> =
                gone.iter().map(|t| json!({"path": format!("tags.{}", t["name"].as_str().unwrap_or_default()), "old": t, "new": Json::Null})).collect();
            // the overrides of those tags go with them
            let dev_ov = ov.get_mut("devices").and_then(Json::as_object_mut).and_then(|d| d.get_mut(id)).and_then(Json::as_object_mut);
            if let Some(dev_ov) = dev_ov {
                if let Some(tag_ov) = dev_ov.get_mut("tags").and_then(Json::as_object_mut) {
                    for n in names {
                        if let Some(old) = tag_ov.remove(n) {
                            changes.push(json!({"path": format!("{OVERRIDES_FILE}: devices.{id}.tags.{n}"), "old": old, "new": Json::Null}));
                        }
                    }
                    if tag_ov.is_empty() {
                        dev_ov.remove("tags");
                    }
                }
            }
            Ok((changes, Json::Null))
        })
    }

    /// `PATCH /devices/{id}/tags`, the body a list of merge patches each naming its tag (`{"name": "T1", "enabled":
    /// false}`): all of them in one write. A tag cannot be renamed here, and a name the device does not have is 404.
    pub fn update_tags(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        patches: &[Json],
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        if patches.is_empty() {
            return Err(WriteFailure::invalid("no tags in the request", &[]));
        }
        let mut names: Vec<String> = Vec::new();
        for (i, p) in patches.iter().enumerate() {
            let name = p.get("name").and_then(Json::as_str).filter(|n| !n.is_empty()).ok_or_else(|| {
                WriteFailure::invalid("every patch names its tag in \"name\"", &[&i.to_string(), "name"])
            })?;
            if names.iter().any(|n| n == name) {
                return Err(WriteFailure::invalid(
                    format!("duplicate tag names in the request: {name:?}"),
                    &[&i.to_string(), "name"],
                ));
            }
            names.push(name.to_string());
        }
        let target = format!("{id} ({} tags)", names.len());
        self.run(audit, actor, "tag.update", &target, if_match, |doc| {
            let (ci, di) = Self::locate(doc, id)?;
            let mut before = Vec::new();
            let mut after = Vec::new();
            for (patch, name) in patches.iter().zip(&names) {
                let tags = Self::channels(doc)[ci]["devices"][di]["tags"].as_array().cloned().unwrap_or_default();
                let pos = tags
                    .iter()
                    .position(|t| t["name"] == json!(name))
                    .ok_or_else(|| WriteFailure::new(404, format!("device {id:?} has no tag {name:?}")))?;
                let mut body = patch.as_object().cloned().unwrap_or_default();
                body.remove("name");
                let mut new = Self::merge_patch(&tags[pos], &Json::Object(body));
                Self::tag_checked(&new, &[])?;
                Self::tag_rate_checked(&new, Some(&tags[pos]), &[])?;
                if let Some(o) = new.as_object_mut() {
                    o.retain(|_, v| !v.is_null());
                }
                before.push(tags[pos].clone());
                after.push(new.clone());
                Self::channels(doc)[ci]["devices"][di]["tags"][pos] = new;
            }
            let dev = Self::channels(doc)[ci]["devices"][di].clone();
            self.check_tags(&dev, &Self::channel_name(doc, ci), &names)?;
            Ok((Json::Array(before), Json::Array(after.clone()), Json::Array(after)))
        })
    }

    /// Sort proposed `tags` against the device `dev` (an object of the devices document): which are new, which
    /// the device has, and which its driver cannot plan or the tag model refuses. Pure; writes nothing.
    fn classify_generated(
        &self,
        dev: &Json,
        channel: &str,
        tags: &[Json],
        on_duplicate: OnDuplicate,
    ) -> Vec<GeneratedRow> {
        let existing: Vec<String> = dev["tags"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let mut rows: Vec<GeneratedRow> = tags
            .iter()
            .map(|tag| {
                let name = tag["name"].as_str().unwrap_or_default();
                if let Err(e) = Self::tag_checked(tag, &[]) {
                    return GeneratedRow { tag: tag.clone(), status: "invalid", reason: Some(e.message) };
                }
                if let Err(e) = from_json::<super::models::Tag>(tag.clone()) {
                    return GeneratedRow { tag: tag.clone(), status: "invalid", reason: Some(e) };
                }
                if let Some(why) = device_limits::tag_scan_fault(tag) {
                    return GeneratedRow { tag: tag.clone(), status: "invalid", reason: Some(why) };
                }
                let dup = existing.iter().any(|n| n == name);
                let status = match (dup, on_duplicate) {
                    (false, _) => "new",
                    (true, OnDuplicate::Replace) => "replace",
                    (true, _) => "duplicate",
                };
                GeneratedRow { tag: tag.clone(), status, reason: dup.then(|| format!("the device has a tag {name:?}")) }
            })
            .collect();
        // the tags that would be written, planned together with what stays
        let adding: Vec<&GeneratedRow> = rows.iter().filter(|r| r.status == "new" || r.status == "replace").collect();
        if let (Some(_), false) = (&self.tag_check, adding.is_empty()) {
            let replaced: Vec<&str> =
                adding.iter().filter(|r| r.status == "replace").filter_map(|r| r.tag["name"].as_str()).collect();
            let mut candidate = dev.clone();
            let mut all: Vec<Json> = dev["tags"]
                .as_array()
                .map(|a| {
                    a.iter().filter(|t| !replaced.contains(&t["name"].as_str().unwrap_or_default())).cloned().collect()
                })
                .unwrap_or_default();
            all.extend(adding.iter().map(|r| r.tag.clone()));
            let names: Vec<String> = adding.iter().filter_map(|r| r.tag["name"].as_str().map(str::to_string)).collect();
            candidate["tags"] = Json::Array(all);
            if let Some(o) = candidate.as_object_mut() {
                o.entry("channel").or_insert_with(|| json!(channel));
            }
            let bad: std::collections::HashMap<String, String> = self
                .tag_check
                .as_ref()
                .map(|check| check(&candidate).into_iter().filter(|(n, _)| names.contains(n)).collect())
                .unwrap_or_default();
            for row in rows.iter_mut().filter(|r| r.status == "new" || r.status == "replace") {
                if let Some(reason) = row.tag["name"].as_str().and_then(|n| bad.get(n)) {
                    row.status = "invalid";
                    row.reason = Some(reason.clone());
                }
            }
        }
        rows
    }

    /// Tags proposed for a device (from a template or a browse), classified, with the revision a following
    /// `generate_tags` must send in `If-Match`. Writes nothing.
    pub fn preview_generated(
        &self,
        id: &str,
        tags: &[Json],
        on_duplicate: OnDuplicate,
    ) -> Result<GeneratePreview, WriteFailure> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let revision = config_revision(&self.dir);
        let mut doc = self.read_devices()?;
        let (ci, di) = Self::locate(&mut doc, id)?;
        let dev = doc["channels"][ci]["devices"][di].clone();
        let rows = self.classify_generated(&dev, &Self::channel_name(&doc, ci), tags, on_duplicate);
        Ok(GeneratePreview { rows, revision })
    }

    /// `POST /devices/{id}/tags:generate` with `dry_run=false`: add the valid proposed tags in one audited change.
    /// An invalid tag is left out and reported; a duplicate follows `on_duplicate` (`Fail` refuses everything).
    pub fn generate_tags(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        tags: &[Json],
        on_duplicate: OnDuplicate,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        if tags.is_empty() {
            return Err(WriteFailure::invalid("no tags in the request", &[]));
        }
        let names: Vec<&str> = tags.iter().filter_map(|t| t["name"].as_str()).collect();
        if let Some(d) = names.iter().find(|n| names.iter().filter(|m| m == n).count() > 1) {
            return Err(WriteFailure::invalid(format!("duplicate tag names in the request: {d:?}"), &["name"]));
        }
        let target = format!("{id} ({} tags generated)", tags.len());
        self.run(audit, actor, "tag.generate", &target, if_match, |doc| {
            let (ci, di) = Self::locate(doc, id)?;
            let channel = Self::channel_name(doc, ci);
            let dev = doc["channels"][ci]["devices"][di].clone();
            let rows = self.classify_generated(&dev, &channel, tags, on_duplicate);
            let clash: Vec<&str> =
                rows.iter().filter(|r| r.status == "duplicate").filter_map(|r| r.tag["name"].as_str()).collect();
            if on_duplicate == OnDuplicate::Fail && !clash.is_empty() {
                return Err(WriteFailure::new(
                    409,
                    format!("device {id:?} already has tag(s) {clash:?} (on_duplicate: skip or replace changes this)"),
                ));
            }
            let target_tags = &mut Self::channels(doc)[ci]["devices"][di];
            if !target_tags["tags"].is_array() {
                target_tags["tags"] = json!([]);
            }
            let list = target_tags["tags"].as_array_mut().expect("tags is an array");
            let (mut added, mut replaced, mut skipped, mut invalid) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for row in &rows {
                let name = row.tag["name"].as_str().unwrap_or_default().to_string();
                match row.status {
                    "new" => {
                        list.push(row.tag.clone());
                        added.push(name);
                    }
                    "replace" => {
                        if let Some(pos) = list.iter().position(|t| t["name"] == json!(name)) {
                            list[pos] = row.tag.clone();
                        }
                        replaced.push(name);
                    }
                    "duplicate" => skipped.push(name),
                    _ => invalid.push(json!({"name": name, "reason": row.reason})),
                }
            }
            let done: Vec<Json> =
                rows.iter().filter(|r| r.status == "new" || r.status == "replace").map(|r| r.tag.clone()).collect();
            let data = json!({"added": added, "replaced": replaced, "skipped": skipped, "invalid": invalid});
            Ok((Json::Null, Json::Array(done), data))
        })
    }

    pub fn delete_device(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        self.run_all(audit, actor, "device.delete", id, if_match, |doc, map, ov| {
            let (ci, di) = Self::locate(doc, id)?;
            let removed = Self::channels(doc)[ci]["devices"].as_array_mut().expect("devices is an array").remove(di);
            let mut changes = vec![json!({"path": "", "old": removed, "new": Json::Null})];
            Self::drop_device_entries(&mut changes, map, ov, id);
            Ok((changes, Json::Null))
        })
    }

    /// The device's entry in `devices_map.yaml` and in `overrides.yaml` (with its tag overrides), when there is one.
    fn drop_device_entries(changes: &mut Vec<Json>, map: &mut Map<String, Json>, ov: &mut Map<String, Json>, id: &str) {
        for (file, doc) in [(MAP_FILE, map), (OVERRIDES_FILE, ov)] {
            if let Some(old) = doc.get_mut("devices").and_then(Json::as_object_mut).and_then(|d| d.remove(id)) {
                changes.push(json!({"path": format!("{file}: devices.{id}"), "old": old, "new": Json::Null}));
            }
        }
    }

    pub fn create_channel(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        body: &Json,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        let body = body.as_object().ok_or_else(|| WriteFailure::invalid("channel must be a JSON object", &[]))?;
        let name = Self::name_of(body)?;
        let mut channel = body.clone();
        let devices = channel.remove("devices").unwrap_or_else(|| json!([]));
        let mut out = Vec::new();
        for (i, dev) in devices
            .as_array()
            .ok_or_else(|| WriteFailure::invalid("devices must be a list", &["devices"]))?
            .iter()
            .enumerate()
        {
            let mut dev = dev
                .as_object()
                .cloned()
                .ok_or_else(|| WriteFailure::invalid("a device must be a JSON object", &["devices"]))?;
            let dname = dev.get("name").and_then(Json::as_str).filter(|n| !n.trim().is_empty() && !n.contains('/'));
            let dname = dname
                .ok_or_else(|| {
                    WriteFailure::invalid("device name is required (no '/')", &["devices", &i.to_string(), "name"])
                })?
                .to_string();
            let id = format!("{name}/{dname}");
            if dev.get("id").is_some_and(|v| v != &json!(id)) || dev.get("channel").is_some_and(|v| v != &json!(name)) {
                return Err(WriteFailure::invalid(
                    format!("device id must be {id:?}"),
                    &["devices", &i.to_string(), "id"],
                ));
            }
            dev.entry("tags").or_insert_with(|| json!([]));
            dev.insert("id".into(), json!(id));
            dev.insert("channel".into(), json!(name));
            out.push(Json::Object(dev));
        }
        channel.insert("devices".into(), Json::Array(out));
        let channel = Json::Object(channel);
        self.run(audit, actor, "channel.create", &name, if_match, |doc| {
            let channels = Self::channels(doc);
            if channels.iter().any(|c| c["name"] == json!(name)) {
                return Err(WriteFailure::new(409, format!("channel {name:?} already exists")));
            }
            channels.push(channel.clone());
            for (i, dev) in channel["devices"].as_array().into_iter().flatten().enumerate() {
                self.check_device(dev, None, &name, &["devices".to_string(), i.to_string()])?;
                let names: Vec<String> = dev["tags"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                self.check_tags(dev, &name, &names)?;
            }
            Ok((Json::Null, channel.clone(), channel.clone()))
        })
    }

    pub fn update_channel(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        name: &str,
        patch: &Json,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        let patch = patch.as_object().ok_or_else(|| WriteFailure::invalid("channel must be a JSON object", &[]))?;
        let unknown: Vec<&String> = patch.keys().filter(|k| !matches!(k.as_str(), "name" | "enabled")).collect();
        if let Some(k) = unknown.first() {
            return Err(WriteFailure::invalid(
                format!("{k}: not a channel setting (use the device endpoints for devices)"),
                &[k.as_str()],
            ));
        }
        if patch.get("name").is_some_and(|n| n != &json!(name)) {
            return Err(WriteFailure::new(409, "renaming a channel is not implemented in the Rust engine yet (it renames the map and override entries too)"));
        }
        let enabled = match patch.get("enabled") {
            None => None,
            Some(Json::Null) => Some(true), // merge patch: null removes the key, the default is enabled
            Some(Json::Bool(b)) => Some(*b),
            Some(_) => return Err(WriteFailure::invalid("Input should be a valid boolean", &["enabled"])),
        };
        self.run(audit, actor, "channel.update", name, if_match, |doc| {
            let ch = Self::channels(doc)
                .iter_mut()
                .find(|c| c["name"] == json!(name))
                .ok_or_else(|| WriteFailure::new(404, format!("unknown channel {name:?}")))?;
            let strip = |c: &Json| {
                let mut c = c.clone();
                if let Some(o) = c.as_object_mut() {
                    o.remove("devices");
                }
                c
            };
            let before = strip(ch);
            if let Some(e) = enabled {
                ch["enabled"] = json!(e);
            }
            let after = strip(ch);
            Ok((before, after.clone(), after))
        })
    }

    pub fn delete_channel(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        name: &str,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        self.run_all(audit, actor, "channel.delete", name, if_match, |doc, map, ov| {
            let channels = Self::channels(doc);
            let i = channels
                .iter()
                .position(|c| c["name"] == json!(name))
                .ok_or_else(|| WriteFailure::new(404, format!("unknown channel {name:?}")))?;
            let removed = channels.remove(i);
            let ids: Vec<String> = removed["devices"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d["id"].as_str().map(String::from))
                .collect();
            let mut changes = vec![json!({"path": "", "old": removed, "new": Json::Null})];
            for id in &ids {
                Self::drop_device_entries(&mut changes, map, ov, id);
            }
            if let Some(old) = ov.get_mut("channels").and_then(Json::as_object_mut).and_then(|c| c.remove(name)) {
                changes
                    .push(json!({"path": format!("{OVERRIDES_FILE}: channels.{name}"), "old": old, "new": Json::Null}));
            }
            Ok((changes, Json::Null))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of `devices_json_text` as it was written before the single pass: one `replacen` per tag.
    fn devices_json_text_reference(doc: &Json) -> String {
        let mut doc = doc.clone();
        let mut lines: Vec<String> = Vec::new();
        let nonce = "@@ref";
        for ch in doc["channels"].as_array_mut().unwrap() {
            for dev in ch["devices"].as_array_mut().unwrap() {
                for tag in dev["tags"].as_array_mut().unwrap() {
                    lines.push(tag.to_string());
                    *tag = Json::String(format!("{nonce}:{}@@", lines.len() - 1));
                }
            }
        }
        let mut text = serde_json::to_string_pretty(&doc).unwrap();
        for (i, line) in lines.iter().enumerate() {
            text = text.replacen(&format!("\"{nonce}:{i}@@\""), line, 1);
        }
        text.push('\n');
        text
    }

    fn plant(channels: usize, devices: usize, tags: usize) -> Json {
        let chans: Vec<Json> = (0..channels)
            .map(|c| {
                let devs: Vec<Json> = (0..devices)
                    .map(|d| {
                        let ts: Vec<Json> = (0..tags)
                            .map(|t| json!({"name": format!("T{t}"), "address": format!("{}", 400001 + t), "dtype": "uint16"}))
                            .collect();
                        json!({"name": format!("D{d}"), "driver": "modbus_tcp", "host": "10.0.0.1", "port": 502, "tags": ts})
                    })
                    .collect();
                json!({"name": format!("C{c}"), "devices": devs})
            })
            .collect();
        json!({"version": 1, "channels": chans, "excluded": []})
    }

    #[test]
    fn devices_json_text_is_the_same_text_as_before_and_does_not_slow_down_with_the_tag_count() {
        // same bytes as the one-replace-per-tag version, including a tag whose name looks like our marker
        let mut small = plant(2, 3, 4);
        small["channels"][0]["devices"][0]["tags"][0]["name"] = json!("@@ref:0@@");
        small["channels"][0]["devices"][1]["tags"] = json!([]);
        let mut expected_doc = small.clone();
        expected_doc["channels"][0]["devices"][0]["tags"][0]["name"] = json!("plain");
        small["channels"][0]["devices"][0]["tags"][0]["name"] = json!("plain");
        assert_eq!(devices_json_text(&small), devices_json_text_reference(&expected_doc));
        // a string of the document that starts like the marker survives
        let mut odd = plant(1, 1, 2);
        odd["note"] = json!("\"@@ x");
        assert!(devices_json_text(&odd).contains("\"@@ x"));
        // 30,000 tags: this took tens of seconds with one `replacen` per tag
        let big = plant(30, 10, 100);
        let t = std::time::Instant::now();
        let text = devices_json_text(&big);
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "took {:?}", t.elapsed());
        assert_eq!(text.matches("\"dtype\":\"uint16\"").count(), 30_000);
        let back: Json = serde_json::from_str(&text).unwrap();
        assert_eq!(back, big);
    }

    fn actor() -> Actor {
        Actor { who: "ops".into(), role: "admin".into(), via: "api".into() }
    }

    fn setup(name: &str) -> (PathBuf, ConfigWriter, AuditLog) {
        let d = std::env::temp_dir().join(format!("opencap-writes-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("poller.yaml"), "instance: t\n").unwrap();
        fs::write(
            d.join("devices.json"),
            r#"{"version": 1, "channels": [{"name": "Site 001", "devices": [{"id": "Site 001/PUMP", "channel": "Site 001", "name": "PUMP", "driver": "simulator", "host": "192.0.2.1", "port": 502, "tags": [{"name": "T1", "address": "1", "dtype": "int16"}]}]}]}"#,
        )
        .unwrap();
        let audit = AuditLog::new(Some(d.join("audit.jsonl")));
        (d.clone(), ConfigWriter::new(d), audit)
    }

    fn v2_setup(name: &str, with_grant: bool) -> (PathBuf, ConfigWriter, AuditLog, String) {
        let (d, w, audit) = setup(name);
        let write = if with_grant {
            r#", "write": {"roles": ["operator"], "interfaces": ["rest"], "min": 0, "max": 10}"#
        } else {
            ""
        };
        let project = format!(
            r#"{{"version": 2, "revision": 1, "name": "p", "streams": [], "channels": [{{"name": "Site 001", "devices": [{{"id": "Site 001/PUMP", "channel": "Site 001", "name": "PUMP", "driver": "simulator", "host": "192.0.2.1", "port": 502, "tags": [{{"name": "T1", "address": "1", "dtype": "int16"{write}}}]}}]}}]}}"#
        );
        fs::write(d.join("project.json"), project).unwrap();
        fs::write(d.join("node.yaml"), "instance: t\n").unwrap();
        let _ = fs::remove_file(d.join("devices.json"));
        let _ = fs::remove_file(d.join("poller.yaml"));
        let rev = config_revision(&d);
        (d, w, audit, rev)
    }

    /// A project v2 is edited through the API (D-228), in `project.json` and under the rules of the v1 files.
    #[test]
    fn a_project_v2_is_edited_in_project_json_with_the_other_sections_kept() {
        let (d, w, audit, rev) = v2_setup("v2edit", false);
        let mut p: Json = serde_json::from_str(&fs::read_to_string(d.join("project.json")).unwrap()).unwrap();
        p["alarms"] = json!([]);
        p["title"] = json!("Plant");
        fs::write(d.join("project.json"), serde_json::to_string_pretty(&p).unwrap()).unwrap();
        let rev = {
            let _ = rev;
            config_revision(&d)
        };
        // a stale revision and a missing one are refused, nothing is written
        assert_eq!(
            w.create_channel(&audit, &actor(), &json!({"name": "B", "devices": []}), Some("stale")).unwrap_err().status,
            412
        );
        assert_eq!(
            w.create_channel(&audit, &actor(), &json!({"name": "B", "devices": []}), None).unwrap_err().status,
            428
        );
        let o = w.create_channel(&audit, &actor(), &json!({"name": "B", "devices": []}), Some(&rev)).unwrap();
        assert_eq!(o.files, ["project.json"]);
        assert!(d.join("project.json.bak").exists());
        let after: Json = serde_json::from_str(&fs::read_to_string(d.join("project.json")).unwrap()).unwrap();
        assert_eq!(after["title"], "Plant");
        assert!(after.get("alarms").is_some());
        assert_eq!(after["channels"].as_array().unwrap().len(), 2);
        // a device and a tag
        let dev = json!({"id": "B/NEW", "channel": "B", "name": "NEW", "driver": "simulator", "host": "h", "port": 1, "tags": []});
        let o = w.create_device(&audit, &actor(), "B", &dev, Some(&o.revision)).unwrap();
        let tag = json!({"name": "X", "address": "2", "dtype": "int16"});
        let o = w.create_tags(&audit, &actor(), "B/NEW", &tag, Some(&o.revision)).unwrap();
        let o = w.delete_device(&audit, &actor(), "B/NEW", Some(&o.revision)).unwrap();
        let after: Json = serde_json::from_str(&fs::read_to_string(d.join("project.json")).unwrap()).unwrap();
        assert!(after["channels"][1]["devices"].as_array().unwrap().is_empty(), "{after}");
        assert!(!d.join("devices.json").exists(), "no v1 file appears");
        // an invalid change is a 422 and writes nothing
        let before = fs::read_to_string(d.join("project.json")).unwrap();
        let bad = json!({"name": "X", "address": "2", "dtype": "no_such_type"});
        let e = w.create_tags(&audit, &actor(), "Site 001/PUMP", &bad, Some(&o.revision)).unwrap_err();
        assert_eq!(e.status, 422, "{e:?}");
        assert_eq!(fs::read_to_string(d.join("project.json")).unwrap(), before);
        let lines = fs::read_to_string(d.join("audit.jsonl")).unwrap().lines().count();
        assert_eq!(lines, 4, "one audit line per change");
        fs::remove_dir_all(&d).unwrap();
    }

    /// RFC 0002 §14.2: no route can add, change or drop a grant of a project v2, even though the project is editable.
    #[test]
    fn the_api_cannot_add_change_or_drop_a_grant_in_a_project_v2() {
        let (d, w, audit, rev) = v2_setup("v2nogrant", false);
        let dev = json!({"id": "Site 001/NEW", "channel": "Site 001", "name": "NEW", "driver": "simulator", "host": "h", "port": 1,
            "writes": {"enabled": true, "identity": "none"}, "tags": []});
        let grant = json!({"name": "G", "address": "2", "dtype": "int16",
            "write": {"roles": ["operator"], "interfaces": ["rest"], "min": 0, "max": 10}});
        for e in [
            w.create_device(&audit, &actor(), "Site 001", &dev, Some(&rev)).unwrap_err(),
            w.create_tags(&audit, &actor(), "Site 001/PUMP", &grant, Some(&rev)).unwrap_err(),
            w.update_tag(&audit, &actor(), "Site 001/PUMP", "T1", &grant, true, Some(&rev)).unwrap_err(),
        ] {
            assert_eq!(e.status, 422, "{e:?}");
            assert!(e.message.contains("write grants cannot be added or changed"), "{e:?}");
        }
        fs::remove_dir_all(&d).unwrap();

        // a grant that is already there stays when the tag is edited with it, and may not be dropped by an edit
        let (d, w, audit, rev) = v2_setup("v2keepgrant", true);
        let with = json!({"name": "T1", "address": "9", "dtype": "int16",
            "write": {"roles": ["operator"], "interfaces": ["rest"], "min": 0, "max": 10}});
        let o = w.update_tag(&audit, &actor(), "Site 001/PUMP", "T1", &with, true, Some(&rev)).unwrap();
        assert!(fs::read_to_string(d.join("project.json")).unwrap().contains("\"address\":\"9\""));
        let without = json!({"name": "T1", "address": "9", "dtype": "int16"});
        // a patch that does not mention the grant leaves it alone
        let _patched =
            w.update_tag(&audit, &actor(), "Site 001/PUMP", "T1", &without, true, Some(&o.revision)).unwrap();
        assert!(fs::read_to_string(d.join("project.json")).unwrap().contains("\"write\""));
        let e = w.update_tag(&audit, &actor(), "Site 001/PUMP", "T1", &without, false, Some(&o.revision)).unwrap_err();
        assert_eq!(e.status, 422, "{e:?}");
        assert!(e.message.contains("cannot be removed"), "{e:?}");
        // deleting the device takes its grants with it
        w.delete_device(&audit, &actor(), "Site 001/PUMP", Some(&o.revision)).unwrap();
        assert!(!fs::read_to_string(d.join("project.json")).unwrap().contains("\"write\""));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_v1_api_cannot_create_a_write_grant() {
        let (d, w, audit) = setup("nogrant");
        let rev = config_revision(&d);
        let tag = json!({"name": "G", "address": "2", "dtype": "int16",
            "write": {"roles": ["operator"], "interfaces": ["rest"], "min": 0, "max": 10}});
        let e = w.create_tags(&audit, &actor(), "Site 001/PUMP", &tag, Some(&rev)).unwrap_err();
        assert_eq!(e.status, 422);
        assert!(format!("{e:?}").contains("project v2 setting"), "{e:?}");
        assert!(!fs::read_to_string(d.join("devices.json")).unwrap().contains("\"G\""));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_tag_the_driver_cannot_plan_is_refused_and_nothing_is_stored() {
        let (d, w, audit) = setup("tagcheck");
        let w = w.with_tag_check(std::sync::Arc::new(|dev: &Json| {
            assert_eq!(dev["channel"], "Site 001", "the checker sees the channel");
            dev["tags"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|t| t["address"] == json!("BAD"))
                .map(|t| (t["name"].as_str().unwrap().to_string(), "cannot parse address".to_string()))
                .collect()
        }));
        let id = "Site 001/PUMP";
        let before = fs::read_to_string(d.join("devices.json")).unwrap();
        let rev = config_revision(&d);
        let bad = json!({"name": "B1", "address": "BAD", "dtype": "int16"});
        let e = w.create_tags(&audit, &actor(), id, &bad, Some(&rev)).unwrap_err();
        assert_eq!(e.status, 422);
        assert!(e.message.contains("B1") && e.message.contains("cannot parse address"), "{}", e.message);
        let e = w.create_tags(&audit, &actor(), id, &json!([bad.clone()]), Some(&rev)).unwrap_err();
        assert_eq!(e.status, 422);
        let good = w
            .create_tags(&audit, &actor(), id, &json!({"name": "G1", "address": "2", "dtype": "int16"}), Some(&rev))
            .unwrap();
        let e = w.update_tag(&audit, &actor(), id, "G1", &json!({"address": "BAD"}), true, Some(&good.revision));
        assert_eq!(e.unwrap_err().status, 422);
        assert!(fs::read_to_string(d.join("devices.json")).unwrap().contains("G1"));
        assert!(!fs::read_to_string(d.join("devices.json")).unwrap().contains("BAD"));
        assert_ne!(before, fs::read_to_string(d.join("devices.json")).unwrap(), "only the good tag was stored");
        let lines = audit.tail(20, 0, &Default::default()).len();
        assert_eq!(lines, 1, "refused writes leave no audit line");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn create_update_delete_with_if_match_bak_and_audit() {
        let (d, w, audit) = setup("crud");
        let rev0 = config_revision(&d);
        assert_eq!(w.create_channel(&audit, &actor(), &json!({"name": "B"}), None).unwrap_err().status, 428);
        assert_eq!(w.create_channel(&audit, &actor(), &json!({"name": "B"}), Some("stale")).unwrap_err().status, 412);
        let out = w.create_channel(&audit, &actor(), &json!({"name": "B"}), Some(&rev0)).unwrap();
        assert_eq!((out.files.clone(), out.action.as_str()), (vec!["devices.json".to_string()], "channel.create"));
        assert_ne!(out.revision, rev0);
        assert_eq!(out.revision, config_revision(&d));
        assert!(d.join("devices.json.bak").exists());
        assert_eq!(
            w.create_channel(&audit, &actor(), &json!({"name": "B"}), Some(&out.revision)).unwrap_err().status,
            409
        );
        let up = w.update_channel(&audit, &actor(), "B", &json!({"enabled": false}), Some(&out.revision)).unwrap();
        assert_eq!(up.data["enabled"], false);
        assert_eq!(
            w.update_channel(&audit, &actor(), "B", &json!({"name": "C"}), Some(&up.revision)).unwrap_err().status,
            409
        );
        assert_eq!(
            w.update_channel(&audit, &actor(), "B", &json!({"x": 1}), Some(&up.revision)).unwrap_err().status,
            422
        );
        assert_eq!(w.update_channel(&audit, &actor(), "Z", &json!({}), Some(&up.revision)).unwrap_err().status, 404);
        let del = w.delete_channel(&audit, &actor(), "B", Some(&up.revision)).unwrap();
        assert_eq!(w.delete_channel(&audit, &actor(), "B", Some(&del.revision)).unwrap_err().status, 404);
        let log = audit.tail(10, 0, &Default::default());
        let actions: Vec<_> = log.iter().map(|e| e["action"].as_str().unwrap()).collect();
        assert_eq!(actions, ["channel.delete", "channel.update", "channel.create"], "refused changes leave no line");
        assert_eq!(log[0]["who"], "ops");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_channel_with_devices_validates_and_a_bad_one_changes_nothing() {
        let (d, w, audit) = setup("val");
        let rev = config_revision(&d);
        let before = fs::read_to_string(d.join("devices.json")).unwrap();
        let bad = json!({"name": "B", "devices": [{"name": "X", "driver": "no-such-driver", "host": "192.0.2.9", "port": 502}]});
        let e = w.create_channel(&audit, &actor(), &bad, Some(&rev)).unwrap_err();
        assert_eq!(e.status, 422, "{e:?}");
        assert!(!e.errors.is_empty());
        assert_eq!(fs::read_to_string(d.join("devices.json")).unwrap(), before, "nothing written");
        assert!(audit.tail(10, 0, &Default::default()).is_empty());
        let ok = json!({"name": "B", "devices": [{"name": "X", "driver": "simulator", "host": "192.0.2.9", "port": 502, "tags": [{"name": "A", "address": "1", "dtype": "int16"}]}]});
        let out = w.create_channel(&audit, &actor(), &ok, Some(&rev)).unwrap();
        let text = fs::read_to_string(d.join("devices.json")).unwrap();
        assert!(text.contains(r#"{"name":"A","address":"1","dtype":"int16"#), "one tag per line: {text}");
        assert_eq!(out.data["devices"][0]["id"], "B/X");
        assert_eq!(
            w.create_channel(&audit, &actor(), &json!({"name": "a/b"}), Some(&out.revision)).unwrap_err().status,
            422
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn device_create_update_patch_delete() {
        let (d, w, audit) = setup("dev");
        let rev = config_revision(&d);
        let dev = json!({"name": "P2", "driver": "simulator", "host": "192.0.2.5", "port": 502});
        assert_eq!(w.create_device(&audit, &actor(), "Nope", &dev, Some(&rev)).unwrap_err().status, 404);
        assert_eq!(
            w.create_device(&audit, &actor(), "Site 001", &json!({"name": "P2/x", "host": "h"}), Some(&rev))
                .unwrap_err()
                .status,
            422
        );
        assert_eq!(
            w.create_device(&audit, &actor(), "Site 001", &json!({"name": "P2", "host": " "}), Some(&rev))
                .unwrap_err()
                .status,
            422
        );
        assert_eq!(
            w.create_device(
                &audit,
                &actor(),
                "Site 001",
                &json!({"name": "_System", "driver": "simulator", "host": "h", "port": 1}),
                Some(&rev)
            )
            .unwrap_err()
            .status,
            422
        );
        let c = w.create_device(&audit, &actor(), "Site 001", &dev, Some(&rev)).unwrap();
        assert_eq!(c.data["id"], "Site 001/P2");
        assert_eq!(w.create_device(&audit, &actor(), "Site 001", &dev, Some(&c.revision)).unwrap_err().status, 409);
        let p = w
            .update_device(
                &audit,
                &actor(),
                "Site 001/P2",
                &json!({"host": "192.0.2.6", "timeout_ms": null}),
                true,
                Some(&c.revision),
            )
            .unwrap();
        assert_eq!((p.data["host"].clone(), p.data["port"].clone()), (json!("192.0.2.6"), json!(502)));
        let put = w
            .update_device(
                &audit,
                &actor(),
                "Site 001/P2",
                &json!({"driver": "simulator", "host": "192.0.2.7", "port": 503}),
                false,
                Some(&p.revision),
            )
            .unwrap();
        assert_eq!(put.data["name"], "P2");
        let mv = w
            .update_device(&audit, &actor(), "Site 001/P2", &json!({"name": "P3"}), true, Some(&put.revision))
            .unwrap_err();
        assert_eq!(mv.status, 409);
        assert_eq!(
            w.update_device(&audit, &actor(), "Site 001/P2", &json!({"id": "x/y"}), true, Some(&put.revision))
                .unwrap_err()
                .status,
            422
        );
        assert_eq!(
            w.update_device(&audit, &actor(), "Site 001/Q", &json!({}), true, Some(&put.revision)).unwrap_err().status,
            404
        );
        assert_eq!(
            w.update_device(
                &audit,
                &actor(),
                "Site 001/P2",
                &json!({"driver": "no-such-driver"}),
                true,
                Some(&put.revision)
            )
            .unwrap_err()
            .status,
            422
        );
        let del = w.delete_device(&audit, &actor(), "Site 001/P2", Some(&put.revision)).unwrap();
        assert_eq!(w.delete_device(&audit, &actor(), "Site 001/P2", Some(&del.revision)).unwrap_err().status, 404);
        let acts: Vec<_> =
            audit.tail(10, 0, &Default::default()).iter().map(|e| e["action"].as_str().unwrap().to_string()).collect();
        assert_eq!(acts, ["device.delete", "device.update", "device.update", "device.create"]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn tag_create_update_patch_delete() {
        let (d, w, audit) = setup("tags");
        let id = "Site 001/PUMP";
        let rev = config_revision(&d);
        let t = |n: &str| json!({"name": n, "address": "2", "dtype": "int16"});
        assert_eq!(w.create_tags(&audit, &actor(), "Site 001/Q", &t("A"), Some(&rev)).unwrap_err().status, 404);
        assert_eq!(w.create_tags(&audit, &actor(), id, &t("T1"), Some(&rev)).unwrap_err().status, 409);
        assert_eq!(
            w.create_tags(&audit, &actor(), id, &json!({"name": "A", "address": " "}), Some(&rev)).unwrap_err().status,
            422
        );
        assert_eq!(w.create_tags(&audit, &actor(), id, &json!([t("A"), t("A")]), Some(&rev)).unwrap_err().status, 422);
        assert_eq!(
            w.create_tags(&audit, &actor(), id, &json!({"name": "A", "address": "2", "dtype": "nope"}), Some(&rev))
                .unwrap_err()
                .status,
            422
        );
        let one = w.create_tags(&audit, &actor(), id, &t("A"), Some(&rev)).unwrap();
        assert_eq!(one.target, "Site 001/PUMP#A");
        let two = w.create_tags(&audit, &actor(), id, &json!([t("B"), t("C")]), Some(&one.revision)).unwrap();
        assert_eq!(two.target, "Site 001/PUMP (2 tags)");
        assert_eq!(two.data.as_array().map(Vec::len), Some(2));
        let p = w
            .update_tag(&audit, &actor(), id, "A", &json!({"address": "9", "scale": null}), true, Some(&two.revision))
            .unwrap();
        assert_eq!((p.data["address"].clone(), p.data["name"].clone()), (json!("9"), json!("A")));
        let put = w
            .update_tag(
                &audit,
                &actor(),
                id,
                "A",
                &json!({"name": "A2", "address": "5", "dtype": "uint16"}),
                false,
                Some(&p.revision),
            )
            .unwrap();
        assert_eq!(put.data["name"], "A2");
        assert_eq!(
            w.update_tag(&audit, &actor(), id, "A2", &json!({"name": "B"}), true, Some(&put.revision))
                .unwrap_err()
                .status,
            409
        );
        assert_eq!(
            w.update_tag(&audit, &actor(), id, "Z", &json!({}), true, Some(&put.revision)).unwrap_err().status,
            404
        );
        let del = w.delete_tag(&audit, &actor(), id, "A2", Some(&put.revision)).unwrap();
        assert_eq!(w.delete_tag(&audit, &actor(), id, "A2", Some(&del.revision)).unwrap_err().status, 404);
        let text = fs::read_to_string(d.join("devices.json")).unwrap();
        assert!(!text.contains("A2") && text.contains("\"B\""), "{text}");
        fs::write(d.join("overrides.yaml"), "devices:\n  Site 001/PUMP:\n    tags:\n      B: {scan_ms: 500}\n")
            .unwrap();
        let rev = config_revision(&d);
        assert_eq!(
            w.update_tag(&audit, &actor(), id, "B", &json!({"name": "B9"}), true, Some(&rev)).unwrap_err().status,
            409
        );
        let kept = w.update_tag(&audit, &actor(), id, "B", &json!({"address": "7"}), true, Some(&rev));
        assert!(kept.is_ok(), "a change that keeps the name is fine: {kept:?}");
        let acts: Vec<_> =
            audit.tail(20, 0, &Default::default()).iter().map(|e| e["action"].as_str().unwrap().to_string()).collect();
        assert_eq!(acts.iter().filter(|a| a.starts_with("tag.")).count(), 6);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn map_and_override_writes_keep_the_files_valid_and_say_when_comments_are_lost() {
        let (d, w, audit) = setup("yaml");
        let id = "Site 001/PUMP";
        let rev = config_revision(&d);
        assert_eq!(
            w.put_map_entry(&audit, &actor(), "Site 001/Q", &json!({"sub_device_id": "S"}), false, Some(&rev))
                .unwrap_err()
                .status,
            404
        );
        assert_eq!(
            w.put_map_entry(&audit, &actor(), id, &json!({"sub_device_id": "S", "nope": 1}), false, Some(&rev))
                .unwrap_err()
                .status,
            422
        );
        assert_eq!(
            w.put_map_entry(&audit, &actor(), id, &json!({"topic": "t"}), true, Some(&rev)).unwrap_err().status,
            404,
            "PATCH needs an entry"
        );
        let put = w.put_map_entry(&audit, &actor(), id, &json!({"sub_device_id": "SUB_1"}), false, Some(&rev)).unwrap();
        assert_eq!((put.files.clone(), put.comments_lost.is_empty()), (vec!["devices_map.yaml".to_string()], true));
        assert!(fs::read_to_string(d.join("devices_map.yaml")).unwrap().contains("SUB_1"));
        let patch = w
            .put_map_entry(&audit, &actor(), id, &json!({"topic": "plant/a", "stub": null}), true, Some(&put.revision))
            .unwrap();
        assert_eq!(patch.data["topic"], "plant/a");
        // a file with comments: they are lost, and the answer, the warning, the .bak and the audit line say so
        fs::write(d.join("devices_map.yaml"), "# the map\ndevices:\n  Site 001/PUMP: {sub_device_id: SUB_1}  # pump\n")
            .unwrap();
        let rev = config_revision(&d);
        let del = w.delete_map_entry(&audit, &actor(), id, Some(&rev)).unwrap();
        assert_eq!(del.comments_lost, ["devices_map.yaml"]);
        assert!(del.warnings.iter().any(|m| m.contains("comments could not be kept")), "{:?}", del.warnings);
        assert!(fs::read_to_string(d.join("devices_map.yaml.bak")).unwrap().contains("# the map"));
        assert_eq!(audit.tail(1, 0, &Default::default())[0]["detail"]["comments_lost"][0], "devices_map.yaml");
        assert_eq!(w.delete_map_entry(&audit, &actor(), id, Some(&del.revision)).unwrap_err().status, 404);
        let defaults = w.put_map_defaults(&audit, &actor(), &json!({"env": "test"}), Some(&del.revision)).unwrap();
        assert_eq!(defaults.data["env"], "test");
        assert_eq!(
            w.put_map_defaults(&audit, &actor(), &json!([1]), Some(&defaults.revision)).unwrap_err().status,
            422
        );
        // overrides
        let rev = defaults.revision;
        let ov = w
            .put_device_override(
                &audit,
                &actor(),
                id,
                &json!({"host": "192.0.2.9", "tags": {"T1": {"scan_ms": 500}}}),
                false,
                Some(&rev),
            )
            .unwrap();
        assert_eq!(ov.data["host"], "192.0.2.9");
        assert_eq!(
            w.put_device_override(&audit, &actor(), id, &json!({"scan_ms": "fast"}), false, Some(&ov.revision))
                .unwrap_err()
                .status,
            422
        );
        assert_eq!(
            w.put_device_override(&audit, &actor(), "Site 001/Q", &json!({}), false, Some(&ov.revision))
                .unwrap_err()
                .status,
            404
        );
        let pv = w
            .put_device_override(&audit, &actor(), id, &json!({"host": null, "port": 503}), true, Some(&ov.revision))
            .unwrap();
        assert_eq!((pv.data["port"].clone(), pv.data.get("host").cloned()), (json!(503), None));
        let ch = w
            .put_channel_override(&audit, &actor(), "Site 001", &json!({"enabled": false}), Some(&pv.revision))
            .unwrap();
        assert_eq!(ch.data["enabled"], false);
        assert_eq!(
            w.put_channel_override(&audit, &actor(), "Site 001", &json!({"enabled": 1}), Some(&ch.revision))
                .unwrap_err()
                .status,
            422
        );
        assert_eq!(
            w.put_channel_override(&audit, &actor(), "Site 001", &json!({"enabled": true, "x": 1}), Some(&ch.revision))
                .unwrap_err()
                .status,
            422
        );
        assert_eq!(
            w.put_channel_override(&audit, &actor(), "Nope", &json!({"enabled": true}), Some(&ch.revision))
                .unwrap_err()
                .status,
            404
        );
        let dc = w.delete_channel_override(&audit, &actor(), "Site 001", Some(&ch.revision)).unwrap();
        assert_eq!(
            w.delete_channel_override(&audit, &actor(), "Site 001", Some(&dc.revision)).unwrap_err().status,
            404
        );
        let dd = w.delete_device_override(&audit, &actor(), id, Some(&dc.revision)).unwrap();
        assert_eq!(w.delete_device_override(&audit, &actor(), id, Some(&dd.revision)).unwrap_err().status, 404);
        // the directory still loads, and nothing the refused calls did was kept
        super::super::load_config(&d).expect("the directory loads");
        assert!(fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        fs::remove_dir_all(&d).unwrap();
    }

    /// Deleting takes the map and override entries of what is deleted with it, in one write.
    #[test]
    fn deleting_a_device_takes_its_map_and_override_entries_with_it() {
        let (d, w, audit) = setup("delmap");
        let id = "Site 001/PUMP";
        fs::write(
            d.join("devices_map.yaml"),
            "# the map, by hand\ndevices:\n  Site 001/PUMP: {sub_device_id: SUB_1}  # pump\n  Site 001/OTHER: {sub_device_id: SUB_2}\n",
        )
        .unwrap();
        fs::write(
            d.join("overrides.yaml"),
            "devices:\n  Site 001/PUMP:\n    host: 192.0.2.8\n    tags:\n      T1: {scan_ms: 500}\n  Site 001/OTHER: {host: 192.0.2.9}\nchannels:\n  Site 001: {enabled: true}\n",
        )
        .unwrap();
        let (dev_before, map_before, ov_before) = (
            fs::read_to_string(d.join("devices.json")).unwrap(),
            fs::read_to_string(d.join("devices_map.yaml")).unwrap(),
            fs::read_to_string(d.join("overrides.yaml")).unwrap(),
        );
        let rev = config_revision(&d);
        let o = w.delete_device(&audit, &actor(), id, Some(&rev)).unwrap();
        // one write, three files, each with its .bak, reported in the answer
        assert_eq!(o.files, ["devices.json", "devices_map.yaml", "overrides.yaml"]);
        let paths: Vec<&str> = o.changes.iter().map(|c| c["path"].as_str().unwrap()).collect();
        assert_eq!(paths, ["", "devices_map.yaml: devices.Site 001/PUMP", "overrides.yaml: devices.Site 001/PUMP"]);
        assert_eq!(o.changes[1]["old"]["sub_device_id"], "SUB_1");
        assert_eq!(o.changes[2]["old"]["tags"]["T1"]["scan_ms"], 500);
        assert!(!fs::read_to_string(d.join("devices.json")).unwrap().contains("PUMP"));
        let map = fs::read_to_string(d.join("devices_map.yaml")).unwrap();
        let ov = fs::read_to_string(d.join("overrides.yaml")).unwrap();
        assert!(!map.contains("PUMP") && map.contains("SUB_2"), "{map}");
        assert!(!ov.contains("PUMP") && ov.contains("192.0.2.9") && ov.contains("channels"), "{ov}");
        assert_eq!(fs::read_to_string(d.join("devices.json.bak")).unwrap(), dev_before);
        assert_eq!(fs::read_to_string(d.join("devices_map.yaml.bak")).unwrap(), map_before);
        assert_eq!(fs::read_to_string(d.join("overrides.yaml.bak")).unwrap(), ov_before);
        // the comments of the rewritten map are gone, said so, and kept in the .bak
        assert_eq!(o.comments_lost, ["devices_map.yaml"]);
        assert!(
            o.warnings.iter().any(|m| m.contains("devices_map.yaml: comments could not be kept")),
            "{:?}",
            o.warnings
        );
        assert!(map_before.contains("# the map, by hand"));
        let line = &audit.tail(1, 0, &Default::default())[0];
        assert_eq!((line["action"].as_str(), line["files"].as_array().unwrap().len()), (Some("device.delete"), 3));
        assert_eq!(line["detail"]["comments_lost"][0], "devices_map.yaml");
        assert_eq!(line["changes"].as_array().unwrap().len(), 3);
        // and the directory loads as before, without the device
        let loaded = super::super::load_config(&d).expect("loads");
        assert!(loaded.devices().all(|dv| dv.id != id));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_device_without_entries_touches_only_devices_json() {
        let (d, w, audit) = setup("delplain");
        let rev = config_revision(&d);
        let o = w.delete_device(&audit, &actor(), "Site 001/PUMP", Some(&rev)).unwrap();
        assert_eq!(o.files, ["devices.json"]);
        assert!(!d.join("devices_map.yaml").exists() && !d.join("overrides.yaml").exists(), "no file is made up");
        assert!(o.comments_lost.is_empty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn deleting_a_channel_takes_its_devices_entries_and_its_own_override() {
        let (d, w, audit) = setup("delchan");
        fs::write(d.join("devices_map.yaml"), "devices:\n  Site 001/PUMP:\n    sub_device_id: SUB_1\n").unwrap();
        fs::write(
            d.join("overrides.yaml"),
            "channels:\n  Site 001: {enabled: false}\ndevices:\n  Site 001/PUMP: {host: 192.0.2.8}\n",
        )
        .unwrap();
        let rev = config_revision(&d);
        let o = w.delete_channel(&audit, &actor(), "Site 001", Some(&rev)).unwrap();
        assert_eq!(o.files, ["devices.json", "devices_map.yaml", "overrides.yaml"]);
        assert_eq!(o.changes.len(), 4, "{:?}", o.changes);
        let ov = fs::read_to_string(d.join("overrides.yaml")).unwrap();
        assert!(!ov.contains("Site 001") && !ov.contains("PUMP"), "{ov}");
        assert!(super::super::load_config(&d).is_ok());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn deleting_a_tag_takes_its_override_with_it_and_leaves_the_device_override() {
        let (d, w, audit) = setup("deltag");
        fs::write(
            d.join("overrides.yaml"),
            "devices:\n  Site 001/PUMP:\n    host: 192.0.2.8\n    tags:\n      T1: {scan_ms: 500}\n",
        )
        .unwrap();
        let rev = config_revision(&d);
        let o = w.delete_tag(&audit, &actor(), "Site 001/PUMP", "T1", Some(&rev)).unwrap();
        assert_eq!(o.files, ["devices.json", "overrides.yaml"]);
        let ov = fs::read_to_string(d.join("overrides.yaml")).unwrap();
        assert!(ov.contains("192.0.2.8") && !ov.contains("T1") && !ov.contains("tags"), "{ov}");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn many_tags_are_deleted_or_patched_in_one_write() {
        let (d, w, audit) = setup("bulktags");
        let id = "Site 001/PUMP";
        let t = |n: &str| json!({"name": n, "address": "2", "dtype": "int16"});
        let rev = config_revision(&d);
        let made = w.create_tags(&audit, &actor(), id, &json!([t("A"), t("B"), t("C"), t("D")]), Some(&rev)).unwrap();
        // patch three at once: one revision, one audit entry
        let p = w
            .update_tags(
                &audit,
                &actor(),
                id,
                &[
                    json!({"name": "A", "enabled": false}),
                    json!({"name": "B", "enabled": false}),
                    json!({"name": "C", "scan_ms": 250}),
                ],
                Some(&made.revision),
            )
            .unwrap();
        assert_eq!(p.target, "Site 001/PUMP (3 tags)");
        assert_eq!(p.data[0]["enabled"], json!(false));
        assert_eq!(p.data[2]["scan_ms"], json!(250));
        let doc: Json = serde_json::from_str(&fs::read_to_string(d.join("devices.json")).unwrap()).unwrap();
        let tags = doc["channels"][0]["devices"][0]["tags"].as_array().unwrap().clone();
        assert!(tags.iter().any(|x| x["name"] == "B" && x["enabled"] == json!(false)));
        // refusals leave the files alone: a missing tag, a nameless patch, a repeated name, an empty list
        let bad = |patches: Vec<Json>, status: u16| {
            assert_eq!(w.update_tags(&audit, &actor(), id, &patches, Some(&p.revision)).unwrap_err().status, status);
        };
        bad(vec![json!({"name": "A", "enabled": true}), json!({"name": "Z", "enabled": true})], 404);
        bad(vec![json!({"enabled": true})], 422);
        bad(vec![json!({"name": "A"}), json!({"name": "A"})], 422);
        bad(vec![], 422);
        assert_eq!(config_revision(&d), p.revision);
        // delete: all or nothing
        let names = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            w.delete_tags(&audit, &actor(), id, &names(&["A", "Z"]), Some(&p.revision)).unwrap_err().status,
            404
        );
        assert_eq!(
            w.delete_tags(&audit, &actor(), id, &names(&["A", "A"]), Some(&p.revision)).unwrap_err().status,
            422
        );
        assert_eq!(w.delete_tags(&audit, &actor(), id, &[], Some(&p.revision)).unwrap_err().status, 422);
        assert_eq!(config_revision(&d), p.revision);
        fs::write(d.join("overrides.yaml"), "devices:\n  Site 001/PUMP:\n    host: 192.0.2.8\n    tags:\n      A: {scan_ms: 500}\n      D: {scan_ms: 900}\n")
            .unwrap();
        let rev = config_revision(&d);
        let del = w.delete_tags(&audit, &actor(), id, &names(&["A", "B"]), Some(&rev)).unwrap();
        assert_eq!(del.target, "Site 001/PUMP (2 tags)");
        assert_eq!(del.files, ["devices.json", "overrides.yaml"]);
        let text = fs::read_to_string(d.join("devices.json")).unwrap();
        assert!(
            !text.contains("\"A\"") && !text.contains("\"B\"") && text.contains("\"C\"") && text.contains("\"D\""),
            "{text}"
        );
        let ov = fs::read_to_string(d.join("overrides.yaml")).unwrap();
        assert!(ov.contains("192.0.2.8") && ov.contains("D:") && !ov.contains("A:"), "{ov}");
        fs::remove_dir_all(&d).unwrap();
    }

    /// A change that cannot be audited or does not validate leaves all three files as they were.
    #[test]
    fn a_delete_that_fails_leaves_every_file_as_it_was() {
        let (d, w, _) = setup("delundo");
        fs::write(d.join("devices_map.yaml"), "# keep\ndevices:\n  Site 001/PUMP: {sub_device_id: SUB_1}\n").unwrap();
        fs::write(d.join("overrides.yaml"), "devices:\n  Site 001/PUMP: {host: 192.0.2.8}\n").unwrap();
        let snap = |d: &Path| -> Vec<String> {
            ["devices.json", "devices_map.yaml", "overrides.yaml"]
                .iter()
                .map(|f| fs::read_to_string(d.join(f)).unwrap())
                .collect()
        };
        let before = snap(&d);
        // the audit log cannot be written: nothing stays changed, and no .bak is left misleading
        let blocked = d.join("a-file");
        fs::write(&blocked, "x").unwrap();
        let broken = AuditLog::new(Some(blocked.join("audit.jsonl")));
        let rev = config_revision(&d);
        let e = w.delete_device(&broken, &actor(), "Site 001/PUMP", Some(&rev)).unwrap_err();
        assert_eq!(e.status, 503);
        assert_eq!(snap(&d), before);
        assert_eq!(config_revision(&d), rev);
        // a precondition that fails, an unknown device: refused, nothing written
        let audit = AuditLog::new(Some(d.join("audit.jsonl")));
        assert_eq!(w.delete_device(&audit, &actor(), "Site 001/PUMP", None).unwrap_err().status, 428);
        assert_eq!(w.delete_device(&audit, &actor(), "Site 001/PUMP", Some("0000")).unwrap_err().status, 412);
        assert_eq!(w.delete_device(&audit, &actor(), "Site 001/NOPE", Some(&rev)).unwrap_err().status, 404);
        assert_eq!(snap(&d), before);
        // a map the models refuse (edited by hand): refused as invalid, not a half delete
        fs::write(d.join("devices_map.yaml"), "devices: [not, a, map]\n").unwrap();
        let rev = config_revision(&d);
        assert_eq!(w.delete_device(&audit, &actor(), "Site 001/PUMP", Some(&rev)).unwrap_err().status, 422);
        assert!(fs::read_to_string(d.join("devices.json")).unwrap().contains("PUMP"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_unwritable_audit_log_undoes_the_change() {
        let (d, w, _) = setup("audit");
        let blocked = d.join("a-file");
        fs::write(&blocked, "x").unwrap();
        let audit = AuditLog::new(Some(blocked.join("audit.jsonl"))); // its parent is a file
        let rev = config_revision(&d);
        let before = fs::read_to_string(d.join("devices.json")).unwrap();
        let e = w.create_channel(&audit, &actor(), &json!({"name": "B"}), Some(&rev)).unwrap_err();
        assert_eq!(e.status, 503);
        assert_eq!(fs::read_to_string(d.join("devices.json")).unwrap(), before);
        fs::remove_dir_all(&d).unwrap();
    }

    fn checked(name: &str) -> (PathBuf, ConfigWriter, AuditLog) {
        let (d, _w, audit) = setup(name);
        // a planner that refuses addresses starting with "bad"
        let check: TagCheck = std::sync::Arc::new(|dev| {
            dev["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|t| t["address"].as_str().is_some_and(|a| a.starts_with("bad")))
                .map(|t| (t["name"].as_str().unwrap_or_default().to_string(), "the driver cannot read it".to_string()))
                .collect()
        });
        (d.clone(), ConfigWriter::new(d).with_tag_check(check), audit)
    }

    fn proposed() -> Vec<Json> {
        vec![
            json!({"name": "T1", "address": "9", "dtype": "int16"}),
            json!({"name": "T2", "address": "2", "dtype": "int16"}),
            json!({"name": "T3", "address": "bad3", "dtype": "int16"}),
            json!({"name": "T4", "address": "4", "dtype": "nope"}),
        ]
    }

    #[test]
    fn a_generate_preview_sorts_new_duplicate_and_invalid_tags_and_writes_nothing() {
        let (d, w, _audit) = checked("genprev");
        let before = fs::read_to_string(d.join("devices.json")).unwrap();
        let p = w.preview_generated("Site 001/PUMP", &proposed(), OnDuplicate::Skip).unwrap();
        let st: Vec<&str> = p.rows.iter().map(|r| r.status).collect();
        assert_eq!(st, ["duplicate", "new", "invalid", "invalid"]);
        assert!(p.rows[2].reason.as_deref().unwrap().contains("driver cannot read"));
        assert!(p.rows[3].reason.is_some(), "an unknown dtype is the model's refusal");
        let p = w.preview_generated("Site 001/PUMP", &proposed(), OnDuplicate::Replace).unwrap();
        assert_eq!(p.rows[0].status, "replace");
        assert_eq!(p.revision, config_revision(&d));
        assert_eq!(fs::read_to_string(d.join("devices.json")).unwrap(), before);
        assert_eq!(w.preview_generated("Nope/X", &proposed(), OnDuplicate::Skip).unwrap_err().status, 404);
    }

    #[test]
    fn generating_adds_only_the_valid_tags_in_one_audited_change() {
        let (d, w, audit) = checked("genapply");
        let rev = config_revision(&d);
        let out =
            w.generate_tags(&audit, &actor(), "Site 001/PUMP", &proposed(), OnDuplicate::Skip, Some(&rev)).unwrap();
        assert_eq!(out.data["added"], json!(["T2"]));
        assert_eq!(out.data["skipped"], json!(["T1"]));
        assert_eq!(out.data["invalid"].as_array().unwrap().len(), 2);
        let doc: Json = serde_json::from_str(&fs::read_to_string(d.join("devices.json")).unwrap()).unwrap();
        let names: Vec<&str> = doc["channels"][0]["devices"][0]["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["T1", "T2"]);
        assert_eq!(doc["channels"][0]["devices"][0]["tags"][0]["address"], "1", "skip keeps the existing tag");
        let log = fs::read_to_string(d.join("audit.jsonl")).unwrap();
        assert!(log.contains("tag.generate"), "{log}");
        assert_eq!(log.lines().count(), 1, "one audit line for the whole batch");
    }

    #[test]
    fn replace_keeps_the_position_and_fail_refuses_everything() {
        let (d, w, audit) = checked("genreplace");
        let rev = config_revision(&d);
        let e = w
            .generate_tags(&audit, &actor(), "Site 001/PUMP", &proposed()[..2], OnDuplicate::Fail, Some(&rev))
            .unwrap_err();
        assert_eq!(e.status, 409);
        let doc: Json = serde_json::from_str(&fs::read_to_string(d.join("devices.json")).unwrap()).unwrap();
        assert_eq!(doc["channels"][0]["devices"][0]["tags"].as_array().unwrap().len(), 1, "nothing was written");
        let out = w
            .generate_tags(&audit, &actor(), "Site 001/PUMP", &proposed()[..2], OnDuplicate::Replace, Some(&rev))
            .unwrap();
        assert_eq!(out.data["replaced"], json!(["T1"]));
        let doc: Json = serde_json::from_str(&fs::read_to_string(d.join("devices.json")).unwrap()).unwrap();
        assert_eq!(doc["channels"][0]["devices"][0]["tags"][0]["address"], "9");
        assert_eq!(doc["channels"][0]["devices"][0]["tags"][1]["name"], "T2");
    }

    #[test]
    fn generating_needs_the_current_revision_and_refuses_repeated_names() {
        let (d, w, audit) = checked("genrev");
        let e = w.generate_tags(&audit, &actor(), "Site 001/PUMP", &proposed(), OnDuplicate::Skip, None).unwrap_err();
        assert_eq!(e.status, 428);
        let e = w
            .generate_tags(&audit, &actor(), "Site 001/PUMP", &proposed(), OnDuplicate::Skip, Some("stale"))
            .unwrap_err();
        assert_eq!(e.status, 412);
        let rev = config_revision(&d);
        let twice = vec![proposed()[1].clone(), proposed()[1].clone()];
        let e = w.generate_tags(&audit, &actor(), "Site 001/PUMP", &twice, OnDuplicate::Skip, Some(&rev)).unwrap_err();
        assert_eq!(e.status, 422);
    }

    #[test]
    fn a_new_device_or_channel_with_a_tag_the_driver_cannot_plan_is_refused_and_nothing_is_stored() {
        let (d, w, audit) = checked("createplan");
        let before = fs::read_to_string(d.join("devices.json")).unwrap();
        let dev =
            |tags: Json| json!({"name": "NEW", "driver": "simulator", "host": "192.0.2.9", "port": 1, "tags": tags});
        let rev = config_revision(&d);
        let bad = json!([{"name": "Good", "address": "1", "dtype": "int16"}, {"name": "Bad", "address": "bad9", "dtype": "int16"}]);
        let e = w.create_device(&audit, &actor(), "Site 001", &dev(bad.clone()), Some(&rev)).unwrap_err();
        assert_eq!(e.status, 422);
        assert_eq!(e.errors[0]["loc"], json!(["tags", "Bad"]), "{:?}", e.errors);
        let chan = json!({"name": "C2", "devices": [dev(bad)]});
        assert_eq!(w.create_channel(&audit, &actor(), &chan, Some(&rev)).unwrap_err().status, 422);
        assert_eq!(fs::read_to_string(d.join("devices.json")).unwrap(), before, "nothing was written");
        let good = json!({"name": "C2", "devices": [dev(json!([{"name": "Good", "address": "1", "dtype": "int16"}]))]});
        assert!(w.create_channel(&audit, &actor(), &good, Some(&rev)).is_ok());
    }

    fn refusing_params(name: &str) -> (PathBuf, ConfigWriter, AuditLog) {
        let (d, _w, audit) = setup(name);
        // a driver that refuses the parameter `bad`
        let check: DeviceCheck =
            std::sync::Arc::new(|dev| dev["params"].get("bad").map(|_| "param bad: not one".to_string()));
        (d.clone(), ConfigWriter::new(d).with_device_check(check), audit)
    }

    fn locs(e: &WriteFailure) -> Vec<Json> {
        e.errors.iter().map(|x| x["loc"].clone()).collect()
    }

    #[test]
    fn a_new_device_or_channel_with_settings_nothing_can_run_with_is_refused_field_by_field() {
        let (d, w, audit) = refusing_params("limits");
        let before = fs::read_to_string(d.join("devices.json")).unwrap();
        let rev = config_revision(&d);
        let dev = json!({"name": "NEW", "driver": "modbus_tcp", "host": "192.0.2.9", "port": 70000, "scan_ms": -5,
                         "timeout_ms": 0, "retries": -1, "tags": [{"name": "T", "address": "400001", "dtype": "int16", "scan_ms": -1}]});
        let e = w.create_device(&audit, &actor(), "Site 001", &dev, Some(&rev)).unwrap_err();
        assert_eq!(e.status, 422);
        assert_eq!(
            locs(&e),
            [json!(["port"]), json!(["scan_ms"]), json!(["timeout_ms"]), json!(["retries"]), json!(["tags", "T"])]
        );
        let chan = json!({"name": "C2", "devices": [dev]});
        let e = w.create_channel(&audit, &actor(), &chan, Some(&rev)).unwrap_err();
        assert_eq!(e.errors[0]["loc"], json!(["devices", "0", "port"]));
        // a name the REST paths use, and parameters the driver does not accept
        let dev = json!({"name": "browse", "driver": "simulator", "host": "h", "port": 0});
        let e = w.create_device(&audit, &actor(), "Site 001", &dev, Some(&rev)).unwrap_err();
        assert_eq!(locs(&e), [json!(["name"])]);
        let dev = json!({"name": "NEW", "driver": "simulator", "host": "h", "port": 0, "params": {"bad": 1}});
        let e = w.create_device(&audit, &actor(), "Site 001", &dev, Some(&rev)).unwrap_err();
        assert_eq!(locs(&e), [json!(["params"])]);
        assert_eq!(fs::read_to_string(d.join("devices.json")).unwrap(), before, "nothing was written");
        let good =
            json!({"name": "NEW", "driver": "simulator", "host": "h", "port": 0, "demote_after": 0, "min_scan_ms": 0});
        assert!(w.create_device(&audit, &actor(), "Site 001", &good, Some(&rev)).is_ok());
    }

    #[test]
    fn an_update_cannot_set_such_a_value_but_a_file_that_has_one_can_still_be_changed() {
        let (d, w, audit) = refusing_params("limitsupd");
        // a value already in the file (edited by hand, or imported)
        let text = fs::read_to_string(d.join("devices.json"))
            .unwrap()
            .replace("\"port\": 502", "\"port\": 502, \"timeout_ms\": 0");
        fs::write(d.join("devices.json"), text).unwrap();
        let rev = config_revision(&d);
        let patch = |body: Json, rev: &str| w.update_device(&audit, &actor(), "Site 001/PUMP", &body, true, Some(rev));
        let e = patch(json!({"retries": -2}), &rev).unwrap_err();
        assert_eq!(locs(&e), [json!(["retries"])]);
        let e = patch(json!({"params": {"bad": true}}), &rev).unwrap_err();
        assert_eq!(locs(&e), [json!(["params"])]);
        let out =
            patch(json!({"host": "192.0.2.77"}), &rev).expect("an unrelated change is not blocked by the old value");
        let out = patch(json!({"timeout_ms": 1500}), &out.revision).expect("and it can be repaired");
        let e = patch(json!({"timeout_ms": 0}), &out.revision).unwrap_err();
        assert_eq!(locs(&e), [json!(["timeout_ms"])]);
        // tag writes
        let e = w
            .update_tag(&audit, &actor(), "Site 001/PUMP", "T1", &json!({"scan_ms": -1}), true, Some(&out.revision))
            .unwrap_err();
        assert_eq!(locs(&e), [json!(["scan_ms"])]);
        let e = w
            .create_tags(
                &audit,
                &actor(),
                "Site 001/PUMP",
                &json!({"name": "T2", "address": "2", "dtype": "int16", "scan_ms": -1}),
                Some(&out.revision),
            )
            .unwrap_err();
        assert_eq!(locs(&e), [json!(["scan_ms"])]);
        let p = w
            .preview_generated(
                "Site 001/PUMP",
                &[json!({"name": "T3", "address": "3", "dtype": "int16", "scan_ms": -1})],
                OnDuplicate::Skip,
            )
            .unwrap();
        assert_eq!(p.rows[0].status, "invalid");
    }
}
