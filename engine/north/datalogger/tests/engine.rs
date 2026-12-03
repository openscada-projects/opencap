//! The running logger over a real tag store: firings reach their destination, nothing is lost while it cannot be
//! written or while the logger is stopped, order is kept, and a refused row does not block the rest.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use opencap_core::config::logger::{LogGroup, LoggerNodeCfg};
use opencap_core::config::{Channel, DType, Device, Tag};
use opencap_core::store::{DeviceWriter, TagStore};
use opencap_core::value::{now_utc, TagValue, Value};
use opencap_datalogger::{Backoff, LoggerPlugin, LoggerStatus};
use opencap_north::plugin::{self, DeviceStatusReader, NorthContext, NorthHandle};

fn device() -> Device {
    let tags = vec![Tag::new("N", "a", DType::Int32), Tag::new("LEVEL", "b", DType::Float64)];
    Device::new("P/D", "P", "D", "simulator", "192.0.2.1", 1, tags)
}

fn channels() -> Vec<Channel> {
    vec![Channel { name: "P".into(), enabled: true, devices: vec![device()] }]
}

struct Rig {
    dir: PathBuf,
    store: Arc<TagStore>,
    writer: DeviceWriter,
    node: LoggerNodeCfg,
    groups: Vec<LogGroup>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    fn new(name: &str, groups: serde_json::Value) -> Rig {
        let dir = std::env::temp_dir().join(format!("opencap-logger-engine-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let node: LoggerNodeCfg = serde_json::from_value(json!({"destinations": {
            "db": {"type": "sqlite", "path": dir.join("out/log.sqlite")}}}))
        .unwrap();
        let groups: Vec<LogGroup> = serde_json::from_value(groups).unwrap();
        opencap_core::config::logger::validate_log_groups(&groups).unwrap();
        let store = Arc::new(TagStore::new());
        let writer = store.register(&device());
        Rig { dir, store, writer, node, groups }
    }

    fn start(&self) -> (NorthHandle, Arc<LoggerStatus>) {
        let (plugin, status) =
            LoggerPlugin::build(&self.node, &self.dir.join("outbox"), &self.groups, &channels(), Arc::new(|_| None));
        let plugin =
            plugin.with_backoff(Backoff { first: Duration::from_millis(20), most: Duration::from_millis(100) });
        let ctx = NorthContext::new("datalogger", self.store.reader(), DeviceStatusReader::new(|_| None));
        (plugin::spawn(Box::new(plugin), ctx), status)
    }

    fn set(&self, tag: &str, v: Value) {
        self.writer.update([(tag, &TagValue::good(v, now_utc()))]);
    }

    fn database(&self) -> PathBuf {
        self.dir.join("out/log.sqlite")
    }
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed() < Duration::from_secs(20), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn column(db: &Path, sql: &str) -> Vec<i64> {
    let Ok(c) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return Vec::new();
    };
    let Ok(mut s) = c.prepare(sql) else { return Vec::new() };
    let Ok(rows) = s.query_map([], |r| r.get::<_, i64>(0)) else { return Vec::new() };
    rows.filter_map(Result::ok).collect()
}

fn counter_group() -> serde_json::Value {
    json!([{"id": "n", "select": {"include": ["P/D/N"]}, "trigger": {"kind": "on_change"}, "destination": "db",
            "table": "n", "layout": "wide"}])
}

/// Write 1, 2, 3 ... and wait for each to be queued, so that every value is one firing.
async fn count(rig: &Rig, status: &LoggerStatus, values: std::ops::RangeInclusive<i64>) {
    for i in values {
        let before = status.groups()[0]["firings"].as_u64().unwrap();
        rig.set("N", Value::Int(i));
        until("the firing", || status.groups()[0]["firings"].as_u64().unwrap() > before).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_lost_while_the_destination_is_unusable_or_the_logger_stopped_and_order_is_kept() {
    let rig = Rig::new("outage", counter_group());
    // the destination's directory cannot be made: a file is in the way
    std::fs::write(rig.dir.join("out"), "in the way").unwrap();
    let (task, status) = rig.start();
    count(&rig, &status, 1..=150).await;
    let db = status.destination("db").unwrap().clone();
    until("the outage to be seen", || db.connected() == Some(false)).await;
    assert_eq!(db.queued(), 150, "every firing waits");
    // the logger stops during the outage (a reload or a restart) and starts again
    task.stop(Duration::from_secs(5)).await;
    drop((status, db));
    let (task, status) = rig.start();
    let db = status.destination("db").unwrap().clone();
    assert!(db.queued() >= 150, "the outbox carried over");
    // the new logger logs the current value once more as its first row
    until("the first value again", || db.queued() == 151).await;
    count(&rig, &status, 151..=160).await;
    std::fs::remove_file(rig.dir.join("out")).unwrap();
    until("the backlog to drain", || db.queued() == 0).await;
    assert_eq!(db.connected(), Some(true));
    let mut want: Vec<i64> = (1..=150).collect();
    want.push(150);
    want.extend(151..=160);
    assert_eq!(column(&rig.database(), "SELECT n FROM n ORDER BY rowid"), want, "all of them, in order, once");
    assert_eq!(db.status()["written_firings"], 161);
    task.stop(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interval_group_logs_rows_and_a_refused_row_is_put_aside() {
    let rig = Rig::new(
        "interval",
        json!([{"id": "all", "select": {"include": ["P/D/*"]}, "trigger": {"kind": "interval", "every_ms": 100},
                "destination": "db", "table": "rows"}]),
    );
    std::fs::create_dir_all(rig.dir.join("out")).unwrap();
    rusqlite::Connection::open(rig.database())
        .unwrap()
        .execute_batch(
            "CREATE TABLE rows (time TEXT, tag TEXT, value REAL CHECK (value IS NULL OR value < 100), text TEXT, quality TEXT)",
        )
        .unwrap();
    let (task, status) = rig.start();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(status.groups()[0]["firings"], 0, "nothing is logged before a first reading");
    rig.set("N", Value::Int(7));
    rig.set("LEVEL", Value::Float(1.5));
    let db = status.destination("db").unwrap().clone();
    until("two firings in the table", || column(&rig.database(), "SELECT COUNT(*) FROM rows")[0] >= 4).await;
    rig.set("LEVEL", Value::Float(500.0));
    until("a refused firing", || db.rejected_total() >= 1).await;
    rig.set("LEVEL", Value::Float(2.5));
    let good = column(&rig.database(), "SELECT COUNT(*) FROM rows")[0];
    until("rows again after the refused ones", || column(&rig.database(), "SELECT COUNT(*) FROM rows")[0] > good).await;
    let rejected = std::fs::read_to_string(rig.dir.join("outbox/db.rejected.jsonl")).unwrap();
    assert!(rejected.contains("500") && rejected.contains("CHECK"), "{rejected}");
    task.stop(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_that_cannot_work_is_reported() {
    let mut rig = Rig::new(
        "problems",
        json!([{"id": "none", "select": {"include": ["Nowhere/**"]}, "trigger": {"kind": "on_change"}, "destination": "db",
                "table": "a"},
               {"id": "off", "enabled": false, "select": {"include": ["P/D/*"]}, "trigger": {"kind": "on_change"},
                "destination": "db", "table": "b", "time_column": "ts"}]),
    );
    rig.node.outbox_max_bytes = 1 << 20;
    let (task, status) = rig.start();
    let groups = status.groups();
    assert_eq!((&groups[0]["id"], &groups[0]["error"]), (&json!("none"), &json!("no tag matches the selection")));
    assert_eq!((&groups[1]["enabled"], &groups[1]["tags"]), (&json!(false), &json!(0)));
    assert_eq!(status.destinations()[0]["type"], "sqlite");
    task.stop(Duration::from_secs(5)).await;
}
