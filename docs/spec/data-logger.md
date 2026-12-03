# Data logger (the KEPServerEX DataLogger equivalent)

Status: draft v1 (D-284, API D-285, page D-286). Config types: `opencap-core::config::logger`. Engine and sinks: `engine/north/datalogger`
(`opencap-datalogger`).

The logger writes selected tag values to **CSV files**, a **SQLite** database or **PostgreSQL**, on an interval or on
change. Every row goes through a store-and-forward outbox first, so a database that is down loses nothing: the rows
wait and are written, in order, when it is back. The logger reads the tag store only; it depends on no driver crate and
on no write path to a device (a test walks its dependency tree).

## 1. Destinations (node settings)

Where data may go is a property of the node, never of the project: a project file, which an admin can edit through the
API, cannot make a node send data to an address or a file of its own choosing. In `node.yaml`:

```yaml
logger:
  outbox_dir: data/logger              # default: logger/ in the directory of saf.path
  outbox_max_bytes: 536870912          # per destination, default 512 MiB
  destinations:
    historian:
      type: postgres
      host: 192.0.2.20
      port: 5432                       # default
      database: plant
      user_env: OPENCAP_PG_USER        # the NAMES of environment variables
      password_env: OPENCAP_PG_PASSWORD
      tls: true                        # default; ca_file: /path/ca.pem for a private CA
    local:
      type: sqlite
      path: data/log.sqlite
    files:
      type: csv
      directory: data/logs
      max_bytes: 10485760              # rotate at this size (default 10 MiB)
      max_age_s: 86400                 # or at this age (default one day, 0: size only)
      keep_files: 0                    # rotated files kept per table, 0: all
```

**Credentials come only from environment variables.** There is no field for a user name or a password; `user_env` and
`password_env` are variable names (a value that is not a variable name is a load error, which catches a pasted secret).
`tls: true` verifies the server certificate (system roots, or `ca_file`); `tls: false` has to be written out. Names are
slugs of 1 to 40 characters `[a-z0-9-]`.

## 2. Log groups (project v2)

`project.json`, key `log_groups` (left out while empty):

```json
{"log_groups": [
  {"id": "tanks-1s", "select": {"include": ["Plant A/PLC1/*"]},
   "trigger": {"kind": "interval", "every_ms": 1000},
   "destination": "historian", "table": "plant.tanks"},
  {"id": "pumps", "select": {"include": ["Plant A/PLC1/RUN", "Plant A/PLC1/SPEED"]},
   "trigger": {"kind": "on_change", "deadband": 0.5},
   "destination": "files", "table": "pumps", "layout": "wide",
   "columns": {"Plant A/PLC1/RUN": "running", "Plant A/PLC1/SPEED": "speed_rpm"}}
]}
```

| Field | Rule |
|---|---|
| `id` | slug of 1 to 40 characters, unique. |
| `name`, `description` | free text, at most 120 and 500 characters. |
| `enabled` | default `true`. |
| `select` | which tags, with the patterns of the streams (`docs/rfc/0006`, section 3): `include`, `exclude`, `system`, `quality` (`any`, `good`, `not_bad`). Derived tags are tags. Events cannot be logged. |
| `trigger` | `{"kind": "interval", "every_ms": N}` (100 to 86 400 000) or `{"kind": "on_change", "deadband": D, "heartbeat_ms": H}` (`D >= 0`, default 0; `H` optional, 1000 to 86 400 000). |
| `destination` | the name of a node destination; unknown: the configuration does not load. |
| `table` | `table` or `schema.table` (PostgreSQL only), each part `[A-Za-z_][A-Za-z0-9_]{0,62}`. For CSV it names the files. |
| `layout` | `narrow` (default) or `wide`. |
| `time_column` | default `time`. |
| `columns` | narrow: renames of `tag`, `value`, `text`, `quality`. wide: `{tag path: column name}`. |
| `create_table` | default `true`: the table is created when it is missing. `false`: it must exist with these columns. |

Two groups may share a table only when they write the same columns. At most 200 groups and 20 000 selected tags a node.

## 3. Rows

**Narrow**: one row per tag and firing.

| column | type | content |
|---|---|---|
| `time` | timestamp with time zone | when the group fired (UTC) |
| `tag` | text | `Channel/Device/Tag` |
| `value` | double precision | numbers; bools as 0 and 1; empty for text, arrays and a value that is not good |
| `text` | text | text values, arrays as JSON, and 64-bit integers beyond 2^53 exactly; else empty |
| `quality` | text | `good`, `bad_comm`, `bad_config`, `bad_decode`, `stale` |

**Wide**: one row per firing, `time` and one column per tag, typed by the tag's data type: bool `boolean`, 16- and
32-bit integers and int64 `bigint`, uint64 `numeric(20)`, floats `double precision`, text `text`. A value that is not
good is empty (NULL). Wide needs exact tag paths in `include` (no patterns); the column of a tag is `columns[path]`, by
default the tag name in lower case with everything but `[a-z0-9_]` replaced by `_`; two tags with one column name is a
load error.

`quality` in `select` filters the rows of a narrow group; a wide row always has all its columns.

A value that is not a finite number is empty. SQLite stores the same columns (times as ISO-8601 text, booleans as 0/1,
uint64 as text).

## 4. Triggers

- **interval**: the first row one period after the start; one row (set) per period; a missed period is skipped, never
  made up in a burst. Nothing is logged until at least one of the group's tags has been read once.
- **on_change**: a tag is logged when its quality changes between good and not good (or between kinds of bad), or its
  good value moves by more than `deadband` (absolute) from the value last logged; text and bools on any difference; the
  first good value is logged. In `wide`, any such change logs one row with all the group's tags. `heartbeat_ms` logs the
  group again after that long without a row.

Rows are made from the tag store, so scaling is applied.

## 5. Store and forward

Each destination has its own outbox (the SQLite outbox of the MQTT link, `docs/decisions.md` D-016, one file per
destination in `logger.outbox_dir`): a firing is appended there and the destination's writer takes the oldest rows,
writes them and removes them. So:

- **Nothing is lost** while a destination is down, up to `outbox_max_bytes`; beyond it the oldest rows are dropped,
  counted and logged (as the MQTT outbox does).
- **Order is kept**: rows are written strictly in the order they were made.
- **No duplicates**: each destination remembers the last outbox row it has written. PostgreSQL and SQLite keep it in
  the table `opencap_logger_state`, in the same transaction as the rows; CSV in a state file written after the data is
  on disk, and a restart cuts off anything beyond it. (Delete an outbox file and the destination starts over with it.)
- The writer retries after 1 s, doubling to 30 s.

A firing the database refuses for what it is (a data or constraint error, SQLSTATE class 22 or 23) is moved to
`<destination>.rejected.jsonl` in the outbox directory, counted and logged, so one bad row cannot block the rest. Any
other error (connection, login, missing table, permission) keeps the rows and retries.

A reload keeps the outboxes; rows already queued are written with the table and columns they were made for. Removing a
destination leaves its outbox file in place.

## 6. CSV files

`<directory>/<table>.csv` is the current file, with a header row (RFC 4180 quoting, UTF-8, `\n`). At `max_bytes` or
`max_age_s`, or when the columns change, it is renamed atomically to `<table>-<UTC start>.csv` (a number is appended
when that name exists; a file is never overwritten) and a new current file starts. A rotated file is complete: nothing
writes it again. `keep_files` removes the oldest rotated files of the table beyond that count.

## 7. Events and status

Log lines: `logger.connected`, `logger.disconnected` (warning, once per outage), `logger.rows_rejected`,
`logger.config_failed`, `logger.outbox_failed`, `logger.rotated`. A disconnection is a state change: the log's flood
control never drops it. Status (API, section 8): per destination connected, queued rows and bytes,
age of the oldest, written, rejected, dropped, last error; per group rows made and the time of the last.

## 8. API

`/api/v1/logger/...` (D-285; contract in `api/openapi.json`). Any token reads; changing groups needs an admin token and
the `If-Match` revision, as for alarm definitions and streams.

| Route | What |
|---|---|
| `GET /logger/status` | The running logger: `{running, reason?, destinations: [...], groups: [...]}`; the fields of section 7. It describes the configuration loaded at the last reload; `running` is false, with the reason, when the node has no destination. |
| `GET /logger/destinations` | The node's destinations: `{name, type, target, used_by, running, status}`. Read only: `target` says where (`host:port/database`, a file, a directory), never a user, a password or the name of a variable. |
| `GET /logger/destinations/{name}/backlog?limit=` | The firings still waiting in the outbox of the destination, oldest first (`id`, `group`, `table`, `rows`, `time`; `limit` 1 to 500, default 50), the destination's status, and the last firings the database refused (`rejected_recent`). 404 for a destination the running logger does not have. |
| `GET /logger/groups`, `GET /logger/groups/{id}` | The groups of the project and the revision (also as `ETag`). `supported: false` for a v1 config. |
| `POST /logger/groups`, `PUT /logger/groups/{id}`, `DELETE /logger/groups/{id}` | Create (409 when the id exists), replace (404 when there is none) and delete one group. The new `project.json` is validated by loading the whole directory with it, so a group that names a destination the node does not have, a trigger out of range or a wide layout with a pattern is a 422 that names the field and writes nothing. Audited as `logger.group.create`, `.update` and `.delete`; the change takes effect at the next reload. |

There is no route to create, change or delete a destination: where data may go is a node setting (section 1), so no
token and no project edit can make the node write to an address or a file of its own choosing. Deleting a group does
not delete what it queued: the firings stay in the outbox of their destination and are written.

## 9. Not in v1

ODBC, MySQL, SQL Server, Oracle (the manual's DataLogger uses ODBC); triggers on a condition or a time of day;
start and stop triggers; custom SQL; pruning old database rows; import of KEPServerEX DataLogger log groups.
