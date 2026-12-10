//! TAG-15: the tag group objects of a device in the address space. A described group's folder carries the
//! description, an empty group is a folder a client can browse to, and the NodeIds of the tags are what the dotted
//! names always gave (`ns=2;s=Channel.Device.Group.Tag`).

mod common;

use std::sync::Arc;

use opcua::types::{
    AttributeId, BrowseDescription, BrowseDirection, BrowseResultMask, NodeClass, NodeId, ReferenceTypeId, Variant,
};
use tokio_util::sync::CancellationToken;

use opencap_core::config::{DType, Device, OpcUaServerCfg, Tag, TagGroup};
use opencap_core::health::{HealthStatus, State};
use opencap_core::store::TagStore;
use opencap_core::value::Value;
use opencap_north::plugin::{DeviceStatusReader, NorthContext, NorthPlugin};
use opencap_north_opcua::OpcUaNorth;

use common::{connect, good, nid, read_attr};

fn device() -> Device {
    let tags = vec![
        Tag::new("Level", "40001", DType::Uint16),
        Tag::new("Pump.Speed", "40002", DType::Uint16),
        Tag::new("Pump.Motor.Temp", "40003", DType::Uint16),
    ];
    let mut dev = Device::new("SITE/PLC", "SITE", "PLC", "modbus_tcp", "192.0.2.1", 502, tags);
    let group = |path: &str, d: Option<&str>| TagGroup { path: path.into(), description: d.map(str::to_string) };
    dev.groups =
        vec![group("Pump", Some("Feed pump 1")), group("Spare", Some("nothing wired yet")), group("Later.On", None)];
    dev.validate().expect("a valid device");
    dev
}

async fn children(s: &opcua::client::Session, id: &NodeId) -> Vec<(String, NodeClass)> {
    let desc = BrowseDescription {
        node_id: id.clone(),
        browse_direction: BrowseDirection::Forward,
        reference_type_id: ReferenceTypeId::HierarchicalReferences.into(),
        include_subtypes: true,
        node_class_mask: 0,
        result_mask: BrowseResultMask::All as u32,
    };
    let r = s.browse(&[desc], 0, None).await.unwrap();
    let mut out: Vec<(String, NodeClass)> = r[0]
        .references
        .clone()
        .unwrap_or_default()
        .iter()
        .map(|x| (x.browse_name.name.to_string(), x.node_class))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

async fn description(s: &opcua::client::Session, path: &str) -> String {
    let d = read_attr(s, &nid(path), AttributeId::Description).await;
    match d.value {
        Some(Variant::LocalizedText(text)) => text.text.as_ref().to_string(),
        _ => String::new(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn group_folders_carry_their_description_and_an_empty_group_is_browsable() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let dev = device();
    let store = Arc::new(TagStore::with_options(64, None));
    let writer = store.register(&dev);
    assert!(writer.update([("Pump.Speed", &good(Value::Int(1450))), ("Pump.Motor.Temp", &good(Value::Int(61)))]));
    let cfg = OpcUaServerCfg {
        enabled: true,
        endpoint: format!("opc.tcp://127.0.0.1:{port}/opencap"),
        anonymous: true,
        update_ms: 20,
        ..OpcUaServerCfg::default()
    };
    let north = OpcUaNorth::new(cfg, vec![dev], &|_| None).unwrap().with_listener(listener);
    let status = DeviceStatusReader::new(|_| Some(HealthStatus { state: State::Ok, last_good: None, errors: 0 }));
    let mut ctx = NorthContext::new("opcua", store.reader(), status);
    let shutdown = CancellationToken::new();
    ctx.shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        if let Err(e) = Box::new(north).run(ctx).await {
            panic!("plugin: {e}")
        }
    });
    let (s, _h) = connect(port).await;

    // the tags are where the dotted names put them, as without group objects
    let speed = read_attr(&s, &nid("SITE.PLC.Pump.Speed"), AttributeId::Value).await;
    assert_eq!(speed.value, Some(Variant::from(1450u16)));
    let temp = read_attr(&s, &nid("SITE.PLC.Pump.Motor.Temp"), AttributeId::Value).await;
    assert_eq!(temp.value, Some(Variant::from(61u16)));

    // the device holds its groups (the empty ones too) and its tags; the diagnostics folder is the server's own
    let under: Vec<(String, NodeClass)> =
        children(&s, &nid("SITE.PLC")).await.into_iter().filter(|(n, _)| !n.starts_with('_')).collect();
    assert_eq!(
        under,
        [
            ("Later".to_string(), NodeClass::Object),
            ("Level".to_string(), NodeClass::Variable),
            ("Pump".to_string(), NodeClass::Object),
            ("Spare".to_string(), NodeClass::Object),
        ]
    );
    assert_eq!(children(&s, &nid("SITE.PLC.Later")).await, [("On".to_string(), NodeClass::Object)]);
    assert_eq!(children(&s, &nid("SITE.PLC.Later.On")).await, []);
    assert_eq!(children(&s, &nid("SITE.PLC.Spare")).await, []);
    assert_eq!(
        children(&s, &nid("SITE.PLC.Pump")).await,
        [("Motor".to_string(), NodeClass::Object), ("Speed".to_string(), NodeClass::Variable)]
    );

    // a group object's description is the Description attribute of its folder; a group without one has none
    assert_eq!(description(&s, "SITE.PLC.Pump").await, "Feed pump 1");
    assert_eq!(description(&s, "SITE.PLC.Spare").await, "nothing wired yet");
    assert_eq!(description(&s, "SITE.PLC.Pump.Motor").await, "");
    assert_eq!(description(&s, "SITE.PLC.Later.On").await, "");

    shutdown.cancel();
    let _ = task.await;
}
