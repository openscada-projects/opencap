//! The output streams of a real `opencap-engine run` (RFC 0006 P1): a project v2 with streams over a simulator
//! device is started, the streams' numbers are read from `/api/v1/streams/_status`, and a reload changes what runs.
//! The sink only counts at this step; nothing here reaches a broker.

use serde_json::{json, Value};

mod common;
use common::Node;

fn project() -> Value {
    json!({"version": 2, "revision": 1, "name": "streams-e2e", "title": "", "channels": [{"name": "Plant", "devices": [{
    "id": "Plant/Pump1", "channel": "Plant", "name": "Pump1", "driver": "simulator", "host": "sim", "port": 0,
    "scan_ms": 100, "min_scan_ms": 100,
    "publish": {"sub_device_id": "PUMP_1"},
    "tags": [{"name": "Level", "address": "SINE(2000, 0, 100)", "dtype": "float32"}]}]}],
    "streams": [
        {"id": "every-second", "select": {"include": ["Plant/**"]}, "trigger": {"kind": "interval", "every_ms": 200},
         "shape": {"kind": "template", "content_type": "json", "template": "{\"v\":{{value | json}}}"},
         "sink": {"type": "mqtt", "connection": "hist", "topic": "plant/data"}},
        {"id": "needs-jq", "select": {"include": ["Plant/**"]}, "trigger": {"kind": "interval", "every_ms": 200},
         "shape": {"kind": "jq", "program": ".samples"},
         "sink": {"type": "mqtt", "connection": "hist", "topic": "plant/jq"}},
        {"id": "off", "enabled": false, "select": {"include": ["Plant/**"]}, "trigger": {"kind": "interval", "every_ms": 200},
         "shape": {"kind": "template", "content_type": "json", "template": "{}"},
         "sink": {"type": "mqtt", "connection": "hist", "topic": "plant/off"}}
    ]})
}

fn status(n: &Node, token: &str) -> Value {
    n.http("GET", "/api/v1/streams/_status", token, None).1
}

fn stream(st: &Value, id: &str) -> Value {
    st["streams"].as_array().unwrap().iter().find(|s| s["id"] == id).cloned().unwrap_or(Value::Null)
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let t0 = std::time::Instant::now();
    while !ok() {
        assert!(t0.elapsed() < std::time::Duration::from_secs(30), "timed out waiting for {what}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
fn streams_run_report_their_numbers_and_follow_a_reload() {
    let mut n = Node::prepare("streams", project(), false);
    let node = n.dir.join("cfg/node.yaml");
    let text = std::fs::read_to_string(&node).unwrap();
    std::fs::write(&node, format!("{text}connections:\n  hist: {{type: mqtt, host: 192.0.2.30}}\n")).unwrap();
    n.start();

    // the streams that can run do, the one that cannot says why, the disabled one is listed as such
    wait_for("the first messages", || {
        stream(&status(&n, "vera"), "every-second")["messages"].as_u64().unwrap_or(0) >= 2
    });
    let st = status(&n, "vera");
    assert_eq!(st["running"], json!(true), "{st}");
    let s = stream(&st, "every-second");
    assert_eq!((s["state"].clone(), s["selected_tags"].clone()), (json!("running"), json!(1)), "{s}");
    let jq = stream(&st, "needs-jq");
    assert_eq!(jq["state"], json!("error"), "{jq}");
    assert!(jq["reason"].as_str().unwrap().contains("not available"), "{jq}");
    assert_eq!(stream(&st, "off")["state"], json!("disabled"));
    // it keeps counting
    let first = s["messages"].as_u64().unwrap();
    wait_for("more messages", || stream(&status(&n, "vera"), "every-second")["messages"].as_u64().unwrap() > first);

    // disable it through the API and reload: it stops, and the other streams are as they were
    let rev = n.http("GET", "/api/v1/project/status", "ada", None).1["revision"].as_str().unwrap().to_string();
    let mut body = project()["streams"][0].clone();
    body["enabled"] = json!(false);
    let put = n
        .try_http(
            "PUT",
            "/api/v1/streams/every-second",
            Some("ada"),
            &[("If-Match", format!("\"{rev}\""))],
            Some(&body),
        )
        .unwrap();
    assert_eq!(put.0, 200, "{}", put.1);
    assert_eq!(n.http("POST", "/api/v1/reload", "ada", None).0, 200);
    wait_for("the stream to stop", || stream(&status(&n, "vera"), "every-second")["state"] == json!("disabled"));
    let st = status(&n, "vera");
    assert_eq!(st["running"], json!(true), "the jq stream is still enabled: {st}");

    // the node's switch turns every stream off
    let text = std::fs::read_to_string(&node).unwrap();
    std::fs::write(&node, format!("{text}streams:\n  enabled: false\n")).unwrap();
    assert_eq!(n.http("POST", "/api/v1/reload", "ada", None).0, 200);
    wait_for("the switch", || status(&n, "vera")["running"] == json!(false));
    assert!(status(&n, "vera")["reason"].as_str().unwrap().contains("streams.enabled"));
}
