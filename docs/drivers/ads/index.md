# Beckhoff ADS (TwinCAT)

![Beckhoff ADS settings in the New Device wizard](../../assets/drivers/ads.png)
*The Beckhoff ADS settings in the web UI: **New Channel** or **New Device**, Communications page. Each setting shows its default and a hint.*

![Beckhoff ADS live values](../../assets/drivers/ads-values.png)
*The Beckhoff ADS device with live values in the web UI.*

![Browsing a Beckhoff ADS device](../../assets/drivers/ads-browse.png)
*Browse tags: tick what you want and opencap writes the tag list for you.*


Driver `ads`: a read-only client for Beckhoff TwinCAT PLCs (and other ADS devices) over ADS/AMS on TCP port 48898. It
reads variables by their TwinCAT name, by index group and offset, or by absolute `%M` address, reads the device's
state, and lists the PLC's symbol table so tags can be generated from what the program has.

!!! warning "Field-untested"
    The driver is tested against opencap's own simulator, against the pyads test server (device info, state and reads by
    index group and offset), against request frames captured from Beckhoff's own AdsLib, and with the `ads-rs` crate as a
    second implementation that decodes the symbol tables. **No open-source ADS server serves a real symbol table, and
    nothing has run against a real PLC.** The symbol and data type upload (browse, and reads by symbol name) is checked
    against the simulator and ads-rs only. Compare one `read` with a value you know before relying on the numbers.

opencap never writes to a PLC: it sends ReadDeviceInfo, Read and ReadState and nothing else. Write, WriteControl (start,
stop), ReadWrite (also used for symbol handles and the sum commands) and notifications are not available, and a test fails
if the driver's source names them (ADR-0020).

## A device

```json
{
  "id": "PLC/T1", "channel": "PLC", "name": "T1", "driver": "ads",
  "host": "192.168.1.10", "port": 48898,
  "params": {"ams_net_id": "192.168.1.10.1.1", "ams_port": 851},
  "scan_ms": 1000,
  "tags": [
    {"name": "Counter", "address": "MAIN.nCounter", "dtype": "uint32"},
    {"name": "Speed", "address": "MAIN.stPump.rSpeed", "dtype": "float32"},
    {"name": "Word", "address": "0x4020:100", "dtype": "uint16"}
  ]
}
```

`host` and `port` are the PLC's TCP address (48898 is the standard ADS port). `ams_net_id` is the PLC's AMS NetId, six
numbers; left out, it is the host's IPv4 address and `.1.1`, which is what TwinCAT uses unless it was changed. `ams_port`
is the PLC runtime: 851 for the first TwinCAT 3 runtime, 852 for the second, 801 for TwinCAT 2.

## The route: what the PLC must be told

ADS has no password. A TwinCAT PLC answers a client only when its **route table has an entry for the client's AMS
NetId**. opencap's NetId is `source_net_id` or, left out, the local IPv4 address and `.1.1`; its AMS port is `source_port`
(32905). In the TwinCAT XAE, open the PLC's real-time (or the router's **Add Route**) dialogue and add a route for that NetId
and this computer's IP address. Until then the PLC answers every request with AMS error 7, and the device's last error says
so: "target machine not found: no route to that AMS NetId ..." with a hint to add a route for this client's NetId, or to set
`source_net_id` to one the PLC has. Error 6, "target port not found",
means `ams_port` is wrong or the PLC runtime is not started.

The project holds no secret: only NetIds and ports.

## Addresses

| Form | Examples |
|---|---|
| a symbol, as TwinCAT names it | `MAIN.nCounter`, `GVL.rTemp`, `MAIN.stPump.rSpeed`, `GVL.Pumps[2].rSpeed`, `MAIN.m[1,2]`, `.gData` |
| a bit of an integer symbol | `MAIN.wStatus.3` |
| index group and offset | `0x4020:100`, `16416:100`, `M:100`, `I:4`, `Q:0x10`, `0x4040:0x20` |
| a bit at an index group address | `0x4020:100.3`, `M:100.3` |
| a string's length in bytes | `0x4020:100#40` |
| an absolute address | `%MB10`, `%MW10`, `%MD10`, `%ML16`, `%MX64.2`, `%IW0`, `%QX0.7` |

Symbol names are matched without regard to case, as in IEC 61131-3. `M`, `I` and `Q` are the index groups 0x4020 (memory),
0xF020 (inputs) and 0xF030 (outputs); in an absolute address the number is the byte offset in that group. `write:`, `set:`,
`notify:`, `sum:` and similar prefixes are refused when the address is checked, with the reason.

**Array tags (D-472).** A tag with `array` on a symbol address reads the whole array variable in one Read:
`{"address": "MAIN.aLevels", "dtype": "int16", "array": [3]}` for `aLevels : ARRAY [1..3] OF INT`, `"array": [2, 3]`
for `ARRAY [0..1,1..3] OF REAL` (rows of columns, the last index fastest). The shape is the variable's own: the number
of elements of each dimension, whatever its lower bounds are. A tag whose shape differs, or whose variable is not an
array, is `bad_config` (the debug log names the variable's shape). Elements are numbers, BOOLs or strings; an array of
structures is read member by member (`GVL.Pumps[2].rSpeed`), and an array of dates, an array at an index group or an
absolute address, and an array larger than `max_read_bytes` are refused. One element is still addressed as before
(`MAIN.aLevels[2]`, no `array`).

Symbols are looked up in the PLC's symbol table, which the driver reads when it connects. A symbol the PLC does not have
makes that tag alone `bad_config`.

## Data types

| In the PLC | dtype |
|---|---|
| `BOOL` | `bool` |
| `SINT`, `INT`, `DINT`, `LINT` and the unsigned `USINT`/`BYTE`, `UINT`/`WORD`, `UDINT`/`DWORD`, `ULINT`/`LWORD` | an integer dtype that holds the number; a value that does not fit is `bad_decode` |
| `REAL`, `LREAL` | `float32`, `float64` |
| `STRING(n)` | `string` (up to the first zero byte; UTF-8, else Latin-1) |
| `WSTRING(n)` | `string` (UTF-16) |
| `TIME`, `DATE`, `DT`, `TOD` | `uint32`, the number the PLC holds (milliseconds, seconds) |
| `LTIME` | `uint64`, nanoseconds |
| enumerations | the integer type the PLC reports for them (not tested against a real PLC) |

At an index group address the tag's dtype decides how many bytes are read and how they are read (a `float32` is 4 bytes,
little-endian). `bool` is true when the byte is not zero; with a bit (`.3`) it is that bit.

A tag whose address the PLC does not have is `bad_config` (ADS errors 0x702, 0x703, 0x704, 0x705, 0x706, 0x710, 0x711,
0x722 and similar: invalid index group, offset or size, symbol not found); any other ADS error, no answer, or a lost
connection is `bad_comm`; a value that does not fit the dtype or comes back short is `bad_decode`.

The 8-bit and date types (D-470): `int8` and `uint8` read a SINT, USINT or BYTE (or any integer whose value fits; one
byte by index group and offset). `date` reads a `DT`, `DATE_AND_TIME` or `DATE` variable (seconds since 1970-01-01) and
the 64-bit `LDT`, `LDATE_AND_TIME` and `LDATE` (nanoseconds), by symbol name only; the count is in the PLC's own clock, so
set `params.device_timezone` when that is not UTC. A variable of another type as `date` is `bad_config`. `bcd16` and
`bcd32` are refused when the tags are planned: TwinCAT variables are binary.

## Parameters

| key | type | default | meaning |
|---|---|---|---|
| `ams_net_id` | text | the host's IPv4 address and `.1.1` | the PLC's AMS NetId |
| `ams_port` | int 1-65535 | 851 | the PLC runtime's AMS port |
| `source_net_id` | text | the local IPv4 address and `.1.1` | this client's AMS NetId, as the PLC's route table has it |
| `source_port` | int 1-65535 | 32905 | this client's AMS port |
| `max_read_bytes` | int 16-65536 | 4096 | the most bytes one Read asks for |
| `max_gap` | int 0-1024 | 16 | variables of one index group this many bytes apart or less share a Read |
| `symbol_check_s` | int 0-86400 | 30 | seconds between checks of the PLC's symbol table version (0: never) |
| `max_upload_bytes` | int 65536-268435456 | 16 MiB | the most bytes of symbol or data type table read from the PLC |
| `max_array` | int 1-100000 | 1000 | the most elements of an array that a browse lists |

`timeout_ms` of the device applies to every request.

## How it reads

- A symbol's place (index group, offset, size) comes from the symbol table, and the value is a plain Read of that place.
  Tags of one index group whose places are within `max_gap` bytes are merged into one Read (at most `max_read_bytes`); a
  merged Read that the PLC refuses is asked again in parts, so one bad address does not take its neighbours with it.
  Symbols are planned in blocks of 50 (`opencap-engine check` shows them).
- The symbol table is read once and kept. Every `symbol_check_s` the driver reads the PLC's symbol version and reads the
  table again when it changed (an online change, a download); it also reads it again after an error that says an address is
  gone.
- A request has `timeout_ms` to be answered. After a timeout the connection is closed and opened again by the next scan
  (a late answer could not be told from the next one).
- On connecting the driver reads the device information, so a wrong NetId or port shows at once.
- `opencap-engine check` shows the reads without touching the network (`Read symbols MAIN.nCounter .. MAIN.stPump.rSpeed (2
  symbols)`, `Read 0x4020:10..14 (4 bytes)`).
- `opencap-engine identity` (and **Test connection**) returns `vendor` (Beckhoff), `model` (the device name, such as
  `Plc30 App`), `firmware` (version and build), `ads_state` (`Run`, `Stop`, `Config` ...), `device_state`, `ams_net_id`
  and `ams_port`.

## Browsing and generating tags

**Browse tags** (and **Auto-generate tags**) in the web UI, or `opencap-engine browse PLC/T1`, list the symbol table as a
tree: programs and global variable lists (`MAIN`, `GVL`) are folders, structures and arrays open (an array shows up to
`max_array` elements as `[1]`, `[2]`), and a variable is a tag. The tag's address is the symbol path, its type follows the
PLC's type, and its description is the IEC type and the comment of the variable in the program (`UDINT: counts every
scan`). A symbol the device already has a tag for is marked. Pointers, references, interface pointers and `REAL80` are shown
with a note and cannot be ticked.

## Importing from KEPServerEX

A device of the KEPServerEX driver **Beckhoff TwinCAT** is imported as `ads` with port 48898. Its identifier is read as an
AMS NetId (`<192.168.1.10.1.1>`, which becomes `params.ams_net_id`, with the first four numbers as the host: check it),
or as an IP address; a host name is kept and the report asks for `params.ams_net_id`. The other Beckhoff properties are
not read (their keys are not verified against a real export), so check `ams_port`. Tag addresses are kept as they are.

## Limits

No writes, no WriteControl, no notifications (they keep state in the PLC and need commands that opencap does not send), no
symbol handles or sum reads (they are ReadWrite). A client talks to the PLC's TCP port directly: the PLC needs a route, and
secure ADS (TLS, PSK) and ADS over UDP are not supported. The tests do not cover: a symbol table from a real TwinCAT
(attributes, type GUIDs, function blocks and methods, enumerations, big programs), TwinCAT 2, and the `%I` and `%Q`
absolute addresses on a real I/O process image.
