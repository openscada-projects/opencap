//! `overrides.yaml` `serial_ports` in the loader: the cases of the Python loader on a small project
//! (`tests/conformance/serial_ports/`), which the Rust loader must reproduce.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

fn conf(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/conformance/serial_ports").join(p)
}

fn overrides_yaml(ov: &Value) -> String {
    let mut doc = json!({"channels": {}, "devices": {}, "serial_ports": {}});
    for (k, v) in ov.as_object().unwrap() {
        doc[k] = v.clone();
    }
    serde_yaml_ng::to_string(&doc).unwrap()
}

#[test]
fn the_loader_maps_serial_ports_as_the_python_loader_did() {
    let cases: Value = serde_json::from_str(&std::fs::read_to_string(conf("load_cases.json")).unwrap()).unwrap();
    let cases = cases["cases"].as_object().unwrap();
    assert!(cases.len() >= 9);
    for (name, case) in cases {
        let d = std::env::temp_dir().join(format!("opencap-serialports-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for f in ["devices.json", "devices_map.yaml", "poller.yaml"] {
            std::fs::copy(conf(&format!("config/{f}")), d.join(f)).unwrap();
        }
        std::fs::write(d.join("overrides.yaml"), overrides_yaml(&case["overrides"])).unwrap();
        let loaded = opencap_core::config::load_config(&d);
        if let Some(expected) = case.get("error") {
            let e = loaded.map(|_| ()).unwrap_err().to_string();
            assert!(e.contains(expected.as_str().unwrap().trim_start_matches("overrides.yaml: ")), "{name}: {e}");
        } else {
            let l = loaded.unwrap_or_else(|e| panic!("{name}: {e}"));
            for dev in l.channels.iter().flat_map(|c| &c.devices) {
                let want = &case["devices"][&dev.id];
                let got = json!({"enabled": dev.enabled, "host": dev.host, "port": dev.port,
                                 "transport": dev.params.get("transport").cloned().unwrap_or(Value::Null)});
                assert_eq!(&got, want, "{name}: {}", dev.id);
            }
            let ours: Vec<&String> = l.warnings.iter().filter(|w| w.to_lowercase().contains("serial")).collect();
            let want: Vec<&str> = case["warnings"].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect();
            assert_eq!(ours, want, "{name}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
