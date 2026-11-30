//! The harness tested against independent clients: raw sockets for Modbus and the proxy, and a real
//! MQTT client (rumqttc) for the broker.

use opencap_testkit::{stable_port, wait_until, Broker, ConfigBuilder, DeviceSpec, ModbusSlave, NetCut};
use rumqttc::{AsyncClient, Event, LastWill, MqttOptions, Packet, QoS};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const T: Duration = Duration::from_secs(10);

/// One Modbus TCP request, the PDU of the answer.
async fn modbus(sock: &mut TcpStream, unit: u8, pdu: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut req = vec![0, 1, 0, 0];
    req.extend_from_slice(&((pdu.len() + 1) as u16).to_be_bytes());
    req.push(unit);
    req.extend_from_slice(pdu);
    sock.write_all(&req).await?;
    let mut head = [0u8; 7];
    sock.read_exact(&mut head).await?;
    let mut out = vec![0u8; usize::from(u16::from_be_bytes([head[4], head[5]])) - 1];
    sock.read_exact(&mut out).await?;
    Ok(out)
}

#[tokio::test]
async fn modbus_slave_reads_counts_and_refuses_writes() {
    let slave = ModbusSlave::start().await;
    slave.set_holding(1, 100, &[7, 8]);
    slave.set_input(1, 0, &[0x1234]);
    slave.set_coils(1, 0, &[true, false, true]);
    let mut sock = TcpStream::connect(("127.0.0.1", slave.port())).await.unwrap();

    assert_eq!(modbus(&mut sock, 1, &[3, 0, 100, 0, 2]).await.unwrap(), [3, 4, 0, 7, 0, 8]);
    assert_eq!(modbus(&mut sock, 1, &[4, 0, 0, 0, 1]).await.unwrap(), [4, 2, 0x12, 0x34]);
    assert_eq!(modbus(&mut sock, 1, &[1, 0, 0, 0, 3]).await.unwrap(), [1, 1, 0b101]);
    assert_eq!(modbus(&mut sock, 1, &[3, 0, 200, 0, 1]).await.unwrap(), [3, 2, 0, 0], "unset reads as zero");
    assert_eq!(slave.reads(), 4);
    assert_eq!(slave.write_attempts(), 0);

    // a write is counted and refused (illegal function)
    assert_eq!(modbus(&mut sock, 1, &[6, 0, 100, 0, 9]).await.unwrap(), [0x86, 1]);
    assert_eq!(modbus(&mut sock, 1, &[16, 0, 100, 0, 1, 2, 0, 9]).await.unwrap(), [0x90, 1]);
    assert_eq!(slave.write_attempts(), 2);
    assert_eq!(modbus(&mut sock, 1, &[3, 0, 100, 0, 1]).await.unwrap(), [3, 2, 0, 7], "the write changed nothing");
    assert_eq!(slave.requests().last().map(|r| (r.unit, r.function, r.address, r.quantity)), Some((1, 3, 100, 1)));

    slave.set_strict(true);
    assert_eq!(modbus(&mut sock, 1, &[3, 0, 200, 0, 1]).await.unwrap(), [0x83, 2]);
    slave.set_strict(false);
    slave.fail_next(1);
    assert_eq!(modbus(&mut sock, 1, &[3, 0, 100, 0, 1]).await.unwrap(), [0x83, 4]);
    assert_eq!(modbus(&mut sock, 1, &[3, 0, 100, 0, 1]).await.unwrap(), [3, 2, 0, 7]);
}

#[tokio::test]
async fn modbus_slave_can_be_killed_stopped_and_restarted_on_its_port() {
    let slave = ModbusSlave::start().await;
    slave.set_holding(1, 0, &[1]);
    let port = slave.port();
    let mut sock = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert!(modbus(&mut sock, 1, &[3, 0, 0, 0, 1]).await.is_ok());

    slave.kill_connections();
    assert!(modbus(&mut sock, 1, &[3, 0, 0, 0, 1]).await.is_err(), "the open connection is gone");
    let mut again = TcpStream::connect(("127.0.0.1", port)).await.expect("it still listens");
    assert!(modbus(&mut again, 1, &[3, 0, 0, 0, 1]).await.is_ok());

    slave.stop().await;
    assert!(!slave.is_up());
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err(), "the port is closed");
    slave.restart().await;
    let mut back = TcpStream::connect(("127.0.0.1", port)).await.expect("same port again");
    assert_eq!(modbus(&mut back, 1, &[3, 0, 0, 0, 1]).await.unwrap(), [3, 2, 0, 1], "values survive a restart");

    // a PLC that hangs: the request is read and counted, nothing comes back
    slave.set_silent(true);
    let silent = tokio::time::timeout(Duration::from_millis(300), modbus(&mut back, 1, &[3, 0, 0, 0, 1])).await;
    assert!(silent.is_err());
    assert!(slave.reads() >= 3);
}

#[tokio::test]
async fn netcut_unplugs_and_replugs_on_the_same_port() {
    let echo = TcpListener::bind(("127.0.0.1", stable_port())).await.unwrap();
    let echo_port = echo.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = echo.accept().await else { continue };
            tokio::spawn(async move {
                let mut buf = [0u8; 64];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    let cut = NetCut::start(echo_port).await;
    let port = cut.port();
    let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    c.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    c.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ping");

    cut.cut().await;
    assert!(!cut.is_up());
    let mut rest = Vec::new();
    // the connection ends (cleanly or with a reset), it does not hang
    let _ended = tokio::time::timeout(T, c.read_to_end(&mut rest)).await.expect("the connection ends");
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err(), "no new connections while cut");

    cut.restore().await;
    let mut c2 = TcpStream::connect(("127.0.0.1", port)).await.expect("same port after restore");
    c2.write_all(b"pong").await.unwrap();
    c2.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"pong");
    assert_eq!(cut.cuts(), 1);
}

/// A rumqttc client with its event loop polled in the background; incoming publishes go to the channel.
fn mqtt_client(
    port: u16,
    id: &str,
    will: Option<LastWill>,
) -> (AsyncClient, tokio::sync::mpsc::UnboundedReceiver<(String, Vec<u8>)>) {
    let mut o = MqttOptions::new(id, "127.0.0.1", port);
    o.set_keep_alive(Duration::from_secs(5));
    if let Some(w) = will {
        o.set_last_will(w);
    }
    let (client, mut el) = AsyncClient::new(o, 16);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            match el.poll().await {
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    let _ = tx.send((p.topic, p.payload.to_vec()));
                }
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    });
    (client, rx)
}

#[tokio::test]
async fn broker_records_publishes_of_every_qos_and_routes_to_subscribers() {
    let broker = Broker::start().await;
    let (sub, mut got) = mqtt_client(broker.port(), "sub", None);
    sub.subscribe("plant/+/data", QoS::AtMostOnce).await.unwrap();
    sub.subscribe("all/#", QoS::AtMostOnce).await.unwrap();
    let (publisher, _rx) = mqtt_client(broker.port(), "pub", None);
    wait_until("both clients connected", T, || broker.clients().len() == 2).await.unwrap();
    // let the SUBSCRIBEs land before publishing
    tokio::time::sleep(Duration::from_millis(300)).await;

    publisher.publish("plant/a/data", QoS::AtLeastOnce, false, b"one".to_vec()).await.unwrap();
    publisher.publish("plant/b/other", QoS::AtMostOnce, false, b"two".to_vec()).await.unwrap();
    publisher.publish("all/x/y", QoS::ExactlyOnce, false, b"three".to_vec()).await.unwrap();
    broker.wait_for("three publishes", T, |m| m.iter().filter(|m| m.client_id == "pub").count() == 3).await.unwrap();
    let recorded = broker.messages_on("plant/a/data");
    assert_eq!((recorded[0].qos, recorded[0].text(), recorded[0].client_id.as_str()), (1, "one".into(), "pub"));
    assert_eq!(broker.messages_on("all/x/y")[0].qos, 2);

    let mut seen = Vec::new();
    while seen.len() < 2 {
        let m = tokio::time::timeout(T, got.recv()).await.expect("delivery").unwrap();
        seen.push(m.0);
    }
    seen.sort();
    assert_eq!(seen, ["all/x/y", "plant/a/data"], "the wildcard filters matched, plant/b/other did not");

    // retained messages reach a later subscriber; an empty retained payload clears
    publisher.publish("state/r", QoS::AtLeastOnce, true, b"kept".to_vec()).await.unwrap();
    broker.wait_for("the retained publish", T, |m| m.iter().any(|m| m.topic == "state/r")).await.unwrap();
    assert_eq!(broker.retained("state/r").map(|m| m.text()), Some("kept".into()));
    let (late, mut late_rx) = mqtt_client(broker.port(), "late", None);
    late.subscribe("state/#", QoS::AtMostOnce).await.unwrap();
    let r = tokio::time::timeout(T, late_rx.recv()).await.expect("retained delivery").unwrap();
    assert_eq!((r.0.as_str(), r.1.as_slice()), ("state/r", &b"kept"[..]));
}

#[tokio::test]
async fn broker_outage_clients_reconnect_and_a_vanished_client_fires_its_will() {
    let broker = Broker::start().await;
    let will = LastWill::new("status/dev", "offline", QoS::AtLeastOnce, true);
    let (client, _rx) = mqtt_client(broker.port(), "dev", Some(will));
    wait_until("connected", T, || broker.connects() == 1).await.unwrap();

    broker.stop().await;
    assert!(!broker.is_up());
    assert!(TcpStream::connect(("127.0.0.1", broker.port())).await.is_err());
    wait_until("the will", T, || !broker.wills_fired().is_empty()).await.unwrap();
    assert_eq!(broker.wills_fired()[0].topic, "status/dev");
    assert_eq!(broker.retained("status/dev").map(|m| m.text()), Some("offline".into()));

    broker.restart().await;
    wait_until("the client reconnects", Duration::from_secs(20), || broker.connects() == 2).await.unwrap();
    client.publish("after/outage", QoS::AtLeastOnce, false, b"x".to_vec()).await.unwrap();
    broker.wait_for("a publish after the outage", T, |m| m.iter().any(|m| m.topic == "after/outage")).await.unwrap();

    // dropping connections while the broker keeps listening: the client comes back by itself
    broker.kill_connections();
    wait_until("a third connect", Duration::from_secs(20), || broker.connects() == 3).await.unwrap();
}

#[test]
fn config_builder_writes_a_loadable_directory() {
    let cfg = ConfigBuilder::new()
        .mqtt_port(1884)
        .device(
            DeviceSpec::new("Site 001", "PUMP", "modbus_tcp", "127.0.0.1", 5020)
                .tag("T1", "400001", "uint16")
                .param("unit_id", serde_json::json!(1))
                .set("scan_ms", serde_json::json!(500)),
        )
        .device(DeviceSpec::new("Site 001", "TANK", "simulator", "sim", 0))
        .device(DeviceSpec::new("Site 002", "X", "simulator", "sim", 0))
        .build();
    let devices: serde_json::Value = serde_json::from_str(&cfg.read("devices.json")).unwrap();
    assert_eq!(devices["channels"].as_array().unwrap().len(), 2, "devices are grouped by channel");
    let pump = &devices["channels"][0]["devices"][0];
    assert_eq!(
        (pump["id"].as_str(), pump["port"].as_i64(), pump["scan_ms"].as_i64()),
        (Some("Site 001/PUMP"), Some(5020), Some(500))
    );
    assert_eq!(pump["tags"][0]["address"], "400001");
    let poller = cfg.read("poller.yaml");
    assert!(poller.contains("port: 1884") && poller.contains(&format!("port: {}", cfg.api_port)), "{poller}");
    assert!(cfg.read("devices_map.yaml").contains("OL_TEST_002"));
    assert_eq!(cfg.device_ids, ["Site 001/PUMP", "Site 001/TANK", "Site 002/X"]);
    let root = cfg.root().to_path_buf();
    drop(cfg);
    assert!(!root.exists(), "the temp dir goes with the config");
}

fn crc(data: &[u8]) -> [u8; 2] {
    let mut c = 0xFFFFu16;
    for b in data {
        c ^= u16::from(*b);
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xA001 } else { c >> 1 };
        }
    }
    c.to_le_bytes()
}

/// An RTU request (unit, PDU, CRC); the answer's bytes read until `n`, or `None` after 300 ms of silence.
async fn rtu(sock: &mut TcpStream, unit: u8, pdu: &[u8], n: usize, corrupt_crc: bool) -> Option<Vec<u8>> {
    let mut req = vec![unit];
    req.extend_from_slice(pdu);
    let mut c = crc(&req);
    if corrupt_crc {
        c[1] ^= 0xFF;
    }
    req.extend_from_slice(&c);
    sock.write_all(&req).await.unwrap();
    let mut out = vec![0u8; n];
    match tokio::time::timeout(Duration::from_millis(300), sock.read_exact(&mut out)).await {
        Ok(Ok(_)) => Some(out),
        _ => None,
    }
}

#[tokio::test]
async fn rtu_slave_frames_with_crc_answers_only_its_units_and_counts_writes() {
    let slave = ModbusSlave::start_rtu().await;
    slave.set_holding(7, 0, &[0x1234, 0x0005]);
    slave.add_unit(0);
    let mut sock = TcpStream::connect(("127.0.0.1", slave.port())).await.unwrap();

    let ok = rtu(&mut sock, 7, &[3, 0, 0, 0, 2], 9, false).await.expect("an answer");
    assert_eq!(&ok[..7], [7, 3, 4, 0x12, 0x34, 0, 5]);
    assert_eq!(ok[7..], crc(&ok[..7]), "the answer carries a valid CRC");
    assert_eq!(rtu(&mut sock, 9, &[3, 0, 0, 0, 1], 7, false).await, None, "a unit nobody has: silence");
    assert_eq!(rtu(&mut sock, 7, &[3, 0, 0, 0, 2], 9, true).await, None, "a wrong CRC is ignored");
    slave.set_exception(Some(2));
    let ex = rtu(&mut sock, 7, &[3, 0, 0, 0, 1], 5, false).await.expect("an exception answer");
    assert_eq!(&ex[..3], [7, 0x83, 2]);
    slave.set_exception(None);
    assert!(rtu(&mut sock, 0, &[4, 0, 0, 0, 1], 7, false).await.is_some(), "an added unit answers");

    let w = rtu(&mut sock, 7, &[16, 0, 0, 0, 1, 2, 0, 9], 5, false).await.expect("a refusal");
    assert_eq!(&w[..3], [7, 0x90, 1]);
    assert_eq!(slave.write_attempts(), 1);
    assert_eq!(rtu(&mut sock, 7, &[3, 0, 0, 0, 1], 7, false).await.map(|r| r[4]), Some(0x34), "nothing was written");
}

#[tokio::test]
async fn netcut_corrupts_the_last_byte_of_replies_on_demand() {
    let slave = ModbusSlave::start_rtu().await;
    slave.set_holding(1, 0, &[0x0102]);
    let line = NetCut::start(slave.port()).await;
    let mut sock = TcpStream::connect(("127.0.0.1", line.port())).await.unwrap();

    let good = rtu(&mut sock, 1, &[3, 0, 0, 0, 1], 7, false).await.expect("a reply");
    assert_eq!(good[5..], crc(&good[..5]));
    line.corrupt_next(1);
    let bad = rtu(&mut sock, 1, &[3, 0, 0, 0, 1], 7, false).await.expect("a reply, damaged");
    assert_ne!(bad[5..], crc(&bad[..5]), "the CRC no longer matches");
    assert_eq!(line.corrupted(), 1);
    let again = rtu(&mut sock, 1, &[3, 0, 0, 0, 1], 7, false).await.expect("a clean reply again");
    assert_eq!(again[5..], crc(&again[..5]));
    assert_eq!(line.corrupted(), 1);
}
