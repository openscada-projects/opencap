//! Modbus RTU through the whole engine (ported from `tests/integration/test_rust_engine_rtu.py`,
//! python-removal plan step 2): RTU framing over TCP (a serial-over-TCP gateway) with the engine's
//! own `read` command and as a polling engine. The Python parity checks (`check` and `read` text
//! against the Python engine) become committed goldens in a following step; the tty leg follows with
//! the pty bridge.

use opencap_testkit::{wait_until_async, Broker, ConfigBuilder, ConfigDir, DeviceSpec, Engine, ModbusSlave, NetCut};
use serde_json::json;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_opencap-engine");
const T: Duration = Duration::from_secs(40);

/// An RTU-over-TCP device on `port`, three tags: a uint16, an int16 and a uint32 (two registers).
fn rtu_device(channel: &str, name: &str, port: u16, unit: u8) -> DeviceSpec {
    DeviceSpec::new(channel, name, "modbus_rtu", "127.0.0.1", port)
        .param("transport", json!("tcp"))
        .param("baudrate", json!(19200))
        .param("unit_id", json!(unit))
        .set("timeout_ms", json!(500))
        .set("retries", json!(0))
        .tag("U16", "400001", "uint16")
        .tag("I16", "400002", "int16")
        .tag("U32", "400003", "uint32")
}

/// What the three tags decode to for registers `[a, b, c, d]`: the uint32 takes `c` as its LOW word.
fn expected(regs: [u16; 4]) -> serde_json::Value {
    json!({"U16": regs[0], "I16": i64::from(regs[1] as i16), "U32": (u64::from(regs[3]) << 16) | u64::from(regs[2])})
}

/// The tag lines of the engine's `read` output: `<tag> <quality> <value>`.
fn value_lines(text: &str) -> Vec<(String, String)> {
    const QUALITIES: [&str; 5] = ["good", "bad_comm", "bad_config", "bad_decode", "stale"];
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let (tag, quality) = (w.next()?, w.next()?);
            QUALITIES.contains(&quality).then(|| (tag.to_string(), quality.to_string()))
        })
        .collect()
}

/// `opencap-engine read <id>` on the config: (exit code, the distinct qualities printed).
async fn read(cfg: &ConfigDir, id: &str) -> (i32, Vec<String>) {
    let dir = cfg.config.to_string_lossy().into_owned();
    let (code, out) = Engine::run_cli(BIN, &["read", id, "-c", &dir]).await.expect("run read");
    let mut qualities: Vec<String> = value_lines(&out).into_iter().map(|(_, q)| q).collect();
    qualities.sort();
    qualities.dedup();
    assert_eq!(value_lines(&out).len(), 3, "three tags are read: {out}");
    (code, qualities)
}

#[tokio::test(flavor = "multi_thread")]
async fn read_qualities_follow_the_fault_switches() {
    let slave = ModbusSlave::start_rtu().await;
    slave.set_holding(0, 0, &[100, 0xFFFE, 1, 2]);
    let noisy = NetCut::start(slave.port()).await;
    let cfg = ConfigBuilder::new()
        .device(rtu_device("RTU_SITE_01", "UNIT0", slave.port(), 0))
        .device(rtu_device("RTU_SITE_02", "UNIT9", slave.port(), 9))
        .device(rtu_device("RTU_SITE_03", "NOISY", noisy.port(), 0))
        .build();
    let (good, stranger, via_noise) = ("RTU_SITE_01/UNIT0", "RTU_SITE_02/UNIT9", "RTU_SITE_03/NOISY");

    assert_eq!(read(&cfg, good).await, (0, vec!["good".into()]), "a healthy unit");
    // a unit id nobody answers is silence, not an answer
    assert_eq!(read(&cfg, stranger).await, (3, vec!["bad_comm".into()]));
    // exception 02 (illegal data address) is permanent: bad_config; 06 (busy) is transient
    slave.set_exception(Some(2));
    assert_eq!(read(&cfg, good).await, (3, vec!["bad_config".into()]));
    slave.set_exception(Some(6));
    assert_eq!(read(&cfg, good).await, (3, vec!["bad_comm".into()]));
    slave.set_exception(None);
    // a silent device
    slave.set_silent(true);
    assert_eq!(read(&cfg, good).await, (3, vec!["bad_comm".into()]));
    slave.set_silent(false);
    assert_eq!(read(&cfg, good).await, (0, vec!["good".into()]));
    // a corrupted CRC is dropped by the framer: no reply within timeout_ms
    noisy.corrupt_next(1000);
    assert_eq!(read(&cfg, via_noise).await, (3, vec!["bad_comm".into()]));
    assert!(noisy.corrupted() >= 1, "the line was noisy ({} corruptions)", noisy.corrupted());
    noisy.corrupt_next(0);
    assert_eq!(read(&cfg, via_noise).await, (0, vec!["good".into()]));
    assert_eq!(slave.write_attempts(), 0, "read-only toward PLCs");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_units_share_one_line_and_a_power_cut_demotes_only_that_gateway() {
    let gateway = ModbusSlave::start_rtu().await; // units 0 and 7 on one line
    gateway.set_holding(0, 0, &[100, 0xFFFE, 1, 2]);
    gateway.set_holding(7, 0, &[200, 5, 0, 70]);
    let other = ModbusSlave::start_rtu().await; // a second gateway that stays up
    other.set_holding(0, 0, &[300, 6, 0, 8]);
    let broker = Broker::start().await;
    let timing = |d: DeviceSpec| {
        d.set("scan_ms", json!(500))
            .set("min_scan_ms", json!(500))
            .set("retries", json!(1))
            .set("demote_after", json!(2))
            .set("demote_for_ms", json!(1500))
    };
    let cfg = ConfigBuilder::new()
        .mqtt_port(broker.port())
        .device(timing(rtu_device("RTU_SITE_01", "UNIT0", gateway.port(), 0)))
        .device(timing(rtu_device("RTU_SITE_01", "UNIT7", gateway.port(), 7)))
        .device(timing(rtu_device("RTU_SITE_02", "METER", other.port(), 0)))
        .build();
    let engine = Engine::start(BIN, &cfg).await.expect("start");

    let values_are = |id: &'static str, regs: [u16; 4]| {
        let engine = &engine;
        async move {
            let v = engine.device_values(id).await;
            let want = expected(regs);
            ["U16", "I16", "U32"].iter().all(|t| v[t]["quality"] == "good" && v[t]["value"] == want[t])
        }
    };
    let state_is = |id: &'static str, state: &'static str| {
        let engine = &engine;
        async move { engine.device_detail(id).await["state"] == state }
    };

    // 1. every unit reads the simulator's values, two units sharing one line
    wait_until_async("good values", T, || async {
        values_are("RTU_SITE_01/UNIT0", [100, 0xFFFE, 1, 2]).await
            && values_are("RTU_SITE_01/UNIT7", [200, 5, 0, 70]).await
            && values_are("RTU_SITE_02/METER", [300, 6, 0, 8]).await
    })
    .await
    .unwrap();
    // 2. values follow the PLC
    gateway.set_holding(7, 0, &[201, 0xFFFF, 1, 1]);
    wait_until_async("new values", T, || values_are("RTU_SITE_01/UNIT7", [201, 0xFFFF, 1, 1])).await.unwrap();
    // 3. the gateway powers off: only its units are demoted, the other line carries on
    gateway.stop().await;
    wait_until_async("UNIT0 demoted", T, || state_is("RTU_SITE_01/UNIT0", "demoted")).await.unwrap();
    wait_until_async("UNIT7 demoted", T, || state_is("RTU_SITE_01/UNIT7", "demoted")).await.unwrap();
    assert_eq!(engine.device_detail("RTU_SITE_02/METER").await["state"], "ok");
    other.set_holding(0, 0, &[301, 6, 0, 9]);
    wait_until_async("the other line is still read", T, || values_are("RTU_SITE_02/METER", [301, 6, 0, 9]))
        .await
        .unwrap();
    // 4. power back on: both units resume
    gateway.restart().await;
    wait_until_async("UNIT0 resumed", T, || state_is("RTU_SITE_01/UNIT0", "ok")).await.unwrap();
    wait_until_async("UNIT7 resumed", T, || state_is("RTU_SITE_01/UNIT7", "ok")).await.unwrap();
    wait_until_async("values after restart", T, || values_are("RTU_SITE_01/UNIT7", [201, 0xFFFF, 1, 1])).await.unwrap();

    assert_eq!(gateway.write_attempts() + other.write_attempts(), 0, "nothing but reads reached the simulators");
}
