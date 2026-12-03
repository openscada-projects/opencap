//! The driver against the pyads test server, an ADS server written by someone else (ADR-0020, D-383): identity, state,
//! reads by index group and offset, absolute addresses, a bad address, and what the peer saw. The peer logs the command
//! id of every request, and only 1 (ReadDeviceInfo), 2 (Read) and 4 (ReadState) may be in the log.
//!
//! What this peer does not do: pyads' symbol upload is a stub, so symbol tables and datatypes are not tested against it
//! (they are tested against the testkit simulator and the ads-rs decoder, `tests/oracle.rs`).
//!
//! Without Python and pyads the tests print that they are skipped and pass, unless `OPENCAP_REQUIRE_ADS_PEER` is set:
//! `.github/workflows/ads-peer.yml` installs pyads 3.6.0 and sets it. `OPENCAP_ADS_PYTHON` names the interpreter.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use opencap_core::config::{DType, Device, Tag};
use opencap_core::driver::Driver;
use opencap_core::value::{Quality, Value};
use opencap_driver_ads::AdsDriver;
use serde_json::json;

struct Peer {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.log);
    }
}

impl Peer {
    fn commands(&self) -> Vec<u16> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().parse().expect("a command id"))
            .collect()
    }
}

fn required() -> bool {
    std::env::var_os("OPENCAP_REQUIRE_ADS_PEER").is_some()
}

fn python() -> Option<String> {
    let mut candidates: Vec<String> = std::env::var("OPENCAP_ADS_PYTHON").into_iter().collect();
    candidates.extend(["python3".to_string(), "python".to_string()]);
    candidates.into_iter().find(|p| {
        Command::new(p)
            .args(["-c", "import pyads.testserver"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn start() -> Option<Peer> {
    let Some(python) = python() else {
        assert!(!required(), "OPENCAP_REQUIRE_ADS_PEER is set but Python with pyads is not available");
        eprintln!("skipped: no Python with pyads (pip install pyads==3.6.0)");
        return None;
    };
    let port = free_port();
    let log = std::env::temp_dir().join(format!("opencap-ads-peer-{}-{port}.log", std::process::id()));
    let _ = std::fs::remove_file(&log);
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/peer_server.py");
    let child = Command::new(python)
        .arg(script)
        .arg(port.to_string())
        .arg(&log)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start the peer");
    let peer = Peer { child, port, log };
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            std::thread::sleep(Duration::from_millis(100));
            return Some(peer);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("the peer did not listen on port {port}");
}

/// The pyads server answers a Read only for the exact address of one of its variables, so reads are not merged here
/// (`max_gap` 0); merging is tested against the simulator.
fn device(port: u16, tags: Vec<Tag>) -> Device {
    let mut d = Device::new("PLC/Peer", "PLC", "Peer", "ads", "127.0.0.1", i64::from(port), tags);
    d.params = json!({"ams_net_id": "127.0.0.1.1.1", "max_gap": 0}).as_object().unwrap().clone();
    (d.scan_ms, d.min_scan_ms, d.timeout_ms) = (200, 100, 1500);
    d
}

async fn read(d: &mut AdsDriver, tags: &[Tag]) -> std::collections::HashMap<String, opencap_core::value::TagValue> {
    let refs: Vec<&Tag> = tags.iter().collect();
    let plan = d.plan(&refs);
    assert!(plan.invalid.is_empty(), "{:?}", plan.invalid);
    let mut out = std::collections::HashMap::new();
    for b in &plan.blocks {
        out.extend(d.read(b.as_ref()).await.expect("read"));
    }
    out
}

#[tokio::test]
async fn identity_and_state_come_from_the_peer() {
    let Some(peer) = start() else { return };
    let mut d = AdsDriver::new(&device(peer.port, vec![])).unwrap();
    d.connect().await.expect("connect to the peer");
    let id = d.identity().await;
    assert!(!id.is_empty(), "{id:?}");
    assert_eq!(id["ads_state"], "Run", "{id:?}");
    assert_eq!(id["ams_net_id"], "127.0.0.1.1.1");
    d.close().await;
    let seen = peer.commands();
    assert!(seen.contains(&1) && seen.contains(&4), "{seen:?}");
    assert!(seen.iter().all(|c| [1, 2, 4].contains(c)), "{seen:?}");
}

#[tokio::test]
async fn index_group_reads_match_what_the_peer_holds() {
    let Some(peer) = start() else { return };
    let tags = vec![
        Tag::new("A", "0x4020:16", DType::Uint16),
        Tag::new("B", "0x4020:32", DType::Float32),
        Tag::new("C", "M:40", DType::Int32),
        Tag::new("S", "0x4040:0#8", DType::String),
        Tag::new("Wide", "0x4020:16", DType::Uint64),
    ];
    let mut d = AdsDriver::new(&device(peer.port, tags.clone())).unwrap();
    d.connect().await.expect("connect");
    let v = read(&mut d, &tags).await;
    let val = |n: &str| {
        assert_eq!(v[n].quality, Quality::Good, "{n}: {:?}", v[n]);
        v[n].value.clone().unwrap()
    };
    assert_eq!(val("A"), Value::Int(1234));
    assert_eq!(val("B"), Value::Float(1.5));
    assert_eq!(val("C"), Value::Int(-70000));
    assert_eq!(val("S"), Value::Str("Hello".into()));
    d.close().await;
    let seen = peer.commands();
    assert!(seen.contains(&2), "{seen:?}");
    assert!(seen.iter().all(|c| [1, 2, 4].contains(c)), "only reads reached the peer: {seen:?}");
}

/// The pyads server does not answer a Read it cannot place (it raises in its handler), so the driver sees a silent
/// peer: the read times out and the connection is closed, as it must be (a late answer could not be told from the next).
#[tokio::test]
async fn a_peer_that_stays_silent_costs_the_connection_not_the_process() {
    let Some(peer) = start() else { return };
    let tags = vec![Tag::new("Ghost", "0x4020:5000", DType::Uint16)];
    let mut d = AdsDriver::new(&device(peer.port, tags.clone())).unwrap();
    d.connect().await.expect("connect");
    let refs: Vec<&Tag> = tags.iter().collect();
    let plan = d.plan(&refs);
    let err = d.read(plan.blocks[0].as_ref()).await.expect_err("no answer");
    assert!(matches!(err, opencap_core::driver::DriverError::ConnectionLost(_)), "{err:?}");
    d.close().await;
    assert!(peer.commands().iter().all(|c| [1, 2, 4].contains(c)));
}
