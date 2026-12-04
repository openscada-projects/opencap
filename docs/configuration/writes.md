# PLC writes (RFC 0002, phase 1)

**Everything is off by default.** opencap reads PLCs; it writes only where an engineer switched on every layer
below, on a build that was compiled for it. [RFC 0002](../rfc/0002-write-safety.md) is the design, D-115 the decision.
Phase 1 is REST writes (the web UI comes later) with a confirmation step and a two-person rule, for the
**Modbus TCP** and **Logix** drivers, both native (no libplctag). The **simulator** driver is the test double.

!!! warning "Two known gaps"
    1. **Untested on a real PLC.** Every write path has been tested against simulators only (a Modbus TCP slave and a
       ControlLogix simulator, with a counter on the wire). It has not run against a real controller until you run the
       [live check](../plan/writes-live-check.md) (one spare register, kill switch tested first) and send back what you saw.
    2. **No fence between two nodes.** If two nodes both have writes on and a grant for the same tag, both can write it, and
       nothing makes one stand down (the fence of ADR-0012 is not built). **Enable writes on one node per plant.**

## 1. A build that can write

The write path is the cargo feature `writes`, and it is **compiled into every build** (the release binaries, the container
image and the desktop installers): PLC writes ship in the first release (owner decision, D-420, which amends D-115 and
ADR-0008). **Compiled in is not on.** With the default configuration the node answers `enabled: false` (`GET /api/v1/whoami` and
`/api/v1/writes/status`, `opencap-engine info` says `plc writes: built in`) and every write route refuses with
`write.node_disabled`, until the node switch, the device switch, a grant on the tag and a role the grant lists are all present
(section 2). A build for a site that must not contain the code at all can drop it:

```bash
cargo build --release -p opencap-engine --no-default-features --features driver-modbus-tcp   # no writes feature
```
Without the feature there is no `Writer`, no pipeline and no `/api/v1/writes` route (`GET /api/v1/writes/status` answers 404).

## 2. The layers, all off by default

A write goes through only when **all** of these are on, and the first one that is off refuses it with a reason code:

| Layer | Where | Default |
|---|---|---|
| the build | `--features writes` | off |
| the node | `writes.enabled: true` in `node.yaml` (and `writes.interfaces: [rest]`) | off |
| the kill switch | no file `writes.disabled` next to `node.yaml` | (file absent) |
| the device | `writes: {enabled: true, identity: ...}` in `project.json` | off |
| the tag | its own `write` block ([grants](index.md#write-grants-project-v2)): roles, `min`/`max`, `max_step`, interlocks, `confirm` | none |
| the person | a token whose role (`operator` or `admin`) the tag's `write.roles` lists | viewers never write |
| the audit log | `api.audit_log` set and writable: no audit line, no write | |

A v1 project (`devices.json`) cannot hold grants, so a node that writes must use a project v2 (`project.json` +
`node.yaml`). Grants are edited in the file on the node and take effect on reload; the configuration API cannot
create them.

```yaml
# node.yaml
api:
  tokens:                                  # one name per token: a principal is its token name
    - {name: olga, role: operator, token_env: OPENCAP_TOKEN_OLGA}
    - {name: ada,  role: admin,    token_env: OPENCAP_TOKEN_ADA}
  audit_log: data/audit.jsonl
writes:
  enabled: true
  interfaces: [rest]
```

## 3. Writing over REST

Every request needs a token, an `Idempotency-Key` header (used once, remembered 24 h, also across restarts) and a
`Date` header within 60 s of the node's clock (a browser cannot set `Date`: it sends `X-Request-Date` with the same format instead; if both are present they must be the same time).

```bash
DATE() { date -u -R | sed 's/+0000/GMT/'; }
# 1. ask: the answer is the preview (`confirm: single`) with a token valid 60 s
curl -s -XPOST -H "Authorization: Bearer $OLGA" -H "Idempotency-Key: $(uuidgen)" -H "Date: $(DATE)" \
  localhost:8080/api/v1/writes/request -d '{"device":"Plant A/PLC1","tag":"SPEED_SP","value":42.5}'
# 2. confirm with the token and the value typed again (only the requester, once)
curl -s -XPOST -H "Authorization: Bearer $OLGA" localhost:8080/api/v1/writes/$ID/confirm -d '{"token":"...","value":42.5}'
```

| `confirm` | What happens |
|---|---|
| `single` (default) | request → preview with current value, age, quality, identity and the raw value → confirm |
| `two_person` | request answers 202 `pending`; a **different** principal approves within 5 minutes with `POST /api/v1/writes/{id}/approve`; the checks run again with fresh values; the requester can `POST .../cancel` |
| `none` | the request writes at once |

Other routes: `GET /api/v1/writes?state=pending`, `GET /api/v1/writes/{id}`, `GET /api/v1/writes/status` (any
role: built, enabled, kill switch, counters), `POST /api/v1/writes/maintenance` and `.../maintenance/close`
(admin). The contract is in `api/openapi.json`.

### What is checked, in order

node switch, kill switch, interface, device switch, tag grant, role, suspension, active node, audit available,
**type** (exactly the tag's type; no string to number), **range** (refused, never clamped), inverse scaling,
allowed set, bit-in-a-word, the **current value must be good and fresh** (at most 2 × its scan period) and within
`max_step`, **interlocks** (`TAG == value && OTHER != value`, on good and fresh values; unknown means refused),
the maintenance window, rate limits (per tag, device, principal and node), replay (`Idempotency-Key`, `Date`),
the pinned device identity, and the confirmation. Then the audit line `write.sending` is written (if that fails, nothing
is sent), the driver sends **one** frame (never retried), the tag is read back, and `write.done` is written.
A timeout after sending is **unknown**, not failed: the read-back decides. A read-back that differs from the
requested value is reported as `read_back_mismatch`.

Reason codes (`reason` in the answer and the audit line) are the closed list `write.*` in `reasons.rs`. Repeated
refusals (20 in a minute by default) suspend that client for 10 minutes.

### Maintenance windows

A tag with `maintenance_only: true` is writable only inside a window an `admin` opens on its device, with a
reason, for at most `writes.maintenance_max_hours` (8). Windows end by themselves and are not kept across a
restart.

### Modbus TCP

The function code follows the tag: a coil is written with FC05, a 16-bit holding register with FC06, a 32-bit
integer or float with FC16 (two registers in the tag's word order), and a bit inside a register only with FC22 when the
device sets `params.write_mask_register: true` (otherwise refused: a read-modify-write could overwrite a change the PLC made
in between). Devices that lack FC05 or FC06 can set `write_use_fc15` or `write_use_fc16`. Discrete inputs, input
registers, 64-bit types, strings and arrays are never written. The write is sent once; no answer after sending is
**unknown**, settled by the read-back, never retried. Modbus has no device identity to pin: use `identity: "none"`.

### Logix (ControlLogix, CompactLogix)

A tag is written with the CIP **Write Tag** service (one request, by symbolic path, on the connection the driver already has),
and only when the controller's own tag list says the tag has the type the config says: `bool` is a BOOL, `int16` an INT,
`int32` a DINT, `float32` a REAL. Any other combination is refused before the socket (`write.not_sent`), and so are strings,
structures, arrays and array elements, unsigned and 64-bit types, and a bit of an integer (`Tag.5`). The device's identity
(from the controller itself) can be pinned, for example `"identity": {"product_name": "1756-L83E/B", "revision": "32.11"}`:
every key of the pin must equal what the controller reports now. A CIP error status is a rejection (`write.device_rejected`);
no answer after sending is **unknown**, settled by the read-back, never retried. Micro800 and PCCC are not written.

## 4. The kill switch

`POST /api/v1/writes/off` (any write role or admin) creates `writes.disabled` next to `node.yaml`, cancels
everything waiting, refuses new requests and raises an error event. A write already on the wire finishes and is
audited. **The file survives restarts and reloads, and no API turns writes back on:** the operator deletes the file
on the node. Runbook after a stop: export the audit log, compare written values with the plant historian, rotate
tokens, review grants, then delete the file.

## 5. The audit log

Every attempt and its outcome is a hash-chained line in `api.audit_log` (the same file as configuration changes):
`write.request`, `write.sending`, `write.done`, `write.refused`, `write.cancelled`, `write.maintenance_open`,
`write.killswitch`. A line carries who and role, the approver, the client address, the device with its pinned
and observed identity, the tag and address, the requested and raw value, the previous good value with its age, the
interlock results, the idempotency key, the config revision, the outcome with the wire status, and the latency.
`opencap-engine audit-verify` checks the chain. If a `write.request` or `write.sending` line cannot be written, the
write is refused (fail closed); a `write.done` line that cannot be written is carried in the next line as
`unlogged_outcome` and raises an error event.

The ways a write could arrive unintentionally, and the test that closes each, are in [the threat model](../plan/writes-threat-model.md); read its open gaps before enabling writes on a node.

## 6. For a client: `GET /api/v1/whoami`

`whoami` has a `writes` object in every build, so a UI shows or hides write controls without guessing:
`{"built": true, "enabled": true, "kill_switch": false, "interfaces": ["rest"], "can_write": true, "can_maintain": false}`.
`can_write` is true for an operator or admin token when writes are built, enabled and not killed; `can_maintain` for an
admin. A tag still needs its own grant: ask the pipeline (a request answers with the reason).
