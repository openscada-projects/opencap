//! The three-way merge of a KEPServerEX import into an existing project v2 (ADR-0013, step 2 of the v2 import).
//!
//! * **base**: the previous import, as it was written (`config/.import-base.json`; `None` for the first import into a
//!   project that was not made by one);
//! * **theirs**: the new import (`kep_import::v2_from_import`);
//! * **ours**: the project as it is now (the user's edits, streams, grants...).
//!
//! The merge works on the project's JSON, keyed by channel name, device id and tag name, and by leaf field below
//! those. For each field: `ours == theirs` keep it; `theirs == base` (the export did not change it) keep **ours**;
//! `ours == base` (the user did not change it) take **theirs**; otherwise it is a **conflict**: the user's value is
//! kept and the conflict is reported. Nothing is ever deleted silently: a device or tag the export dropped is removed
//! only when the user never touched it, otherwise it stays and is reported; what the user added stays. Streams, write
//! grants, node settings, the project's name and title are not part of an import and are never read here.
//!
//! Without a base (the first import into an existing project) the devices that are in both are **kept as they are**
//! (the project wins), the devices that are only in the import are added, and a note says how many were kept.

use serde_json::{json, Map, Value as Json};

use super::models::{Channel, ExcludedDevice};

/// One thing the merge could not decide: the user's value is kept.
#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    /// `field` (both changed it), `removed_by_import` (the export dropped what you edited) or `removed_by_you` (you
    /// removed what the export changed).
    pub kind: &'static str,
    /// `Channel/Device`, `Channel/Device#tag` or `Channel`, then `/field/path` below it.
    pub path: String,
    pub base: Json,
    pub ours: Json,
    pub theirs: Json,
}

impl Conflict {
    pub fn to_json(&self) -> Json {
        json!({"kind": self.kind, "path": self.path, "base": self.base, "ours": self.ours, "theirs": self.theirs})
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MergeSummary {
    pub devices_added: Vec<String>,
    pub devices_removed: Vec<String>,
    pub devices_changed: Vec<String>,
    pub devices_kept_yours: Vec<String>,
    pub tags_added: usize,
    pub tags_removed: usize,
    pub tags_changed: usize,
    pub channels_added: Vec<String>,
    pub channels_removed: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Merged {
    pub channels: Vec<Channel>,
    pub excluded: Vec<ExcludedDevice>,
    pub conflicts: Vec<Conflict>,
    pub summary: MergeSummary,
    pub notes: Vec<String>,
}

fn to_json<T: serde::Serialize>(v: &T) -> Json {
    super::reader::without_nulls(serde_json::to_value(v).unwrap_or(Json::Null))
}

fn obj(v: &Json) -> Map<String, Json> {
    v.as_object().cloned().unwrap_or_default()
}

fn without(v: &Json, key: &str) -> Json {
    let mut m = obj(v);
    m.remove(key);
    Json::Object(m)
}

fn name_of(v: &Json, key: &str) -> String {
    v.get(key).and_then(Json::as_str).unwrap_or_default().to_string()
}

/// Three-way merge of one JSON value. `None` is "absent". Returns the merged value; conflicts go to `out`.
fn merge_value(
    base: Option<&Json>,
    ours: Option<&Json>,
    theirs: Option<&Json>,
    path: &str,
    out: &mut Vec<Conflict>,
) -> Option<Json> {
    if ours == theirs || theirs == base {
        return ours.cloned();
    }
    if ours == base {
        return theirs.cloned();
    }
    if let (Some(Json::Object(o)), Some(Json::Object(t))) = (ours, theirs) {
        let b = base.and_then(Json::as_object).cloned().unwrap_or_default();
        let mut keys: Vec<&String> = o.keys().collect();
        keys.extend(t.keys().filter(|k| !o.contains_key(*k)));
        let mut merged = Map::new();
        for k in keys {
            let sub = format!("{path}/{k}");
            if let Some(v) = merge_value(b.get(k), o.get(k), t.get(k), &sub, out) {
                merged.insert(k.clone(), v);
            }
        }
        return Some(Json::Object(merged));
    }
    out.push(Conflict {
        kind: "field",
        path: path.to_string(),
        base: base.cloned().unwrap_or(Json::Null),
        ours: ours.cloned().unwrap_or(Json::Null),
        theirs: theirs.cloned().unwrap_or(Json::Null),
    });
    ours.cloned()
}

/// The merged order: ours first (minus what is dropped), then what is new in theirs, in theirs' order.
fn keyed<'a>(items: &'a [Json], key: &str) -> Vec<(String, &'a Json)> {
    items.iter().map(|i| (name_of(i, key), i)).collect()
}

fn find<'a>(v: &'a [(String, &'a Json)], k: &str) -> Option<&'a Json> {
    v.iter().find(|(n, _)| n == k).map(|(_, j)| *j)
}

/// Merge tags of one device (lists of tag objects keyed by `name`).
fn merge_tags(
    device_id: &str,
    base: Option<&[Json]>,
    ours: &[Json],
    theirs: &[Json],
    out: &mut Vec<Conflict>,
    sum: &mut MergeSummary,
) -> Vec<Json> {
    let (ko, kt) = (keyed(ours, "name"), keyed(theirs, "name"));
    let kb = base.map(|b| keyed(b, "name"));
    let mut merged: Vec<Json> = Vec::new();
    for (name, o) in &ko {
        let path = format!("{device_id}#{name}");
        let (t, b) = (find(&kt, name), kb.as_ref().and_then(|k| find(k, name)));
        match (t, b) {
            (Some(t), b) => {
                let m = merge_value(b, Some(o), Some(t), &path, out).unwrap_or_else(|| (*o).clone());
                if m != **o {
                    sum.tags_changed += 1;
                }
                merged.push(m);
            }
            (None, Some(b)) => {
                // the export dropped this tag
                if **o == *b {
                    sum.tags_removed += 1;
                } else {
                    out.push(Conflict {
                        kind: "removed_by_import",
                        path,
                        base: b.clone(),
                        ours: (*o).clone(),
                        theirs: Json::Null,
                    });
                    merged.push((*o).clone());
                }
            }
            // not in the export and not in the previous import (or there is none): yours, kept
            (None, None) => merged.push((*o).clone()),
        }
    }
    for (name, t) in &kt {
        if find(&ko, name).is_some() {
            continue;
        }
        let b = kb.as_ref().and_then(|k| find(k, name));
        match b {
            // you removed it: stays removed unless the export changed it since
            Some(b) if *b == **t => {}
            Some(b) => out.push(Conflict {
                kind: "removed_by_you",
                path: format!("{device_id}#{name}"),
                base: b.clone(),
                ours: Json::Null,
                theirs: (*t).clone(),
            }),
            None => {
                sum.tags_added += 1;
                merged.push((*t).clone());
            }
        }
    }
    merged
}

/// Merge the channels of the new import into the project's.
///
/// `first_import` is true when there is no base: the devices in both are kept as the project has them.
pub fn merge_import(
    base: Option<&[Channel]>,
    ours: &[Channel],
    theirs: &[Channel],
    theirs_excluded: &[ExcludedDevice],
) -> Merged {
    let first_import = base.is_none();
    let (b_json, o_json, t_json): (Vec<Json>, Vec<Json>, Vec<Json>) = (
        base.unwrap_or(&[]).iter().map(to_json).collect(),
        ours.iter().map(to_json).collect(),
        theirs.iter().map(to_json).collect(),
    );
    let (kb, ko, kt) = (keyed(&b_json, "name"), keyed(&o_json, "name"), keyed(&t_json, "name"));
    let mut conflicts = Vec::new();
    let mut sum = MergeSummary::default();
    let mut notes = Vec::new();
    let mut out_channels: Vec<Json> = Vec::new();

    let devices = |c: &Json| -> Vec<Json> { c["devices"].as_array().cloned().unwrap_or_default() };
    let merge_channel = |name: &str,
                         o: Option<&Json>,
                         t: Option<&Json>,
                         b: Option<&Json>,
                         conflicts: &mut Vec<Conflict>,
                         sum: &mut MergeSummary|
     -> Option<Json> {
        // channel fields except the devices
        let fields = match (o, t) {
            (Some(o), Some(t)) if !first_import => merge_value(
                b.map(|b| without(b, "devices")).as_ref(),
                Some(&without(o, "devices")),
                Some(&without(t, "devices")),
                name,
                conflicts,
            ),
            (Some(o), _) => Some(without(o, "devices")),
            (None, Some(t)) => Some(without(t, "devices")),
            (None, None) => None,
        }?;
        let (od, td, bd) = (o.map(devices).unwrap_or_default(), t.map(devices).unwrap_or_default(), b.map(devices));
        let (ko, kt) = (keyed(&od, "id"), keyed(&td, "id"));
        let kb = bd.as_ref().map(|d| keyed(d, "id"));
        let mut devs: Vec<Json> = Vec::new();
        for (id, od) in &ko {
            let (td, bd) = (find(&kt, id), kb.as_ref().and_then(|k| find(k, id)));
            match (td, bd) {
                (Some(_), _) if first_import => {
                    sum.devices_kept_yours.push(id.clone());
                    devs.push((*od).clone());
                }
                (Some(td), bd) => {
                    let mut merged = merge_value(
                        bd.map(|b| without(b, "tags")).as_ref(),
                        Some(&without(od, "tags")),
                        Some(&without(td, "tags")),
                        id,
                        conflicts,
                    )
                    .unwrap_or_else(|| without(od, "tags"));
                    let tags = merge_tags(
                        id,
                        bd.map(|b| b["tags"].as_array().map_or(&[][..], Vec::as_slice)),
                        od["tags"].as_array().map_or(&[][..], Vec::as_slice),
                        td["tags"].as_array().map_or(&[][..], Vec::as_slice),
                        conflicts,
                        sum,
                    );
                    merged["tags"] = Json::Array(tags);
                    if merged != **od {
                        sum.devices_changed.push(id.clone());
                    }
                    devs.push(merged);
                }
                (None, Some(bd)) => {
                    if **od == *bd {
                        sum.devices_removed.push(id.clone());
                    } else {
                        conflicts.push(Conflict {
                            kind: "removed_by_import",
                            path: id.clone(),
                            base: without(bd, "tags"),
                            ours: without(od, "tags"),
                            theirs: Json::Null,
                        });
                        devs.push((*od).clone());
                    }
                }
                (None, None) => {
                    sum.devices_kept_yours.push(id.clone());
                    devs.push((*od).clone());
                }
            }
        }
        for (id, td) in &kt {
            if find(&ko, id).is_some() {
                continue;
            }
            match kb.as_ref().and_then(|k| find(k, id)) {
                Some(bd) if *bd == **td => {}
                Some(bd) => conflicts.push(Conflict {
                    kind: "removed_by_you",
                    path: id.clone(),
                    base: without(bd, "tags"),
                    ours: Json::Null,
                    theirs: without(td, "tags"),
                }),
                None => {
                    sum.devices_added.push(id.clone());
                    sum.tags_added += td["tags"].as_array().map_or(0, Vec::len);
                    devs.push((*td).clone());
                }
            }
        }
        let mut ch = fields;
        ch["devices"] = Json::Array(devs);
        Some(ch)
    };

    for (name, o) in &ko {
        let (t, b) = (find(&kt, name), find(&kb, name));
        match (t, b) {
            (Some(t), b) => {
                if let Some(c) = merge_channel(name, Some(o), Some(t), b, &mut conflicts, &mut sum) {
                    out_channels.push(c);
                }
            }
            (None, Some(b)) => {
                // the export dropped the channel: only one nobody touched goes
                if **o == *b {
                    sum.channels_removed.push(name.clone());
                    sum.devices_removed.extend(devices(o).iter().map(|d| name_of(d, "id")));
                } else {
                    conflicts.push(Conflict {
                        kind: "removed_by_import",
                        path: name.clone(),
                        base: without(b, "devices"),
                        ours: without(o, "devices"),
                        theirs: Json::Null,
                    });
                    out_channels.push((*o).clone());
                }
            }
            (None, None) => {
                if let Some(c) = merge_channel(name, Some(o), None, None, &mut conflicts, &mut sum) {
                    out_channels.push(c);
                }
            }
        }
    }
    for (name, t) in &kt {
        if find(&ko, name).is_some() {
            continue;
        }
        match find(&kb, name) {
            Some(b) if devices(b) == devices(t) && without(b, "devices") == without(t, "devices") => {} // you removed it
            Some(b) => conflicts.push(Conflict {
                kind: "removed_by_you",
                path: name.clone(),
                base: without(b, "devices"),
                ours: Json::Null,
                theirs: without(t, "devices"),
            }),
            None => {
                sum.channels_added.push(name.clone());
                let c = merge_channel(name, None, Some(t), None, &mut conflicts, &mut sum);
                if let Some(c) = c {
                    out_channels.push(c);
                }
            }
        }
    }
    if first_import && !sum.devices_kept_yours.is_empty() {
        notes.push(format!(
            "no previous import to compare with: {} device(s) already in the project were kept as they are, {} device(s) are new",
            sum.devices_kept_yours.len(),
            sum.devices_added.len()
        ));
    }
    let channels: Vec<Channel> = out_channels.into_iter().filter_map(|c| serde_json::from_value(c).ok()).collect();
    Merged { channels, excluded: theirs_excluded.to_vec(), conflicts, summary: sum, notes }
}
