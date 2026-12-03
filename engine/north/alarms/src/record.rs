//! What opencap keeps about one condition, and one row of its history (`docs/spec/alarms.md` sections 6 and 8).

use serde_json::{json, Value as Json};

use opencap_core::config::alarms::{split_tag_path, ConditionKind};

use crate::machine::{AlarmState, Event};

/// The severity band's name (spec section 8).
pub fn priority(severity: i64) -> &'static str {
    match severity {
        i64::MIN..=250 => "low",
        251..=500 => "medium",
        501..=750 => "high",
        _ => "critical",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// `<alarm id>:<condition>`.
    pub key: String,
    pub alarm: String,
    pub condition: ConditionKind,
    pub tag: String,
    pub state: AlarmState,
    pub severity: i64,
    pub message: String,
    /// The tag's value at the last change.
    pub value: Json,
    pub quality: String,
    pub occurrence: u64,
    /// ISO-8601 UTC with milliseconds.
    pub active_since: Option<String>,
    pub cleared_at: Option<String>,
    pub ack_by: Option<String>,
    pub ack_at: Option<String>,
    pub comment: Option<String>,
    pub last_change: String,
}

impl Record {
    /// `Channel/Device` of the tag.
    pub fn device(&self) -> &str {
        split_tag_path(&self.tag).map_or("", |(d, _)| d)
    }

    /// The item of the API (spec section 8).
    pub fn to_json(&self) -> Json {
        json!({
            "key": self.key,
            "alarm": self.alarm,
            "condition": self.condition.as_str(),
            "tag": self.tag,
            "state": self.state.as_str(),
            "severity": self.severity,
            "priority": priority(self.severity),
            "message": self.message,
            "value": self.value,
            "quality": self.quality,
            "occurrence": self.occurrence,
            "active_since": self.active_since,
            "cleared_at": self.cleared_at,
            "ack_by": self.ack_by,
            "ack_at": self.ack_at,
            "comment": self.comment,
            "last_change": self.last_change,
        })
    }
}

/// One change of one condition, as recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRow {
    /// Never reused; the order of the changes.
    pub seq: i64,
    pub event: Event,
    /// Who acknowledged (an `acknowledged` row only).
    pub who: Option<String>,
    /// The condition after the change; `last_change` is the time of the change.
    pub record: Record,
}

impl HistoryRow {
    pub fn to_json(&self) -> Json {
        let mut v = self.record.to_json();
        v["seq"] = json!(self.seq);
        v["event"] = json!(self.event.as_str());
        v["time"] = json!(self.record.last_change);
        v["who"] = json!(self.who);
        v
    }
}
