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
variables to set. A project v2 directory is imported into by a three-way merge (see below), not overwritten.

### Into a project v2 (`--format v2`)

`opencap-engine import-kep project.json -c config --format v2` writes a **project v2** instead: `config/project.json` (the devices with the stub SubDeviceIds in `publish.sub_device_id`, no map or override files) and a `node.yaml` when there is none, into an **empty** directory. It also records the import's result as the *base* for the next import (`config/.import-base.json`, below). It refuses a directory that already holds `project.json` or a v1 file; use `--into` for that. The devices are the ones the v1 command plus `config migrate` would give (tested field for field). Streams and write grants are not part of an import.

### Importing again into a project v2 (`--into`, the three-way merge)

```
opencap-engine import-kep new-export.json --format v2 --into config --dry-run   # the report, nothing written
opencap-engine import-kep new-export.json --format v2 --into config             # apply: one new revision
```

The new export (*theirs*) is merged with the project as it is now (*ours*) and with the result of the last import (*base*,
`config/.import-base.json`). The merge is `config::import_merge` (D-227), wired to the normal project write by
`config::import_project` (D-412): the same validation, the `.bak`, the revision +1, the `If-Match` check and the audit
entry `config.import_kep` as any other config write. The CLI, the API and the UI call the same code.

**Per field:** the same on both sides, or unchanged in the export: ours stays. Unchanged in the project: the export's
value is taken. Changed on both and different: a **conflict**, and by default **yours wins** (`--prefer import`, or
`?prefer=import` on the API, lets the export win and says so in the report). A first import into a project without a base
keeps the devices already in the project as they are and only adds the new ones.

**Never touched:** streams, derived tags, alarms, log groups, `node.yaml`, and write grants (an import never creates, changes
or drops a `write` or a `writes`, RFC 0002 section 14.2; the merge refuses to report success if one would change).
A device or tag that the export dropped but that a derived tag, alarm, stream or log group still names is **kept**, with a
conflict "removed by import" and the reason. Devices you added yourself are kept (they were never in the base).

**Reported:** added, changed and removed devices and tags, what was kept because you changed it, the conflicts with both
values and the result, devices the export dropped, the excluded list (entries for devices that are in the project are
dropped from it), and **probable renames** (same driver, host, port and parameters and at least 80 percent of the tag
addresses in common). A rename is reported, never applied on its own: the old device is removed only if nobody touched it,
the new one arrives as an addition. A channel that cannot be read back is an error and nothing is written (422).

**Exit codes of `--dry-run`:** 0 nothing to resolve, 2 there are conflicts, 1 an error or refusal.

**Where the base lives.** `config/.import-base.json` next to `project.json`: the channels and the excluded list exactly as
the last import produced them, with `imported_at` and the source file name. It holds no credentials (an import never
copies them) and no secrets; it is written after `project.json`, with 0600 on Unix, through a temporary file and a rename.
It is not part of the config revision (editing nothing in the project changes it), and an export of the project does not
include it. If it is missing or unreadable the next import is a first import (see above) and says so.
A crash between the two writes leaves the new project with the old base, which the next import treats as a changed
export; the reverse never happens (tested by killing the process during an apply).

**API.** The staged routes below work on a project v2 too: upload (`stage=true`) returns the merge report, apply writes it.
`prefer=yours|import` is a query parameter of the upload; an apply is refused with 412 when the project or the base
changed since the review. `GET /api/v1/whoami` has `import_writable` (an admin on a node with a config directory), which
the UI uses. In the UI the import page shows added, changed, removed, kept, conflicts and excluded as cards, the
conflict table and the probable renames before Apply; File > Import KEPServerEX project... opens it.


## In the web UI (the staged import)

![Import page](../assets/features/import-upload.png)
*Upload the export.*

![Import review](../assets/features/import-review.png)
*Review what would change before anything is written.*

![Import applied](../assets/features/import-applied.png)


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

Not carried over: aliases, Advanced Tags, Custom Alarms, the Data Logger, IoT Gateway REST agents and the user manager. The report no longer drops them silently: when the export holds any, `import_summary.json` has a `not_imported` section (alias names and count, Advanced Tag groups, Custom Alarm areas, Data Logger log groups and items) and the console prints a `not imported:` line. Alias names are listed so the SCADA's NodeIds that go through them can be re-created by hand (an alias is a second NodeId for a tag; opencap serves the tag under its own `<channel>.<device>.<tag>` id).

### Advanced Tags and Custom Alarms in a real export

A real export (KEPServerEX 6.x, Save as JSON) holds the Advanced Tags plug-in as `_advancedtags` and the Alarms & Events plug-in as `_customalarms`. Each is a container with its default group (`AutoResetGroup`, `Area1`) and `common.ALLTYPES_HASHED_LEGACY_BLOB` byte arrays: an **opaque, hashed legacy blob**, not property lists. An export with a project that really uses derived (Advanced) tags or alarms does not expose their expressions, tag references, limits or deadbands as JSON properties either, so **no converter can be built from it**: the importer counts the containers and the blobs and leaves it at that. What a converter would need, and what to do until then:

* from the export, per Advanced Tag: name, group, type (Average, Derived, Min/Max, Reset, Summary, Timer ...), the referenced input tags and, for derived tags, the expression text; per alarm: name, area, the monitored tag, type (level, deviation, rate of change, digital), limit values, deadband, delay, severity and message text. Whether another KEPServerEX version or another export route exposes those as readable properties is unverified (only one export was available); a file that does would be passed through `scripts/sanitize_kep_export.py` and added as a second fixture.
* until then: list the Advanced Tags and alarms from the KEPServerEX configuration screens and re-create them as [derived tags](../spec/derived-tags.md) and [alarms](../northbound/index.md). Anything that was a value the SCADA read stays reachable through the device tags it came from.

### Test fixture from a real export

`scripts/sanitize_kep_export.py SOURCE.json OUT.json` makes a reduced, anonymised copy of a real export (names, hosts, secrets, hashes, DSN and paths replaced, structure kept, a few hundred KB). The committed `tests/fixtures/kep_real_shape.json` is such a copy; `engine/crates/opencap-core/tests/kep_real_shape.rs` pins its counts, exclusions, problem list and idempotent re-import, and checks that no `CANARY_*` secret of the fixture reaches any output. The source export itself is never committed.

What the importer reported for the full 141-channel, 157-device, 22,412-tag export it was checked against: 22,200 tags in 153 devices included; 4 devices excluded with their reason (MQTT client, simulator, data collection off) and one channel without devices; 29 problems, all expected (serial DF1 devices waiting for a `serial_ports` mapping and their unverified error-check and station-id notes, OPC UA credentials not copied, test channels kept, one trailing-space host, one Mitsubishi model note, two "request all data at scan rate" devices); 21,488 tags that ask for 10 or 100 ms (the KEPServerEX tag default is 100 ms) while the devices say "no faster than 1000 ms", so they are polled at 1000 ms as in KEPServerEX; 1,075 same-address groups of which 281 are suspect and look like copy-paste address errors in the source project (for example a pair of "start" and "stop" tags on one coil) and 794 are aliases.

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

