# OPC UA client

![OPC UA client settings in the New Device wizard](../../assets/drivers/opcua-client.png)
*The OPC UA client settings in the web UI: **New Channel** or **New Device**, Communications page. Each setting shows its default and a hint.*


| key | type | default | Notes (KEPServerEX source) |
|---|---|---|---|
| `endpoint` | str | `opc.tcp://<host>:<port>` | `opcuaclient.CHANNEL_UA_SERVER_ENDPOINT_URL` (channel level) |
| `security_policy` | str | "None" | `opcuaclient.CHANNEL_UA_SERVER_SECURITY_POLICY` |
| `message_mode` | str | "None" | `opcuaclient.CHANNEL_UA_SERVER_MESSAGE_MODE` |
| `username_env` | str \| null | null | set only when the channel has a username: name of the env var holding it |
| `password_env` | str \| null | null | set only when the channel has a password: name of the env var holding it |
| `update_mode` | str | "poll" | — (`poll`: the Read service at the scan rate; `subscribe`: monitored items, see **Subscriptions** below. KEPServerEX's name `exception` is accepted for `subscribe`. The import does not set it.) |
| `publishing_interval_ms` | int \| null | null | `opcuaclient.DEVICE_SUBSCRIPTION_PUBLISHING_INTERVAL_MILLISECONDS` (subscribe mode; null = the device's fastest rate group, at most 5000) |
| `sampling_interval_ms` | int \| null | null | `opcuaclient.DEVICE_MONITORED_ITEMS_SAMPLE_INTERVAL_MILLISECONDS` (subscribe mode; null = each tag's rate, 0 = as fast as the server samples, -1 = the publishing interval) |
| `queue_size` | int \| null | null | — (subscribe mode; monitored item queue, the oldest value is discarded when it is full; null = the samples of one publishing interval and one more, 2 to 1000, or 10 with `sampling_interval_ms: 0`) |
| `keepalive_ms` | int | 5000 | — (subscribe mode; a subscription without changes sends a keep-alive about this often; at least 100) |
| `max_items_per_subscription` | int \| null | null | — (subscribe mode; null = one subscription for the device) |
| `channel_lifetime_ms` | int \| null | null | — (requested lifetime of the secure channel's security token, at least 1000; the stack renews the token after three quarters of it; null = 60000. Only a secure policy renews anything worth testing; a short value is for tests and slow links.) |
| `certificate` | str \| null | null | — (client certificate path, DER or PEM; needed by a security policy other than None) |
| `private_key` | str \| null | null | — (its key; a self-signed pair is generated at both paths when both files are missing) |
| `private_key_password_env` | str \| null | null | — (name of the env var holding the key password, if the key is encrypted) |
| `server_certificate` | str \| null | null | — (pin the server certificate; null = take it from GetEndpoints) |
| `application_uri` | str | "urn:opencap:client" | — (must match the client certificate's URI) |
| `max_items` | int | 100 | — (monitored items per CreateMonitoredItems, nodes per Read, tags per block) |
| `session_timeout_ms` | int | 60000 | — (requested session timeout; a dropped session is cleaned up on the server after it) |

Credentials are **never** copied from the KEPServer export into any generated file.

opcua_client addresses are NodeIds (`ns=7;s=LTI002_PV`, `i=2258`, `ns=4;g=<guid>`,
`ns=5;b=<base64>`, `nsu=<namespace uri>;s=...`). Params named `username`, `password` (or
`user`, `passwd`, `private_key_password`) are rejected: put secrets in environment variables
and name them in the `*_env` params. Security policy names: `None`, `Basic256Sha256`,
`Aes128_Sha256_RsaOaep`, `Aes256_Sha256_RsaPss` (case and underscores do not matter); message
mode `None`, `Sign` or `SignAndEncrypt`.

**Browse and tag generation.** The Browse service lists the server's Objects and Variables (hierarchical references, one
folder at a time) and each variable's built-in DataType; the web UI (device > **Browse tags**),
`opencap-engine browse "<channel>/<device>"` and `GET /api/v1/devices/{id}/browse` show it, and the chosen variables become
tags whose address is the NodeId (D-240). Array variables and types other than booleans, integers, floats and strings are
listed but not selectable (an array variable is added by hand as an array tag, below).

**Timestamps and staleness.** A tag's `source_ts` is the server's SourceTimestamp (the ServerTimestamp when the server sends
none), so it is the time the value last changed at its source and can be much older than the last scan. A tag goes `stale`
when it has had no good read within 3 x its scan rate, not because that time is old (D-326).

8-bit and date types (D-470): `int8` and `uint8` take any integer value that fits (SByte and Byte fit by nature); `date`
takes a DateTime node, or a String node that holds an ISO 8601 date and time, and stores it in UTC. `bcd16` and `bcd32`
are refused when the tags are planned: a server says the type of every value and none of them is BCD.

**Array tags (D-472).** A tag with `"array": [n]` reads a node whose value is an array of n elements; `"array": [rows,
cols]` one whose ArrayDimensions are those. Each element is read as the tag's `dtype` like a single value; a ByteString
is the array of its bytes. The shape must be the node's own: another length, a single value on an array tag or an
array on a single-value tag is `bad_decode`. A polled read and a subscription (`update_mode: subscribe`) deliver the
same value. An array tag has at most 1000 elements: the OPC UA stack does not decode a longer array, so a longer one is
refused when the tags are planned.

## Subscriptions

By default the driver polls: one Read request per block at the scan rate. With `update_mode: subscribe` on the device it
creates a subscription instead, with one monitored item per node, and the server reports changes by itself. The values
reach the tag store when they arrive, not at the next scan, each with the server's own timestamp, so the data logger and
the streams see every change in order (D-460, D-461). The driver still only reads: CreateSubscription and
CreateMonitoredItems are subscribe services, and nothing is written to the server.

```json
{
  "driver": "opcua_client",
  "host": "192.0.2.20",
  "port": 4840,
  "scan_ms": 1000,
  "params": { "update_mode": "subscribe", "sampling_interval_ms": 100 }
}
```

(`sampling_interval_ms` is optional; here the server samples ten times per scan period.)

What is asked of the server:

- **Publishing interval:** `publishing_interval_ms`, or the fastest scan rate of the device's tags, but at least every
  5 s. This is how long a change may wait at the server before it is sent.
- **Sampling interval:** `sampling_interval_ms`, or each tag's own scan rate. With the default, a subscribed tag is
  sampled as often as it would be polled; the gain is no request traffic and the server's exact time for each change. Set
  it lower than the scan rate to see changes between scans, or to 0 for every change the server can detect.
- **Queue:** each monitored item queues the samples of one publishing interval and one more (`queue_size` overrides).
  When the queue is full the server discards the oldest sample, so the newest value always arrives.
- **Keep-alive and lifetime:** the server sends a keep-alive when nothing changed for about `keepalive_ms`. The lifetime
  is three keep-alives, the shortest OPC UA allows, so a subscription the engine no longer uses is removed quickly.
- At most 1000 values per publish response; the server sends the rest in the next one.

The server may revise each of these; the driver uses the server's values.

What to expect:

- **A tag the server refuses to monitor is polled.** The refusal (the server's status, for example
  `BadTooManyMonitoredItems` or `BadNodeIdUnknown`) is logged once as `device.subscribe_refused` and listed under
  `push.refused` in `GET /api/v1/devices/{id}` (beside `push.live` and `push.subscribed_tags`). The tag is then read
  with the Read service at its scan rate like a polled tag. A server that has no subscription service at all gets every
  tag polled. `GET /api/v1/devices/{id}/plan` marks each block `"delivery": "subscribed"` or `"polled"` as planned.
- **An unchanged value is not stale.** While keep-alives or data arrive, every subscribed tag counts as read. A
  subscription that is silent for two keep-alives plus the device timeout is treated as dead.
- **A lost server makes the tags `bad_comm`,** as for a polled device. When the session ends, the server ends the
  subscription, a keep-alive is overdue or a notification is missing (a gap in the sequence numbers), the driver connects
  again and creates the subscriptions again; the server then reports every item's current value. Nothing has to be done
  by hand. The first reconnect is tried at once, later ones at the scan rate with the usual backoff.
- **`opencap-engine check`** shows which tags will be subscribed (`subscribed: N tags delivered by subscription, M
  polled`, and `[1000ms subscribed] UA monitor 100 nodes` with `-v`) without connecting. A subscribed block counts no
  request per scan. `opencap-engine read` reads the nodes once with the Read service.
- **`/metrics`:** `push_updates_total{device}` counts the values received by notification,
  `push_overflow_total{device}` those dropped because the engine could not keep up (the newest value of each tag is
  never dropped), `push_subscribed_tags{device}` the tags being delivered by subscription now.

Limits: one or more subscriptions on one session per device; no deadband or other filter (a change of value or status is
reported); `update_mode` is not set by the KEPServerEX import, so an imported device is polled until it is set. A change
that comes inside a monitored item's sampling interval is reported at the next sample, and the tag's source time is
then that sample's, not the change's (the OPC UA server built into opencap does this since D-490; an earlier version
held such a change back until the node changed again). For every change with its own time, ask for
`sampling_interval_ms: 0`.
