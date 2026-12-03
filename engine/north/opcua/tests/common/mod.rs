//! Shared rig of the integration tests: the plugin on a listener the test bound, a tag store the test writes to,
//! and clients of the async-opcua client stack (the server stack is the same crate family, so the independent
//! check is `tests/scada/asyncua_smoke.py`, which runs the asyncua client against the same server).
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use opcua::client::{ClientBuilder, IdentityToken, Session};
use opcua::types::{AttributeId, DataValue, MessageSecurityMode, NodeId, ReadValueId, StatusCode, TimestampsToReturn};
use tokio_util::sync::CancellationToken;

use opencap_core::config::{DType, Device, OpcUaServerCfg, Scale, Tag};
use opencap_core::health::{HealthStatus, State};
use opencap_core::store::{DeviceWriter, TagStore};
use opencap_core::value::{now_utc, Quality, TagValue, Value};
use opencap_north::plugin::{DeviceStatusReader, NorthContext, NorthPlugin};
use opencap_north_opcua::{OpcUaNorth, OpcUaStatus};

pub struct Rig {
    pub port: u16,
    pub writers: Vec<DeviceWriter>,
    pub shutdown: CancellationToken,
    pub task: tokio::task::JoinHandle<()>,
    pub status: OpcUaStatus,
}

impl Rig {
    pub async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
    }
}

/// A device with `n` Uint16 tags `T0000`.. in group `G`, a scaled tag `Level` (0..1000 raw to 0..100 `%`, with a
/// description) and a plain `Raw`.
pub fn device(n: usize) -> Device {
    let mut tags: Vec<Tag> =
        (0..n).map(|i| Tag::new(&format!("G.T{i:04}"), &format!("{}", 40001 + i), DType::Uint16)).collect();
    let mut level = Tag::new("Level", "30001", DType::Uint16);
    level.scale = Some(Scale { raw_hi: 1000.0, eng_hi: 100.0, units: Some("%".into()), ..Scale::default() });
    level.description = Some("Tank level".into());
    tags.push(level);
    tags.push(Tag::new("Raw", "30002", DType::Int16));
    Device::new("SITE/PLC", "SITE", "PLC", "modbus_tcp", "192.0.2.1", 502, tags)
}

pub fn good(v: Value) -> TagValue {
    TagValue::new(Some(v), Quality::Good, Some(now_utc()))
}

pub async fn rig(n: usize, edit: impl FnOnce(&mut OpcUaServerCfg)) -> Rig {
    rig_env(n, edit, &|_| None).await
}

pub async fn rig_env(n: usize, edit: impl FnOnce(&mut OpcUaServerCfg), env: &dyn Fn(&str) -> Option<String>) -> Rig {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let dev = device(n);
    let store = Arc::new(TagStore::with_options(64, None));
    let writer = store.register(&dev);
    let (level, raw) = (good(Value::Int(500)), good(Value::Int(-4)));
    assert!(writer.update([("Level", &level), ("Raw", &raw)]));
    let mut cfg = OpcUaServerCfg {
        enabled: true,
        endpoint: format!("opc.tcp://127.0.0.1:{port}/opencap"),
        anonymous: true,
        update_ms: 20,
        min_publishing_interval_ms: 100,
        min_sampling_interval_ms: 100,
        ..OpcUaServerCfg::default()
    };
    edit(&mut cfg);
    let north = OpcUaNorth::new(cfg, vec![dev], env).unwrap().with_listener(listener);
    let status = north.status();
    let st = DeviceStatusReader::new(|_| Some(HealthStatus { state: State::Ok, last_good: None, errors: 0 }));
    let mut ctx = NorthContext::new("opcua", store.reader(), st);
    let shutdown = CancellationToken::new();
    ctx.shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        if let Err(e) = Box::new(north).run(ctx).await {
            panic!("plugin: {e}")
        }
    });
    Rig { port, writers: vec![writer], shutdown, task, status }
}

pub fn url(port: u16) -> String {
    format!("opc.tcp://127.0.0.1:{port}/opencap")
}

/// An anonymous session on `SecurityPolicy::None`; the session's event loop runs until the handle is aborted.
pub async fn connect(port: u16) -> (Arc<Session>, tokio::task::JoinHandle<StatusCode>) {
    try_connect(port).await.unwrap_or_else(|s| panic!("connect failed: {s}"))
}

/// As [`connect`], `Err(status)` with the status code the server refused the session with.
pub async fn try_connect(port: u16) -> Result<(Arc<Session>, tokio::task::JoinHandle<StatusCode>), StatusCode> {
    let mut client = ClientBuilder::new()
        .application_name("t")
        .application_uri("urn:t")
        .product_uri("urn:t")
        .trust_server_certs(true)
        .create_sample_keypair(false)
        .session_retry_limit(0)
        .max_array_length(100_000)
        .max_message_size(16 * 1024 * 1024)
        .max_chunk_count(300)
        .client()
        .unwrap();
    let u = url(port);
    let (session, event_loop) = client
        .connect_to_matching_endpoint((u.as_str(), "None", MessageSecurityMode::None), IdentityToken::Anonymous)
        .await
        .map_err(|e| e.status())?;
    let mut handle = event_loop.spawn();
    let connected = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            ok = session.wait_for_connection() => Ok(ok),
            ended = &mut handle => Err(ended.unwrap_or(StatusCode::BadInternalError)),
        }
    })
    .await;
    match connected {
        Ok(Ok(true)) => Ok((session, handle)),
        Ok(Ok(false)) => Err(handle.await.unwrap_or(StatusCode::BadInternalError)),
        Ok(Err(status)) => Err(status),
        Err(_) => Err(StatusCode::BadTimeout),
    }
}

pub fn nid(path: &str) -> NodeId {
    NodeId::new(2, path.to_string())
}

pub fn rv(id: &NodeId, attr: AttributeId) -> ReadValueId {
    ReadValueId { node_id: id.clone(), attribute_id: attr as u32, ..Default::default() }
}

pub async fn read_attr(s: &Session, id: &NodeId, attr: AttributeId) -> DataValue {
    s.read(&[rv(id, attr)], TimestampsToReturn::Both, 0.0).await.unwrap().remove(0)
}

/// Poll `f` until it holds (the status numbers are refreshed once a second).
pub async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
