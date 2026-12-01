# MQTT and payload

opencap publishes one JSON message per device to an MQTT broker, plus retained status topics. Delivery is QoS 1 through a local outbox ([store-and-forward](#store-and-forward)). Broker settings are in [Configuration](../configuration/index.md#polleryaml-global-settings).

| Topic | Retained | Content |
|---|---|---|
| `<prefix>/<channel>/<device>/data`, or the device's `topic` | no | SubDevice JSON, below |
| `<prefix>/<channel>/<device>/status` | yes | `{"state": "ok" \| "offline" \| "demoted", "last_good": "<ISO-8601 UTC>", "errors": N}` |
| `<prefix>/poller/<instance>/status` | yes | `online` after each connect; `offline` on a clean stop, and as the LWT |

`<prefix>` is `mqtt.topic_prefix` (default `opencap`). It is used verbatim and may have
several levels; it must not contain `+`, `#`, empty levels, or start with `$`. Channel,
device and instance names are slugged: lowercase, and anything outside `[a-z0-9._-]`
becomes `_` (`Plant A` → `plant_a`).

```json
{"SubDeviceId": "PLANT_A_PLC1", "FirmVersion": "opencap-0.1.0", "Env": "prod",
 "isSecure": true, "DataValid": false,
 "Data": {"FLOW_1": 12.5, "PUMP_1_RUN": true},
 "DateTime": "2026-11-16 15:45:01", "BadTags": ["LEVEL_1"]}
```

- `Data` holds only tags with good quality. `DataValid` is false when any enabled tag is not
  good, and `BadTags` lists those tags.
- `DateTime` is the time of the newest good read (or now, if no tag is good), in `payload.timezone`.
- A device with no good read since start publishes only status messages.
- QoS 1 means at least once: after a reconnect a message can arrive twice.

## Store-and-forward

Every message is written to the outbox (`saf.path`, a SQLite file) first and deleted only after the broker's
acknowledgement. If the broker is down, messages queue (up to `saf.max_bytes`; the oldest are dropped first, counted by
`saf_dropped_total`) and are sent after the reconnect, oldest first. To test it, run opencap with a publishing device,
stop the broker for 30 seconds, start it again, and watch the gap arrive.

## When data is published

Per device, in `devices_map.yaml` or the device's `publish` block: `mode: interval` publishes every `interval_ms`;
`mode: on_change` publishes when a value changes by more than `deadband`, and at least every `heartbeat_ms`. A device that
has never had a good read publishes only its status topic.

## Other payload formats

- **`subdevice_json`** (default): the message above.
- **`iotgw_json`**: set `publish.format: iotgw_json` on a device for the [IoT Gateway JSON payload](payload-iotgw-json.md).
- **Sparkplug B**: set `sparkplug.enabled: true` in `poller.yaml` to publish an edge node (`group_id`, optional
  `edge_node_id`, `primary_host_id`, and a `devices` map from opencap device id to Sparkplug device id; the default
  device id is `<channel>.<device>`). It uses its own connection to the same broker and its own outbox
  (`sparkplug.outbox`, 64 MiB by default). Sparkplug messages follow the Eclipse Sparkplug 3.0 topic namespace
  `spBv1.0/<group_id>/...`.
