//! Presets are byte-identical to the MQTT agent (RFC 0006 section 8, the P1 gate): the 200+ cases recorded from the
//! Python reference for the agent's payload (`opencap-north/tests/golden/payload_cases.json`) are run through the
//! `subdevice_json` preset as a stream's frame, and the bytes must be the agent's. The IoT Gateway preset is checked
//! against `build_iotgw` on the same cases.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::{json, Value as Json};

use opencap_core::config::{Device, PayloadCfg};
use opencap_core::store::Snapshot;
use opencap_core::value::{Quality, TagValue, Value};
use opencap_core::FIRM_VERSION;
use opencap_north::payload_iotgw::build_iotgw;
use opencap_streams::frame::{iso, value_json, QualityClass};
use opencap_streams::preset::{PresetEnv, PresetShaper};

fn dec_value(v: &Json) -> Option<Value> {
    let x = &v["v"];
    Some(match v["t"].as_str().unwrap() {
        "none" => return None,
        "bool" => Value::Bool(x.as_bool().unwrap()),
        "int" => {
            let s = x.as_str().unwrap();
            s.parse::<i64>().map(Value::Int).unwrap_or_else(|_| Value::UInt(s.parse().unwrap()))
        }
        "float" => Value::Float(x.as_str().unwrap().parse().unwrap()),
        "str" => Value::Str(x.as_str().unwrap().to_string()),
        "list" => Value::List(x.as_array().unwrap().iter().map(|e| dec_value(e).unwrap()).collect()),
        other => panic!("unknown tag {other}"),
    })
}

fn quality(s: &str) -> Quality {
    match s {
        "good" => Quality::Good,
        "bad_comm" => Quality::BadComm,
        "bad_config" => Quality::BadConfig,
        "bad_decode" => Quality::BadDecode,
        _ => Quality::Stale,
    }
}

fn ts(v: &Json) -> Option<DateTime<Utc>> {
    v.as_str().map(|s| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc))
}

fn golden() -> Json {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/opencap-north/tests/golden/payload_cases.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// What a trigger would hand over for `values`: one sample per tag the cache holds, in the cache's order.
fn frame_of(device: &Device, values: &Snapshot, at: DateTime<Utc>) -> Json {
    let samples: Vec<Json> = values
        .iter()
        .map(|(name, tv)| {
            json!({"channel": device.channel, "device": device.name, "tag": name,
                   "path": format!("{}/{}/{name}", device.channel, device.name), "dtype": "float64",
                   "value": tv.value.as_ref().map(value_json).unwrap_or(Json::Null),
                   "quality": QualityClass::of(tv).as_str(),
                   "ts": iso(tv.source_ts.unwrap_or(at))})
        })
        .collect();
    json!({"trigger": "interval", "at": iso(at), "resync": false, "stream": "s", "samples": samples, "changed": []})
}

fn env(device: &Device, cfg: &PayloadCfg, secure: bool) -> Arc<PresetEnv> {
    Arc::new(PresetEnv {
        devices: [(format!("{}/{}", device.channel, device.name), device.clone())].into(),
        payload: cfg.clone(),
        secure_connections: if secure { HashSet::from(["c".to_string()]) } else { HashSet::new() },
    })
}

#[test]
fn subdevice_json_preset_is_the_agents_bytes_on_every_golden_case() {
    let g = golden();
    let py_version = g["firm_version"].as_str().unwrap();
    let cases = g["payload"].as_array().unwrap();
    assert!(cases.len() > 200);
    let (mut failures, mut skipped) = (Vec::new(), 0);
    for (i, case) in cases.iter().enumerate() {
        let device: Device = serde_json::from_value(case["device"].clone()).unwrap();
        let cfg: PayloadCfg = serde_json::from_value(case["cfg"].clone()).unwrap();
        let values = Snapshot::from_pairs(
            &device.id,
            case["values"].as_object().unwrap().iter().map(|(name, tv)| {
                (
                    name.clone(),
                    TagValue::new(
                        dec_value(&tv["value"]),
                        quality(tv["quality"].as_str().unwrap()),
                        ts(&tv["source_ts"]),
                    ),
                )
            }),
        );
        let at = ts(&case["now"]).unwrap();
        let shaper = PresetShaper::new(
            "subdevice_json",
            "site/{{device | slug}}/data",
            "c",
            env(&device, &cfg, case["is_secure"].as_bool().unwrap()),
        )
        .unwrap();
        let out = shaper.shape(&frame_of(&device, &values, at)).unwrap();
        if case["values"].as_object().unwrap().is_empty() {
            // a frame without a sample is never fired by a trigger; the agent's "everything bad" message has no stream
            assert!(out.messages.is_empty(), "case {i}");
            skipped += 1;
            continue;
        }
        assert_eq!(out.messages.len(), 1, "case {i}");
        let got = String::from_utf8(out.messages[0].payload.clone()).unwrap();
        let expected = case["expected"]
            .as_str()
            .unwrap()
            .replace(&format!("\"FirmVersion\":\"{py_version}\""), &format!("\"FirmVersion\":\"{FIRM_VERSION}\""));
        if got != expected {
            failures.push(format!("case {i}:\n  python: {expected}\n  preset: {got}"));
        }
    }
    assert!(failures.is_empty(), "{} of {} cases differ:\n{}", failures.len(), cases.len(), failures.join("\n"));
    assert!(cases.len() - skipped > 200, "only {} cases compared", cases.len() - skipped);
}

#[test]
fn iotgw_json_preset_is_the_agents_bytes_on_every_golden_case() {
    let g = golden();
    let mut n = 0;
    for (i, case) in g["payload"].as_array().unwrap().iter().enumerate() {
        let device: Device = serde_json::from_value(case["device"].clone()).unwrap();
        let cfg: PayloadCfg = serde_json::from_value(case["cfg"].clone()).unwrap();
        let values = Snapshot::from_pairs(
            &device.id,
            case["values"].as_object().unwrap().iter().map(|(name, tv)| {
                // the IoT Gateway message carries a tag's own time: whole milliseconds, as a frame holds them
                let t = ts(&tv["source_ts"]).map(|t| DateTime::from_timestamp_millis(t.timestamp_millis()).unwrap());
                (name.clone(), TagValue::new(dec_value(&tv["value"]), quality(tv["quality"].as_str().unwrap()), t))
            }),
        );
        let at = ts(&case["now"]).unwrap();
        let at = DateTime::from_timestamp_millis(at.timestamp_millis()).unwrap();
        let shaper = PresetShaper::new("iotgw_json", "gw/{{device | slug}}", "c", env(&device, &cfg, false)).unwrap();
        let out = shaper.shape(&frame_of(&device, &values, at)).unwrap();
        if case["values"].as_object().unwrap().is_empty() {
            assert!(out.messages.is_empty(), "case {i}");
            continue;
        }
        let expected = build_iotgw(&device, &values, &cfg, at);
        assert_eq!(out.messages.len(), 1, "case {i}");
        assert_eq!(String::from_utf8_lossy(&out.messages[0].payload), String::from_utf8_lossy(&expected), "case {i}");
        n += 1;
    }
    assert!(n > 200);
}

#[test]
fn a_frame_of_two_devices_is_two_messages_each_on_its_own_topic_and_unknown_things_are_refused() {
    let g = golden();
    let case = &g["payload"][0];
    let d1: Device = serde_json::from_value(case["device"].clone()).unwrap();
    let cfg: PayloadCfg = serde_json::from_value(case["cfg"].clone()).unwrap();
    let mut d2 = d1.clone();
    d2.name = "Other".into();
    d2.id = format!("{}/Other", d2.channel);
    let e = Arc::new(PresetEnv {
        devices: [
            (format!("{}/{}", d1.channel, d1.name), d1.clone()),
            (format!("{}/{}", d2.channel, d2.name), d2.clone()),
        ]
        .into(),
        payload: cfg,
        secure_connections: HashSet::new(),
    });
    let at = ts(&case["now"]).unwrap();
    let sample = |d: &Device| {
        json!({"channel": d.channel, "device": d.name, "tag": d.tags[0].name, "path": "p", "dtype": "float64",
               "value": 1.5, "quality": "good", "ts": iso(at)})
    };
    let frame = json!({"trigger": "interval", "at": iso(at), "resync": false, "stream": "s",
                       "samples": [sample(&d1), sample(&d2), sample(&d1)], "changed": []});
    let out = PresetShaper::new("iotgw_json", "gw/{{device | slug}}", "c", e.clone()).unwrap().shape(&frame).unwrap();
    let topics: Vec<_> = out.messages.iter().map(|m| m.topic.clone().unwrap()).collect();
    assert_eq!(topics, [format!("gw/{}", opencap_core::config::slug(&d1.name)), "gw/other".to_string()]);

    // a device that is not in the project is a warning, not a message
    let mut f2 = frame.clone();
    f2["samples"][0]["device"] = json!("Nobody");
    let out = PresetShaper::new("iotgw_json", "gw/x", "c", e.clone()).unwrap().shape(&f2).unwrap();
    assert!(out.warnings.iter().any(|w| w.contains("Nobody")), "{:?}", out.warnings);

    assert!(PresetShaper::new("sparkplug_b", "t", "c", e.clone()).unwrap_err().to_string().contains("own agent"));
    assert!(PresetShaper::new("nope", "t", "c", e).unwrap_err().to_string().contains("unknown preset"));
}
