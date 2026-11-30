use crate::ports::stable_port;
use crate::tempdir::TempDir;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// One device of a test config. `channel` and `name` make the id `<channel>/<name>`.
#[derive(Debug, Clone)]
pub struct DeviceSpec {
    pub channel: String,
    pub name: String,
    pub driver: String,
    pub host: String,
    pub port: i64,
    fields: Map<String, Value>,
    params: Map<String, Value>,
    tags: Vec<Value>,
}

impl DeviceSpec {
    pub fn new(channel: &str, name: &str, driver: &str, host: &str, port: u16) -> Self {
        Self {
            channel: channel.into(),
            name: name.into(),
            driver: driver.into(),
            host: host.into(),
            port: i64::from(port),
            fields: Map::new(),
            params: Map::new(),
            tags: Vec::new(),
        }
    }

    pub fn id(&self) -> String {
        format!("{}/{}", self.channel, self.name)
    }

    /// A tag with the three required fields.
    #[must_use]
    pub fn tag(self, name: &str, address: &str, dtype: &str) -> Self {
        self.tag_json(json!({"name": name, "address": address, "dtype": dtype}))
    }

    /// A tag as JSON, for the optional fields (`scale`, `scan_ms`, `enabled`, ...).
    #[must_use]
    pub fn tag_json(mut self, tag: Value) -> Self {
        self.tags.push(tag);
        self
    }

    /// A driver parameter (`params.<key>`).
    #[must_use]
    pub fn param(mut self, key: &str, value: Value) -> Self {
        self.params.insert(key.into(), value);
        self
    }

    /// Any other device field (`scan_ms`, `timeout_ms`, `retries`, `enabled`, `publish`, ...).
    #[must_use]
    pub fn set(mut self, key: &str, value: Value) -> Self {
        self.fields.insert(key.into(), value);
        self
    }

    fn to_json(&self) -> Value {
        let mut d = Map::new();
        d.insert("id".into(), json!(self.id()));
        d.insert("channel".into(), json!(self.channel));
        d.insert("name".into(), json!(self.name));
        d.insert("driver".into(), json!(self.driver));
        d.insert("host".into(), json!(self.host));
        d.insert("port".into(), json!(self.port));
        d.insert("params".into(), Value::Object(self.params.clone()));
        for (k, v) in &self.fields {
            d.insert(k.clone(), v.clone());
        }
        d.insert("tags".into(), Value::Array(self.tags.clone()));
        Value::Object(d)
    }
}

/// Builds a complete config directory (`devices.json`, `devices_map.yaml`, `poller.yaml`) in a temp dir.
#[derive(Debug, Clone)]
pub struct ConfigBuilder {
    devices: Vec<DeviceSpec>,
    mqtt_port: u16,
    api_port: u16,
    instance: String,
    log_level: String,
    poller_extra: String,
    overrides: Option<String>,
}

impl Default for ConfigBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigBuilder {
    /// No devices; MQTT at 127.0.0.1:1883 (set the broker's port with [`mqtt_port`](Self::mqtt_port));
    /// the admin API on a fresh stable port.
    pub fn new() -> Self {
        Self {
            devices: Vec::new(),
            mqtt_port: 1883,
            api_port: stable_port(),
            instance: "opencap-test".into(),
            log_level: "INFO".into(),
            poller_extra: String::new(),
            overrides: None,
        }
    }

    #[must_use]
    pub fn device(mut self, d: DeviceSpec) -> Self {
        self.devices.push(d);
        self
    }

    #[must_use]
    pub fn mqtt_port(mut self, port: u16) -> Self {
        self.mqtt_port = port;
        self
    }

    #[must_use]
    pub fn api_port(mut self, port: u16) -> Self {
        self.api_port = port;
        self
    }

    #[must_use]
    pub fn instance(mut self, name: &str) -> Self {
        self.instance = name.into();
        self
    }

    #[must_use]
    pub fn log_level(mut self, level: &str) -> Self {
        self.log_level = level.into();
        self
    }

    /// Raw YAML appended at the top level of `poller.yaml` (new keys only: `north:`, `plugins:`, ...).
    #[must_use]
    pub fn poller_yaml(mut self, extra: &str) -> Self {
        self.poller_extra.push_str(extra);
        if !extra.ends_with('\n') {
            self.poller_extra.push('\n');
        }
        self
    }

    /// The text of `overrides.yaml`.
    #[must_use]
    pub fn overrides_yaml(mut self, text: &str) -> Self {
        self.overrides = Some(text.into());
        self
    }

    pub fn build(self) -> ConfigDir {
        let dir = TempDir::new("opencap-test");
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).expect("create config dir");

        let mut channels: Vec<(String, Vec<Value>)> = Vec::new();
        for d in &self.devices {
            match channels.iter_mut().find(|(n, _)| *n == d.channel) {
                Some((_, list)) => list.push(d.to_json()),
                None => channels.push((d.channel.clone(), vec![d.to_json()])),
            }
        }
        let channels: Vec<Value> =
            channels.into_iter().map(|(name, devices)| json!({"name": name, "devices": devices})).collect();
        let devices = json!({"version": 1, "channels": channels});
        write(&config, "devices.json", &(serde_json::to_string_pretty(&devices).expect("json") + "\n"));

        let mut map = String::from("defaults:\n  env: test\ndevices:\n");
        for (i, d) in self.devices.iter().enumerate() {
            map.push_str(&format!("  {}:\n    sub_device_id: OL_TEST_{i:03}\n", quote(&d.id())));
        }
        if self.devices.is_empty() {
            map = String::from("defaults:\n  env: test\ndevices: {}\n");
        }
        write(&config, "devices_map.yaml", &map);
        if let Some(text) = &self.overrides {
            write(&config, "overrides.yaml", text);
        }

        let saf = dir.path().join("saf.sqlite");
        let poller = format!(
            "instance: {}\nlog_level: {}\nmqtt:\n  host: 127.0.0.1\n  port: {}\n  client_id: {}\nsaf:\n  path: {}\napi:\n  bind: 127.0.0.1\n  port: {}\n{}",
            quote(&self.instance),
            self.log_level,
            self.mqtt_port,
            quote(&format!("{}-{}", self.instance, self.api_port)),
            quote(&saf.to_string_lossy()),
            self.api_port,
            self.poller_extra
        );
        write(&config, "poller.yaml", &poller);

        ConfigDir {
            device_ids: self.devices.iter().map(DeviceSpec::id).collect(),
            api_port: self.api_port,
            mqtt_port: self.mqtt_port,
            config,
            dir,
        }
    }
}

/// A YAML double-quoted scalar (JSON strings are valid YAML).
fn quote(s: &str) -> String {
    serde_json::to_string(s).expect("string")
}

fn write(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).unwrap_or_else(|e| panic!("write {name}: {e}"));
}

/// A written config directory; the temp dir goes with it.
#[derive(Debug)]
pub struct ConfigDir {
    dir: TempDir,
    /// The directory to pass to `opencap-engine --config`.
    pub config: PathBuf,
    pub api_port: u16,
    pub mqtt_port: u16,
    pub device_ids: Vec<String>,
}

impl ConfigDir {
    /// The temp dir that holds the config, the outbox file and the engine's log and tap.
    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    /// Replace a file of the config (a reload test edits `devices.json`).
    pub fn write(&self, name: &str, text: &str) {
        write(&self.config, name, text);
    }

    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.config.join(name)).unwrap_or_default()
    }
}
