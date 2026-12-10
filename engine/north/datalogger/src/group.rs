//! One log group at work: which tags it logs, when it fires and what the rows hold (`docs/spec/data-logger.md`
//! sections 3 and 4). Pure: readings come from a function, time is given.

use std::collections::HashMap;

use chrono::{DateTime, SecondsFormat, Utc};

use opencap_core::config::logger::{Layout, LogGroup, LogTrigger};
use opencap_core::config::streams::QualityFilter;
use opencap_core::config::{Channel, DType};
use opencap_core::value::{Quality, TagValue, Value};
use opencap_streams::catalog::{Catalog, Selector};

use crate::record::{Cell, ColType, Column, Record};

/// The largest integer a double holds exactly.
const EXACT: u64 = 1 << 53;

/// One tag a group logs.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub path: String,
    pub device: String,
    pub tag: String,
    /// The type of its wide column.
    pub column: ColType,
}

/// What was last logged of one item.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    quality: Quality,
    value: Option<Value>,
}

#[derive(Debug)]
pub struct Group {
    spec: LogGroup,
    items: Vec<Item>,
    /// device id -> indices of its items.
    by_device: HashMap<String, Vec<usize>>,
    quality: QualityFilter,
    last: Vec<Option<Seen>>,
    /// Monotonic milliseconds of the last row.
    last_row: Option<i64>,
}

/// The value of one tag of one device, as the tag store holds it.
pub trait Readings {
    fn read(&self, device: &str, tag: &str) -> Option<TagValue>;
}

impl<F: Fn(&str, &str) -> Option<TagValue>> Readings for F {
    fn read(&self, device: &str, tag: &str) -> Option<TagValue> {
        self(device, tag)
    }
}

/// `None` for an item whose tag is not in the running configuration (a wide column that stays empty).
fn read_item(item: &Item, values: &impl Readings) -> Option<TagValue> {
    if item.device.is_empty() {
        return None;
    }
    values.read(&item.device, &item.tag)
}

/// The wide column type of a tag: a scaled number is a float whatever it was on the wire. A `date` tag is a timestamp
/// column (D-470); the 8-bit and BCD dtypes are integers.
fn column_type(dtype: DType, scaled: bool) -> ColType {
    match dtype {
        DType::Bool => ColType::Bool,
        DType::String => ColType::Text,
        DType::Date => ColType::Time,
        DType::Float32 | DType::Float64 => ColType::Float,
        _ if scaled => ColType::Float,
        DType::Uint64 => ColType::Numeric,
        _ => ColType::Int,
    }
}

pub fn time_cell(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// Never read since the start: there is nothing to say yet.
fn never_read(v: &TagValue) -> bool {
    v.quality == Quality::Stale && v.source_ts.is_none()
}

fn differs(prev: Option<&Seen>, now: &TagValue, deadband: f64) -> bool {
    if never_read(now) {
        return false;
    }
    let Some(prev) = prev else { return true };
    if prev.quality != now.quality {
        return true;
    }
    if now.quality != Quality::Good {
        return false;
    }
    let number = |v: &Value| match v {
        Value::Bool(_) => None,
        v => v.as_f64(),
    };
    match (&prev.value, &now.value) {
        (Some(a), Some(b)) => match (number(a), number(b)) {
            (Some(x), Some(y)) if x.is_nan() && y.is_nan() => false,
            (Some(x), Some(y)) => x.is_nan() || y.is_nan() || (y - x).abs() > deadband,
            _ => a != b,
        },
        (a, b) => a != b,
    }
}

fn finite(f: f64) -> Cell {
    f.is_finite().then(|| f.to_string())
}

/// `value` and `text` of a narrow row.
fn narrow_value(v: &Value) -> (Cell, Cell) {
    match v {
        Value::Bool(b) => (Some(u8::from(*b).to_string()), None),
        Value::Int(i) => (finite(*i as f64), (i.unsigned_abs() > EXACT).then(|| i.to_string())),
        Value::UInt(u) => (finite(*u as f64), (*u > EXACT).then(|| u.to_string())),
        Value::Float(f) => (finite(*f), None),
        Value::Str(s) => (None, Some(s.clone())),
        Value::List(_) => (None, Some(v.to_json().to_string())),
    }
}

/// The cell of a wide column; empty when the value is not of its kind.
fn wide_value(kind: ColType, v: &Value) -> Cell {
    match (kind, v) {
        (ColType::Bool, Value::Bool(b)) => Some(b.to_string()),
        (ColType::Bool, Value::Int(i)) => Some((*i != 0).to_string()),
        (ColType::Int, Value::Int(i)) => Some(i.to_string()),
        (ColType::Int, Value::UInt(u)) => i64::try_from(*u).ok().map(|i| i.to_string()),
        (ColType::Int, Value::Bool(b)) => Some(u8::from(*b).to_string()),
        (ColType::Int, Value::Float(f)) => {
            (f.is_finite() && f.fract() == 0.0 && f.abs() <= EXACT as f64).then(|| (*f as i64).to_string())
        }
        (ColType::Numeric, Value::UInt(u)) => Some(u.to_string()),
        (ColType::Numeric, Value::Int(i)) => (*i >= 0).then(|| i.to_string()),
        (ColType::Float, Value::Bool(b)) => Some(u8::from(*b).to_string()),
        (ColType::Float, v) => v.as_f64().and_then(finite),
        // a date tag's value is ISO 8601 text; the column is a timestamp
        (ColType::Time, Value::Str(s)) => opencap_core::dtypes::parse_date(s).map(time_cell),
        (ColType::Time, _) => None,
        (ColType::Text, Value::Str(s)) => Some(s.clone()),
        (ColType::Text, v) => Some(v.to_json().to_string()),
        _ => None,
    }
}

impl Group {
    /// Resolve the group's tags in the running channels (derived tags' virtual channels included).
    pub fn new(spec: LogGroup, channels: &[Channel]) -> Result<Group, String> {
        let mut types: HashMap<String, (String, String, ColType)> = HashMap::new();
        for ch in channels.iter().filter(|c| c.enabled) {
            for d in ch.devices.iter().filter(|d| d.enabled) {
                for t in d.tags.iter().filter(|t| t.enabled) {
                    // an array tag is one text column holding the JSON list (D-471): a column per element would
                    // change the table when the array's length does
                    let array = opencap_core::config::arrays::tag_dims(&d.driver, t).ok().flatten().is_some();
                    let column = if array { ColType::Text } else { column_type(t.dtype, t.scale.is_some()) };
                    types.insert(format!("{}/{}", d.id, t.name), (d.id.clone(), t.name.clone(), column));
                }
            }
        }
        let item = |path: &str| {
            types.get(path).map(|(device, tag, column)| Item {
                path: path.to_string(),
                device: device.clone(),
                tag: tag.clone(),
                column: *column,
            })
        };
        let selector = Selector::new(&spec.select)?;
        let items: Vec<Item> = match spec.layout {
            // the order of `include` is the order of the columns; a tag that is not there keeps its (empty) column
            Layout::Wide => spec
                .select
                .include
                .iter()
                .map(|p| {
                    item(p).unwrap_or_else(|| Item {
                        path: p.clone(),
                        device: String::new(),
                        tag: String::new(),
                        column: ColType::Text,
                    })
                })
                .collect(),
            Layout::Narrow => {
                let catalog = Catalog::from_channels(channels);
                selector.resolve(&catalog).into_iter().filter_map(|i| item(&catalog.get(i)?.path)).collect()
            }
        };
        let mut by_device: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, it) in items.iter().enumerate().filter(|(_, it)| !it.device.is_empty()) {
            by_device.entry(it.device.clone()).or_default().push(i);
        }
        let last = vec![None; items.len()];
        Ok(Group { quality: selector.quality(), spec, items, by_device, last, last_row: None })
    }

    pub fn spec(&self) -> &LogGroup {
        &self.spec
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn devices(&self) -> impl Iterator<Item = &str> {
        self.by_device.keys().map(String::as_str)
    }

    /// The period of an interval group.
    pub fn every_ms(&self) -> Option<i64> {
        match self.spec.trigger {
            LogTrigger::Interval { every_ms } => Some(every_ms),
            LogTrigger::OnChange { .. } => None,
        }
    }

    /// When an on_change group's heartbeat is due.
    pub fn heartbeat_at(&self) -> Option<i64> {
        match self.spec.trigger {
            LogTrigger::OnChange { heartbeat_ms: Some(h), .. } => self.last_row.map(|t| t.saturating_add(h)),
            _ => None,
        }
    }

    /// Every tag of the group (an interval firing or a heartbeat). `None` while none of them has ever been read.
    pub fn fire(&mut self, values: &impl Readings, now_ms: i64, now: DateTime<Utc>) -> Option<Record> {
        let read: Vec<Option<TagValue>> = self.items.iter().map(|it| read_item(it, values)).collect();
        if !read.iter().flatten().any(|v| !never_read(v)) {
            return None;
        }
        let all: Vec<usize> = (0..self.items.len()).collect();
        self.record(&all, &read, now_ms, now)
    }

    /// Readings of `device` changed: an on_change group logs what moved.
    pub fn changed(&mut self, device: &str, values: &impl Readings, now_ms: i64, now: DateTime<Utc>) -> Option<Record> {
        let LogTrigger::OnChange { deadband, .. } = self.spec.trigger else { return None };
        let mine = self.by_device.get(device)?;
        let moved: Vec<usize> = mine
            .iter()
            .copied()
            .filter(|i| {
                read_item(&self.items[*i], values).is_some_and(|v| differs(self.last[*i].as_ref(), &v, deadband))
            })
            .collect();
        if moved.is_empty() {
            return None;
        }
        let logged = match self.spec.layout {
            Layout::Narrow => moved,
            Layout::Wide => (0..self.items.len()).collect(),
        };
        let mut read: Vec<Option<TagValue>> = vec![None; self.items.len()];
        for i in &logged {
            read[*i] = read_item(&self.items[*i], values);
        }
        self.record(&logged, &read, now_ms, now)
    }

    fn record(
        &mut self,
        logged: &[usize],
        read: &[Option<TagValue>],
        now_ms: i64,
        now: DateTime<Utc>,
    ) -> Option<Record> {
        let time = Some(time_cell(now));
        let (columns, rows) = match self.spec.layout {
            Layout::Narrow => {
                let [t, tag, value, text, quality] = self.spec.narrow_columns();
                let columns = vec![
                    Column::new(t, ColType::Time),
                    Column::new(tag, ColType::Text),
                    Column::new(value, ColType::Float),
                    Column::new(text, ColType::Text),
                    Column::new(quality, ColType::Text),
                ];
                let rows: Vec<Vec<Cell>> = logged
                    .iter()
                    .filter_map(|i| {
                        let v = read[*i].as_ref();
                        let q = v.map_or(Quality::Stale, |v| v.quality);
                        let wanted = match self.quality {
                            QualityFilter::Any => true,
                            QualityFilter::Good => q == Quality::Good,
                            QualityFilter::NotBad => matches!(q, Quality::Good | Quality::Stale),
                        };
                        let (value, text) = v
                            .filter(|v| v.quality == Quality::Good)
                            .and_then(|v| v.value.as_ref())
                            .map_or((None, None), narrow_value);
                        wanted.then(|| {
                            vec![time.clone(), Some(self.items[*i].path.clone()), value, text, Some(q.as_str().into())]
                        })
                    })
                    .collect();
                (columns, rows)
            }
            Layout::Wide => {
                let mut columns = vec![Column::new(self.spec.time_column(), ColType::Time)];
                columns.extend(self.items.iter().map(|it| Column::new(self.spec.wide_column(&it.path), it.column)));
                let mut row = vec![time.clone()];
                row.extend(self.items.iter().zip(read).map(|(it, v)| {
                    v.as_ref()
                        .filter(|v| v.quality == Quality::Good)
                        .and_then(|v| v.value.as_ref())
                        .and_then(|v| wide_value(it.column, v))
                }));
                (columns, vec![row])
            }
        };
        for i in logged {
            if let Some(v) = read[*i].as_ref().filter(|v| !never_read(v)) {
                self.last[*i] = Some(Seen { quality: v.quality, value: v.value.clone() });
            }
        }
        self.last_row = Some(now_ms);
        (!rows.is_empty()).then(|| Record {
            group: self.spec.id.clone(),
            table: self.spec.table.clone(),
            create: self.spec.create_table,
            columns,
            rows,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use opencap_core::config::{Device, Scale, Tag};
    use serde_json::json;
    use std::cell::RefCell;

    fn channels() -> Vec<Channel> {
        let scaled = Tag { scale: Some(Scale::default()), ..Tag::new("SCALED", "e", DType::Int16) };
        let tags = vec![
            Tag::new("LEVEL", "a", DType::Float32),
            Tag::new("RUN", "b", DType::Bool),
            Tag::new("NAME", "c", DType::String),
            Tag::new("BIG", "d", DType::Uint64),
            scaled,
        ];
        let d = Device::new("P/D", "P", "D", "simulator", "192.0.2.1", 1, tags);
        vec![Channel { name: "P".into(), enabled: true, devices: vec![d] }]
    }

    fn spec(extra: serde_json::Value) -> LogGroup {
        let mut v = json!({"id": "g", "select": {"include": ["P/D/*"]}, "trigger": {"kind": "interval", "every_ms": 1000},
                           "destination": "db", "table": "t"});
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        let g: LogGroup = serde_json::from_value(v).unwrap();
        g.validate("g").unwrap();
        g
    }

    #[derive(Default)]
    struct Values(RefCell<HashMap<String, TagValue>>);

    impl Values {
        fn good(&self, tag: &str, v: Value) {
            self.0.borrow_mut().insert(tag.into(), TagValue::good(v, at()));
        }
        fn bad(&self, tag: &str, q: Quality) {
            self.0.borrow_mut().insert(tag.into(), TagValue::bad(q, Some(at())));
        }
    }

    impl Readings for Values {
        fn read(&self, device: &str, tag: &str) -> Option<TagValue> {
            assert_eq!(device, "P/D");
            Some(self.0.borrow().get(tag).cloned().unwrap_or_else(|| TagValue::bad(Quality::Stale, None)))
        }
    }

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 3, 10, 0, 0).unwrap()
    }

    fn row(cells: &[Option<&str>]) -> Vec<Cell> {
        cells.iter().map(|c| c.map(str::to_string)).collect()
    }

    const T: &str = "2026-12-03T10:00:00.000000Z";

    #[test]
    fn narrow_rows_of_an_interval_group() {
        let mut g = Group::new(spec(json!({})), &channels()).unwrap();
        let v = Values::default();
        assert!(g.fire(&v, 0, at()).is_none(), "nothing read yet");
        v.good("LEVEL", Value::Float(12.5));
        v.good("RUN", Value::Bool(true));
        v.good("NAME", Value::Str("a,\"b\"".into()));
        v.good("BIG", Value::UInt(u64::MAX));
        let r = g.fire(&v, 0, at()).unwrap();
        assert_eq!(
            r.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["time", "tag", "value", "text", "quality"]
        );
        assert_eq!(
            r.rows,
            [
                row(&[Some(T), Some("P/D/LEVEL"), Some("12.5"), None, Some("good")]),
                row(&[Some(T), Some("P/D/RUN"), Some("1"), None, Some("good")]),
                row(&[Some(T), Some("P/D/NAME"), None, Some("a,\"b\""), Some("good")]),
                row(&[
                    Some(T),
                    Some("P/D/BIG"),
                    Some("18446744073709552000"),
                    Some("18446744073709551615"),
                    Some("good")
                ]),
                row(&[Some(T), Some("P/D/SCALED"), None, None, Some("stale")]),
            ]
        );
        assert_eq!(Record::decode(&r.encode()).unwrap(), r);
        let mut good = Group::new(
            spec(json!({"select": {"include": ["P/D/LEVEL", "P/D/SCALED"], "quality": "good"}})),
            &channels(),
        )
        .unwrap();
        assert_eq!(good.fire(&v, 0, at()).unwrap().rows.len(), 1);
    }

    #[test]
    fn on_change_logs_what_moved_beyond_the_deadband_or_changed_quality() {
        let mut g = Group::new(
            spec(json!({"trigger": {"kind": "on_change", "deadband": 1.0, "heartbeat_ms": 5000}})),
            &channels(),
        )
        .unwrap();
        let v = Values::default();
        assert!(g.changed("P/D", &v, 0, at()).is_none());
        assert_eq!(g.heartbeat_at(), None);
        v.good("LEVEL", Value::Float(10.0));
        v.good("RUN", Value::Bool(false));
        assert_eq!(g.changed("P/D", &v, 100, at()).unwrap().rows.len(), 2, "the first values");
        assert_eq!(g.heartbeat_at(), Some(5100));
        v.good("LEVEL", Value::Float(11.0));
        assert!(g.changed("P/D", &v, 200, at()).is_none(), "within the deadband");
        v.good("LEVEL", Value::Float(11.1));
        assert_eq!(g.changed("P/D", &v, 300, at()).unwrap().rows.len(), 1, "against the value last logged");
        v.good("RUN", Value::Bool(true));
        assert_eq!(g.changed("P/D", &v, 400, at()).unwrap().rows[0][1].as_deref(), Some("P/D/RUN"), "any bool change");
        v.bad("LEVEL", Quality::BadComm);
        let r = g.changed("P/D", &v, 500, at()).unwrap();
        assert_eq!(r.rows, [row(&[Some(T), Some("P/D/LEVEL"), None, None, Some("bad_comm")])]);
        assert!(g.changed("P/D", &v, 600, at()).is_none(), "still bad");
        assert!(g.changed("Other/D", &v, 600, at()).is_none());
    }

    #[test]
    fn wide_rows_are_typed_and_complete() {
        let mut g = Group::new(
            spec(json!({"layout": "wide", "trigger": {"kind": "on_change"},
                        "select": {"include": ["P/D/RUN", "P/D/LEVEL", "P/D/BIG", "P/D/SCALED", "P/D/GONE"]},
                        "columns": {"P/D/RUN": "running"}})),
            &channels(),
        )
        .unwrap();
        let kinds: Vec<ColType> = g.items().iter().map(|i| i.column).collect();
        assert_eq!(kinds, [ColType::Bool, ColType::Float, ColType::Numeric, ColType::Float, ColType::Text]);
        let v = Values::default();
        v.good("RUN", Value::Bool(true));
        v.good("BIG", Value::UInt(u64::MAX));
        v.bad("LEVEL", Quality::BadComm);
        let r = g.changed("P/D", &v, 0, at()).unwrap();
        assert_eq!(
            r.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["time", "running", "level", "big", "scaled", "gone"]
        );
        assert_eq!(r.rows, [row(&[Some(T), Some("true"), None, Some("18446744073709551615"), None, None])]);
        assert!(g.changed("P/D", &v, 1, at()).is_none());
        v.good("LEVEL", Value::Float(f64::NAN));
        assert_eq!(g.changed("P/D", &v, 2, at()).unwrap().rows[0][2], None, "not a number is empty");
        assert!(g.changed("P/D", &v, 3, at()).is_none());
    }

    #[test]
    fn an_array_tag_is_one_text_column_holding_the_json_list() {
        let tags = vec![
            Tag::new("ROW", "40001[3]", DType::Int16),
            Tag { array: Some(vec![2, 2]), ..Tag::new("GRID", "40010", DType::Float32) },
        ];
        let d = Device::new("P/D", "P", "D", "modbus_tcp", "192.0.2.1", 502, tags);
        let channels = vec![Channel { name: "P".into(), enabled: true, devices: vec![d] }];
        let mut g = Group::new(
            spec(json!({"layout": "wide", "trigger": {"kind": "on_change"},
                        "select": {"include": ["P/D/ROW", "P/D/GRID"]}})),
            &channels,
        )
        .unwrap();
        let kinds: Vec<ColType> = g.items().iter().map(|i| i.column).collect();
        assert_eq!(kinds, [ColType::Text, ColType::Text]);
        let ints = |v: &[i64]| Value::List(v.iter().map(|i| Value::Int(*i)).collect());
        let v = Values::default();
        v.good("ROW", ints(&[1, -2, 3]));
        v.good("GRID", Value::List(vec![ints(&[1, 2]), ints(&[3, 4])]));
        let r = g.changed("P/D", &v, 0, at()).unwrap();
        assert_eq!(r.rows, [row(&[Some(T), Some("[1,-2,3]"), Some("[[1,2],[3,4]]")])]);
    }

    #[test]
    fn a_date_tag_is_a_timestamp_column_and_bcd_and_bytes_are_integers() {
        let tags = vec![
            Tag::new("WHEN", "f", DType::Date),
            Tag::new("BCD", "g", DType::Bcd16),
            Tag::new("BYTE", "h", DType::Int8),
        ];
        let d = Device::new("P/D", "P", "D", "simulator", "192.0.2.1", 1, tags);
        let channels = vec![Channel { name: "P".into(), enabled: true, devices: vec![d] }];
        let mut g = Group::new(
            spec(json!({"layout": "wide", "trigger": {"kind": "on_change"},
                        "select": {"include": ["P/D/WHEN", "P/D/BCD", "P/D/BYTE"]}})),
            &channels,
        )
        .unwrap();
        let kinds: Vec<ColType> = g.items().iter().map(|i| i.column).collect();
        assert_eq!(kinds, [ColType::Time, ColType::Int, ColType::Int]);
        let v = Values::default();
        v.good("WHEN", Value::Str("2026-11-16T10:15:00.250Z".into()));
        v.good("BCD", Value::Int(1234));
        v.good("BYTE", Value::Int(-5));
        let r = g.changed("P/D", &v, 0, at()).unwrap();
        assert_eq!(r.rows, [row(&[Some(T), Some("2026-11-16T10:15:00.250000Z"), Some("1234"), Some("-5")])]);
        v.good("WHEN", Value::Str("not a date".into()));
        assert_eq!(g.changed("P/D", &v, 1, at()).unwrap().rows[0][1], None, "never text in a timestamp column");
    }
}
