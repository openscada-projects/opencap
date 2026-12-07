//! The output streams of a real `opencap-engine run` (RFC 0006 P1): a project v2 with streams over a simulator
//! device is started, the streams' numbers are read from `/api/v1/streams/_status`, and a reload changes what runs.
//! Messages go through the outbox of the stream's connection to a small MQTT broker of the test.

use serde_json::{json, Value};

mod common;
use common::minibroker::MiniBroker;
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

/// One system tag of a stream (`_System._Streams.<id>.<name>`), `Null` while it does not exist.
fn systag(n: &Node, id: &str, name: &str) -> Value {
    let (_, tags) = n.http("GET", "/api/v1/system/tags?prefix=_System._Streams.", "vera", None);
    let path = format!("_System._Streams.{id}.{name}");
    tags["items"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["path"] == path.as_str()))
        .map_or(Value::Null, |t| t["value"].clone())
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

/// The broker is away when the stream starts: its messages wait in the connection's outbox (`streams-<name>`), and
/// reach the broker, with the stream's topic, QoS and retain flag, once it is there. The outbox shows in the outbox
/// API; paused, nothing is sent.
#[test]
fn a_message_waits_in_the_outbox_until_the_broker_is_there() {
    let port = common::free_port();
    let mut p = project();
    p["streams"] = json!([{"id": "to-hist", "select": {"include": ["Plant/**"]},
        "trigger": {"kind": "interval", "every_ms": 200},
        "shape": {"kind": "template", "content_type": "json", "template": "{\"v\":{{value | json}}}"},
        "sink": {"type": "mqtt", "connection": "hist", "topic": "plant/{{device.name | slug}}/level", "qos": 1, "retain": true},
        "delivery": {"retry": {"initial_ms": 100, "max_ms": 500}}}]);
    let mut n = Node::prepare("streams-outbox", p, false);
    let node = n.dir.join("cfg/node.yaml");
    let text = std::fs::read_to_string(&node).unwrap();
    std::fs::write(&node, format!("{text}connections:\n  hist: {{type: mqtt, host: 127.0.0.1, port: {port}}}\n"))
        .unwrap();
    n.start();

    // no broker: the messages are queued, and the connection says it is not connected
    wait_for("queued messages", || stream(&status(&n, "vera"), "to-hist")["queued"].as_u64().unwrap_or(0) >= 3);
    let st = status(&n, "vera");
    assert_eq!(st["connections"][0]["agent"], json!("streams-hist"), "{st}");
    assert_eq!(st["connections"][0]["connected"], json!(false));
    let ob = n.http("GET", "/api/v1/north/streams-hist/outbox", "vera", None).1;
    assert!(ob["messages"].as_u64().unwrap() >= 3, "{ob}");
    assert_eq!(ob["kind"], json!("streams"));

    // the broker comes up: everything queued arrives, in order, with the stream's topic, QoS and retain flag
    let broker = MiniBroker::start(port);
    wait_for("delivery", || broker.published().len() >= 3);
    let got = broker.published();
    assert!(got.iter().all(|m| m.topic == "plant/pump1/level" && m.qos == 1 && m.retain), "{got:?}");
    assert!(got.iter().all(|m| m.client_id.ends_with("-hist")), "{:?}", got[0]);
    assert!(got.iter().all(|m| serde_json::from_slice::<Value>(&m.payload).unwrap()["v"].is_number()));
    // and not the node's own status: this broker is somebody else's
    assert!(got.iter().all(|m| !m.topic.contains("status")), "{got:?}");
    wait_for("the outbox to drain", || {
        n.http("GET", "/api/v1/north/streams-hist/outbox", "vera", None).1["messages"].as_u64() == Some(0)
    });
    assert_eq!(status(&n, "vera")["connections"][0]["connected"], json!(true));

    // paused, the outbox keeps what the stream makes and sends none of it
    assert_eq!(n.http("POST", "/api/v1/north/streams-hist/outbox/pause", "ada", None).0, 200);
    std::thread::sleep(std::time::Duration::from_millis(600));
    let sent = broker.published().len();
    wait_for("messages to wait", || {
        n.http("GET", "/api/v1/north/streams-hist/outbox", "vera", None).1["messages"].as_u64().unwrap_or(0) >= 2
    });
    assert_eq!(broker.published().len(), sent, "a paused outbox sends nothing");
    assert_eq!(n.http("POST", "/api/v1/north/streams-hist/outbox/resume", "ada", None).0, 200);
    wait_for("the backlog to go out", || broker.published().len() >= sent + 2);
}

/// Test-publish sends one message of the saved stream through its own connection; pause stops a stream (a reload
/// keeps the pause), resume starts it again. Only an admin may do either.
#[test]
fn test_publish_and_pause_act_on_a_running_stream() {
    let broker = MiniBroker::start(0);
    let mut p = project();
    p["streams"] = json!([{"id": "to-hist", "select": {"include": ["Plant/**"]},
        "trigger": {"kind": "interval", "every_ms": 200},
        "shape": {"kind": "template", "content_type": "json", "template": "{\"v\":{{value | json}}}"},
        "sink": {"type": "mqtt", "connection": "hist", "topic": "plant/{{device.name | slug}}/level", "qos": 1}}]);
    let mut n = Node::prepare("streams-ctl", p, false);
    let node = n.dir.join("cfg/node.yaml");
    let text = std::fs::read_to_string(&node).unwrap();
    std::fs::write(
        &node,
        format!("{text}connections:\n  hist: {{type: mqtt, host: 127.0.0.1, port: {}}}\n", broker.port),
    )
    .unwrap();
    n.start();
    wait_for("delivery", || broker.published().len() >= 2);

    // a test message: the stream's topic, one more message at the broker; an operator may not
    let url = "/api/v1/streams/to-hist/test-publish";
    assert_eq!(n.http("POST", url, "olga", None).0, 403);
    assert_eq!(n.http("POST", "/api/v1/streams/nope/test-publish", "ada", None).0, 404);
    let (st, out) = n.http("POST", url, "ada", Some(&json!({"frame": null})));
    assert_eq!(st, 200, "{out}");
    assert_eq!((out["topic"].clone(), out["queued"].clone()), (json!("plant/pump1/level"), json!(true)));
    assert!(n.audit_lines().iter().any(|l| l["action"] == "stream.test_publish" && l["target"] == "to-hist"));

    // pause: nothing more reaches the broker, the stream says so, and a reload keeps it paused
    assert_eq!(n.http("POST", "/api/v1/streams/to-hist/pause", "olga", None).0, 403);
    assert_eq!(n.http("POST", "/api/v1/streams/to-hist/pause", "ada", None).0, 200);
    wait_for("paused", || stream(&status(&n, "vera"), "to-hist")["state"] == json!("paused"));
    std::thread::sleep(std::time::Duration::from_millis(500));
    let sent = broker.published().len();
    std::thread::sleep(std::time::Duration::from_millis(700));
    assert_eq!(broker.published().len(), sent, "a paused stream sends nothing");
    assert!(stream(&status(&n, "vera"), "to-hist")["paused_dropped"].as_u64().unwrap() > 0);
    assert_eq!(n.http("POST", "/api/v1/reload", "ada", None).0, 200);
    wait_for("the reload", || status(&n, "vera")["streams"][0]["frames"].as_u64().is_some());
    assert_eq!(stream(&status(&n, "vera"), "to-hist")["state"], json!("paused"), "a reload keeps the pause");
    // the same numbers as system tags (RFC 0006 section 11.1)
    wait_for("the paused state as a tag", || systag(&n, "to-hist", "_State") == json!("paused"));
    assert!(systag(&n, "to-hist", "_Dropped").as_u64().is_some());
    assert!(systag(&n, "to-hist", "_Published").as_u64().is_some(), "counters reset at a reload");

    // resume
    assert_eq!(n.http("POST", "/api/v1/streams/to-hist/resume", "ada", None).0, 200);
    wait_for("messages again", || broker.published().len() > sent + 1);
    wait_for("the state tag to leave paused", || systag(&n, "to-hist", "_State") != json!("paused"));
    let actions: Vec<String> = n.audit_lines().iter().filter_map(|l| l["action"].as_str().map(String::from)).collect();
    for a in ["stream.pause", "stream.resume", "stream.test_publish"] {
        assert!(actions.iter().any(|x| x == a), "{a} is audited: {actions:?}");
    }
    assert!(n.audit_verify());
}

/// A stream with a built-in preset sends the agent's SubDevice JSON for the device: its keys, the device's
/// SubDeviceId and the good tag in `Data`, on the topic the stream's template gives.
#[test]
fn a_preset_stream_sends_the_agents_subdevice_json_and_the_iotgw_message() {
    let broker = MiniBroker::start(0);
    let mut p = project();
    p["streams"] = json!([
        {"id": "sub", "select": {"include": ["Plant/**"]}, "trigger": {"kind": "interval", "every_ms": 200},
         "shape": {"kind": "preset", "name": "subdevice_json"},
         "sink": {"type": "mqtt", "connection": "hist", "topic": "site/{{device | slug}}/sub"}},
        {"id": "gw", "select": {"include": ["Plant/**"]}, "trigger": {"kind": "interval", "every_ms": 200},
         "shape": {"kind": "preset", "name": "iotgw_json"},
         "sink": {"type": "mqtt", "connection": "hist", "topic": "site/{{device | slug}}/gw"}}]);
    let mut n = Node::prepare("streams-preset", p, false);
    let node = n.dir.join("cfg/node.yaml");
    let text = std::fs::read_to_string(&node).unwrap();
    std::fs::write(
        &node,
        format!("{text}connections:\n  hist: {{type: mqtt, host: 127.0.0.1, port: {}}}\n", broker.port),
    )
    .unwrap();
    n.start();
    let find = |topic: &str| {
        broker.published().into_iter().find(|m| m.topic == topic).map(|m| String::from_utf8(m.payload).unwrap())
    };
    wait_for("both presets", || find("site/pump1/sub").is_some() && find("site/pump1/gw").is_some());
    let sub: Value = serde_json::from_str(&find("site/pump1/sub").unwrap()).unwrap();
    assert_eq!(sub["SubDeviceId"], json!("PUMP_1"));
    assert_eq!(sub["isSecure"], json!(false));
    assert!(sub["Data"]["Level"].is_number(), "{sub}");
    let keys: Vec<&String> = sub.as_object().unwrap().keys().collect();
    assert_eq!(keys[..4], ["SubDeviceId", "FirmVersion", "Env", "isSecure"]);
    let gw: Value = serde_json::from_str(&find("site/pump1/gw").unwrap()).unwrap();
    assert_eq!(gw["values"][0]["id"], json!("Plant.Pump1.Level"));
    assert_eq!(gw["values"][0]["q"], json!(true));
    assert!(status(&n, "vera")["streams"].as_array().unwrap().iter().all(|s| s["state"] != json!("error")));
}
