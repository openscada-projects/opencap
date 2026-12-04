//! The staged KEPServerEX import (`config::import_stage`): upload, review, apply, discard.

use std::fs;
use std::path::{Path, PathBuf};

use opencap_core::config::audit::{Actor, AuditLog};
use opencap_core::config::import_stage::{devices_file_diff, STAGED_FILE, STAGING_DIR};
use opencap_core::config::writes::ConfigWriter;
use opencap_core::config::{config_revision, load_config};
use serde_json::{json, Value};

fn repo(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").join(p)
}

fn actor() -> Actor {
    Actor { who: "ops".into(), role: "admin".into(), via: "api".into() }
}

fn sample() -> Vec<u8> {
    fs::read(repo("tests/fixtures/project_sample.json")).unwrap()
}

/// A v1 directory that already has a device, a commented map and no overrides.yaml.
fn setup(name: &str) -> (PathBuf, ConfigWriter, AuditLog) {
    let d = std::env::temp_dir().join(format!("opencap-import-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("poller.yaml"), "instance: t\n").unwrap();
    fs::write(
        d.join("devices.json"),
        r#"{"version": 1, "channels": [{"name": "Old", "devices": [{"id": "Old/D1", "channel": "Old", "name": "D1", "driver": "simulator", "host": "192.0.2.1", "port": 502, "tags": [{"name": "T1", "address": "1", "dtype": "int16"}]}]}]}"#,
    )
    .unwrap();
    fs::write(
        d.join("devices_map.yaml"),
        "# my map\ndefaults: {}\ndevices:\n  Old/D1: {sub_device_id: KEEP_ME}   # important\n",
    )
    .unwrap();
    let audit = AuditLog::new(Some(d.join("audit.jsonl")));
    (d.clone(), ConfigWriter::new(d), audit)
}

/// The credential values in the sample export (the importer must name environment variables instead).
const SECRETS: [&str; 4] = ["dummy-mqtt-pass-x", "dummy-pass-x", "dummy-mqtt-user-x", "dummy-user-x"];

fn staged_dirs(d: &Path) -> Vec<String> {
    fs::read_dir(d.join(STAGING_DIR))
        .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default()
}

#[test]
fn stage_review_apply() {
    let (d, w, audit) = setup("flow");
    let rev0 = config_revision(&d);
    let old_devices = fs::read_to_string(d.join("devices.json")).unwrap();
    let r = w.stage_import(&sample(), Some("plant export.json"), "ops").unwrap();
    // the report the wizard shows
    let id = r["import_id"].as_str().unwrap().to_string();
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        (r["kind"].clone(), r["staged"].clone(), r["applied"].clone(), r["dry_run"].clone()),
        (json!("kepserver"), json!(true), json!(false), json!(true))
    );
    assert_eq!(r["revision"], json!(rev0));
    assert_eq!(r["import_summary"]["source"]["file"], "plant export.json", "{}", r["import_summary"]["source"]);
    assert!(r["import_summary"]["included"]["devices"].as_i64().unwrap() > 0);
    assert!(r["devices_json"]["devices_removed"].as_array().unwrap().iter().any(|x| x["id"] == "Old/D1"));
    assert!(!r["devices_json"]["devices_added"].as_array().unwrap().is_empty());
    assert!(r["devices_map"]["stubs_added"].as_array().unwrap().len() > 1);
    assert_eq!(r["overrides"]["created"], json!(true));
    assert_eq!(r["files"], json!(["devices.json", "devices_map.yaml", "overrides.yaml"]));
    assert!(r["expires_at"].as_str().unwrap().ends_with('Z') && r["created_at"].is_string());
    assert!(r["text"]["devices_map.yaml"]["diff"].as_str().unwrap().contains("+  "), "{}", r["text"]);
    assert!(r["excluded_devices"].is_array() && r["same_address"].is_array());
    // nothing was written to the config, only staged; the upload itself is gone
    assert_eq!(fs::read_to_string(d.join("devices.json")).unwrap(), old_devices);
    assert_eq!(config_revision(&d), rev0);
    assert_eq!(staged_dirs(&d), std::slice::from_ref(&id));
    let files: Vec<String> = fs::read_dir(d.join(STAGING_DIR).join(&id))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(files, [STAGED_FILE], "the upload is deleted before the report is returned: {files:?}");
    // credentials are never copied (D-010): the staged output has environment variable names, not the secrets
    let staged_text = fs::read_to_string(d.join(STAGING_DIR).join(&id).join(STAGED_FILE)).unwrap();
    for secret in SECRETS {
        assert!(!staged_text.contains(secret), "the secret {secret:?} leaked into the staged output");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(d.join(STAGING_DIR)), 0o700);
        assert_eq!(mode(d.join(STAGING_DIR).join(&id)), 0o700);
        assert_eq!(mode(d.join(STAGING_DIR).join(&id).join(STAGED_FILE)), 0o600);
    }
    // the same report again
    assert_eq!(w.staged_report(&id).unwrap()["import_id"], json!(id));
    // apply: If-Match is the report's revision
    assert_eq!(w.apply_staged(&audit, &actor(), &id, None).unwrap_err().status, 428);
    assert_eq!(w.apply_staged(&audit, &actor(), &id, Some("0000")).unwrap_err().status, 412);
    let done = w.apply_staged(&audit, &actor(), &id, Some(&rev0)).unwrap();
    assert_eq!((done["applied"].clone(), done["files"].clone()), (json!(true), r["files"].clone()), "{done}");
    assert_ne!(done["revision"], json!(rev0));
    assert_eq!(done["revision"], json!(config_revision(&d)));
    // the files: devices.json replaced (with .bak), the map appended to (comments kept), overrides template made
    assert_eq!(fs::read_to_string(d.join("devices.json.bak")).unwrap(), old_devices);
    let map = fs::read_to_string(d.join("devices_map.yaml")).unwrap();
    assert!(
        map.starts_with("# my map\n")
            && map.contains("{sub_device_id: KEEP_ME}   # important")
            && map.contains("stubs added by the config API import"),
        "{map}"
    );
    assert!(
        d.join("devices_map.yaml.bak").exists()
            && d.join("overrides.yaml").exists()
            && !d.join("overrides.yaml.bak").exists()
    );
    // the staging is gone, a second apply is a 404, and the directory loads
    assert!(staged_dirs(&d).is_empty());
    assert_eq!(
        w.apply_staged(&audit, &actor(), &id, Some(done["revision"].as_str().unwrap())).unwrap_err().status,
        404
    );
    let loaded = load_config(&d).expect("loads");
    assert!(loaded.devices().count() > 1 && loaded.devices().all(|dv| dv.id != "Old/D1"));
    // audited as config.import_kep with who, files and the stubs
    let line = &audit.tail(1, 0, &Default::default())[0];
    assert_eq!(
        (line["action"].as_str(), line["who"].as_str(), line["target"].as_str()),
        (Some("config.import_kep"), Some("ops"), Some("plant export.json"))
    );
    assert_eq!(line["files"].as_array().unwrap().len(), 3);
    assert!(line["detail"]["stubs_added"].as_array().unwrap().len() > 1);
    // the importer never writes a grant (RFC 0002): no tag of the new devices.json has a `write` block
    assert!(!fs::read_to_string(d.join("devices.json")).unwrap().contains("\"write\""));
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_changed_config_makes_the_staged_import_stale() {
    let (d, w, audit) = setup("stale");
    let rev0 = config_revision(&d);
    let id = w.stage_import(&sample(), None, "ops").unwrap()["import_id"].as_str().unwrap().to_string();
    // someone edits the map after the upload
    fs::write(d.join("devices_map.yaml"), "devices: {}\n").unwrap();
    assert_eq!(w.apply_staged(&audit, &actor(), &id, Some(&rev0)).unwrap_err().status, 412);
    assert!(staged_dirs(&d).contains(&id), "a stale one is kept: discard or upload again");
    w.discard_staged(&id).unwrap();
    assert!(staged_dirs(&d).is_empty());
    assert_eq!(w.discard_staged(&id).unwrap_err().status, 404);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn staged_imports_expire() {
    let (d, w, audit) = setup("expire");
    let rev0 = config_revision(&d);
    let id = w.stage_import(&sample(), None, "ops").unwrap()["import_id"].as_str().unwrap().to_string();
    let p = d.join(STAGING_DIR).join(&id).join(STAGED_FILE);
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    doc["expires"] = json!(1);
    fs::write(&p, doc.to_string()).unwrap();
    assert_eq!(w.staged_report(&id).unwrap_err().status, 404);
    assert!(staged_dirs(&d).is_empty(), "expired ones are removed");
    assert_eq!(w.apply_staged(&audit, &actor(), &id, Some(&rev0)).unwrap_err().status, 404);
    // an id that is not an id
    for bad in ["../x", "ABC", "", "0123456789abcdef0123456789abcdeg"] {
        assert_eq!(w.staged_report(bad).unwrap_err().status, 404, "{bad}");
    }
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn what_is_refused() {
    let (d, w, _) = setup("refuse");
    let e = |raw: &[u8]| w.stage_import(raw, None, "ops").unwrap_err();
    assert_eq!(e(b"not json").status, 422);
    assert!(e(b"not json").message.contains("not JSON"));
    let msg = e(br#"{"hello": 1}"#).message;
    assert!(msg.contains("KEPServerEX project.json"), "{msg}");
    let msg = e(br#"{"format": "opencap-export", "files": {}}"#).message;
    assert!(msg.contains("opencap export cannot be imported"), "{msg}");
    let msg = e(br#"{"project": {"channels": "not a list"}}"#).message;
    assert_eq!(e(br#"{"project": {"channels": "x"}}"#).status, 422, "{msg}");
    assert!(staged_dirs(&d).is_empty(), "a refused upload leaves no staging");
    // a project v2 is imported by the merge (tests/import_project.rs); the staged file of one layout is not applied to the other
    fs::write(d.join("project.json"), r#"{"version": 2, "channels": []}"#).unwrap();
    fs::write(d.join("node.yaml"), "instance: t\n").unwrap();
    let id = w.stage_import(&sample(), None, "ops").unwrap()["import_id"].as_str().unwrap().to_string();
    fs::remove_file(d.join("project.json")).unwrap();
    let f = w.apply_staged(&AuditLog::new(None), &actor(), &id, Some(&config_revision(&d))).unwrap_err();
    assert_eq!(f.status, 409, "{f:?}");
    assert!(f.message.contains("layout"), "{}", f.message);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn an_unaudited_import_is_not_made() {
    let (d, w, _) = setup("audit");
    let rev0 = config_revision(&d);
    let id = w.stage_import(&sample(), None, "ops").unwrap()["import_id"].as_str().unwrap().to_string();
    let before =
        (fs::read_to_string(d.join("devices.json")).unwrap(), fs::read_to_string(d.join("devices_map.yaml")).unwrap());
    fs::create_dir_all(d.join("broken-audit")).unwrap();
    let broken = AuditLog::new(Some(d.join("broken-audit")));
    let e = w.apply_staged(&broken, &actor(), &id, Some(&rev0)).unwrap_err();
    assert_eq!(e.status, 503);
    assert_eq!(
        (fs::read_to_string(d.join("devices.json")).unwrap(), fs::read_to_string(d.join("devices_map.yaml")).unwrap()),
        before
    );
    assert!(!d.join("overrides.yaml").exists(), "a file the import made is removed again");
    assert_eq!(config_revision(&d), rev0);
    assert!(staged_dirs(&d).contains(&id), "the staged import is kept for a retry");
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn dry_run_keeps_nothing_and_a_direct_import_needs_if_match() {
    let (d, w, audit) = setup("direct");
    let rev0 = config_revision(&d);
    let r = w.import_dry_run(&sample(), Some("p.json")).unwrap();
    assert_eq!((r["dry_run"].clone(), r["files"].as_array().unwrap().len()), (json!(true), 3));
    assert!(r.get("import_id").is_none());
    assert!(staged_dirs(&d).is_empty() || staged_dirs(&d).iter().all(|n| !n.len().eq(&32)), "{:?}", staged_dirs(&d));
    assert_eq!(config_revision(&d), rev0);
    assert_eq!(w.import_now(&audit, &actor(), &sample(), Some("p.json"), None).unwrap_err().status, 428);
    assert_eq!(w.import_now(&audit, &actor(), &sample(), Some("p.json"), Some("0000")).unwrap_err().status, 412);
    let done = w.import_now(&audit, &actor(), &sample(), Some("p.json"), Some(&rev0)).unwrap();
    assert_eq!(done["applied"], json!(true));
    assert!(load_config(&d).is_ok());
    // importing the same file again changes nothing: no files, same revision
    let rev1 = config_revision(&d);
    let again = w.import_now(&audit, &actor(), &sample(), Some("p.json"), Some(&rev1)).unwrap();
    assert_eq!(again["files"], json!([]), "{again}");
    assert_eq!(config_revision(&d), rev1);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_device_diff() {
    let old = json!({"channels": [{"name": "A", "devices": [
        {"id": "A/1", "driver": "simulator", "host": "h1", "tags": [{"name": "t1", "address": "1"}, {"name": "t2", "address": "2"}]},
        {"id": "A/2", "driver": "simulator", "host": "h2", "tags": []}]}], "excluded": []});
    let new = json!({"channels": [{"name": "A", "devices": [
        {"id": "A/1", "driver": "simulator", "host": "h9", "tags": [{"name": "t1", "address": "7"}, {"name": "t3", "address": "3"}]},
        {"id": "A/3", "driver": "ab_logix", "host": "h3", "tags": [{"name": "x", "address": "x"}]}]}],
        "excluded": [{"channel": "A", "device": "Q"}]});
    let d = devices_file_diff(&old, &new);
    assert_eq!(d["summary"]["devices"], json!({"added": 1, "removed": 1, "changed": 1, "unchanged": 0}));
    assert_eq!(d["summary"]["tags"], json!({"added": 2, "removed": 1, "changed": 1}));
    assert_eq!(d["summary"]["excluded"], json!({"added": 1, "removed": 0}));
    assert_eq!(d["devices_added"][0], json!({"id": "A/3", "driver": "ab_logix", "host": "h3", "tags": 1}));
    assert_eq!(d["devices_removed"][0]["id"], "A/2");
    let c = &d["devices_changed"][0];
    assert_eq!(
        (c["id"].clone(), c["fields"][0].clone()),
        (json!("A/1"), json!({"path": "host", "old": "h1", "new": "h9"}))
    );
    assert_eq!((c["tags_added"].clone(), c["tags_removed"].clone()), (json!(["t3"]), json!(["t2"])));
    assert_eq!(c["tags_changed"][0], json!({"name": "t1", "changes": [{"path": "address", "old": "1", "new": "7"}]}));
    assert_eq!(devices_file_diff(&old, &old)["unchanged"], json!(true));
}

/// The importer stamps `generated_at` (to the second) on its output: an import of the same export again must change
/// nothing even when the clock has moved on. (The check above straddled a second boundary now and then and failed.)
#[test]
fn importing_the_same_export_again_a_second_later_changes_nothing() {
    let (d, w, audit) = setup("restamp");
    let rev0 = config_revision(&d);
    w.import_now(&audit, &actor(), &sample(), Some("p.json"), Some(&rev0)).unwrap();
    let rev1 = config_revision(&d);
    let text1 = fs::read_to_string(d.join("devices.json")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let again = w.import_now(&audit, &actor(), &sample(), Some("p.json"), Some(&rev1)).unwrap();
    assert_eq!(again["files"], json!([]), "{again}");
    assert_eq!(config_revision(&d), rev1);
    assert_eq!(fs::read_to_string(d.join("devices.json")).unwrap(), text1);
    fs::remove_dir_all(&d).unwrap();
}
