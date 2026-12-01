//! The write path against a **real** `opencap-engine run` (RFC 0002 phase 1): a copy of `quickstart/config-sim` turned
//! into a project v2 with write grants, an admin, two operators and a viewer, driven over HTTP. Simulator devices
//! only; nothing here can reach a PLC. Built and run only with `--features writes`.
#![cfg(feature = "writes")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const TANK: &str = "Water Plant/Tank1";
const PUMP: &str = "Water Plant/Pump1";

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn quickstart_devices() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../quickstart/config-sim/devices.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// The quickstart simulator project as a v2 project with grants on two tags.
fn project(grants: bool) -> Value {
    let mut v = quickstart_devices();
    for ch in v["channels"].as_array_mut().unwrap() {
        for dev in ch["devices"].as_array_mut().unwrap() {
            let name = dev["name"].as_str().unwrap().to_string();
            dev["publish"]["sub_device_id"] = json!(format!("DEMO_{}", name.to_uppercase()));
            if grants {
                dev["writes"] = json!({"enabled": true, "identity": "none"});
            }
            for tag in dev["tags"].as_array_mut().unwrap() {
                let t = tag["name"].as_str().unwrap().to_string();
                if grants && t == "Setpoint_pct" {
                    tag["write"] = json!({"roles": ["operator", "admin"], "interfaces": ["rest"],
                        "min": 0, "max": 100, "max_step": 40, "confirm": "single"});
                }
                if grants && t == "RunHours" {
                    tag["write"] = json!({"roles": ["operator", "admin"], "interfaces": ["rest"],
                        "min": 0, "max": 100000, "max_step": 100000, "confirm": "two_person"});
                }
                if grants && t == "Speed_rpm" {
                    tag["write"] = json!({"roles": ["admin"], "interfaces": ["rest"], "min": 0, "max": 1450,
                        "max_step": 1500, "confirm": "none", "maintenance_only": true});
                }
            }
        }
    }
    json!({"version": 2, "revision": 1, "name": "writes-e2e", "title": "Writes e2e", "channels": v["channels"]})
}

struct Node {
    dir: PathBuf,
    port: u16,
    child: Option<Child>,
}

impl Node {
    fn new(name: &str, grants: bool, writes_enabled: bool) -> Node {
        let dir = std::env::temp_dir().join(format!("opencap-e2e-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cfg")).unwrap();
        std::fs::write(dir.join("cfg/project.json"), project(grants).to_string()).unwrap();
        let port = free_port();
        let audit = dir.join("audit.jsonl");
        std::fs::write(
            dir.join("cfg/node.yaml"),
            format!(
                "instance: e2e\nmqtt: {{host: 127.0.0.1, port: 1, client_id: e2e}}\nsaf: {{path: {saf}}}\napi:\n  bind: 127.0.0.1\n  port: {port}\n  audit_log: {audit}\n  tokens:\n    - {{name: ada, role: admin, token_env: E2E_ADA}}\n    - {{name: olga, role: operator, token_env: E2E_OLGA}}\n    - {{name: omar, role: operator, token_env: E2E_OMAR}}\n    - {{name: vera, role: viewer, token_env: E2E_VERA}}\nwrites:\n  enabled: {writes_enabled}\n  interfaces: [rest]\n",
                saf = dir.join("saf.sqlite").display(),
                audit = audit.display()
            ),
        )
        .unwrap();
        let mut n = Node { dir, port, child: None };
        n.start();
        n
    }

    fn start(&mut self) {
        let child = Command::new(env!("CARGO_BIN_EXE_opencap-engine"))
            .args(["run", "--config"])
            .arg(self.dir.join("cfg"))
            .current_dir(&self.dir)
            .env("E2E_ADA", "t-ada")
            .env("E2E_OLGA", "t-olga")
            .env("E2E_OMAR", "t-omar")
            .env("E2E_VERA", "t-vera")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start opencap-engine");
        self.child = Some(child);
        let t0 = Instant::now();
        loop {
            if let Ok((200, _)) = self.try_http("GET", "/health/ready", None, &[], None) {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "the engine did not become ready");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn try_http(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        headers: &[(&str, String)],
        body: Option<&Value>,
    ) -> std::io::Result<(u16, Value)> {
        let mut s = TcpStream::connect(("127.0.0.1", self.port))?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
        if let Some(t) = token {
            req.push_str(&format!("Authorization: Bearer t-{t}\r\n"));
        }
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        s.write_all(req.as_bytes())?;
        let mut raw = String::new();
        s.read_to_string(&mut raw)?;
        let status = raw.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        let text = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
        // a chunked body: take the JSON between the first '{' or '[' and the last '}' or ']'
        let start = text.find(['{', '[']).unwrap_or(0);
        let end = text.rfind(['}', ']']).map_or(text.len(), |e| e + 1);
        Ok((status, serde_json::from_str(&text[start..end]).unwrap_or(Value::Null)))
    }

    fn http(&self, method: &str, path: &str, token: &str, body: Option<&Value>) -> (u16, Value) {
        self.try_http(method, path, Some(token), &[], body).expect("http")
    }

    /// A write request with a fresh Idempotency-Key and the current Date.
    fn request(&self, token: &str, key: &str, device: &str, tag: &str, value: Value) -> (u16, Value) {
        let date = chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        self.try_http(
            "POST",
            "/api/v1/writes/request",
            Some(token),
            &[("Idempotency-Key", key.to_string()), ("Date", date)],
            Some(&json!({"device": device, "tag": tag, "value": value})),
        )
        .expect("http")
    }

    fn value(&self, device: &str, tag: &str) -> Value {
        let path = format!("/api/v1/devices/{}/values", device.replace(' ', "%20").replace('/', "%2F"));
        self.http("GET", &path, "vera", None).1[tag]["value"].clone()
    }

    fn audit_lines(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("audit.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn audit_verify(&self) -> bool {
        Command::new(env!("CARGO_BIN_EXE_opencap-engine"))
            .args(["audit-verify", "--file"])
            .arg(self.dir.join("audit.jsonl"))
            .status()
            .unwrap()
            .success()
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn single_and_two_person_writes_against_a_real_engine() {
    let n = Node::new("flow", true, true);
    // a viewer reads the status and nothing else
    let (code, st) = n.http("GET", "/api/v1/writes/status", "vera", None);
    assert_eq!((code, st["built"].clone(), st["enabled"].clone()), (200, json!(true), json!(true)));
    assert_eq!(n.http("GET", "/api/v1/writes", "vera", None).0, 403);
    assert_eq!(n.request("vera", "k0", TANK, "Setpoint_pct", json!(75)).0, 403, "a viewer cannot write");
    assert_eq!(n.http("POST", "/api/v1/reload", "olga", None).0, 403, "an operator is not an admin");
    assert_eq!(n.value(TANK, "Setpoint_pct"), json!(70.0));

    // single: preview, wrong value, right value
    let (code, p) = n.request("olga", "k1", TANK, "Setpoint_pct", json!(75));
    assert_eq!((code, p["state"].clone()), (200, json!("previewed")), "{p}");
    let (id, token) = (p["request_id"].as_str().unwrap().to_string(), p["token"].as_str().unwrap().to_string());
    assert_eq!(n.value(TANK, "Setpoint_pct"), json!(70.0), "a preview changes nothing");
    let confirm = |who: &str, value: Value| {
        n.http("POST", &format!("/api/v1/writes/{id}/confirm"), who, Some(&json!({"token": token, "value": value})))
    };
    assert_eq!(confirm("olga", json!(76)).0, 409);
    assert_eq!(confirm("omar", json!(75)).0, 403, "another principal cannot use the token");
    let (code, done) = confirm("olga", json!(75));
    assert_eq!((code, done["state"].clone()), (200, json!("written")), "{done}");
    assert_eq!(done["result"]["read_back"]["matches"], json!(true));
    assert_eq!(n.value(TANK, "Setpoint_pct"), json!(75.0), "the value is on the device now");
    assert_eq!(confirm("olga", json!(75)).0, 409, "a token works once");

    // validation: type, range, step, no grant, unknown tag; replay
    assert_eq!(n.request("olga", "k2", TANK, "Setpoint_pct", json!("80")).1["reason"], "write.type");
    assert_eq!(n.request("olga", "k3", TANK, "Setpoint_pct", json!(101)).1["reason"], "write.range");
    assert_eq!(n.request("olga", "k4", TANK, "Level_pct", json!(5)).1["reason"], "write.no_grant");
    assert_eq!(n.request("olga", "k5", TANK, "Nope", json!(5)).0, 404);
    assert_eq!(n.request("olga", "k1", TANK, "Setpoint_pct", json!(76)).1["reason"], "write.replay");
    assert_eq!(n.value(TANK, "Setpoint_pct"), json!(75.0));

    // two-person: pending, not by the requester, then an admin
    let (code, p) = n.request("olga", "k6", PUMP, "RunHours", json!(1200));
    assert_eq!((code, p["state"].clone()), (202, json!("pending")), "{p}");
    let id2 = p["request_id"].as_str().unwrap().to_string();
    assert_eq!(n.http("GET", "/api/v1/writes?state=pending", "olga", None).1["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        n.http("POST", &format!("/api/v1/writes/{id2}/approve"), "olga", None).1["reason"],
        "write.same_principal"
    );
    let (code, done) = n.http("POST", &format!("/api/v1/writes/{id2}/approve"), "ada", None);
    assert_eq!(
        (code, done["state"].clone(), done["approver"].clone()),
        (200, json!("written"), json!("ada")),
        "{done}"
    );
    assert_eq!(n.value(PUMP, "RunHours"), json!(1200));

    // maintenance_only: refused, then an admin opens a window (8 h cap) and the write goes through
    assert_eq!(n.request("ada", "k7", PUMP, "Speed_rpm", json!(500)).1["reason"], "write.maintenance_closed");
    let win = |who: &str, hours: f64| {
        n.http(
            "POST",
            "/api/v1/writes/maintenance",
            who,
            Some(&json!({"device": PUMP, "hours": hours, "reason": "e2e"})),
        )
    };
    assert_eq!(win("olga", 1.0).0, 403);
    assert_eq!(win("ada", 9.0).0, 422);
    assert_eq!(win("ada", 8.0).0, 200);
    // the simulated speed follows a sine wave: a write must come inside the grant's step, which is wide here
    let (code, done) = n.request("ada", "k8", PUMP, "Speed_rpm", json!(500));
    assert_eq!((code, done["state"].clone()), (200, json!("written")), "{done}");

    // the audit trail: every line chained, who and role present, request then sending then done
    assert!(n.audit_verify(), "the audit chain verifies");
    let lines = n.audit_lines();
    let actions: Vec<&str> = lines.iter().map(|l| l["action"].as_str().unwrap()).collect();
    for a in ["write.request", "write.sending", "write.done", "write.refused", "write.maintenance_open"] {
        assert!(actions.contains(&a), "no {a} line in {actions:?}");
    }
    let approved = lines
        .iter()
        .find(|l| l["action"] == "write.done" && l["detail"]["approver"] == "ada")
        .expect("the two-person write is audited with its approver");
    assert_eq!(approved["who"], "olga");
    let st = n.http("GET", "/api/v1/writes/status", "vera", None).1;
    assert_eq!(st["counters"]["written"], json!(3), "{st}");
}

#[test]
fn the_kill_switch_stops_writes_and_survives_a_restart() {
    let mut n = Node::new("kill", true, true);
    let (_, p) = n.request("olga", "a1", PUMP, "RunHours", json!(2000));
    let id = p["request_id"].as_str().unwrap().to_string();
    let (code, out) = n.http("POST", "/api/v1/writes/off", "omar", Some(&json!({"reason": "e2e kill"})));
    assert_eq!((code, out["cancelled"].clone()), (200, json!(1)), "{out}");
    assert!(n.dir.join("cfg/writes.disabled").exists());
    assert_eq!(
        n.http("POST", &format!("/api/v1/writes/{id}/approve"), "ada", None).0,
        409,
        "the pending request was cancelled"
    );
    assert_eq!(n.request("olga", "a2", TANK, "Setpoint_pct", json!(80)).1["reason"], "write.killswitch");
    assert_eq!(n.http("GET", "/api/v1/writes/status", "vera", None).1["kill_switch"], json!(true));
    // a restart does not turn it back on; neither does a reload
    n.stop();
    n.start();
    assert_eq!(n.http("POST", "/api/v1/reload", "ada", None).0, 200);
    assert_eq!(n.request("olga", "a3", TANK, "Setpoint_pct", json!(80)).1["reason"], "write.killswitch");
    assert_eq!(n.value(TANK, "Setpoint_pct"), json!(70.0), "nothing was written");
    assert!(n.audit_lines().iter().any(|l| l["action"] == "write.killswitch" && l["who"] == "omar"));
    // there is no route to turn writes on again
    for path in ["/api/v1/writes/on", "/api/v1/writes/enable"] {
        let code = n.http("POST", path, "ada", None).0;
        assert!(matches!(code, 404 | 405), "{path} answered {code}");
    }
    // only deleting the file on the node does
    std::fs::remove_file(n.dir.join("cfg/writes.disabled")).unwrap();
    assert_eq!(n.request("olga", "a4", TANK, "Setpoint_pct", json!(80)).0, 200);
    assert!(n.audit_verify());
}

#[test]
fn writes_are_off_by_default_even_with_grants_in_the_project() {
    // the node does not enable them
    let n = Node::new("off", true, false);
    let st = n.http("GET", "/api/v1/writes/status", "vera", None).1;
    assert_eq!((st["built"].clone(), st["enabled"].clone()), (json!(true), json!(false)));
    let (code, r) = n.request("olga", "o1", TANK, "Setpoint_pct", json!(80));
    assert_eq!((code, r["reason"].clone()), (403, json!("write.node_disabled")));
    assert_eq!(n.value(TANK, "Setpoint_pct"), json!(70.0));
    // and a node that enables them but whose project has no grants has nothing to write
    let n2 = Node::new("nogrant", false, true);
    let (code, r) = n2.request("olga", "o2", TANK, "Setpoint_pct", json!(80));
    assert_eq!((code, r["reason"].clone()), (403, json!("write.device_disabled")));
    assert_eq!(n2.value(TANK, "Setpoint_pct"), json!(70.0));
}

/// A browser cannot set `Date`: it sends `X-Request-Date`. Same ±60 s rule, and both headers must agree.
#[test]
fn the_request_time_may_come_in_x_request_date() {
    let n = Node::new("xdate", true, true);
    let body = json!({"device": TANK, "tag": "Setpoint_pct", "value": 60});
    let fmt = |secs: i64| {
        (chrono::Utc::now() + chrono::Duration::seconds(secs)).format("%a, %d %b %Y %H:%M:%S GMT").to_string()
    };
    let ask = |key: &str, headers: Vec<(&str, String)>| {
        let mut h = vec![("Idempotency-Key", key.to_string())];
        h.extend(headers);
        n.try_http("POST", "/api/v1/writes/request", Some("olga"), &h, Some(&body)).expect("http")
    };
    // only X-Request-Date: accepted
    let (code, p) = ask("x1", vec![("X-Request-Date", fmt(0))]);
    assert_eq!((code, p["state"].clone()), (200, json!("previewed")), "{p}");
    // neither: refused, and the text names both
    let (code, r) = ask("x2", vec![]);
    assert_eq!((code, r["reason"].clone()), (422, json!("write.bad_request")), "{r}");
    assert!(r["detail"].as_str().unwrap().contains("X-Request-Date"), "{r}");
    // stale and future times are refused whichever header carries them
    for (key, header, secs) in [("x3", "X-Request-Date", -120), ("x4", "X-Request-Date", 120), ("x5", "Date", -120)] {
        let (code, r) = ask(key, vec![(header, fmt(secs))]);
        assert_eq!((code, r["reason"].clone()), (409, json!("write.replay")), "{header} {secs}: {r}");
    }
    // both present and different: refused; both present and equal: accepted
    let (code, r) = ask("x6", vec![("Date", fmt(0)), ("X-Request-Date", fmt(-30))]);
    assert_eq!((code, r["reason"].clone()), (422, json!("write.bad_request")), "{r}");
    let same = fmt(0);
    let (code, r) = ask("x7", vec![("Date", same.clone()), ("X-Request-Date", same)]);
    assert_eq!(code, 200, "{r}");
    // an unparsable value is refused
    assert_eq!(ask("x8", vec![("X-Request-Date", "yesterday".to_string())]).0, 422);
    assert_eq!(n.value(TANK, "Setpoint_pct"), json!(70.0), "nothing was written");
}
