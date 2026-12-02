//! Browse against the ControlLogix simulator (`opencap-testkit`) over a counting proxy: the driver lists the tag list it
//! uploaded at connect, the listing sends nothing more, no write service is on the wire, and every tag it proposes plans
//! and reads back.

use opencap_core::config::{DType, Device, Tag};
use opencap_core::driver::{BrowseKind, BrowseRequest, Driver, DriverError};
use opencap_core::value::Value;
use opencap_driver_ab_logix::AbLogixDriver;
use opencap_testkit::{Atomic, CountingProxy, LogixSim};

fn device(port: u16) -> Device {
    let mut d = Device::new("S/PLC", "S", "PLC", "ab_logix", "127.0.0.1", i64::from(port), vec![]);
    d.timeout_ms = 500;
    d
}

async fn rig() -> (LogixSim, CountingProxy, AbLogixDriver) {
    let sim =
        LogixSim::start(&[("SP", Atomic::Dint), ("Flow", Atomic::Real), ("Mode", Atomic::Int), ("Run", Atomic::Bool)])
            .await
            .unwrap();
    let proxy = CountingProxy::start_eip(sim.addr()).await.unwrap();
    let driver = AbLogixDriver::new(&device(proxy.addr().port())).unwrap();
    (sim, proxy, driver)
}

#[tokio::test]
async fn browsing_before_connect_says_the_driver_is_not_connected() {
    let (_sim, _proxy, mut driver) = rig().await;
    let e = driver.browse(&BrowseRequest::default()).await.unwrap_err();
    assert!(matches!(e, DriverError::ConnectionLost(_)), "{e:?}");
}

#[tokio::test]
async fn the_uploaded_tag_list_is_browsed_without_another_request_and_without_a_write() {
    let (_sim, proxy, mut driver) = rig().await;
    driver.connect().await.unwrap();
    let before = proxy.frames().len();
    let r = driver.browse(&BrowseRequest::default()).await.unwrap();
    assert_eq!(proxy.frames().len(), before, "a browse reads the cached list: no frame goes out");
    assert!(proxy.non_read_frames().is_empty(), "{:?}", proxy.non_read_frames());
    let names: Vec<&str> = r.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["Flow", "Mode", "Run", "SP"]);
    let dtypes: Vec<(&str, &str)> =
        r.nodes.iter().map(|n| (n.address.as_deref().unwrap(), n.dtype.as_deref().unwrap())).collect();
    assert_eq!(dtypes, [("Flow", "float32"), ("Mode", "int16"), ("Run", "bool"), ("SP", "int32")]);
    assert!(r.nodes.iter().all(|n| n.kind == BrowseKind::Tag && n.selectable()));
    // a parent the controller does not have is an error, not an empty answer
    let e = driver.browse(&BrowseRequest { parent: Some("Nope".into()), depth: 1, limit: 10 }).await.unwrap_err();
    assert!(e.to_string().contains("not in the controller's tag list"), "{e}");
}

#[tokio::test]
async fn every_proposed_tag_plans_and_reads_back() {
    let (sim, proxy, mut driver) = rig().await;
    sim.set_dint("SP", 42);
    sim.set_real("Flow", 1.5);
    driver.connect().await.unwrap();
    let r = driver.browse(&BrowseRequest::default()).await.unwrap();
    let tags: Vec<Tag> = r
        .nodes
        .iter()
        .map(|n| Tag::new(&n.name, n.address.as_deref().unwrap(), DType::parse(n.dtype.as_deref().unwrap()).unwrap()))
        .collect();
    let refs: Vec<&Tag> = tags.iter().collect();
    let plan = driver.plan(&refs);
    assert!(plan.invalid.is_empty(), "{:?}", plan.invalid);
    let mut seen = std::collections::HashMap::new();
    for b in &plan.blocks {
        seen.extend(driver.read(b.as_ref()).await.unwrap());
    }
    assert_eq!(seen["SP"].value, Some(Value::Int(42)));
    assert_eq!(seen["Flow"].value, Some(Value::Float(1.5)));
    assert!(proxy.non_read_frames().is_empty());
}
