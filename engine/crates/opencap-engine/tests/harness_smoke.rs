//! The harness (`opencap-testkit`) driving the real engine binary: the pieces the Python suites
//! used (config dir, process, API, log, publish tap, MQTT broker, Modbus slave) in Rust.
//! These are the first suites of docs/plan/python-removal.md step 2 and the template for the rest.

use opencap_testkit::{wait_until, wait_until_async, Broker, ConfigBuilder, DeviceSpec, Engine, ModbusSlave};
use serde_json::json;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_opencap-engine");
const T: Duration = Duration::from_secs(30);

fn simulator_device() -> DeviceSpec {
    DeviceSpec::new("Water Plant", "Tank1", "simulator", "sim", 0)
        .tag("Level_pct", "SINE(60000, 20, 95)", "float32")
        .tag("Heartbeat", "COUNTER", "uint32")
}

#[tokio::test]
async fn the_engine_polls_a_simulator_and_publishes_to_the_broker() {
    let broker = Broker::start().await;
    let cfg = ConfigBuilder::new().mqtt_port(broker.port()).device(simulator_device()).build();
    let mut engine = Engine::start(BIN, &cfg).await.expect("start");
    engine.wait_ready(T).await.expect("ready");

    broker
        .wait_for("a data message", T, |m| m.iter().any(|m| m.topic.ends_with("/data")))
        .await
        .expect("the broker receives the publishes");
    let data = broker.messages().into_iter().find(|m| m.topic.ends_with("/data")).unwrap();
    assert_ne!(data.json(), serde_json::Value::Null, "the payload is JSON");

    assert_eq!(engine.health().await["status"], "ok");
    let values = engine.device_values("Water Plant/Tank1").await;
    assert_eq!(values["Level_pct"]["quality"], "good", "{values}");
    assert!(!engine.tap().is_empty(), "the publish tap saw what the publisher handed to the link");
    assert!(!engine.log_events("device.ok").is_empty(), "{}", engine.log_tail(20));

    let status = engine.stop(Duration::from_secs(15)).await.expect("it stops");
    // SIGTERM is a clean shutdown (exit 0); Windows has no SIGTERM, so there it is terminated
    if cfg!(unix) {
        assert!(status.success(), "{status}");
    }
}

#[tokio::test]
async fn the_engine_reads_a_modbus_slave_and_never_writes() {
    let slave = ModbusSlave::start().await;
    // 400001 is wire address 0 (holding register 1); the device uses unit 1 (set below; the default is 0)
    slave.set_holding(1, 0, &[123]);
    let broker = Broker::start().await;
    let cfg = ConfigBuilder::new()
        .mqtt_port(broker.port())
        .device(
            DeviceSpec::new("Site 001", "PLC", "modbus_tcp", "127.0.0.1", slave.port())
                .tag("T1", "400001", "uint16")
                .param("unit_id", json!(1))
                .set("scan_ms", json!(200)),
        )
        .build();
    let engine = Engine::start(BIN, &cfg).await.expect("start");
    engine.wait_ready(T).await.expect("ready");

    wait_until("the tag value", T, || slave.reads() > 0).await.unwrap();
    let values = engine.device_values("Site 001/PLC").await;
    assert_eq!(values["T1"]["value"], 123, "{values}");
    assert_eq!(slave.write_attempts(), 0, "read-only toward PLCs (RFC 0002): no write function was ever sent");
    assert!(slave.requests().iter().all(|r| (1..=4).contains(&r.function)));

    // the PLC changes; the engine follows
    slave.set_holding(1, 0, &[456]);
    wait_until_async("the new value", T, || async { engine.device_values("Site 001/PLC").await["T1"]["value"] == 456 })
        .await
        .unwrap();
    assert_eq!(slave.write_attempts(), 0);
}

#[tokio::test]
async fn publishes_made_during_a_broker_outage_arrive_after_it() {
    let broker = Broker::start().await;
    let cfg = ConfigBuilder::new()
        .mqtt_port(broker.port())
        .device(simulator_device().set("scan_ms", json!(200)))
        .poller_yaml("")
        .build();
    let engine = Engine::start(BIN, &cfg).await.expect("start");
    broker.wait_for("the first data", T, |m| m.iter().any(|m| m.topic.ends_with("/data"))).await.unwrap();

    broker.stop().await;
    let before = engine.tap().len();
    wait_until("publishes while the broker is down", T, || engine.tap().len() >= before + 3).await.unwrap();
    let during = broker.messages().len();

    broker.restart().await;
    wait_until("the outbox drains to the broker", Duration::from_secs(60), || broker.messages().len() >= during + 3)
        .await
        .unwrap();
    assert!(broker.connects() >= 2, "the engine reconnected");
}

#[tokio::test]
async fn cli_check_accepts_the_generated_config_and_rejects_a_broken_one() {
    let cfg = ConfigBuilder::new().device(simulator_device()).build();
    let dir = cfg.config.to_string_lossy().into_owned();
    let (code, out) = Engine::cli(BIN, &["check", "--config", &dir], None).unwrap();
    assert_eq!(code, 0, "{out}");

    cfg.write("devices.json", "{ not json");
    let (code, out) = Engine::cli(BIN, &["check", "--config", &dir], None).unwrap();
    assert_ne!(code, 0, "{out}");
}
