# Output streams

An **output stream** (RFC 0006) selects tags, says when to send, shapes the data into a message and names where it goes.
Each stream is an entry of `streams` in `project.json` (a project v2); where the messages go is a **connection** in
`node.yaml`. A node with no stream behaves exactly as without the feature: the MQTT agent, Sparkplug B and the data logger
are separate and unchanged.

In the first release a stream shapes with a **template** and sends to an **MQTT broker**. The jq and JavaScript shapes,
other sinks (HTTP, file, Kafka, NATS, SQL) and the built-in presets come later; a stream that asks for what this build
cannot do is listed with its reason and the others run.

## How a stream works

1. **Select**: tag patterns (`Plant A/**`, `group:...`, `device:...`, `event:...`), exceptions, a quality filter, and `system: true` for system tags.
2. **Trigger**: `on_change` (deadband, heartbeat), `interval` (optionally aligned to the wall clock), `quality_change`, `event`, `batch`, or `any_of`; every period is at least 50 ms.
3. **Shape**: a template writes the message (and, for the topic, a template of its own). A message the shape cannot render is dropped and counted as a shape error.
4. **Deliver**: the message goes into the outbox of the stream's connection and the connection's MQTT link sends it. While the broker is away the messages wait on disk (`<streams.outbox_dir>/<connection>.sqlite`, agent `streams-<connection>`) and are sent in order when it is back, at least once (QoS 1) or at most once (QoS 0).

## Configuration

`project.json`:

```json
"streams": [{
  "id": "plant-a-json",
  "select":   {"include": ["Plant A/**"], "exclude": ["**/_Debug*"], "quality": "any"},
  "trigger":  {"kind": "on_change", "deadband": {"percent": 0.5}, "heartbeat_ms": 60000},
  "shape":    {"kind": "template", "content_type": "json", "template": "{\"v\": {{value}}}"},
  "sink":     {"type": "mqtt", "connection": "historian", "topic": "plant-a/{{device.name | slug}}/data", "qos": 1, "retain": false},
  "delivery": {"durable": true, "max_bytes": 268435456, "drop": "oldest",
               "rate_limit": {"messages_per_s": 200}, "retry": {"initial_ms": 500, "max_ms": 30000}, "dead_max": 1000}
}]
```

`node.yaml` holds the **connections** and the limits. A stream names a connection, never a host: a project that is copied or
imported cannot make the node send data to an address of its own choosing.

```yaml
connections:
  historian: {type: mqtt, host: 192.0.2.30, port: 8883, tls: true, username: opencap, password_env: HISTORIAN_PASSWORD, client_id: opencap-historian}
streams:
  enabled: true            # false stops every stream
  max_streams: 64
  outbox_dir: data/outbox  # one outbox file per connection, and dead.sqlite
```

- A stream id is a slug (`[a-z0-9-]`, up to 40); ids starting with `_` are reserved for the built-in presets.
- No secret in a project: a stream has no host, user or password field (an unknown key is an error); a connection names the **environment variable** that holds its password. `GET /api/v1/connections` lists the connections without secrets, and which streams use each.
- The link of a connection belongs to somebody else's broker: it publishes no `online`/`offline` status and leaves no will on the node's status topic.
- The load refuses: an unknown or wrong-typed connection, a duplicate id, a trigger below the floor, a topic with `+` or `#`, a script path that leaves `scripts/`, more streams than `streams.max_streams`.

### Delivery

| Field | Default | Meaning |
|---|---|---|
| `durable` | `true` | `true`: messages wait in the connection's outbox on disk and survive a restart. `false`: they wait in a bounded **memory queue** (size `max_bytes`) that is sent ahead of the outbox and lost when the node stops or a connection breaks while they are in flight; for low-value telemetry. |
| `max_bytes` | 256 MiB | the stream's share of the outbox (the sum of a connection's durable streams sets the file's cap), or the memory queue of a non-durable stream |
| `drop` | `oldest` | when full: `oldest` makes room by dropping the oldest, `newest` refuses the new message (counted `refused`) |
| `rate_limit.messages_per_s` | none | a token bucket (burst of one second); what exceeds it is dropped and counted `rate_limited` |
| `retry.initial_ms`, `retry.max_ms` | 500, 30 000 | the link's reconnect backoff to this connection (the smallest and largest of its streams) |
| `dead_max` | 1000 | how many **dead letters** are kept for the stream (0 keeps none but counts them), at most 100 000 |

A **dead letter** is a message the sink can never send (an invalid topic, a packet over the link's limit). It is not queued and
does not block the stream: it is counted (`rejected`), kept in `<streams.outbox_dir>/dead.sqlite` and listed with its reason
at `GET /api/v1/streams/{id}/dead`. Over MQTT this is rare, because the shaper already refuses a topic with a wildcard, a
leading `$` or `/`, or an empty level.

## Controls and what to read

| What | How |
|---|---|
| Every stream and what it did since the last reload | `GET /api/v1/streams/_status` (any token) |
| One stream's numbers | `GET /api/v1/streams/{id}/metrics` |
| The outbox of a stream's connection and its dead letters | `GET /api/v1/streams/{id}/outbox[?limit=]`; pause, resume and purge the outbox itself at `/api/v1/north/streams-<connection>/outbox/...` (it is shared by the streams of the connection) |
| Dead letters | `GET /api/v1/streams/{id}/dead[?limit=]`, `DELETE` to clear them (admin, audited) |
| Pause and resume one stream | `POST /api/v1/streams/{id}/pause` and `/resume` (admin, audited): what the stream makes is dropped and counted (`paused_dropped`); a reload keeps the pause, a restart does not |
| One test message | `POST /api/v1/streams/{id}/test-publish` (admin, audited): shapes one message of the saved definition from the live values and queues it through the stream's own connection, topic, QoS and retain flag, also while paused |
| The dry run behind the editor | `POST /api/v1/streams/_preview` (admin): send a draft stream (and optionally a frame) and get the selected tags, the frame, the messages it would send and the errors by stage, with line and column. Nothing is stored or sent. |
| Create, replace, change, delete | `POST /api/v1/streams`, `PUT`, `PATCH` (a JSON merge patch), `DELETE /api/v1/streams/{id}`: admin, `If-Match`, audited as `stream.create`, `stream.update`, `stream.delete`; each shows as a pending reload |

The numbers are also **system tags** (`_System._Streams.<id>.*`, see [system tags](../system-tags.md); other streams can select
them) and **Prometheus** series (`stream_*{stream="..."}`, see the [API reference](../api/index.md)). A stream's `state` is
`ok`, `connecting` (its broker is not reachable), `backlog` (messages wait in the outbox), `paused`, `faulted` (it could not be
built), `idle` (streams are off or none is enabled) or `disabled`.

The **Event Log** has `stream.faulted` (a stream cannot reach its broker, or cannot be built; with the reason) and
`stream.recovered` (it can again), `stream.dead_letter` and `stream.not_running`.

## In the web UI

**Streams** in the top bar lists the streams with their state, what they did, and buttons to pause, resume, send a test
message, disable and delete; the editor has one form per stream with a live preview. See [Web UI](../web-ui.md#streams).

## Limits of this release

- Shapes: templates only. jq and JavaScript are planned; the editor shows their tabs disabled.
- Sinks: MQTT (3.1.1) only. Because of that, the message's idempotency key is not sent as an MQTT 5 user property; put `{{stream.id}}` and `{{count}}` in the payload if a consumer needs one.
- The outbox is per connection, not per stream.
- The built-in presets (the node's own MQTT, IoT Gateway and Sparkplug B outputs as read-only streams) are not built; those outputs keep their own settings.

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
