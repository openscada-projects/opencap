//! Shared by the write end-to-end tests: a real `opencap-engine run` on a project written to a temp directory,
//! with an admin `ada`, operators `olga` and `omar` and a viewer `vera`, driven over plain HTTP.
#![allow(dead_code)] // each test file uses part of it

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

pub struct Node {
    pub dir: PathBuf,
    pub port: u16,
    pub child: Option<Child>,
}

impl Node {
    /// The directory, config and tokens, without starting the engine.
    pub fn prepare(name: &str, project: Value, writes_enabled: bool) -> Node {
        let dir = std::env::temp_dir().join(format!("opencap-e2e-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cfg")).unwrap();
        std::fs::write(dir.join("cfg/project.json"), project.to_string()).unwrap();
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
        Node { dir, port, child: None }
    }

    /// [`Node::prepare`] and start it.
    pub fn with_project(name: &str, project: Value, writes_enabled: bool) -> Node {
        let mut n = Node::prepare(name, project, writes_enabled);
        n.start();
        n
    }

    pub fn start(&mut self) {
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

    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    pub fn try_http(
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

    pub fn http(&self, method: &str, path: &str, token: &str, body: Option<&Value>) -> (u16, Value) {
        self.try_http(method, path, Some(token), &[], body).expect("http")
    }

    /// A write request with a fresh Idempotency-Key and the current Date.
    pub fn request(&self, token: &str, key: &str, device: &str, tag: &str, value: Value) -> (u16, Value) {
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

    pub fn value(&self, device: &str, tag: &str) -> Value {
        let path = format!("/api/v1/devices/{}/values", device.replace(' ', "%20").replace('/', "%2F"));
        self.http("GET", &path, "vera", None).1[tag]["value"].clone()
    }

    pub fn audit_lines(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("audit.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    pub fn audit_verify(&self) -> bool {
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
