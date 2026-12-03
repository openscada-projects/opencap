//! DNP3 end to end: `opencap-engine check` plans a `dnp3` device with nothing to connect to; a real
//! `opencap-engine run` against the testkit's outstation serves values with event times over REST, keeps an old event
//! time good while polls succeed, reports an event buffer overflow in the event log, and answers the wizard's routes
//! (test connection, browse an unsaved device, generate the browsed tags). The outstation sees no write.

use std::process::Command;
use std::time::{Duration, Instant};

use opencap_testkit::dnp3::{Type, ONLINE};
use opencap_testkit::Dnp3Outstation;
use serde_json::{json, Value};

mod common;
use common::Node;

const DEV: &str = "Sub/RTU";
/// 2026-01-02 03:04:05.678 UTC
const OLD_MS: u64 = 1_767_323_045_678;

fn device(id: &str, port: u16, tags: Value) -> Value {
    let (channel, name) = id.split_once('/').unwrap();
    json!({"id": id, "channel": channel, "name": name, "driver": "dnp3", "host": "127.0.0.1", "port": port,
           "scan_ms": 200, "min_scan_ms": 100, "timeout_ms": 1500, "retries": 0, "tags": tags})
}

/// A v1 directory (`devices.json` + `poller.yaml`) in place of the v2 project the shared harness writes.
fn node(name: &str, devices: Value) -> Node {
    let node = Node::prepare(name, json!({"version": 2, "revision": 1, "name": "x", "channels": []}), false);
    let cfg = node.dir.join("cfg");
    std::fs::remove_file(cfg.join("project.json")).unwrap();
    let yaml = std::fs::read_to_string(cfg.join("node.yaml")).unwrap();
    let yaml: String = yaml.lines().take_while(|l| !l.starts_with("writes:")).map(|l| format!("{l}\n")).collect();
    std::fs::write(cfg.join("poller.yaml"), yaml).unwrap();
    std::fs::write(cfg.join("devices.json"), json!({"version": 1, "channels": devices}).to_string()).unwrap();
    node
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !ok() {
        assert!(t0.elapsed() < Duration::from_secs(30), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn values(node: &Node) -> Value {
    node.http("GET", &format!("/api/v1/devices/{}/values", DEV.replace('/', "%2F")), "vera", None).1
}

fn tags() -> Value {
    json!([
        {"name": "Level", "address": "AI:0", "dtype": "float32"},
        {"name": "Run", "address": "BI:0", "dtype": "bool"},
        {"name": "Energy", "address": "20.0.0.Value", "dtype": "uint32"},
    ])
}

#[test]
fn check_plans_a_dnp3_device_without_connecting() {
    // nothing listens on the device's port: planning opens no socket
    let mut list = tags().as_array().unwrap().clone();
    list.push(json!({"name": "Bad", "address": "41.1.0.Value", "dtype": "int32"}));
    let node = node("dnp3-check", json!([{"name": "Sub", "devices": [device(DEV, 1, Value::Array(list))]}]));
    let out = Command::new(env!("CARGO_BIN_EXE_opencap-engine"))
        .args(["check", "--verbose", "--config"])
        .arg(node.dir.join("cfg"))
        .current_dir(&node.dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("event poll, integrity poll when due (3 point tags)"), "{text}");
    assert!(text.contains("read-only"), "the refused control address says why: {text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_read_events_overflow_and_the_wizard_routes() {
    let outstation = Dnp3Outstation::start(4, 3).await.unwrap();
    outstation.set(Type::Analog, 0, 40.0, ONLINE);
    outstation.configure(Type::Analog, 0, 5, 7, 2);
    outstation.set(Type::Binary, 0, 0.0, ONLINE);
    outstation.set(Type::Counter, 0, 7.0, ONLINE);
    let port = outstation.port();
    let mut node = node("dnp3-run", json!([{"name": "Sub", "devices": [device(DEV, port, tags())]}]));
    node.start();
    wait_for("the first values", || node.value(DEV, "Level") == json!(40.0));
    assert_eq!((node.value(DEV, "Run"), node.value(DEV, "Energy")), (json!(false), json!(7)));

    // an event carries the outstation's time; an old one does not make a value that is still polled stale
    outstation.change(Type::Analog, 0, 41.5, ONLINE, OLD_MS);
    wait_for("the event", || node.value(DEV, "Level") == json!(41.5));
    let polls = outstation.seen().reads.len();
    wait_for("many more polls", || outstation.seen().reads.len() > polls + 8);
    let v = values(&node);
    assert_eq!(v["Level"]["quality"], "good", "{v}");
    assert!(v["Level"]["source_ts"].as_str().unwrap().starts_with("2026-01-02T03:04:05.678"), "{v}");

    // the outstation drops events: a device event in the log, and an integrity poll
    outstation.set_event_limit(2);
    for i in 0..8 {
        outstation.change(Type::Counter, 0, f64::from(100 + i), ONLINE, OLD_MS + i as u64);
    }
    let events = || node.http("GET", "/api/v1/events?source=dnp3&severity=warning", "vera", None).1;
    wait_for("the overflow event", || {
        events()["items"].as_array().is_some_and(|a| a.iter().any(|e| e["event"] == "dnp3.event_buffer_overflow"))
    });
    let e = events()["items"].as_array().unwrap().iter().find(|e| e["event"] == "dnp3.event_buffer_overflow").cloned();
    let e = e.unwrap();
    assert_eq!((e["device"].clone(), e["severity"].clone()), (json!(DEV), json!("warning")), "{e}");
    wait_for("the last count", || node.value(DEV, "Energy") == json!(107));

    // the wizard: test a device that is not saved, browse it, generate its tags
    let unsaved = device("Sub/New", port, json!([{"name": "L", "address": "AI:0", "dtype": "float32"}]));
    let (st, t) = node.http("POST", "/api/v1/devices/test", "ada", Some(&unsaved));
    assert_eq!(st, 200, "{t}");
    assert_eq!((t["ok"].clone(), t["good"].clone()), (json!(true), json!(1)), "{t}");
    let mut wrong = unsaved.clone();
    wrong["params"] = json!({"outstation_address": 9});
    let (_, t) = node.http("POST", "/api/v1/devices/test", "ada", Some(&wrong));
    assert_eq!(t["ok"], json!(false), "{t}");
    let (st, b) = node.http("POST", "/api/v1/devices/browse", "ada", Some(&json!({"device": unsaved, "depth": 2})));
    assert_eq!(st, 200, "{b}");
    let found: Vec<Value> = b["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["kind"] == "tag")
        .map(|n| json!({"name": format!("Found.{}", n["name"].as_str().unwrap()), "address": n["address"], "dtype": n["dtype"]}))
        .collect();
    assert_eq!(found.len(), 3, "{b}");
    let path = format!("/api/v1/devices/{DEV}/tags:generate");
    let (_, dry) = node.http("POST", &path, "ada", Some(&json!({"tags": found})));
    assert_eq!((dry["summary"]["new"].clone(), dry["summary"]["invalid"].clone()), (json!(3), json!(0)), "{dry}");

    // a setting no device can run with is refused at the write: no port, or link addresses the driver refuses
    let refused = |port: u16, params: Value| {
        let (_, status) = node.http("GET", "/api/v1/project/status", "vera", None);
        let rev = format!("\"{}\"", status["revision"].as_str().unwrap());
        let body = json!({"name": "Z", "driver": "dnp3", "host": "192.0.2.1", "port": port, "params": params});
        let (st, e) = node
            .try_http("POST", "/api/v1/channels/Sub/devices", Some("ada"), &[("If-Match", rev)], Some(&body))
            .unwrap();
        assert_eq!(st, 422, "{e}");
        e["detail"][0].clone()
    };
    assert_eq!(refused(0, json!({}))["loc"], json!(["port"]));
    let e = refused(20000, json!({"master_address": 4}));
    assert_eq!(e["loc"], json!(["params"]), "{e}");
    assert!(e["msg"].as_str().unwrap().contains("must differ"), "{e}");

    let seen = outstation.seen();
    assert_eq!(seen.forbidden, Vec::<u8>::new());
    assert!(seen.functions.keys().all(|f| matches!(f, 0x00 | 0x01)), "{:?}", seen.functions);
    node.stop();
}
