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
