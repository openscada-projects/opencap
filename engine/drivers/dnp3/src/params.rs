//! Typed view of `Device.params` for dnp3 (docs/driver_params.md). Unknown keys are ignored; `null` means the
//! default. Defaults follow KEPServerEX's DNP3 Client where it has the setting.

use serde_json::{Map, Value as Json};

use opencap_core::config::Device;
use opencap_core::pyfmt::py_repr_json;
use opencap_dnp3::app::Classes;

/// Highest data link address a station may use (65520..65535 are reserved).
pub const MAX_ADDRESS: i64 = 65_519;
pub const ANALOG_VARIATIONS: std::ops::RangeInclusive<i64> = 0..=6;

/// Which time an event's value is stamped with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceTime {
    /// The outstation's, unless it says its clock is not set (IIN1.4 NEED_TIME, or an unsynchronised time base).
    Auto,
    Always,
    /// The time the reply arrived.
    Never,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DnpParams {
    pub master_address: u16,
    pub outstation_address: u16,
    /// Seconds between integrity polls; 0 = only at connect and when the outstation calls for one.
    pub integrity_interval_s: u32,
    /// The classes an event poll asks for. None selected: every scan reads class 0 (static data) instead.
    pub event_classes: Classes,
    /// Send ENABLE_UNSOLICITED for the selected classes after connecting.
    pub unsolicited: bool,
    /// 0: the outstation's default static analog variation; 1..6: also ask for g30 in this variation.
    pub analog_variation: u8,
    pub device_time: DeviceTime,
}

fn get<'a>(p: &'a Map<String, Json>, key: &str) -> Option<&'a Json> {
    p.get(key).filter(|v| !v.is_null())
}

fn int(p: &Map<String, Json>, key: &str, lo: i64, hi: i64, default: i64) -> Result<i64, String> {
    match get(p, key) {
        None => Ok(default),
        Some(v) => match v.as_i64() {
            Some(n) if (lo..=hi).contains(&n) => Ok(n),
            Some(n) => Err(format!("dnp3 param {key}={n}: must be {lo}..{hi}")),
            None => Err(format!("dnp3 param {key}={}: expected an integer", py_repr_json(v))),
        },
    }
}

fn boolean(p: &Map<String, Json>, key: &str, default: bool) -> Result<bool, String> {
    match get(p, key) {
        None => Ok(default),
        Some(Json::Bool(b)) => Ok(*b),
        Some(v) => Err(format!("dnp3 param {key}={}: expected true or false", py_repr_json(v))),
    }
}

impl DnpParams {
    pub fn from_device(device: &Device) -> Result<Self, String> {
        let p = &device.params;
        let master_address = int(p, "master_address", 0, MAX_ADDRESS, 3)? as u16;
        let outstation_address = int(p, "outstation_address", 0, MAX_ADDRESS, 4)? as u16;
        if master_address == outstation_address {
            return Err(format!(
                "dnp3: master_address and outstation_address are both {master_address}; they must differ"
            ));
        }
        let device_time = match get(p, "device_time") {
            None => DeviceTime::Auto,
            Some(v) => match v.as_str() {
                Some("auto") => DeviceTime::Auto,
                Some("always") => DeviceTime::Always,
                Some("never") => DeviceTime::Never,
                _ => return Err(format!("dnp3 param device_time={}: must be auto, always or never", py_repr_json(v))),
            },
        };
        Ok(Self {
            master_address,
            outstation_address,
            integrity_interval_s: int(p, "integrity_interval_s", 0, 2_592_000, 3600)? as u32,
            event_classes: Classes {
                c1: boolean(p, "class1_events", true)?,
                c2: boolean(p, "class2_events", true)?,
                c3: boolean(p, "class3_events", true)?,
            },
            unsolicited: boolean(p, "unsolicited", false)?,
            analog_variation: int(p, "analog_variation", *ANALOG_VARIATIONS.start(), *ANALOG_VARIATIONS.end(), 0)?
                as u8,
            device_time,
        })
    }
}
