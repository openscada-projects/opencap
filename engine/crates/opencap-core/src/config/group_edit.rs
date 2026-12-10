//! Editing the tag groups of a device through the API (TAG-15, API-24; D-480, D-482): list, read, create, set the
//! description, rename or move, delete.
//!
//! A group's path is the dotted prefix of the names of its tags (`groups`), so **renaming or moving a group renames
//! every tag below it**. That is one change: one revision, one audit entry, and the rest of the project follows in the
//! same write, or the change is refused with the list of what stands in its way (409, nothing written):
//!
//! * an alarm's `tag`, a derived tag's input, a column of a wide log group and an entry of a stream's or log group's
//!   `select` that name a tag of the group (or the group, `group:Channel/Device/Group`) are rewritten;
//! * a `select` that reaches the tags only through a wildcard that does not follow the new name is **not** guessed at:
//!   when the stream or log group would select different tags of the group afterwards, the rename is refused;
//! * a tag with a write grant is refused: no route of the API adds, changes or drops a grant (RFC 0002 §14.2), and a
//!   grant that moved to another name would be both. So is a grant elsewhere on the device whose interlock reads a
//!   tag of the group: following the name would change that grant.
//!
//! Deleting a group that has tags or groups in it needs `recursive`; anything of the project that names the group or
//! one of its tags refuses the delete (the import's `Protect` rule, applied to what is named, not to what a wildcard
//! happens to reach). The tags' write grants go with the tags, as they do when a tag or a device is deleted.
//!
//! Every change follows the rules of the other config writes: `If-Match` (428 / 412), one lock, the new `project.json`
//! validated by loading the whole directory with it in place, an atomic write that keeps `project.json.bak`, an audit
//! entry (an unaudited change is put back).

use std::fs;

use serde_json::{json, Map, Value as Json};

use super::audit::{Actor, AuditLog, Change};
use super::config_revision;
use super::groups::{self, ancestors, is_under};
use super::loader::{from_json, PROJECT_FILE};
use super::models::{name_faults, Device, DevicesFile};
use super::reader::{without_nulls, ConfigReader, ReadError};
use super::stream_edit::read_project;
use super::streams::path_pattern_matches;
use super::writer::{check_if_match, write_files};
use super::writes::{check_grants_unchanged, devices_json_text, ConfigWriter, Outcome, WriteFailure};

/// The fields the group list can be sorted by (`?sort=`).
pub const GROUP_SORT: [&str; 5] = ["path", "name", "tags", "total_tags", "groups"];

// ------------------------------------------------------------------------------------------------------ reads

fn device_model(rd: &ConfigReader, id: &str) -> Result<(Device, Json), ReadError> {
    let d = rd.get_device(id)?;
    let dev: Device = from_json(d["device"].clone()).map_err(|e| ReadError {
        status: 409,
        message: format!("{PROJECT_FILE}: device {id:?} cannot be read: {e}"),
        errors: Vec::new(),
    })?;
    Ok((dev, d["revision"].clone()))
}

/// `GET /devices/{id}/groups`: every group of the device (implied by a tag name or a group object), with its counts.
pub fn list_groups(rd: &ConfigReader, id: &str) -> Result<Json, ReadError> {
    let (dev, revision) = device_model(rd, id)?;
    let list: Vec<Json> =
        groups::group_infos(&dev).iter().map(|g| serde_json::to_value(g).unwrap_or(Json::Null)).collect();
    Ok(json!({"groups": list, "revision": revision}))
}

/// `GET /devices/{id}/groups/{path}`: one group. 404 when the device has none of that path.
pub fn get_group(rd: &ConfigReader, id: &str, path: &str) -> Result<Json, ReadError> {
    let (dev, revision) = device_model(rd, id)?;
    match groups::group_info(&dev, path) {
        Some(g) => Ok(json!({"group": g, "revision": revision})),
        None => Err(ReadError {
            status: 404,
            message: format!("device {id:?} has no tag group {path:?}"),
            errors: Vec::new(),
        }),
    }
}

// ----------------------------------------------------------------------------------------------- request body

const KEYS: [&str; 4] = ["path", "name", "parent", "description"];

fn body_object(body: &Json) -> Result<&Map<String, Json>, WriteFailure> {
    let obj = body.as_object().ok_or_else(|| WriteFailure::invalid("a tag group must be a JSON object", &[]))?;
    if let Some(k) = obj.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(WriteFailure::invalid(
            format!("{k}: not a tag group field (path, name, parent, description)"),
            &[k.as_str()],
        ));
    }
    Ok(obj)
}

fn text<'a>(obj: &'a Map<String, Json>, key: &str) -> Result<Option<&'a str>, WriteFailure> {
    match obj.get(key) {
        None => Ok(None),
        Some(Json::String(s)) => Ok(Some(s)),
        Some(_) => Err(WriteFailure::invalid(format!("{key} must be a string"), &[key])),
    }
}

/// The path a body names: `path`, or `name` under `parent`. For an update the missing half comes from `current`.
fn body_path(obj: &Map<String, Json>, current: Option<&str>) -> Result<Option<String>, WriteFailure> {
    let (path, name, parent) = (text(obj, "path")?, text(obj, "name")?, text(obj, "parent")?);
    if let Some(p) = path {
        if name.is_some() || parent.is_some() {
            return Err(WriteFailure::invalid("send path, or name (with an optional parent), not both", &["path"]));
        }
        return Ok(Some(p.to_string()));
    }
    if name.is_none() && parent.is_none() {
        return Ok(None);
    }
    let name = match (name, current) {
        (Some(n), _) => n,
        (None, Some(c)) => groups::leaf(c),
        (None, None) => return Err(WriteFailure::invalid("name is required", &["name"])),
    };
    if name.contains('.') {
        return Err(WriteFailure::invalid(
            "a group name has no '.': the dots separate the groups of a path (send path, or name and parent)",
            &["name"],
        ));
    }
    let parent = parent.unwrap_or_else(|| current.map_or("", groups::parent));
    Ok(Some(if parent.is_empty() { name.to_string() } else { format!("{parent}.{name}") }))
}

/// The naming rules of a new path (the loader would refuse it too; here the answer names the field).
fn check_path(path: &str, loc: &str) -> Result<(), WriteFailure> {
    if let Some(fault) = groups::path_fault(path) {
        return Err(WriteFailure::invalid(fault, &[loc]));
    }
    for seg in path.split('.') {
        if let Some(fault) = name_faults(seg, "tag group segment", false).into_iter().next() {
            return Err(WriteFailure::invalid(format!("{fault} (in tag group {path:?})"), &[loc]));
        }
        if seg.starts_with('_') {
            return Err(WriteFailure::invalid(
                format!("tag group {path:?} has a segment starting with '_': such names are reserved for system tags"),
                &[loc],
            ));
        }
    }
    Ok(())
}

/// `description` of a body: absent = leave it, `null` or `""` = none, a string = that text.
fn description_of(obj: &Map<String, Json>) -> Result<Option<Option<String>>, WriteFailure> {
    match obj.get("description") {
        None => Ok(None),
        Some(Json::Null) => Ok(Some(None)),
        Some(Json::String(s)) if s.chars().any(|c| c.is_control() && c != '\n' && c != '\t') => {
            Err(WriteFailure::invalid("description must not contain control characters", &["description"]))
        }
        Some(Json::String(s)) => Ok(Some(Some(s.clone()).filter(|s| !s.is_empty()))),
        Some(_) => Err(WriteFailure::invalid("description must be a string or null", &["description"])),
    }
}

// ------------------------------------------------------------------------------------------- the device's JSON

fn locate(doc: &Json, id: &str) -> Result<(usize, usize), WriteFailure> {
    doc["channels"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .find_map(|(ci, c)| c["devices"].as_array()?.iter().position(|d| d["id"] == json!(id)).map(|di| (ci, di)))
        .ok_or_else(|| WriteFailure::new(404, format!("unknown device {id:?}")))
}

fn names(dev: &Json, list: &str, key: &str) -> Vec<String> {
    dev[list].as_array().into_iter().flatten().filter_map(|t| t[key].as_str().map(str::to_string)).collect()
}

/// Does the device have a group at `path` (an object, or a tag or an object below it)?
fn exists(dev: &Json, path: &str) -> bool {
    names(dev, "tags", "name").iter().any(|t| is_under(t, path))
        || names(dev, "groups", "path").iter().any(|g| g == path || is_under(g, path))
}

/// The tag whose name is `path` or one of the groups `path` is in: a name cannot be both.
fn tag_clash(dev: &Json, path: &str) -> Option<String> {
    let tags = names(dev, "tags", "name");
    std::iter::once(path).chain(ancestors(path)).find(|p| tags.iter().any(|t| t == p)).map(str::to_string)
}

/// The group as the list route shows it (`null` when the device does not parse as a model: the load reports that).
fn info(dev: &Json, path: &str) -> Json {
    from_json::<Device>(dev.clone())
        .ok()
        .and_then(|d| groups::group_info(&d, path))
        .and_then(|g| serde_json::to_value(g).ok())
        .unwrap_or(Json::Null)
}

/// What the audit entry keeps of a group: its path, its description and the names of the tags in and below it.
fn state(dev: &Json, path: &str) -> Json {
    let mut v = json!({"path": path, "tags": names(dev, "tags", "name").into_iter().filter(|t| is_under(t, path)).collect::<Vec<_>>()});
    let object = dev["groups"].as_array().into_iter().flatten().find(|g| g["path"] == json!(path));
    if let Some(d) = object.and_then(|g| g.get("description")).filter(|d| !d.is_null()) {
        v["description"] = d.clone();
    }
    v
}

fn set_description(dev: &mut Json, path: &str, description: &Option<String>) {
    if !dev["groups"].is_array() {
        if description.is_none() {
            return;
        }
        dev["groups"] = json!([]);
    }
    let list = dev["groups"].as_array_mut().expect("groups is an array");
    let object = list.iter_mut().find(|g| g["path"] == json!(path)).and_then(Json::as_object_mut);
    match (object, description) {
        (Some(o), Some(d)) => {
            o.insert("description".into(), json!(d));
        }
        (Some(o), None) => {
            o.remove("description");
        }
        // a description makes the group an object; no description needs none
        (None, Some(d)) => list.push(json!({"path": path, "description": d})),
        (None, None) => {}
    }
}

// --------------------------------------------------------------------------------------------------- references

const SECTIONS: [(&str, &str); 4] =
    [("alarms", "alarm"), ("derived", "derived tag"), ("streams", "stream"), ("log_groups", "log group")];

fn spec_id(spec: &Json) -> String {
    spec.get("id").and_then(Json::as_str).unwrap_or("?").to_string()
}

fn has_wildcard(s: &str) -> bool {
    s.contains(['*', '?'])
}

/// Does one `select` entry select the tag `tag` of the device `id`? The rules of RFC 0006 section 3 for a configured
/// tag: a path pattern, `group:` over the groups the tag is in, `device:` over the device; an `event:` selects no tag.
fn entry_selects(entry: &str, id: &str, tag: &str) -> bool {
    if entry.starts_with("event:") {
        return false;
    }
    if let Some(p) = entry.strip_prefix("device:") {
        return path_pattern_matches(p, id);
    }
    if let Some(p) = entry.strip_prefix("group:") {
        return ancestors(tag).any(|g| path_pattern_matches(p, &format!("{id}/{g}")));
    }
    path_pattern_matches(entry, &format!("{id}/{tag}"))
}

fn selects(include: &[String], exclude: &[String], id: &str, tag: &str) -> bool {
    include.iter().any(|e| entry_selects(e, id, tag)) && !exclude.iter().any(|e| entry_selects(e, id, tag))
}

/// `(is a group: entry, what follows "Channel/Device/")` of an entry that names this device literally.
fn entry_rest<'a>(entry: &'a str, id: &str) -> Option<(bool, &'a str)> {
    if entry.starts_with("event:") || entry.starts_with("device:") || has_wildcard(id) {
        return None;
    }
    let (group, body) = match entry.strip_prefix("group:") {
        Some(b) => (true, b),
        None => (false, entry),
    };
    body.strip_prefix(id)?.strip_prefix('/').map(|rest| (group, rest))
}

/// Does the entry name the group `group` of the device, or something in it, by its text (not through a wildcard)?
fn entry_names(entry: &str, id: &str, group: &str) -> bool {
    match entry_rest(entry, id) {
        Some((true, rest)) => rest == group || is_under(rest, group),
        Some((false, rest)) => is_under(rest, group),
        None => false,
    }
}

/// The entry after the group `old` became `new`, when its text names the group.
fn entry_renamed(entry: &str, id: &str, old: &str, new: &str) -> Option<String> {
    if has_wildcard(old) || !entry_names(entry, id, old) {
        return None;
    }
    let (_, rest) = entry_rest(entry, id)?;
    let head = &entry[..entry.len() - rest.len()];
    Some(format!("{head}{new}{}", &rest[old.len()..]))
}

fn strings(v: &Json) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_string)).collect()
}

fn reference(key: &str, id: &str, field: &str, msg: String, kind: &str) -> Json {
    json!({"loc": [key, id, field], "msg": msg, "type": kind})
}

/// The texts of a stream's shape (a template, a jq program, a script source) are not parsed: a tag named in one is
/// found by eye. A text that mentions the group's prefix is reported, never changed.
fn shape_mentions(doc: &Json, group: &str, warnings: &mut Vec<String>) {
    let needle = format!("{group}.");
    for s in doc["streams"].as_array().into_iter().flatten() {
        let shape = &s["shape"];
        let hit = ["template", "program", "source"]
            .iter()
            .any(|k| shape.get(*k).and_then(Json::as_str).is_some_and(|t| t.contains(&needle)));
        if hit {
            warnings.push(format!(
                "stream {}: the text of its shape mentions {needle:?}; it was not changed, check that it still names the tags it means",
                spec_id(s)
            ));
        }
    }
}

/// The write grants of the device, on tags outside the group, whose interlocks read a tag of the group: a grant is
/// out of the API's reach, so each stands in the way of a rename and of a delete.
fn interlock_readers(doc: &Json, id: &str, group: &str, verb: &str) -> Vec<Json> {
    let mut out = Vec::new();
    let Ok((ci, di)) = locate(doc, id) else { return out };
    for t in doc["channels"][ci]["devices"][di]["tags"].as_array().into_iter().flatten() {
        let name = t["name"].as_str().unwrap_or_default();
        if is_under(name, group) {
            continue;
        }
        for text in t["write"]["interlocks"].as_array().into_iter().flatten().filter_map(Json::as_str) {
            for term in super::grants::parse_interlock(text).unwrap_or_default() {
                if is_under(term.tag, group) {
                    out.push(reference(
                        "tags",
                        name,
                        "write.interlocks",
                        format!(
                            "the write grant of tag {name:?} reads {:?} in an interlock, and no route of the API changes a write grant: {verb} it in project.json on the node",
                            term.tag
                        ),
                        "write_grant",
                    ));
                }
            }
        }
    }
    out
}

struct Followed {
    updated: Vec<Json>,
    warnings: Vec<String>,
}

/// Make the rest of the project follow the rename of the group `old` of the device `id` to `new` (`tags`: the names
/// of the tags below it, before). On success `doc` has the new names everywhere; otherwise the answer is the 409 with
/// everything that stands in the way, and `doc` must be thrown away.
fn follow_rename(doc: &mut Json, id: &str, old: &str, new: &str, tags: &[String]) -> Result<Followed, WriteFailure> {
    let mut blocked: Vec<Json> = Vec::new();
    let mut updated: Vec<Json> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let renamed = |name: &str| format!("{new}{}", &name[old.len()..]);
    // write grants: out of the API's reach (RFC 0002 section 14.2)
    if let Ok((ci, di)) = locate(doc, id) {
        for t in doc["channels"][ci]["devices"][di]["tags"].as_array().into_iter().flatten() {
            let name = t["name"].as_str().unwrap_or_default();
            if is_under(name, old) && t.get("write").is_some_and(|w| !w.is_null()) {
                blocked.push(reference(
                    "tags",
                    name,
                    "write",
                    format!("tag {name:?} has a write grant, and no route of the API moves a write grant: rename it in project.json on the node"),
                    "write_grant",
                ));
            }
        }
    }
    blocked.extend(interlock_readers(doc, id, old, "rename"));
    // exact paths `Channel/Device/Tag`
    let moved = |path: &str| -> Option<String> {
        let rest = path.strip_prefix(id)?.strip_prefix('/')?;
        is_under(rest, old).then(|| format!("{id}/{}", renamed(rest)))
    };
    let mut note = |kind: &str, spec: &str, field: String, from: &str, to: &str| {
        updated.push(json!({"kind": kind, "id": spec, "field": field, "from": from, "to": to}));
    };
    for (key, label) in SECTIONS {
        let Some(list) = doc.get_mut(key).and_then(Json::as_array_mut) else { continue };
        for spec in list {
            let sid = spec_id(spec);
            if key == "alarms" {
                if let Some((from, to)) = spec["tag"].as_str().and_then(|t| moved(t).map(|n| (t.to_string(), n))) {
                    note(label, &sid, "tag".into(), &from, &to);
                    spec["tag"] = json!(to);
                }
            }
            if let Some(inputs) = spec.get_mut("inputs").and_then(Json::as_object_mut) {
                for (name, v) in inputs.iter_mut() {
                    if let Some((from, to)) = v.as_str().and_then(|t| moved(t).map(|n| (t.to_string(), n))) {
                        note(label, &sid, format!("inputs.{name}"), &from, &to);
                        *v = json!(to);
                    }
                }
            }
            if let Some(columns) = spec.get_mut("columns").and_then(Json::as_object_mut) {
                let keys: Vec<String> = columns.keys().cloned().collect();
                let mut out = Map::new();
                for k in keys {
                    let v = columns.remove(&k).unwrap_or(Json::Null);
                    match moved(&k) {
                        Some(to) => {
                            note(label, &sid, format!("columns.{k}"), &k, &to);
                            out.insert(to, v);
                        }
                        None => {
                            out.insert(k, v);
                        }
                    }
                }
                *columns = out;
            }
            if spec.get("select").is_some_and(Json::is_object) {
                let (inc, exc) = (strings(&spec["select"]["include"]), strings(&spec["select"]["exclude"]));
                let rewrite = |list: &[String]| -> Vec<String> {
                    list.iter().map(|e| entry_renamed(e, id, old, new).unwrap_or_else(|| e.clone())).collect()
                };
                let (inc2, exc2) = (rewrite(&inc), rewrite(&exc));
                // What the selection may not do by itself: drop a tag it sends now, or start sending one an `exclude`
                // kept out. A wildcard that does not follow the new name is not guessed at: the rename is refused.
                // A tag that an `include` pattern newly reaches (the group moved into what the pattern selects) is
                // what a pattern is for, as when a tag is created there: the answer says so.
                let (mut lost, mut unexcluded, mut gained): (Vec<&String>, Vec<&String>, Vec<&String>) =
                    Default::default();
                for t in tags {
                    let now = renamed(t);
                    match (selects(&inc, &exc, id, t), selects(&inc2, &exc2, id, &now)) {
                        (true, false) => lost.push(t),
                        (false, true) if exc.iter().any(|e| entry_selects(e, id, t)) => unexcluded.push(t),
                        (false, true) => gained.push(t),
                        _ => {}
                    }
                }
                if !lost.is_empty() || !unexcluded.is_empty() {
                    let part = |n: &[&String], what: &str| {
                        if n.is_empty() {
                            String::new()
                        } else {
                            format!(" would {what} {} tag(s) of the group (for example {:?})", n.len(), n[0])
                        }
                    };
                    blocked.push(reference(
                        key,
                        &sid,
                        "select",
                        format!(
                            "{label} {sid}{}{}{}: its select reaches them through a pattern that does not follow the new name; change the select first",
                            part(&lost, "stop selecting"),
                            if !lost.is_empty() && !unexcluded.is_empty() { " and" } else { "" },
                            part(&unexcluded, "no longer exclude"),
                        ),
                        "selection",
                    ));
                    continue;
                }
                if !gained.is_empty() {
                    warnings.push(format!(
                        "{label} {sid} now also selects {} tag(s) of the group (for example {:?}): a pattern of its select reaches the new name",
                        gained.len(),
                        renamed(gained[0])
                    ));
                }
                for (field, before, after) in [("include", &inc, &inc2), ("exclude", &exc, &exc2)] {
                    if before == after {
                        continue;
                    }
                    for (i, (from, to)) in before.iter().zip(after).enumerate().filter(|(_, (a, b))| a != b) {
                        note(label, &sid, format!("select.{field}[{i}]"), from, to);
                    }
                    spec["select"][field] = json!(after);
                }
            }
        }
    }
    shape_mentions(doc, old, &mut warnings);
    if !blocked.is_empty() {
        return Err(WriteFailure {
            status: 409,
            message: format!(
                "the tag group {old:?} of {id} cannot be renamed: {} thing(s) of the project stand in the way; nothing was changed",
                blocked.len()
            ),
            errors: blocked,
        });
    }
    Ok(Followed { updated, warnings })
}

/// What of the project names the group `group` of the device `id` or a tag in it: each is a reason not to delete it.
fn named_by(doc: &Json, id: &str, group: &str) -> Vec<Json> {
    let mut out = Vec::new();
    let exact =
        |path: &str| path.strip_prefix(id).and_then(|r| r.strip_prefix('/')).is_some_and(|r| is_under(r, group));
    for (key, label) in SECTIONS {
        for spec in doc[key].as_array().into_iter().flatten() {
            let sid = spec_id(spec);
            let mut hit = |field: String, value: &str| {
                out.push(reference(key, &sid, &field, format!("{label} {sid} names {value:?} ({field})"), "reference"));
            };
            if key == "alarms" {
                if let Some(t) = spec["tag"].as_str().filter(|t| exact(t)) {
                    hit("tag".into(), t);
                }
            }
            for (name, v) in spec.get("inputs").and_then(Json::as_object).into_iter().flatten() {
                if let Some(t) = v.as_str().filter(|t| exact(t)) {
                    hit(format!("inputs.{name}"), t);
                }
            }
            for k in spec.get("columns").and_then(Json::as_object).into_iter().flat_map(|c| c.keys()) {
                if exact(k) {
                    hit(format!("columns.{k}"), k);
                }
            }
            for field in ["include", "exclude"] {
                for (i, e) in strings(&spec["select"][field]).iter().enumerate() {
                    if entry_names(e, id, group) {
                        hit(format!("select.{field}[{i}]"), e);
                    }
                }
            }
        }
    }
    out
}

// ------------------------------------------------------------------------------------------------------- writes

struct Applied {
    before: Json,
    after: Json,
    data: Json,
    warnings: Vec<String>,
}

impl ConfigWriter {
    /// One change that may touch the devices and the lists that name their tags (`alarms`, `derived`, `streams`,
    /// `log_groups`) together: `apply` edits the whole project document.
    fn run_project(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        action: &str,
        target: &str,
        if_match: Option<&str>,
        apply: impl FnOnce(&mut Json) -> Result<Applied, WriteFailure>,
    ) -> Result<Outcome, WriteFailure> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = config_revision(&self.dir);
        check_if_match(if_match, &current)?;
        self.require_project()?;
        let old_doc = read_project(&self.dir)?;
        if !old_doc.is_object() {
            return Err(WriteFailure::new(409, format!("{PROJECT_FILE} is not an object; fix it by hand first")));
        }
        let mut doc = old_doc.clone();
        let Applied { before, after, data, warnings: mut notes } = apply(&mut doc)?;
        check_grants_unchanged(&old_doc, &doc)?;
        // the channels go through the model, as every write of a device or tag does
        let devices = json!({"version": 1, "channels": doc.get("channels").cloned().unwrap_or_else(|| json!([])),
                             "excluded": doc.get("excluded").cloned().unwrap_or_else(|| json!([]))});
        let model: DevicesFile = from_json(devices).map_err(|e| WriteFailure::invalid(e, &[PROJECT_FILE]))?;
        let dumped = without_nulls(serde_json::to_value(&model).map_err(|e| WriteFailure::new(500, e.to_string()))?);
        doc["channels"] = dumped["channels"].clone();
        let new_text = devices_json_text(&doc);
        let mut warnings = self.probe_project("channels", &new_text, "")?;
        warnings.append(&mut notes);
        let outcome = |revision: String, files: Vec<String>, changes: Vec<Json>| Outcome {
            action: action.into(),
            target: target.into(),
            revision,
            files,
            changes,
            warnings: warnings.clone(),
            data: data.clone(),
            comments_lost: Vec::new(),
        };
        let old_text = fs::read_to_string(self.dir.join(PROJECT_FILE)).ok();
        if old_text.as_deref() == Some(new_text.as_str()) {
            return Ok(outcome(current, Vec::new(), Vec::new()));
        }
        write_files(&self.dir, &[(PROJECT_FILE, &new_text)])?;
        let revision = config_revision(&self.dir);
        let changes = vec![json!({"path": "", "old": before, "new": after})];
        let files = vec![PROJECT_FILE.to_string()];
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
            let _ = write_files(&self.dir, &[(PROJECT_FILE, &restore)]);
            return Err(WriteFailure::new(
                503,
                format!("the audit log cannot be written, so the change was not made: {e}"),
            ));
        }
        Ok(outcome(revision, files, changes))
    }

    /// `POST /devices/{id}/groups`: a group object, empty until tags are named into it. The body gives `path`
    /// (`Pump.Motor`) or `name` with an optional `parent`, and an optional `description`. 409 when the device has a
    /// group or a tag of that path.
    pub fn create_group(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        body: &Json,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        let obj = body_object(body)?;
        let path = body_path(obj, None)?
            .ok_or_else(|| WriteFailure::invalid("path is required (or name, with an optional parent)", &["path"]))?;
        check_path(&path, if obj.contains_key("path") { "path" } else { "name" })?;
        let description = description_of(obj)?.flatten();
        let target = format!("{id}#{path}");
        self.run_project(audit, actor, "group.create", &target, if_match, |doc| {
            let (ci, di) = locate(doc, id)?;
            let dev = &mut doc["channels"][ci]["devices"][di];
            if exists(dev, &path) {
                return Err(WriteFailure::new(
                    409,
                    format!("device {id:?} already has a tag group {path:?} (PATCH sets its description)"),
                ));
            }
            if let Some(tag) = tag_clash(dev, &path) {
                return Err(WriteFailure::new(
                    409,
                    format!("device {id:?} has a tag {tag:?}: a name cannot be both a tag and a tag group"),
                ));
            }
            let mut group = json!({"path": path});
            if let Some(d) = &description {
                group["description"] = json!(d);
            }
            if !dev["groups"].is_array() {
                dev["groups"] = json!([]);
            }
            dev["groups"].as_array_mut().expect("groups is an array").push(group.clone());
            Ok(Applied {
                before: Json::Null,
                after: group,
                data: json!({"group": info(dev, &path)}),
                warnings: Vec::new(),
            })
        })
    }

    /// `PATCH /devices/{id}/groups/{path}`: set the `description` (`null` clears it), rename the group (`name`), move
    /// it (`parent`, `""` for the device level) or both (`path`). A new path renames every tag of the group and
    /// everything below it in this one change; see the module documentation for what follows and what refuses.
    pub fn update_group(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        path: &str,
        body: &Json,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        let obj = body_object(body)?;
        let new_path = body_path(obj, Some(path))?.filter(|p| p != path);
        if let Some(p) = &new_path {
            let loc = if obj.contains_key("path") {
                "path"
            } else if obj.contains_key("name") {
                "name"
            } else {
                "parent"
            };
            check_path(p, loc)?;
            if is_under(p, path) {
                return Err(WriteFailure::invalid(
                    format!("the tag group {path:?} cannot be moved into itself"),
                    &[loc],
                ));
            }
        }
        let description = description_of(obj)?;
        let action = if new_path.is_some() { "group.rename" } else { "group.update" };
        let target = format!("{id}#{path}");
        self.run_project(audit, actor, action, &target, if_match, |doc| {
            let (ci, di) = locate(doc, id)?;
            let dev = doc["channels"][ci]["devices"][di].clone();
            if !exists(&dev, path) {
                return Err(WriteFailure::new(404, format!("device {id:?} has no tag group {path:?}")));
            }
            let before = state(&dev, path);
            let (mut updated, mut warnings, mut renamed, mut now) = (Vec::new(), Vec::new(), 0usize, path.to_string());
            if let Some(new) = &new_path {
                if exists(&dev, new) {
                    return Err(WriteFailure::new(409, format!("device {id:?} already has a tag group {new:?}")));
                }
                if let Some(tag) = tag_clash(&dev, new) {
                    return Err(WriteFailure::new(
                        409,
                        format!("device {id:?} has a tag {tag:?}: a name cannot be both a tag and a tag group"),
                    ));
                }
                let tags: Vec<String> = names(&dev, "tags", "name").into_iter().filter(|t| is_under(t, path)).collect();
                let followed = follow_rename(doc, id, path, new, &tags)?;
                (updated, warnings) = (followed.updated, followed.warnings);
                let d = &mut doc["channels"][ci]["devices"][di];
                for (list, key) in [("tags", "name"), ("groups", "path")] {
                    // `get_mut`, not an index: indexing a missing key for writing would put a `null` there
                    for item in d.get_mut(list).and_then(Json::as_array_mut).into_iter().flatten() {
                        let Some(name) = item[key].as_str().map(str::to_string) else { continue };
                        if is_under(&name, path) || (list == "groups" && name == path) {
                            item[key] = json!(format!("{new}{}", &name[path.len()..]));
                            renamed += usize::from(list == "tags");
                        }
                    }
                }
                now = new.clone();
            }
            let d = &mut doc["channels"][ci]["devices"][di];
            if let Some(text) = &description {
                set_description(d, &now, text);
            }
            let after = state(d, &now);
            let data = json!({"group": info(d, &now), "tags_renamed": renamed, "references_updated": updated});
            Ok(Applied { before, after, data, warnings })
        })
    }

    /// `DELETE /devices/{id}/groups/{path}`: the group object goes. A group with tags or groups in it is refused (409)
    /// unless `recursive`, which deletes them with it. Anything of the project that names the group or one of its
    /// tags refuses the delete (409 with the list).
    pub fn delete_group(
        &self,
        audit: &AuditLog,
        actor: &Actor,
        id: &str,
        path: &str,
        recursive: bool,
        if_match: Option<&str>,
    ) -> Result<Outcome, WriteFailure> {
        let target = format!("{id}#{path}");
        self.run_project(audit, actor, "group.delete", &target, if_match, |doc| {
            let (ci, di) = locate(doc, id)?;
            let dev = doc["channels"][ci]["devices"][di].clone();
            if !exists(&dev, path) {
                return Err(WriteFailure::new(404, format!("device {id:?} has no tag group {path:?}")));
            }
            let inside = |name: &str| is_under(name, path);
            let tags: Vec<Json> =
                dev["tags"].as_array().into_iter().flatten().filter(|t| t["name"].as_str().is_some_and(inside)).cloned().collect();
            let below = from_json::<Device>(dev.clone())
                .map(|d| groups::group_infos(&d).iter().filter(|g| inside(&g.path)).count())
                .unwrap_or_else(|_| names(&dev, "groups", "path").iter().filter(|g| inside(g)).count());
            if (!tags.is_empty() || below > 0) && !recursive {
                return Err(WriteFailure::new(
                    409,
                    format!(
                        "the tag group {path:?} of {id} is not empty ({} tag(s), {below} group(s)): ?recursive=true deletes them with it",
                        tags.len()
                    ),
                ));
            }
            let mut blocked = interlock_readers(doc, id, path, "change");
            blocked.extend(named_by(doc, id, path));
            if !blocked.is_empty() {
                return Err(WriteFailure {
                    status: 409,
                    message: format!(
                        "the tag group {path:?} of {id} cannot be deleted: {} thing(s) of the project name it or its tags; nothing was changed",
                        blocked.len()
                    ),
                    errors: blocked,
                });
            }
            let mut warnings = Vec::new();
            shape_mentions(doc, path, &mut warnings);
            let grants = tags.iter().filter(|t| t.get("write").is_some_and(|w| !w.is_null())).count();
            if grants > 0 {
                warnings.push(format!("{grants} write grant(s) went with the deleted tags"));
            }
            let d = &mut doc["channels"][ci]["devices"][di];
            let objects: Vec<Json> = d["groups"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|g| g["path"].as_str().is_some_and(|p| p == path || inside(p)))
                .cloned()
                .collect();
            if let Some(list) = d.get_mut("tags").and_then(Json::as_array_mut) {
                list.retain(|t| !t["name"].as_str().is_some_and(inside));
            }
            if let Some(list) = d.get_mut("groups").and_then(Json::as_array_mut) {
                list.retain(|g| !g["path"].as_str().is_some_and(|p| p == path || inside(p)));
            }
            let data = json!({"deleted": {"path": path, "tags": tags.len(), "groups": below, "write_grants": grants}});
            let before = json!({"path": path, "groups": objects, "tags": tags});
            Ok(Applied { before, after: Json::Null, data, warnings })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "Plant A/PLC1";

    #[test]
    fn a_body_names_the_path_whole_or_as_name_and_parent() {
        let path = |body: Json, current: Option<&str>| body_path(body.as_object().unwrap(), current);
        assert_eq!(path(json!({"path": "A.B"}), None).unwrap().as_deref(), Some("A.B"));
        assert_eq!(path(json!({"name": "B", "parent": "A"}), None).unwrap().as_deref(), Some("A.B"));
        assert_eq!(path(json!({"name": "B"}), None).unwrap().as_deref(), Some("B"));
        // an update fills the other half from the group it changes
        assert_eq!(path(json!({"name": "C"}), Some("A.B")).unwrap().as_deref(), Some("A.C"));
        assert_eq!(path(json!({"parent": "X.Y"}), Some("A.B")).unwrap().as_deref(), Some("X.Y.B"));
        assert_eq!(path(json!({"parent": ""}), Some("A.B")).unwrap().as_deref(), Some("B"));
        assert_eq!(path(json!({"description": "d"}), Some("A.B")).unwrap(), None);
        for bad in
            [json!({"path": "A", "name": "A"}), json!({"name": "A.B"}), json!({"parent": "A"}), json!({"path": 5})]
        {
            assert_eq!(path(bad.clone(), None).unwrap_err().status, 422, "{bad}");
        }
        assert!(body_object(&json!({"path": "A", "enabled": true})).unwrap_err().message.contains("enabled"));
    }

    #[test]
    fn a_new_path_keeps_the_naming_rules() {
        assert!(check_path("Pump.Motor 1", "path").is_ok());
        for (bad, why) in [
            ("", "needs a path"),
            ("A..B", "empty segment"),
            ("A. B", "leading or trailing whitespace"),
            ("A.\"B\"", "contains '\"'"),
            ("_Spare", "reserved for system tags"),
            ("A._x", "reserved for system tags"),
        ] {
            let e = check_path(bad, "path").unwrap_err();
            assert_eq!(e.status, 422);
            assert!(e.message.contains(why), "{bad:?}: {}", e.message);
            assert_eq!(e.errors[0]["loc"], json!(["path"]));
        }
    }

    #[test]
    fn a_select_entry_is_matched_as_a_stream_resolves_it() {
        let sel = |e: &str, tag: &str| entry_selects(e, ID, tag);
        assert!(sel("Plant A/PLC1/Pump.Speed", "Pump.Speed") && !sel("Plant A/PLC1/Pump.Speed", "Pump.Run"));
        assert!(sel("Plant A/PLC1/Pump.*", "Pump.Speed") && sel("**", "Pump.Speed") && sel("*/*/*", "Pump.Speed"));
        assert!(sel("group:Plant A/PLC1/Pump", "Pump.Motor.Speed") && !sel("group:Plant A/PLC1/Pump", "Pumps.X"));
        assert!(
            sel("group:Plant A/PLC1/Pump.Motor", "Pump.Motor.Speed")
                && !sel("group:Plant A/PLC1/Pump.Motor", "Pump.Run")
        );
        assert!(!sel("group:Plant A/PLC1/Pump", "Pump"), "a tag is not in the group of its own name");
        assert!(sel("device:Plant A/*", "Anything") && !sel("device:Plant B/*", "Anything"));
        assert!(!sel("event:device_status_changed", "Pump.Speed"));
    }

    #[test]
    fn an_entry_that_names_the_group_follows_its_new_name() {
        let r = |e: &str| entry_renamed(e, ID, "Pump", "P101");
        assert_eq!(r("Plant A/PLC1/Pump.Speed").as_deref(), Some("Plant A/PLC1/P101.Speed"));
        assert_eq!(r("Plant A/PLC1/Pump.Motor.*").as_deref(), Some("Plant A/PLC1/P101.Motor.*"));
        assert_eq!(r("group:Plant A/PLC1/Pump").as_deref(), Some("group:Plant A/PLC1/P101"));
        assert_eq!(r("group:Plant A/PLC1/Pump.Motor").as_deref(), Some("group:Plant A/PLC1/P101.Motor"));
        // not this group, not this device, or only reached through a wildcard: left as it is
        for other in [
            "Plant A/PLC1/Pumps.Speed",
            "Plant A/PLC1/Pump",
            "Plant A/PLC2/Pump.Speed",
            "Plant A/PLC1/Pum*",
            "*/*/Pump.*",
            "device:Plant A/PLC1",
            "event:device_status_changed",
            "group:Plant A/PLC1/Pum?",
        ] {
            assert_eq!(r(other), None, "{other}");
        }
        assert!(
            entry_names("Plant A/PLC1/Pump.Motor.*", ID, "Pump.Motor")
                && !entry_names("Plant A/PLC1/Pump.*", ID, "Pump.Motor")
        );
    }
}
