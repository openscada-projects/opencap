# DNP3

![DNP3 settings in the New Device wizard](../../assets/drivers/dnp3.png)
*The DNP3 settings in the web UI: **New Channel** or **New Device**, Communications page. Each setting shows its default and a hint.*

![DNP3 live values](../../assets/drivers/dnp3-values.png)
*The DNP3 device with live values in the web UI.*


A read-only **DNP3 master over TCP** (IEEE 1815), for RTUs, IEDs, relays and meters. It does what
KEPServerEX's "DNP3 Client" driver does for reading.

> **Field-untested.** Proven against opencap's simulated outstation and against opendnp3 3.1.2, not yet
> against a real outstation. See [Check on site](#check-on-site).

```json
{
  "id": "Substation/RTU1", "channel": "Substation", "name": "RTU1", "driver": "dnp3",
  "host": "192.0.2.40", "port": 20000,
  "params": { "master_address": 3, "outstation_address": 4 },
  "tags": [
    { "name": "Voltage", "address": "AI:12", "dtype": "float32" },
    { "name": "BreakerClosed", "address": "BI:3", "dtype": "bool" },
    { "name": "Energy", "address": "CNT:0", "dtype": "uint32" }
  ]
}
```

In the UI: **New Device**, driver `dnp3`, the host, port 20000, the two link addresses, **Browse tags** on the
Tags page (or Browse and Auto-generate on an existing device).

## How it reads

- **At connect** the driver makes an **integrity poll**: one READ of classes 1, 2, 3 and 0. A device that does
  not answer it does not count as connected, so a wrong link address shows up at once.
- **Each scan** is an **event poll** of the selected classes (1, 2, 3). The driver keeps the latest report of
  every point and gives each tag its value from that. Tag scan rates are the event poll rates. A point the
  outstation assigns to **no event class changes only at an integrity poll**: give it a class, or shorten
  `integrity_interval_s`.
- The integrity poll repeats every `integrity_interval_s`, after a reconnect, and when the outstation reports a
  **restart** (IIN1.7) or an **event buffer overflow** (IIN2.3). An overflow is written to the event log as
  `dnp3.event_buffer_overflow` (a warning on the device): events were lost.
- **Unsolicited responses** are off by default. If the outstation sends them anyway they are confirmed and used.
  With `unsolicited: true` the driver sends ENABLE_UNSOLICITED for the selected classes after connecting. Either
  way the values reach the tags at the next scan.
- Responses of several fragments are confirmed fragment by fragment. Link status requests and confirmed link
  data from the outstation are answered between scans too.

**Only the latest report of a point reaches the tag.** Several events of one point between two scans are all
received and confirmed, but only the last value and its time are kept: this is not a sequence-of-events
recorder.

## Read-only

The driver can send three application requests: READ, CONFIRM and, only when `unsolicited` is on,
ENABLE_UNSOLICITED. The codec has no way to build any other. So there are **no controls** (CROB, analog output,
select, operate, direct operate), **no writes**, **no time synchronisation** (the outstation's clock is never
set), and the restart bit is never cleared.

## Parameters (`params`)

| key | type | default | meaning |
|---|---|---|---|
| `master_address` | int 0-65519 | 3 | data link address of opencap |
| `outstation_address` | int 0-65519 | 4 | data link address of the outstation |
| `integrity_interval_s` | int | 3600 | seconds between integrity polls; 0: only at connect, restart and overflow |
| `class1_events`, `class2_events`, `class3_events` | bool | true | the classes an event poll asks for; none: every scan reads class 0 (static data) instead |
| `unsolicited` | bool | false | ask the outstation for unsolicited reports |
| `analog_variation` | 0-6 | 0 | also read analog inputs as g30 variation 1-6 (5: float, 6: double); 0: the outstation's default. Dropped, with a warning, if the outstation refuses it |
| `device_time` | `auto`, `always`, `never` | `auto` | which time stamps an event, see below |

`host` and `port` (normally 20000) are the TCP connection. `timeout_ms` is the longest wait for a reply, or for
the next fragment of one; after two requests in a row without a reply the connection is closed and opened again.

## Addresses

`<type>:<index>`, index 0-65535:

| type | points | static / event objects | dtypes |
|---|---|---|---|
| `BI` | binary inputs | g1v1, g1v2 / g2v1-v3 | `bool`, integers (0/1) |
| `DBI` | double-bit binary inputs | g3v1, g3v2 / g4v1-v3 | integers: 0 intermediate, 1 off, 2 on, 3 indeterminate; `bool` (1/2 only) |
| `BO` | binary output **status** | g10v1, g10v2 / g11v1, v2 | `bool`, integers |
| `CNT` | counters | g20v1, v2, v5, v6 / g22v1, v2, v5, v6 | integers, floats |
| `FCNT` | frozen counters | g21v1, v2, v5, v6, v9, v10 / g23v1, v2, v5, v6 | integers, floats |
| `AI` | analog inputs | g30v1-v6 / g32v1-v8 | integers, floats |
| `AO` | analog output **status** | g40v1-v4 / g42v1-v8 | integers, floats |

A value that does not fit the tag's data type (out of range, a fraction for an integer tag) is `bad_decode`.
Many outstations report analog inputs as 32-bit integers (g30v1) by default; for decimals configure a float
variation on the outstation or set `analog_variation`.

An attribute after the index reads something else about the point:

| address | dtype | reads |
|---|---|---|
| `AI:4.FLAGS` | integer | the flags octet (binary and double-bit points with the state in the top bits) |
| `AI:4.ONLINE`, `.RESTART`, `.COMM_LOST`, `.REMOTE_FORCED`, `.LOCAL_FORCED` | `bool` | one flag |
| `BI:4.CHATTER`, `AI:4.OVER_RANGE`, `AI:4.REFERENCE_ERR`, `CNT:4.ROLLOVER`, `CNT:4.DISCONTINUITY` | `bool` | one flag |
| `BI:4.TIME` | `date`, `string`, `int64`, `uint64`, `float64` | the time of the last event that had one (a date, ISO 8601 text, or milliseconds since 1970); `stale` until there is one |

### KEPServerEX addresses

`OBJ.VAR.IDX.SUB` also works for object groups 1, 3, 10, 20, 21, 30 and 40, so imported tags keep their
address: `30.0.12.Value` is `AI:12`, `1.0.9.Flags` is `BI:9.FLAGS`, `1.2.10.Value` with an integer type is the
flags-and-state byte. Sub-types `Value`, `Explicit`, `Flags`, `Timestamp`, `Online`, `Restart`, `Lost`,
`RemoteForce`, `LocalForce`, `Chatter`, `Over-range`, `ReferenceCheck`. Differences from KEPServerEX:

- the variation does not choose what is requested: class polls return the outstation's variations;
- `.Explicit` reads like `.Value`; there is no separate read per tag, so the point must be in the integrity poll;
- `.Operate`, `.DO`, `.SO` and group 41 are controls and are refused;
- forced points (`RemoteForce`, `LocalForce`) stay `good`; KEPServerEX marks them bad unless told to ignore the
  flag;
- device attributes (group 0), deadbands (34), the clock (50), data sets and octet strings are not read.

The types of D-470: `int8` and `uint8` are integer types like the others (a value outside the range is `bad_decode`). A
`date` tag reads a point's `.TIME` (`AI:1.TIME`), the same instant an `int64` tag gets as milliseconds. `bcd16` and
`bcd32` are refused when the tags are planned: DNP3 values are binary.

## Quality and time

| outstation flags | opencap quality |
|---|---|
| `COMM_LOST` | `bad_comm` |
| `RESTART` (not updated since the outstation restarted), or not `ONLINE` | `stale` |
| analog `OVER_RANGE` or `REFERENCE_ERR` | `bad_decode` |
| forced, chatter filter, counter rollover and discontinuity | `good` (read the flag as a tag) |
| a point the integrity poll does not report | `bad_config` until it is reported |
| no reply, connection lost | `bad_comm` |

Static data is stamped with the time the reply arrived. An event is stamped with the **outstation's time**,
unless `device_time` is `never`, or it is `auto` and the outstation reports NEED_TIME (IIN1.4) or marks its
common time of occurrence unsynchronised: then the arrival time is used (counted as `device_time_rejected`).
opencap does not set outstation clocks, so check them. A tag with an old event time does not go `stale` while
polls succeed: freshness is counted from the last successful read.

## Browse and generate tags

Browse lists the points of the last integrity poll in one folder per type, with a data type taken from the
reported variation. `opencap-engine browse <device>` does the same from the command line.

## Diagnostics

`opencap-engine identity <device>` (and the device's identity in the UI and API) shows the addresses, the
last internal indications and counters: integrity polls, events, unsolicited responses, event buffer
overflows, restarts and rejected device times. Log events: `dnp3.event_buffer_overflow`, `dnp3.device_restart`,
`dnp3.need_time`, `dnp3.unexpected_address`, `dnp3.variation_refused`, `dnp3.unsolicited_refused`.

## Importing from KEPServerEX

`opencap-engine import-kep` maps devices of the "DNP Client Ethernet" (and older "DNP Master Ethernet")
driver: destination host and port, master (client) and outstation (server) addresses and the integrity poll
interval. Tag addresses are kept. The property names are matched by their ending and were **not verified
against a real export**: check every DNP3 device before go-live. Serial and UDP DNP3 devices are listed as
excluded.

## Limits

- TCP only: no serial lines, UDP or TLS yet.
- An integrity poll made during a scan has to finish within about 1.3 times `timeout_ms`, or the connection is
  reopened (the poll at connect has about 4 times): raise `timeout_ms` for a slow outstation with many points.
- No Secure Authentication (SAv5).
- One TCP connection per device. A gateway that serves several outstations behind one port and accepts one
  connection only cannot be read yet.
- No octet strings, device attributes, data sets, files or time-and-interval objects.
- The **DNP3 outstation** (serving opencap tags to a utility SCADA) is a separate north plugin that is not
  built yet.

## Test coverage

- `engine/crates/opencap-dnp3`: frames and responses from the IEEE 1815 layouts, truncated and random input.
- `engine/drivers/dnp3/tests/outstation.rs`: the driver against the simulated outstation of
  `opencap-testkit`, with faults (silence, bad CRC, hang-up, unknown object, overflow, restart).
- `engine/drivers/dnp3/tests/opendnp3_peer.rs`: the driver against opendnp3 3.1.2 built from source (CI job
  "dnp3 against opendnp3").
- `tests/conformance/dnp3/`: address vectors, and decode vectors from opendnp3 responses.

## Check on site

Before relying on it, on the real outstation: the link addresses and port; that every wanted point is in the
integrity poll and has an event class; the static and event variations (decimals for analogs); the outstation's
clock and time base (UTC); event buffer size against the scan rate; whether it insists on the restart bit being
cleared or on time synchronisation before it reports; behaviour after a cable pull and after a restart.
