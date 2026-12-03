# Import from KEPServerEX

opencap is built to take over from KEPServerEX, keeping the same device ids (`<channel>/<device>`), address syntax and
OPC UA NodeIds (`ns=2;s=<channel>.<device>.<tag>`), so a SCADA client changes only its endpoint URL.

## Status

`opencap-engine import-kep project.json [-c config] [--reports reports]` reads a KEPServerEX JSON export (Save as
JSON from the KEPServerEX Configuration) and writes:

| File | Behaviour |
|---|---|
| `config/devices.json` | overwritten on every import |
| `config/devices_map.yaml` | never rewritten: stub entries (`stub: true`, `SUB_<SITE>_<DEVICE>`) are appended for device ids it does not have; confirm each SubDeviceId with the backend, then delete the `stub` line |
| `config/overrides.yaml` | a commented template, written only when the file is missing |
| `reports/same_address.csv` | tags that read the same address, suspect groups first, for review |
| `reports/import_summary.json` | counts, what was excluded and why, and every problem found |

Mapped drivers: Modbus TCP/IP Ethernet, Allen-Bradley ControlLogix (symbolic and data-table) and Micro800, Siemens
TCP/IP Ethernet, Mitsubishi Ethernet, OPC UA Client, Allen-Bradley DF1 (serial, skipped until `overrides.yaml`
`serial_ports` maps its COM port) and Omron FINS Ethernet. Simulator, MQTT Client and U-CON devices, devices with
data collection off and devices without a usable host are listed as excluded. **An import never creates a write
grant** ([RFC 0002](../rfc/0002-write-safety.md)): tags that were Read/Write in KEPServerEX stay read-only.
Credentials in the export (OPC UA user and password) are not copied; the device gets the names of the environment
variables to set. Importing into a project v2 directory is refused (import into an empty one).

### Into a project v2 (`--format v2`)

`opencap-engine import-kep project.json -c config --format v2` writes a **project v2** instead: `config/project.json` (the devices with the stub SubDeviceIds in `publish.sub_device_id`, no map or override files) and a `node.yaml` when there is none, into an **empty** directory. It refuses a directory that already holds `project.json` or a v1 file: a v1 config converts with `opencap-engine config migrate`, and re-importing into an existing project is a merge done through the API (ADR-0013). The devices are the ones the v1 command plus `config migrate` would give (tested field for field). Streams and write grants are not part of an import.

## In the web UI (the staged import)

The import page uploads the export, shows a review and writes it only when you apply it (an admin token, a v1 config):

```
POST   /api/v1/project/import?stage=true&filename=plant.json   upload; the report has an import_id and expires_at
GET    /api/v1/project/import/{import_id}                      the report again
POST   /api/v1/project/import/{import_id}/apply[?apply=true]   write it (If-Match = the report's revision); apply=true reloads
DELETE /api/v1/project/import/{import_id}                      discard it
```

The review is the same report as the command's (counts, drivers, excluded devices, same-address groups) plus what would change in `devices.json` (devices and tags added, removed, changed), the stub SubDeviceIds for `devices_map.yaml` and a diff of the YAML files. A staged import lives in `config/.import-staging/` (private to the service user) for an hour; the uploaded file is deleted as soon as it was read, and no credential is kept. Applying is one atomic write of `devices.json`, `devices_map.yaml` and `overrides.yaml` with `.bak` copies and an audit line (`config.import_kep`); a changed configuration since the upload is a 412. A project v2 answers 409, and an opencap export (`GET /api/v1/project`) is not accepted yet (422). The size limit of these routes is `api.max_import_bytes` (64 MiB by default).

## How KEPServerEX settings map

| KEPServerEX | opencap |
|---|---|
| Channel | channel (`devices.json`); one request on the wire at a time per channel |
| Device | device, id `<channel>/<device>` |
| Tag group path | dot-joined tag name (`Group.Sub.TAG`) |
| Tag address / data type | `address` / `dtype` (native address syntax kept) |
| Tag scan rate | `scan_ms` per tag; tags with the same rate are read together |
| Scan mode "Request data no faster than" | device `min_scan_ms` |
| Scan mode "Request all data at scan rate" | device `scan_ms`, tag rates not set |
| Request timeout | `timeout_ms` |
| Retry attempts | `retries` = attempts − 1 (KEPServerEX counts the first request) |
| Auto-demotion | `demote_after` (failed cycles), `demote_for_ms` |
| Tag scaling (linear, square root, clamps, negate) | `scale` |
| Driver-specific device properties | `params` ([drivers](../drivers/index.md)) |
| IoT Gateway MQTT agent | `poller.yaml` `mqtt` and `devices_map.yaml`; payloads: [MQTT and payload](../northbound/index.md) |
| OPC UA server | [OPC UA server](../northbound/opcua-server/index.md) |

Not carried over: Advanced Tags (the plug-in's channel is listed in the report as excluded, with the pointer to derived tags, [spec](../spec/derived-tags.md); its property names are not mapped yet because no exported project was available to read them from), alarms, the data logger, IoT Gateway REST agents and the user manager.

## Moving over safely

1. Build the configuration, then run `opencap-engine check -v`: it shows each device's read plan and flags tags with an
   unusable address (`bad_config`) before anything goes on the wire.
2. `opencap-engine read "<channel>/<device>"` and compare every value with the KEPServerEX Quick Client.
3. Run side by side: point opencap at a test broker and slow the device in `overrides.yaml` (`min_scan_ms: 30000`) so the two
   servers do not compete for the PLC's connections. For PLCs with few free connections (Micro800), skip this and cut over directly.
4. Cut over channel by channel: disable the channel in KEPServerEX, remove the slow-down override, reload.
5. Watch `/metrics` (`poll_requests_total{result="conn_error"}` should stay flat), the device status topics and the Event Log.

## Tag lists as CSV

KEPServerEX keeps a device's tags as a CSV file (Tag Management, Export CSV / Import CSV). opencap reads and writes
the same file, so a tag list can be edited in a spreadsheet and moved both ways:

```
opencap-engine tags export "Plant A/PLC1" plc1.csv [-c config]
opencap-engine tags import plc1.csv --driver modbus_tcp --out tags.json [--default-type int16]
```

`export` writes the device's tags (UTF-8, CRLF, no BOM; an `Enabled` column only when a tag is disabled; delete it
before importing the file into KEPServerEX). `import` converts a CSV to a JSON tag list for `devices.json`: nothing is
written when a row fails, every failing row is listed with its line number, and each tag's address is checked with the
driver's planner (a bad address is a warning). `Read/Write` tags are imported as read-only: an import never creates a
[write grant](../rfc/0002-write-safety.md). Char and Byte become `int16`/`uint16`, BCD, LBCD and Date are imported
disabled, `Default` needs `--default-type`, array types are refused.

