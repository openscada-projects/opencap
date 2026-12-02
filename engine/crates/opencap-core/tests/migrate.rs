//! `config::migrate`: a v1 layout becomes a project v2 that loads to the same thing (ADR-0013, RFC 0006).

use std::fs;
use std::path::PathBuf;

use opencap_core::config::audit::{Actor, AuditLog};
use opencap_core::config::config_revision;
use opencap_core::config::loader::{load_config, load_v1};
use opencap_core::config::migrate::{apply, migrate_with_audit, plan};
use serde_json::json;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("opencap-migrate-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn actor() -> Actor {
    Actor { who: "ops".into(), role: "admin".into(), via: "api".into() }
}

/// A v1 directory with every layer in use: overrides (host, a channel switch), the map (SubDeviceId, topic, defaults),
/// an unmapped serial device, a device left on the default topic, comments in poller.yaml.
fn v1(name: &str) -> PathBuf {
    let d = dir(name);
    fs::write(d.join("poller.yaml"), "# this node\ninstance: plc-gw\nmqtt:\n  topic_prefix: acme/plant   # prefix\n")
        .unwrap();
    let devices = json!({"version": 1, "generated_from": "export.json", "channels": [
        {"name": "Plant A", "devices": [
            {"id": "Plant A/PLC1", "channel": "Plant A", "name": "PLC1", "driver": "modbus_tcp", "host": "192.0.2.1", "port": 502,
             "tags": [{"name": "FLOW_1", "address": "400001", "dtype": "float32"}, {"name": "RUN", "address": "1", "dtype": "bool"}]},
            {"id": "Plant A/PLC2", "channel": "Plant A", "name": "PLC2", "driver": "modbus_tcp", "host": "192.0.2.2", "port": 502,
             "tags": [{"name": "T", "address": "400001", "dtype": "int16"}]},
            {"id": "Plant A/COM", "channel": "Plant A", "name": "COM", "driver": "modbus_rtu", "host": "COM3", "port": 0,
             "params": {"transport": "unmapped", "com_port": "COM3"}, "tags": [{"name": "X", "address": "400001", "dtype": "int16"}]}]},
        {"name": "Plant B", "enabled": true, "devices": []}]});
    fs::write(d.join("devices.json"), serde_json::to_string_pretty(&devices).unwrap()).unwrap();
    fs::write(
        d.join("devices_map.yaml"),
        "# the map\ndefaults:\n  env: prod\ndevices:\n  Plant A/PLC1: {sub_device_id: SUB_1}\n  Plant A/PLC2: {sub_device_id: SUB_2, topic: custom/plc2/data}\n",
    )
    .unwrap();
    fs::write(
        d.join("overrides.yaml"),
        "channels:\n  Plant B: {enabled: false}\ndevices:\n  Plant A/PLC1: {host: 192.0.2.99}\n",
    )
    .unwrap();
    d
}

#[test]
fn a_dry_run_changes_nothing_and_says_what_would_happen() {
    let d = v1("dry");
    let before: Vec<_> = ["poller.yaml", "devices.json", "devices_map.yaml", "overrides.yaml"]
        .iter()
        .map(|f| fs::read(d.join(f)).unwrap())
        .collect();
    let rev = config_revision(&d);
    let m = plan(&d).unwrap();
    let r = m.report(false);
    assert_eq!((r["dry_run"].clone(), r["applied"].clone()), (json!(true), json!(false)));
    assert_eq!(r["summary"], json!({"channels": 2, "devices": 3, "tags": 4, "excluded": 0}));
    let files: Vec<(String, String)> = r["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["file"].as_str().unwrap().into(), f["action"].as_str().unwrap().into()))
        .collect();
    assert_eq!(
        files,
        [
            ("node.yaml", "create"),
            ("project.json", "create"),
            ("poller.yaml", "move"),
            ("devices.json", "move"),
            ("devices_map.yaml", "move"),
            ("overrides.yaml", "move")
        ]
        .map(|(a, b)| (a.to_string(), b.to_string()))
    );
    assert!(r["v1_warnings"].as_array().is_some() && r["v2_warnings"].as_array().is_some());
    assert!(!d.join("project.json").exists() && !d.join("node.yaml").exists());
    let after: Vec<_> = ["poller.yaml", "devices.json", "devices_map.yaml", "overrides.yaml"]
        .iter()
        .map(|f| fs::read(d.join(f)).unwrap())
        .collect();
    assert_eq!(before, after);
    assert_eq!(config_revision(&d), rev);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn applying_gives_a_project_v2_that_loads_to_the_same_devices() {
    let d = v1("apply");
    let v1_loaded = load_v1(&d).unwrap();
    let m = plan(&d).unwrap();
    apply(&m).unwrap();
    // the v1 files were moved, not deleted; the new ones are there; the directory is v2 now
    for f in ["poller.yaml", "devices.json", "devices_map.yaml", "overrides.yaml"] {
        assert!(!d.join(f).exists(), "{f} moved");
        assert!(d.join(format!("{f}.bak")).exists(), "{f}.bak kept");
    }
    assert!(fs::read_to_string(d.join("node.yaml")).unwrap().contains("# this node"), "comments of poller.yaml kept");
    assert!(fs::read_to_string(d.join("devices_map.yaml.bak")).unwrap().contains("# the map"));
    let v2_loaded = load_config(&d).unwrap();
    assert_eq!(v2_loaded.poller, v1_loaded.poller);
    let ids = |l: &opencap_core::config::LoadedConfig| {
        l.devices().map(|d| (d.id.clone(), d.enabled, d.host.clone(), d.publish.clone())).collect::<Vec<_>>()
    };
    assert_eq!(ids(&v2_loaded), ids(&v1_loaded));
    // what the layers decided is now in project.json: the host override, the SubDeviceId, the topic, the channel switch
    let p: serde_json::Value = serde_json::from_str(&fs::read_to_string(d.join("project.json")).unwrap()).unwrap();
    let plc1 = &p["channels"][0]["devices"][0];
    assert_eq!(
        (plc1["host"].clone(), plc1["publish"]["sub_device_id"].clone(), plc1["publish"]["env"].clone()),
        (json!("192.0.2.99"), json!("SUB_1"), json!("prod"))
    );
    assert_eq!(p["channels"][0]["devices"][1]["publish"]["topic"], "custom/plc2/data");
    assert!(
        p["channels"][0]["devices"][0]["publish"].get("topic").is_none(),
        "a topic left to its default still follows mqtt.topic_prefix"
    );
    assert_eq!(p["channels"][1]["enabled"], json!(false));
    assert_eq!((p["version"].clone(), p["generated_from"].clone()), (json!(2), json!("export.json")));
    // the unmapped serial device stays unmapped in the project (the v2 load disables it with its own warning)
    assert_eq!(p["channels"][0]["devices"][2]["params"]["transport"], "unmapped");
    assert!(v2_loaded.warnings.iter().any(|w| w.contains("not mapped to a transport")), "{:?}", v2_loaded.warnings);
    // a second run refuses: it is a v2 now
    assert_eq!(plan(&d).err().unwrap().status, 409);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_serial_mapping_is_applied_once_into_the_project() {
    let d = v1("serial");
    fs::write(d.join("overrides.yaml"), "serial_ports:\n  COM3: 192.0.2.50:4001\n").unwrap();
    let before = load_v1(&d).unwrap();
    let com = before.devices().find(|d| d.id == "Plant A/COM").unwrap().clone();
    assert!(com.enabled && com.host == "192.0.2.50", "mapped in v1");
    apply(&plan(&d).unwrap()).unwrap();
    let after = load_config(&d).unwrap();
    let got = after.devices().find(|d| d.id == "Plant A/COM").unwrap();
    assert_eq!((got.enabled, got.host.as_str(), got.port), (true, "192.0.2.50", 4001));
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn refuses_when_unsure_and_writes_nothing() {
    // already a project v2
    let d = v1("v2");
    fs::write(d.join("project.json"), r#"{"version": 2, "channels": []}"#).unwrap();
    let e = plan(&d).err().unwrap();
    assert_eq!(e.status, 409);
    assert!(e.message.contains("already a project v2"));
    // nothing to migrate
    let d2 = dir("empty");
    fs::write(d2.join("poller.yaml"), "instance: x\n").unwrap();
    assert_eq!(plan(&d2).err().unwrap().status, 404);
    // a v1 config that does not load
    let d3 = v1("broken");
    fs::write(d3.join("devices.json"), r#"{"version": 1, "channels": [{"name": "A", "devices": [{"id": "A/x"}]}]}"#)
        .unwrap();
    let e = plan(&d3).err().unwrap();
    assert_eq!(e.status, 422);
    assert!(e.message.contains("the v1 config does not load"), "{e}");
    assert!(!d3.join("project.json").exists() && !d3.join("node.yaml").exists());
    // a node.yaml already beside the v1 files: not overwritten
    let d4 = v1("nodeyaml");
    fs::write(d4.join("node.yaml"), "instance: other\n").unwrap();
    let m = plan(&d4).unwrap();
    assert_eq!(apply(&m).unwrap_err().status, 409);
    assert_eq!(fs::read_to_string(d4.join("node.yaml")).unwrap(), "instance: other\n");
    assert!(d4.join("devices.json").exists() && !d4.join("project.json").exists());
    for x in [d, d2, d3, d4] {
        fs::remove_dir_all(&x).unwrap();
    }
}

#[test]
fn an_existing_backup_is_never_overwritten() {
    let d = v1("bak");
    fs::write(d.join("devices.json.bak"), "an older backup").unwrap();
    let m = plan(&d).unwrap();
    assert!(m.moves.contains(&("devices.json".to_string(), "devices.json.bak.2".to_string())));
    apply(&m).unwrap();
    assert_eq!(fs::read_to_string(d.join("devices.json.bak")).unwrap(), "an older backup");
    assert!(d.join("devices.json.bak.2").exists());
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn without_a_poller_yaml_the_node_file_is_empty_settings() {
    let d = v1("nopoller");
    fs::remove_file(d.join("poller.yaml")).unwrap();
    let m = plan(&d).unwrap();
    assert!(m.node_text.contains("{}") && m.moves.iter().all(|(f, _)| f != "poller.yaml"));
    apply(&m).unwrap();
    assert!(load_config(&d).is_ok());
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn through_the_api_function_it_needs_if_match_and_is_audited_and_undone_without_an_audit_line() {
    let d = v1("audit");
    let audit = AuditLog::new(Some(d.join("audit.jsonl")));
    let rev = config_revision(&d);
    // dry run needs no If-Match and writes nothing
    let (r, r_rev) = migrate_with_audit(&d, &audit, &actor(), true, None).unwrap();
    assert_eq!((r["dry_run"].clone(), r_rev), (json!(true), rev.clone()));
    assert!(!d.join("project.json").exists());
    // the real one
    assert_eq!(migrate_with_audit(&d, &audit, &actor(), false, None).err().unwrap().status, 428);
    assert_eq!(migrate_with_audit(&d, &audit, &actor(), false, Some("0000")).err().unwrap().status, 412);
    // an audit log that cannot be written: everything is put back
    fs::create_dir_all(d.join("broken-audit")).unwrap();
    let broken = AuditLog::new(Some(d.join("broken-audit")));
    let e = migrate_with_audit(&d, &broken, &actor(), false, Some(&rev)).err().unwrap();
    assert_eq!(e.status, 503);
    assert!(
        d.join("devices.json").exists()
            && d.join("poller.yaml").exists()
            && !d.join("project.json").exists()
            && !d.join("node.yaml").exists()
    );
    assert!(!d.join("devices.json.bak").exists());
    assert_eq!(config_revision(&d), rev);
    // and now for real
    let (r, new_rev) = migrate_with_audit(&d, &audit, &actor(), false, Some(&rev)).unwrap();
    assert_eq!(r["applied"], json!(true));
    assert_ne!(new_rev, rev);
    assert_eq!(new_rev, config_revision(&d));
    let line = &audit.tail(1, 0, &Default::default())[0];
    assert_eq!((line["action"].as_str(), line["who"].as_str()), (Some("project.migrate"), Some("ops")));
    assert!(line["files"].as_array().unwrap().iter().any(|f| f == "project.json"));
    fs::remove_dir_all(&d).unwrap();
}
