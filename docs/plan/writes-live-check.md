# Live check of the write path (RFC 0002 phase 1, step 4)

Run on 2026-12-01 against a real `opencap-engine run` (debug build, `--features writes`) on a copy of
`quickstart/config-sim` turned into a project v2 (`project.json` + `node.yaml`): simulator devices, an admin `ada`,
operators `olga` and `omar`, a viewer `vera`, `api.audit_log`, `writes: {enabled: true, interfaces: [rest]}`, grants on
`Tank1/Setpoint_pct` (`single`) and `Pump1/RunHours` (`two_person`), driven with `curl`. The same flow runs on every PR
as `engine/crates/opencap-engine/tests/writes_e2e.rs`. Simulators only: nothing here reached a PLC.

| Check | Seen |
|---|---|
| viewer asks for a write | 403, role viewer |
| operator asks, `single` | `previewed`, the value on the device is unchanged |
| confirm with the token and the value typed again | `written`, read-back matches, the device value is the new one |
| confirm with another value, another principal, or twice | 409 / 403 / 409, nothing written |
| `two_person` request | 202 `pending`; the requester's own approval is refused (`write.same_principal`); `ada` approves, `written`, `approver: ada` |
| value out of range, a string for a float, a tag without a grant | 422 `write.range`, 422 `write.type`, 403 `write.no_grant` |
| `Idempotency-Key` used twice, `Date` missing | 409 `write.replay`, 422 `write.bad_request` |
| operator calls `POST /api/v1/reload` | 403 (operators are not admins) |
| maintenance window by an operator, by an admin for 9 h, for 8 h | 403, 422, 200; `maintenance_only` tag writable only inside |
| `POST /api/v1/writes/off` by an operator | `writes.disabled` created, pending requests cancelled, next request 403 `write.killswitch` |
| restart, then `POST /api/v1/reload` | still 403 `write.killswitch`; no route turns writes on (404/405) |
| delete `writes.disabled` on the node | writes work again |
| `opencap-engine audit-verify` | 15 lines, 15 chained; `write.request`, `write.sending`, `write.done`, `write.refused`, `write.killswitch` with who and role |
| engine log | one `error` line (the kill switch), none otherwise |

Not covered here (later steps): Modbus TCP and Logix on the wire through the counting proxy, the web UI, `opencap writes`
on the command line, a failover. **Nothing is validated on a real PLC**: commissioning there is on site, by the owner.

## Step 5: Modbus TCP on the wire

Run on 2026-12-01 against a real `opencap-engine run` (`--features writes`) polling a Modbus slave **through a counting TCP
proxy** (`cargo run -p opencap-testkit --example modbus_slave` starts both and prints the function codes it saw; a
`modbus_tcp` device points at the proxy). The same checks run on every PR in
`engine/crates/opencap-engine/tests/writes_modbus_e2e.rs` and `engine/drivers/modbus_tcp/tests/modbus_write.rs`.

| Check | Seen |
|---|---|
| polling alone | only FC03 (and FC43 for the identity); `non-read []` |
| `single` write of an int16 (`SP_INT`, interlock `STATUS == 1`), confirm | preview sends nothing; confirm: `FC06 ok`, slave holds 640, read-back `matches: true`, the poll shows 640; proxy saw one FC06 |
| `two_person` write of a float32 | pending; the requester's own approval refused (`write.same_principal`); the admin approves: `FC16 ok`; the slave holds 12.25 as two registers, low word first |
| a bit in a register (`400030.3`) with no `write_mask_register` | 422 `write.bit_in_word`, no frame |
| a discrete input, 64-bit, string and array tags with a grant | refused by the driver before the socket |
| value out of range | 422 `write.range`, no frame |
| kill switch, then another request | 403 `write.killswitch`; at the end the proxy had seen exactly `[6, 16]` as non-read frames |
| with each of node switch, kill switch, device switch, tag grant, role off alone (and in all 32 combinations) | no write frame at the proxy; only the all-on combination puts exactly one FC06 on the wire |
| a slave that answers a write with an exception | 502 `write.device_rejected`, the slave keeps its value, one frame |
| a slave that stores a write and never answers | one frame, no retry; the read-back shows the value, so the outcome is `written` ("unknown, confirmed by the read-back") |
| a slave that neither stores nor answers | one frame, no retry; outcome `unknown`, not `failed` |
| `opencap-engine audit-verify` | 11 lines, 11 chained |

Not covered: a real PLC (nothing is validated on one; on-site commissioning is the owner's), Logix (step 6), the web UI.

## Step 6: Logix on the wire

Run on 2026-12-01 against a real `opencap-engine run` (`--features writes`) polling a small ControlLogix simulator **through a
counting proxy** (`cargo run -p opencap-testkit --example logix_sim` starts both and prints the CIP services it saw; an `ab_logix`
device points at the proxy). The same checks run on every PR in `engine/crates/opencap-engine/tests/writes_logix_e2e.rs` and
`engine/drivers/ab_logix/tests/logix_write.rs`. The device identity is pinned to the controller's own (`1756-L83E/B`, `32.11`).

| Check | Seen |
|---|---|
| polling alone | only Get Attributes All, Multiple Service Packet, Read Tag and the tag-list service; `non-read []` |
| `single` write of a DINT (`SP`, interlock `Status == 1`), confirm | the preview shows the controller's identity and sends nothing; confirm: `CIP Write Tag ok`, the controller holds 640, read-back `matches: true`; the proxy saw one `0x4D` |
| `two_person` write of a REAL | pending; the requester's own approval refused; the admin approves: `CIP Write Tag ok`, the controller holds 12.25 |
| a bit of an integer (`SP.3`) with a grant | 422 `write.bit_in_word`, no frame |
| a tag the controller holds as an INT but the config says int32 | 502 `write.not_sent`, no frame |
| a wrong identity pin (revision 99.9) | 403 `write.identity`, no frame |
| value out of range | 422 `write.range`, no frame |
| kill switch, then another request | 403 `write.killswitch`; at the end the proxy had seen exactly two `0x4D` |
| with each of node switch, kill switch, device switch, tag grant, role and identity pin off alone (and in all 64 combinations) | no Write Tag at the proxy; only the all-on combination puts exactly one `0x4D` on the wire |
| a CIP error status (permission denied) | 502 `write.device_rejected`, the controller keeps its value, one frame |
| a controller that stores a write and never answers | one frame, no retry; the read-back shows the value, so the outcome is `written` ("unknown, confirmed by the read-back") |
| a controller that neither stores nor answers | one frame, no retry; outcome `unknown`, not `failed` |
| `opencap-engine audit-verify` | 11 lines, 11 chained |

Not covered: a real controller (nothing is validated on one; on-site commissioning is the owner's), Micro800, the web UI.
