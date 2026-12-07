//! The built-in presets (RFC 0006 section 8): `subdevice_json` and `iotgw_json`.
//!
//! A preset does not go through a template. It rebuilds each device's values from the frame and calls the same
//! builders as the MQTT agent (`opencap_north::payload::{build_payload, encode}` and `payload_iotgw::build_iotgw`),
//! so the bytes are those of the agent by construction (golden test: `tests/preset_golden.rs`).
//!
//! What a frame must carry for that: the device's enabled tags (an interval trigger on `Channel/Device/**`). A tag
//! the frame does not carry is a bad tag, as a tag the cache has no good value for is in the agent. A frame with
//! several devices gives one message per device, in the order the devices first appear. The topic is the stream's
//! `sink.topic`, rendered for that device (the preset only shapes the payload). `sparkplug_b` is not a preset of a
//! stream: Sparkplug keeps its own state machine (RFC 0006 section 8).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use opencap_core::config::streams::ContentType;
use opencap_core::config::{Device, PayloadCfg};
use opencap_core::store::Snapshot;
use opencap_core::value::{Quality, TagValue, Value};
use opencap_north::payload::{build_payload, encode};
use opencap_north::payload_iotgw::build_iotgw;
use serde_json::Value as Json;

use crate::shape::{Message, ShapeError, Shaped, TemplateShaper};

/// The presets a stream can name.
pub const PRESETS: &[&str] = &["subdevice_json", "iotgw_json"];

/// What a preset needs from the node: the devices (tag order, `publish` settings), the payload settings, and
/// which connections are secure (TLS), for `isSecure`.
#[derive(Debug, Clone, Default)]
pub struct PresetEnv {
    /// `Channel/Device` -> the device.
    pub devices: HashMap<String, Device>,
    pub payload: PayloadCfg,
    pub secure_connections: HashSet<String>,
}

impl PresetEnv {
    /// The environment for a node: the devices of `channels`, the payload settings and the connections that use TLS.
    pub fn new(
        channels: &[opencap_core::config::Channel],
        payload: &PayloadCfg,
        connections: &std::collections::BTreeMap<String, opencap_core::config::streams::ConnectionCfg>,
    ) -> PresetEnv {
        use opencap_core::config::streams::ConnectionCfg;
        PresetEnv {
            devices: channels
                .iter()
                .flat_map(|c| c.devices.iter().map(|d| (format!("{}/{}", c.name, d.name), d.clone())))
                .collect(),
            payload: payload.clone(),
            secure_connections: connections
                .iter()
                .filter(|(_, c)| matches!(c, ConnectionCfg::Mqtt { tls: true, .. }))
                .map(|(n, _)| n.clone())
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    SubDevice,
    IotGw,
}

#[derive(Debug, Clone)]
pub struct PresetShaper {
    kind: Kind,
    topic: TemplateShaper,
    env: std::sync::Arc<PresetEnv>,
    secure: bool,
}

impl PresetShaper {
    /// `name` is one of [`PRESETS`]; `topic` is the stream's MQTT topic template; `connection` is the stream's.
    pub fn new(
        name: &str,
        topic: &str,
        connection: &str,
        env: std::sync::Arc<PresetEnv>,
    ) -> Result<PresetShaper, ShapeError> {
        let kind = match name {
            "subdevice_json" => Kind::SubDevice,
            "iotgw_json" => Kind::IotGw,
            "sparkplug_b" => return Err(ShapeError::Compile(
                "preset \"sparkplug_b\" is not a stream shape: Sparkplug B is its own agent (sparkplug: in node.yaml)"
                    .into(),
            )),
            other => {
                return Err(ShapeError::Compile(format!(
                    "unknown preset {other:?}; the presets are {}",
                    PRESETS.join(", ")
                )))
            }
        };
        let secure = env.secure_connections.contains(connection);
        // the payload is not a template: this only renders the topic
        let topic = TemplateShaper::new(ContentType::Text, "x", Some(topic))?;
        Ok(PresetShaper { kind, topic, env, secure })
    }

    pub fn shape(&self, frame: &Json) -> Result<Shaped, ShapeError> {
        let at = frame["at"]
            .as_str()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc))
            .ok_or_else(|| ShapeError::Render("preset: the frame has no valid \"at\"".into()))?;
        let samples = frame["samples"].as_array().map(Vec::as_slice).unwrap_or_default();
        // samples per device, in order of first appearance
        let mut order: Vec<String> = Vec::new();
        let mut per: HashMap<String, Vec<&Json>> = HashMap::new();
        for s in samples {
            let (Some(ch), Some(dev)) = (s["channel"].as_str(), s["device"].as_str()) else { continue };
            let id = format!("{ch}/{dev}");
            if !per.contains_key(&id) {
                order.push(id.clone());
            }
            per.entry(id).or_default().push(s);
        }
        let mut out = Shaped::default();
        for id in order {
            let Some(device) = self.env.devices.get(&id) else {
                out.warnings.push(format!("preset: {id} is not a device of this project"));
                continue;
            };
            let mine = &per[&id];
            let snapshot = snapshot_of(device, mine);
            let payload = match self.kind {
                Kind::SubDevice => {
                    let p = build_payload(device, &snapshot, &self.env.payload, self.secure, Some(at))
                        .map_err(|e| ShapeError::Render(format!("preset: {e}")))?;
                    encode(&p)
                }
                Kind::IotGw => build_iotgw(device, &snapshot, &self.env.payload, at),
            };
            // the topic is rendered from this device's part of the frame
            let mut sub = frame.clone();
            sub["samples"] = Json::Array(mine.iter().map(|s| (*s).clone()).collect());
            let topic = self.topic.shape(&sub)?;
            out.warnings.extend(topic.warnings);
            let Some(t) = topic.messages.into_iter().next() else { continue };
            out.messages.push(Message {
                payload,
                topic: t.topic,
                content_type: Some("application/json".into()),
                ..Default::default()
            });
        }
        out.warnings.sort();
        out.warnings.dedup();
        Ok(out)
    }
}

/// The values of one device's samples as the cache would hold them.
fn snapshot_of(device: &Device, samples: &[&Json]) -> Snapshot {
    let pairs = samples.iter().filter_map(|s| {
        let name = s["tag"].as_str()?;
        let ts = s["ts"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok()).map(|t| t.with_timezone(&Utc));
        let value = value_of(&s["value"]);
        let quality = match s["quality"].as_str() {
            Some("good") => Quality::Good,
            Some("uncertain") => Quality::Stale,
            _ => Quality::BadComm,
        };
        Some((name.to_string(), TagValue::new(value, quality, ts)))
    });
    Snapshot::from_pairs(&format!("{}/{}", device.channel, device.name), pairs)
}

/// A JSON number is a float when it is one in the frame (`Value::Float` is written as a float, an integer as an
/// integer), so the value the agent would have formatted is the value this formats.
fn value_of(j: &Json) -> Option<Value> {
    Some(match j {
        Json::Null => return None,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => Value::Int(i),
            (None, Some(u)) => Value::UInt(u),
            _ => Value::Float(n.as_f64()?),
        },
        Json::String(s) => Value::Str(s.clone()),
        Json::Array(a) => Value::List(a.iter().map(value_of).collect::<Option<Vec<_>>>()?),
        Json::Object(_) => return None,
    })
}
