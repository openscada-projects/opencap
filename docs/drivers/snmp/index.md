# SNMP

![SNMP settings in the New Device wizard](../../assets/drivers/snmp.png)
*The SNMP settings in the web UI: **New Channel** or **New Device**, Communications page. Each setting shows its default and a hint.*

![SNMP live values](../../assets/drivers/snmp-values.png)
*The SNMP device with live values in the web UI.*

![Browsing a SNMP device](../../assets/drivers/snmp-browse.png)
*Browse tags: tick what you want and opencap writes the tag list for you.*


Driver `snmp`: a read-only SNMP manager for network devices and anything else that has an SNMP agent
(switches, UPSs, power meters, PDUs, chillers, gateways, servers). It reads single values with GET, can
read the object after one with GETNEXT, and lists an agent's tree by walking it so tags can be generated
from what the agent has. SNMP versions 1, 2c and 3 are supported.

!!! warning "Field-untested"
    The driver is tested against opencap's own simulator and against net-snmp's `snmpd`, an independent
    agent (v1, v2c and v3). It has not yet been checked against a real device. Compare one `read` with a
    value you know before relying on the numbers.

opencap never writes an SNMP object: it sends GET, GETNEXT and GETBULK and nothing else. `SET` is not
available (a test fails if the driver's source names it), and traps and informs are not received.

## A device

```json
{
  "id": "NET/SW1", "channel": "NET", "name": "SW1", "driver": "snmp",
  "host": "192.0.2.20", "port": 161,
  "params": {"version": "2c", "community_env": "SW1_COMMUNITY"},
  "scan_ms": 5000,
  "tags": [
    {"name": "Uptime", "address": "sysUpTime.0", "dtype": "uint32"},
    {"name": "Name", "address": "1.3.6.1.2.1.1.5.0", "dtype": "string"},
    {"name": "Port2In", "address": "ifInOctets.2", "dtype": "uint32"}
  ]
}
```

`host` and `port` are the agent's address (UDP 161 is the standard port).

## Credentials: environment variables only

The project file never holds a community string or a password. `params` names the **environment
variables** that hold them, and the engine reads them when it connects:

| Version | Parameters | Holds |
|---|---|---|
| 1, 2c | `community_env` | the community string. Left out: the community `public` |
| 3 | `username_env`, `auth_password_env`, `priv_password_env` | the user name and the two passphrases |

A project that carries a plain `community`, `username`, `password` or similar key is refused when it is
loaded, and the message does not repeat the value. In a service or container, set the variables in the
unit file or the secret mechanism of the platform (see [Deployment](../../deployment.md)). When a
variable named in the project is not set, the device does not connect and says which variable is missing.

## Addresses

An object identifier (OID), as numbers or by a common name plus an index:

| Form | Example |
|---|---|
| numbers, a leading dot is allowed | `1.3.6.1.2.1.1.3.0`, `.1.3.6.1.2.1.1.3.0` |
| a name and the index | `sysUpTime.0`, `ifInOctets.2`, `hrStorageUsed.1` |
| `next:` or `getnext:` and either form | `next:ifDescr` reads the first object after `ifDescr` |

The names are a small built-in table (SNMPv2-MIB system group, IF-MIB, IP, TCP, UDP, HOST-RESOURCES and a few
UCD-SNMP objects); there are no MIB files to load. Any other object is written as numbers. Write numbers
when you want **Browse tags** to mark the addresses a device already has: it compares the address text.

`set:`, `write:`, `trap:` and `inform:` prefixes are refused when the address is checked, with the reason.

## Data types

| Value on the wire | Usual dtype |
|---|---|
| INTEGER, Counter32, Gauge32, TimeTicks, Counter64 | an integer dtype that holds the number (`uint32` for Counter32 and Gauge32; a value that does not fit is `bad_decode`); `float64` is exact up to 2^53 |
| OCTET STRING | `string` (printable UTF-8 as it is, other bytes as hex pairs `0a:1b:2c`); text that is a decimal number can be read as a number |
| IpAddress, OBJECT IDENTIFIER | `string`, in dotted form |
| TruthValue (INTEGER 1 or 2) | `bool`: 1 is true, 0 and 2 are false |
| Opaque float and double | `float32`, `float64` |

TimeTicks are hundredths of a second. Counters wrap; opencap reads the value and does not compute rates
(use a derived tag).

A noSuchObject, noSuchInstance or endOfMibView answer makes that tag alone `bad_config`; no answer at all
makes the device's tags `bad_comm`. v3 authentication failures are `bad_comm` too, with the reason in the
device's last error (never with a secret).

`int8` and `uint8` are integer dtypes like the others (a value outside the range is `bad_decode`). `bcd16`, `bcd32` and
`date` are refused when the tags are planned (D-470): SNMP numbers are binary, and a DateAndTime is an octet string
whose form depends on the agent, which reads as `string`.

## Parameters

| key | type | default | meaning |
|---|---|---|---|
| `version` | `1` \| `2c` \| `3` | `2c` | SNMP version |
| `community_env` | text | none (community `public`) | name of the environment variable that holds the community (v1, v2c) |
| `username_env` | text | none | name of the variable that holds the v3 user name |
| `auth_password_env` | text | none | name of the variable that holds the v3 authentication passphrase |
| `priv_password_env` | text | none | name of the variable that holds the v3 privacy passphrase |
| `security_level` | `noAuthNoPriv` \| `authNoPriv` \| `authPriv` | `authPriv` | v3 only |
| `auth_protocol` | `md5` \| `sha` \| `sha224` \| `sha256` \| `sha384` \| `sha512` | `sha` | v3 authentication |
| `priv_protocol` | `des` \| `aes` \| `aes192` \| `aes256` | `aes` | v3 privacy (`aes` is AES-128) |
| `key_extension` | `reeder` \| `blumenthal` | `reeder` | how a short key is lengthened for AES-192 and AES-256 |
| `context` | text | empty | v3 context name |
| `max_per_request` | int 1-60 | 10 | objects per GET; halved by the driver when the agent answers tooBig, and remembered for the device |
| `use_bulk` | bool | true | walk with GETBULK (v2c, v3); v1 always uses GETNEXT |
| `bulk_repetitions` | int 1-100 | 10 | max-repetitions of a GETBULK |
| `max_walk` | int 100-1000000 | 20000 | objects read at most per browse listing |
| `browse_root` | OID | `1.3.6.1.2.1` (mib-2) | where **Browse tags** starts |

`timeout_ms` and `retries` of the device apply to every request. After a timeout the driver opens a new
socket (a late answer to the old request is not mistaken for the next one).

## How it reads

- Polled tags are read with GET, `max_per_request` objects at a time. An agent that answers tooBig gets a
  smaller request. With SNMPv1 an object the agent does not have (`noSuchName`) makes only that tag
  `bad_config`; the rest is asked again.
- A `next:` tag is read with GETNEXT and takes the value of the object that follows its address.
- `opencap-engine check` shows the requests without touching the network. On connecting the driver
  reads `sysUpTime.0`, so a wrong community or a wrong v3 user shows at once.
- `opencap-engine identity` (and **Test connection**) reads the system group: `model` (sysDescr),
  `object_id` (sysObjectID), `uptime_s`, `contact`, `name`, `location` and `snmp_version`.

## Browsing and generating tags

**Browse tags** (and **Auto-generate tags**) in the web UI, or `opencap-engine browse NET/SW1`, walk the
agent from `browse_root`. A folder is an arc of the OID with objects below it (`system`, `interfaces`,
`ifEntry`, a vendor's number), a tag is an object. A scalar's instance `.0` is folded into the tag
(`sysDescr`, not `sysDescr` then `0`); the rows of a table are the tags of the column's folder
(`ifDescr_1`, `ifDescr_2`). Tag names have no dots (`enterprises_54321_4`), the address is the numeric OID,
the type follows what the agent reports (Counter32 is `uint32`, an OCTET STRING `string`) and the description holds
the SNMP type and, for text, the text.

The children of a folder are found without reading everything below them, so listing `mib-2` costs a few
requests, not one per row of the routing table. At most `max_walk` objects are read per listing, and the
answer says when that left something out.

## Importing from KEPServerEX

A KEPServerEX SNMP device is imported with its IP address, port and (when found) version. Its community
string, v3 user and passwords are **not** carried into the project: the report tells you to set the
`*_env` parameters. Tag addresses are kept as they are.

## Limits

No SET, no traps or informs, no MIB parsing (the name table is small and fixed), no SNMP over TCP or TLS,
no IPv6 scoped addresses. Not verified: AES-192 and AES-256 key extension and SHA-2 authentication against
an independent agent (the tests use net-snmp's `snmpd`, which in common builds lacks them).
