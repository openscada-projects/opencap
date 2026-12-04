# Configuration

![The Config tab of the web UI](../assets/guide/21-config.png)
*The **Config** tab shows the configuration as the engine sees it, and whether a reload is pending.*

![The Project window](../assets/guide/03-project-tree.png)
*Most of this configuration can also be changed in the Project window.*


opencap reads one config directory (`--config DIR`, default `./config`). A starting point is
`example-config/` in the release archive; `opencap-engine check --config DIR -v` validates it and
prints the read plan.

| File | Holds |
|---|---|
| `poller.yaml` | this node: MQTT broker, outbox, API, payload format, OPC UA server |
| `devices.json` | channels, devices and tags |
| `devices_map.yaml` | the name each device publishes under (`SubDeviceId`), its topic and environment |
| `overrides.yaml` | optional per-device and per-tag changes layered on top of `devices.json` |

Device ids are `<channel>/<device>`. Per-driver `params` and address syntax are on the
[driver pages](../drivers/index.md).

Unknown keys are
errors. Unknown device ids or tag names in `overrides.yaml` and `devices_map.yaml` are
warnings. `SIGHUP` or `POST /reload` re-reads the files and restarts only the channels
whose config changed.

## `poller.yaml`: global settings

Every key is optional; a missing file means all defaults. `example-config/poller.yaml` in the release archive is an annotated template.

| Key | Default | Meaning |
|---|---|---|
| `instance` | `opencap-1` | name of this server; used in the LWT topic and as the MQTT client id |
| `log_level` | `INFO` | `DEBUG` logs every request |
| `stats_interval_s` | `300` | one `device.stats` INFO line per device (cycle times); `0` = off |
| `mqtt.host` / `port` | `localhost` / `1883` | broker (8883 with TLS) |
| `mqtt.tls` / `ca_file` | `false` / `null` | TLS on, and an optional CA bundle; sets `isSecure` in the payload |
| `mqtt.username` / `password_env` | `null` / `OPENCAP_MQTT_PASSWORD` | user, and the **name** of the env var with the password |
| `mqtt.client_id` | `null` | `null` = `instance` |
| `mqtt.qos` / `keepalive_s` | `1` / `30` | |
| `mqtt.topic_prefix` | `opencap` | first level(s) of every derived topic, e.g. `acme/plant-1` ([topics](../northbound/index.md)) |
| `saf.path` | `data/saf.sqlite` | outbox file, relative to the working directory |
| `saf.max_bytes` | 2 GiB | cap on queued topic + payload bytes; the oldest messages are dropped first |
| `saf.dir` | `data/outbox` | directory of the outboxes that have no path of their own (Sparkplug: `<dir>/sparkplug.sqlite`) |
| `saf.min_free_bytes` | 500 MiB | free disk to keep; below it an outbox stops growing |
| `saf.disk_policy` | `drop_oldest` | below the reserve: `drop_oldest` or `refuse` |
| `saf.memory_max_messages` | 10000 | messages held in memory while the outbox file cannot be used |
| `check.outage_hours` | 24 | outage the outboxes are sized for in `opencap check` |

The outbox settings are explained in [Northbound: store-and-forward](../northbound/index.md#store-and-forward).
| `api.bind` / `port` | `127.0.0.1` / `8080` | admin API; bind to localhost or a VPN address only |
| `api.token_env` | `OPENCAP_API_TOKEN` | **name** of the env var holding the bearer token |
| `api.tokens` | `[]` | named tokens `{name, role: viewer\|admin, token_env}` ([tokens and roles](../web-ui.md#tokens-and-roles)) |
| `api.audit_log` | `data/audit.jsonl` | audit log of config changes (JSON lines, hash-chained: each line has `seq` and `prev`; it rotates to `<file>.<UTC time>` at 16 MiB and rotated files are kept; `opencap-engine audit-verify` checks the chain) |
| `api.cors_origins` | `[]` | other web origins allowed to call the API (desktop app) |
| `api.max_import_bytes` | `67108864` (64 MiB) | largest request body of the project import routes (`POST /api/v1/project/import…`); every other route keeps 1 MiB. 1 MiB to 1 GiB. A KEPServerEX export of a plant is several MiB |
| `payload.float_decimals` | `4` | floats rounded to this many decimal places |
| `payload.bad_tags_field` | `true` | add `BadTags` for tags without good quality |
| `payload.timezone` | `Asia/Kolkata` | zone of the payload's `DateTime`; set your own (any IANA name, e.g. `UTC`) |
| `defaults.*` | see template | defaults for device fields a device does not set (`scan_ms`, `min_scan_ms`, `timeout_ms`, `retries`, `demote_after`, `demote_for_ms`) |
| `check.est_rtt_ms` | `60` | assumed round trip per request in `opencap-engine check` estimates |
| `writes.*` | off | the node's write switches ([write grants](#write-grants-project-v2)). The `writes` feature is compiled into every build and is off until the node, the device and the tag all say so; [how to write](writes.md). `enabled` (default `false`), `interfaces` (`rest`, …), `audit_retention_days` (at least 365), `maintenance_max_hours` (1 to 8), `limits.*`, `confirm_ttl_s`, `two_person_ttl_s`, `idempotency_hours` |

Changes to `mqtt` connection settings and the LWT topic take effect at restart. A changed
`mqtt.topic_prefix` moves the data and status topics at the next reload.

## `devices.json`: channels, devices, tags

The channels, devices and tags. Write it by hand, generate it, or edit it in the [web UI](../web-ui.md).

```json
{
  "version": 1,
  "channels": [
    {
      "name": "Plant A",
      "enabled": true,
      "devices": [
        {
          "id": "Plant A/PLC1", "channel": "Plant A", "name": "PLC1",
          "driver": "modbus_tcp", "host": "192.0.2.10", "port": 502,
          "params": {"unit_id": 1, "zero_based": true},
          "scan_ms": 1000, "min_scan_ms": 1000, "timeout_ms": 3000, "retries": 2,
          "demote_after": 3, "demote_for_ms": 30000, "enabled": true,
          "tags": [
            {"name": "FLOW_1", "address": "400001", "dtype": "float32"},
            {"name": "PUMP_1_RUN", "address": "000010", "dtype": "bool", "scan_ms": 5000},
            {"name": "LEVEL_1", "address": "300005", "dtype": "uint16",
             "scale": {"raw_lo": 0, "raw_hi": 4095, "eng_lo": 0, "eng_hi": 10, "units": "m"}}
          ]
        }
      ]
    }
  ]
}
```

A tag polls at `max(tag.scan_ms or device.scan_ms, device.min_scan_ms)`. A tag with no
good read for 3 × that rate becomes `stale`.

## Moving a v1 config to a project v2

Output streams (and every other project v2 feature) need `project.json` + `node.yaml`. A v1 config (`poller.yaml`, `devices.json`, `devices_map.yaml`, `overrides.yaml`) converts in one step:

```
opencap-engine config migrate --config config            # shows what would happen, writes nothing
opencap-engine config migrate --config config --apply    # writes it
```

or `POST /api/v1/project/migrate` (admin; `{"dry_run": false}` and `If-Match` to write; the web UI's "Convert to project v2" button uses it). The overrides, the map and the serial port mapping are applied once and written into `project.json`; `poller.yaml` becomes `node.yaml` unchanged (comments kept); a topic left to its default still follows `mqtt.topic_prefix`. **It refuses unless sure:** the two new files are loaded from a scratch directory first and must give the same channels, devices and node settings as the v1 layout, the directory must not be a project v2 already, and `node.yaml` must not exist. The v1 files are moved to `<name>.bak` (`.bak.2`... when one exists), never deleted: to go back, delete `project.json` and `node.yaml` and rename the `.bak` files. The API change is audited as `project.migrate` and shows as a pending reload; the CLI does not reload a running engine.

### What a device write refuses

The API (and so the web UI) does not store settings no device can run with: a port outside 0 to 65535, or port 0 for a
driver that connects to `host:port` (Modbus TCP, Logix, PCCC over EtherNet/IP, S7, MELSEC, FINS); `scan_ms` or
`timeout_ms` below 1; `min_scan_ms`, `retries`, `demote_after` (0 turns demotion off) or `demote_for_ms` below 0; a negative
tag `scan_ms`; `params` the driver refuses; and a new device named like a REST path (`tags`, `values`, `plan`, `identity`,
`status`, `read-once`, `browse`, `tags:generate`). Only what a write sets or changes is judged. A file edited by hand is not
checked against these bounds at load, and an old value does not block an unrelated change (D-243).

## Write grants (project v2)

PLC writes are designed in [RFC 0002](../rfc/0002-write-safety.md) and described in [PLC writes](writes.md). **The write
path is compiled into every build and is off by default (D-420):** nothing writes until the node (`writes.enabled` in
`node.yaml`), the device (`writes.enabled`) and the tag (its `write` block) all say so, for a token whose role the grant
lists. A build made with `--no-default-features` has no write path: it loads a project with grants, warns once per grant
("this build has no write feature; the write grant is ignored") and behaves exactly as without them.

Grants live in `project.json` only (a v1 `devices.json` refuses them), never in an import, and there is no
wildcard form: a tag is writable only through its own `write` block, on a device whose `writes.enabled` is
true.

```json
{"id": "Plant A/PLC1", "driver": "modbus_tcp", "writes": {"enabled": true, "identity": {"vendor": "ACME", "serial": "1234"}},
 "tags": [{"name": "SPEED_SP", "address": "400120", "dtype": "float32",
           "write": {"roles": ["operator"], "interfaces": ["rest"], "min": 0, "max": 85, "max_step": 10,
                     "confirm": "single", "interlocks": ["REMOTE == true"]}}]}
```

| Key | Rule |
|---|---|
| `writes.enabled`, `writes.identity` | the device switch (default off); with it on, `identity` is the pinned identity object, or `"none"` for a protocol that has none |
| `write.roles` | at least one of `operator`, `admin` |
| `write.interfaces` | at least one of `rest`, `opcua_server`, `modbus_server`, `dnp3`, `iec104`, `sparkplug`; must be listed in the node's `writes.interfaces` once the node enables writes |
| `write.min`, `write.max` | required for numbers, inclusive, engineering units; an unscaled integer must fit its dtype |
| `write.max_step`, `write.allowed`, `write.max_length` | step limit per write; allowed values of the tag's type; a string needs `max_length` or `allowed` |
| `write.max_per_minute` | 1 to 600, default 6 |
| `write.confirm` | `none`, `single` (default) or `two_person`; `two_person` only for `rest` (the other interfaces cannot hold a write for confirmation) |
| `write.interlocks` | `TAG == value` or `TAG != value`, joined with `&&`, on other tags of the same device |
| `write.maintenance_only`, `write.read_back` | default `false`, `true` |

A grant is refused at load on a disabled tag, on a driver without write support (phase 1: `modbus_tcp`,
`ab_logix`, `simulator`), and on a tag whose scale cannot be inverted (square-root, empty range).

## Output streams (project v2)

A project v2 can list **output streams** (RFC 0006): each one selects tags, says when to send, shapes the data and names where it goes. The engine selects, triggers and shapes each enabled stream and puts the messages into the outbox of the stream's connection (`data/outbox/<connection>.sqlite`, agent `streams-<connection>`); the connection's MQTT link sends them to the broker named in `node.yaml` (`connections`), keeping them while the broker is away. What each stream did is in `GET /api/v1/streams/_status`; the outbox is paused, resumed and purged like the others (`/api/v1/north/streams-<connection>/outbox`). A `jq` or `script` shape is not available in this build: that stream is reported with its reason and the others run.

`project.json`:

```json
"streams": [{
  "id": "plant-a-json",
  "select":   {"include": ["Plant A/**"], "exclude": ["**/_Debug*"], "quality": "any"},
  "trigger":  {"kind": "on_change", "deadband": {"percent": 0.5}, "heartbeat_ms": 60000},
  "shape":    {"kind": "template", "content_type": "json", "template": "{\"v\": {{value}}}"},
  "sink":     {"type": "mqtt", "connection": "historian", "topic": "plant-a/{{device.name | slug}}/data", "qos": 1},
  "delivery": {"durable": true, "max_bytes": 268435456, "drop": "oldest", "rate_limit": {"messages_per_s": 200}}
}]
```

`node.yaml` holds the **connections** (a stream names one, never a host) and the limits:

```yaml
connections:
  historian: {type: mqtt, host: 192.0.2.30, port: 8883, tls: true, username: opencap, password_env: HISTORIAN_PASSWORD}
streams:
  max_streams: 64
  script: {wall_ms: 50, memory_mib: 16}
```

- A stream id is a slug (`[a-z0-9-]`, up to 40); ids starting with `_` are the built-in presets and cannot be used.
- Triggers: `on_change`, `interval`, `quality_change`, `event`, `batch`, `any_of` (no nesting); every period is at least 50 ms.
- Shapes: `template`, `jq`, `script` (`file: scripts/<name>.js` or `source`). `preset` cannot be written in a project.
- No secret in a project: a stream has no host, user or password field (an unknown key is an error); a connection names the **environment variable** that holds its password.
- Through the API (admin, `If-Match`): `GET/POST /api/v1/streams`, `GET/PUT/DELETE /api/v1/streams/{id}`, `GET /api/v1/connections`; the only part of a project v2 the API changes. Each change is audited (`stream.create`, `stream.update`, `stream.delete`) and shows as a pending reload.
- `POST /api/v1/streams/_preview` (admin) is the dry run behind the editor: send a draft stream (and optionally a frame) and get the selected tags, the frame, the messages it would send and the errors by stage, with line and column. Nothing is stored or sent.
- The load refuses: an unknown or wrong-typed connection, a duplicate id, a trigger below the floor, a topic with `+` or `#`, a script path that leaves `scripts/`, more streams than `streams.max_streams`.

### Templates (level 1 shaping)

A stream with `"shape": {"kind": "template", ...}` writes its message from text with `{{ }}` holes. They are checked when the engine starts (a mistake names the line and column), cannot read the environment, and are escaped for the content type, so a tag name with a quote cannot break a JSON document.

```
{"site":"{{channel}}","ts":"{{at | iso}}",
 "data":{ {{#each samples}}"{{tag | slug}}":{{value | round 2 | json}}{{#unless @last}},{{/unless}}{{/each}} }}
```

- **Names:** `at`, `now`, `trigger`, `stream.id`, `resync`, `count`, `samples`, `changed`; outside a loop also the fields of the first sample (`channel`, `device`, `tag`, `path`, `dtype`, `value`, `quality`, `ts`, `unit`, `prev.value`). `device.name` and `tag.name` are the same text as `device` and `tag`. A name that does not exist is empty.
- **Blocks:** `{{#each samples}}…{{/each}}` (also `changed`; `this`, `@index`, `@first`, `@last`), `{{#if cond}}…{{else}}…{{/if}}`, `{{#unless cond}}…{{/unless}}`; conditions use `== != < <= > >=`, `and`, `or`, `not`. `{{! note }}` is a comment, `\{{` a literal `{{`.
- **Filters** (`{{value | round 2 | json}}`): `round N` (floats only), `json` (a JSON literal, never escaped again), `iso`, `epoch_ms`, `local "Asia/Kolkata"`, `date "%Y-%m-%d"`, `slug`, `upper`, `lower`, `default x`, `rename {"FLOW_1":"flow"}`, `unit "degC" "degF"` (temperature, pressure, flow, volume, length, speed, energy; another pair is an error at start), `scale a b` (`value*a+b`).
- **Escaping:** `json` content escapes string contents, `csv` quotes a field with a comma, quote or line break, `text` writes as is. 64-bit integers stay exact unless a numeric filter rounds them (then the message gets a `precision_loss` warning).
- The sink's `topic` is a template of its own (text); a result with `+`, `#`, an empty level or a leading `$` drops the frame and counts it.

### Deleting through the API

`DELETE` of a device, a channel or a tag also removes the entries that name it in `devices_map.yaml` and `overrides.yaml` (a tag's override, a device's map entry and override with its tag overrides, a channel's devices and its own override), in the same atomic write: each file that changes keeps its `<name>.bak`, the answer's `changes` lists every removed entry (`{path, old, new}`) and the audit line names every file. A YAML file that had comments is rewritten without them (the answer says `comments_lost`; the old text is in its `.bak`). A change the loader would refuse, or one whose audit line cannot be written, leaves all files as they were. Renaming a device, a channel or a tag (which must rename those entries too) is still not offered.

## `devices_map.yaml`: SubDeviceId, topic and env per device

Names each device on the wire: the `SubDeviceId` in the payload, an optional topic and environment.

```yaml
defaults:                      # merged into every device's publish settings
  env: prod
  interval_ms: 10000
devices:
  "Plant A/PLC1":
    sub_device_id: PLANT_A_PLC1
    topic: plant-a/plc1/data   # optional; default <mqtt.topic_prefix>/<channel>/<device>/data
    env: staging               # optional
```

Publish settings (`PublishCfg`): `sub_device_id`, `topic`, `env` (default `prod`), `mode`
(`interval` or `on_change`), `interval_ms` (10000), `heartbeat_ms` (300000; `on_change`
only), `deadband` (absolute, `on_change` only). They layer, lowest priority first:
`devices.json` → `devices_map.yaml` `defaults` → `overrides.yaml` `publish` → the device's
`devices_map.yaml` entry.

## `overrides.yaml`: hand fixes layered on top

```yaml
channels:
  "Plant B": {enabled: false}
devices:
  "Plant A/PLC1":
    host: 192.0.2.11
    min_scan_ms: 5000
    params: {max_holding: 32}                  # merged into params
    publish: {mode: on_change, deadband: 0.5}  # merged into publish settings
    tags:
      SPARE_1: {enabled: false}
      FLOW_1: {address: "400047", dtype: float32, scan_ms: 10000}
      LEVEL_1: {scale: {raw_lo: 0, raw_hi: 4095, eng_lo: 0, eng_hi: 10}}
```

Device fields: `enabled`, `host`, `port`, `scan_ms`, `min_scan_ms`, `timeout_ms`, `retries`,
`demote_after`, `demote_for_ms`, `params`, `publish`, `tags`. Tag fields: `enabled`,
`address`, `dtype`, `scan_ms`, `scale`.


## Secrets and environment variables

Secrets are never stored in config files. `poller.yaml` and `devices.json` hold only the
**names** of the environment variables that contain them.

| Variable | Used for |
|---|---|
| `OPENCAP_MQTT_PASSWORD` | broker password (the name is `mqtt.password_env`) |
| `OPENCAP_API_TOKEN` | admin API bearer token (the name is `api.token_env`); required when `api.bind` is not loopback |
| any name in `api.tokens[].token_env` | one named API/UI token each (e.g. `OPENCAP_TOKEN_ALICE`) |
| the names in an OPC UA device's `params.username_env` / `password_env` | OPC UA client credentials |
| `OPENCAP_HEALTH_URL` | Docker health check URL (default `http://127.0.0.1:8080/health/live`) |
