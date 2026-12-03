//! IF-09: tag properties as standard OPC UA properties and attributes, and write refusal for every node.

mod common;

use opcua::types::{
    AttributeId, BrowseDescription, BrowseDirection, BrowseResultMask, DataChangeFilter, DataChangeTrigger,
    DeadbandType, EUInformation, ExtensionObject, MonitoredItemCreateRequest, MonitoringMode, MonitoringParameters,
    NodeClass, NodeId, ObjectId, Range, ReferenceTypeId, StatusCode, TimestampsToReturn, Variant, WriteValue,
};
use opcua::client::DataChangeCallback;
use std::time::Duration;

use common::*;

fn browse_desc(id: &NodeId) -> BrowseDescription {
    BrowseDescription {
        node_id: id.clone(),
        browse_direction: BrowseDirection::Forward,
        reference_type_id: ReferenceTypeId::HierarchicalReferences.into(),
        include_subtypes: true,
        node_class_mask: 0,
        result_mask: BrowseResultMask::All as u32,
    }
}

async fn children(s: &opcua::client::Session, id: &NodeId) -> Vec<String> {
    let r = s.browse(&[browse_desc(id)], 0, None).await.unwrap();
    let mut names: Vec<String> = r[0]
        .references
        .clone()
        .unwrap_or_default()
        .iter()
        .map(|x| x.browse_name.name.to_string())
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scaled_tag_exposes_eurange_engineering_units_and_description() {
    let r = rig(2, |_| {}).await;
    let (s, _h) = connect(r.port).await;
    let level = nid("SITE.PLC.Level");
    // the properties are children of the tag, as KEPServerEX shows them
    assert_eq!(children(&s, &level).await, ["EURange", "EngineeringUnits"]);
    let range = read_attr(&s, &nid("SITE.PLC.Level.EURange"), AttributeId::Value).await;
    let Some(Variant::ExtensionObject(eo)) = range.value else { panic!("EURange is a Range: {range:?}") };
    let range = eo.inner_as::<Range>().expect("a Range").clone();
    assert_eq!((range.low, range.high), (0.0, 100.0));
    let units = read_attr(&s, &nid("SITE.PLC.Level.EngineeringUnits"), AttributeId::Value).await;
    let Some(Variant::ExtensionObject(eo)) = units.value else { panic!("EngineeringUnits: {units:?}") };
    let eu = eo.inner_as::<EUInformation>().expect("an EUInformation").clone();
    assert_eq!((eu.display_name.text.as_ref(), eu.unit_id), ("%", 0x5031));
    // description, data type and access are attributes of the variable
    let d = read_attr(&s, &level, AttributeId::Description).await;
    let Some(Variant::LocalizedText(text)) = d.value else { panic!("Description: {d:?}") };
    assert_eq!(text.text.as_ref(), "Tank level");
    let dt = read_attr(&s, &level, AttributeId::DataType).await;
    assert_eq!(dt.value, Some(Variant::from(NodeId::from(opcua::types::DataTypeId::Double))));
    let al = read_attr(&s, &level, AttributeId::UserAccessLevel).await;
    assert_eq!(al.value, Some(Variant::from(1u8)), "CurrentRead only");
    // a tag without scaling has no properties, and the device holds groups and tags only
    assert_eq!(children(&s, &nid("SITE.PLC.Raw")).await, Vec::<String>::new());
    assert_eq!(children(&s, &nid("SITE.PLC")).await, ["G", "Level", "Raw"]);
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_percent_deadband_works_on_a_tag_with_a_range_and_is_refused_on_one_without() {
    let r = rig(1, |_| {}).await;
    let (s, _h) = connect(r.port).await;
    let sub = s
        .create_subscription(Duration::from_millis(200), 60, 10, 0, 0, true, DataChangeCallback::new(|_, _| {}))
        .await
        .unwrap();
    let with = |path: &str, handle: u32| MonitoredItemCreateRequest {
        item_to_monitor: rv(&nid(path), AttributeId::Value),
        monitoring_mode: MonitoringMode::Reporting,
        requested_parameters: MonitoringParameters {
            client_handle: handle,
            sampling_interval: 100.0,
            filter: ExtensionObject::from_message(DataChangeFilter {
                trigger: DataChangeTrigger::StatusValue,
                deadband_type: DeadbandType::Percent as u32,
                deadband_value: 10.0,
            }),
            queue_size: 1,
            discard_oldest: true,
        },
    };
    let res = s
        .create_monitored_items(sub, TimestampsToReturn::Both, vec![with("SITE.PLC.Level", 1), with("SITE.PLC.Raw", 2)])
        .await
        .unwrap();
    assert!(res[0].result.status_code.is_good(), "{:?}", res[0].result.status_code);
    assert_eq!(res[1].result.status_code, StatusCode::BadDeadbandFilterInvalid, "no range, no percent");
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_can_be_written_by_anyone_variable_property_or_attribute() {
    let r = rig_env(
        1,
        |c| {
            c.anonymous = true;
            c.username_env = Some("U".into());
            c.password_env = Some("P".into());
        },
        &|n| Some(if n == "U" { "operator".into() } else { "pw".into() }),
    )
    .await;
    let (s, _h) = connect(r.port).await;
    let w = |path: &str, attr: AttributeId, v: Variant| WriteValue {
        node_id: nid(path),
        attribute_id: attr as u32,
        index_range: Default::default(),
        value: opcua::types::DataValue::value_only(v),
    };
    let out = s
        .write(&[
            w("SITE.PLC.Raw", AttributeId::Value, Variant::from(1i16)),
            w("SITE.PLC.Level", AttributeId::Value, Variant::from(1.0f64)),
            w("SITE.PLC.Level.EURange", AttributeId::Value, Variant::from(1i32)),
            w("SITE.PLC.Raw", AttributeId::DisplayName, Variant::from("x")),
            w("SITE.PLC.G", AttributeId::Value, Variant::from(1i32)),
            w("SITE.PLC.Nope", AttributeId::Value, Variant::from(1i32)),
        ])
        .await
        .unwrap();
    assert_eq!(out[0], StatusCode::BadNotWritable);
    assert_eq!(out[1], StatusCode::BadNotWritable);
    assert_eq!(out[2], StatusCode::BadNotWritable);
    assert!(!out[3].is_good() && !out[4].is_good());
    assert_eq!(out[5], StatusCode::BadNodeIdUnknown);
    // the value is what the device said, not what was written
    let v = read_attr(&s, &nid("SITE.PLC.Raw"), AttributeId::Value).await;
    assert_eq!(v.value, Some(Variant::from(-4i16)));
    let _ = (NodeClass::Variable, ObjectId::ObjectsFolder);
    r.stop().await;
}
