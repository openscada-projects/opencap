# opencap program board

Status, assignments and priorities for opencap. This file and issue #1 carry the same text.

**Last updated:** 2026-11-30, v0.1 push (Rust only). Config write routes and the KEPServerEX-style UI are on main.

## Decisions in force
- **Rust is the only engine** (ADR-0018). No new Python. Python is deleted when v0.1 is done (`docs/plan/v0.1-rust.md`).
- **Drivers: open source first.** An open-source Rust crate, then a C/C++ library through FFI, then our own code, with the reason recorded in `docs/decisions.md`. Read-only toward PLCs until the audited write feature lands (ADR-0008 amended, D-115).
- **Writes to PLCs: decided (RFC 0002 Accepted, D-115).** Phase 1 only (option B): REST and UI writes with a confirmation step and the two-person rule, on Modbus TCP and Logix only; every write stored for audit. Defaults: 1-year audit retention, 8-hour maximum maintenance window, select-before-operate only for DNP3 and IEC 104. Every RFC 0002 section 14 prohibition stays. Each later phase needs the owner's approval first; do not start phase 2 on our own.
- **Release:** no `v0.1.0` tag until the owner has tested the Phoenix PLC and says so. PyPI is skipped.
- **Workers:** two at a time (core, drivers), on the Sonnet model.

## Merged on `main` (this push)
- **Drivers:** Siemens S7 with batch reads, Mitsubishi MELSEC, Allen-Bradley Logix, PCCC over EtherNet/IP (libplctag, read-only binding with a CI guard), native DF1 serial, Omron FINS, Modbus TCP and RTU, the simulator driver, and the OPC UA client (polled reads).
- **North side:** MQTT with store-and-forward, Sparkplug B, IoT Gateway JSON, the read-only OPC UA server (with the owner-approved RUSTSEC-2023-0071 ignore, D-127).
- **Core:** system tags (both halves), project v2 loading, config validation (timezone and DST), config and API events, one log format with reason codes, readiness / about / support endpoints, the web UI served by the engine.
- **Packaging and docs:** Rust-only container and release workflow, a Linux binary artifact on release runs, ADR-0018, the v0.1 plan, the user guide (`docs/user-guide.md`), `docs/run-linux.md`.
- **Tests:** Windows wall-clock hardening, and the OPC UA certificate flake fixed at its root cause.

## In flight
- **Core worker:** config write routes (G7): channels, devices done; tags (#311), map and override (#313), validate and devices/test (#306), whoami and pending (#310) in review. Next: PLC writes per RFC 0002 phase 1.
- **UI worker:** channel and device dialogs done; next: tag dialogs, import, wizards.
- **Python-era PRs #244, #249, #251:** closed (contradict the Rust-only rule).

## Not done for v0.1
1. Admin API parity (#140, #132). The web UI needs it; some panels fail until it lands.
2. Real-hardware test with a Phoenix Contact PLC (waiting on the owner's port probe).
3. Deleting Python, after replacements exist for the Python test simulators and suites.
4. Release setup: `v0.1.0` tag, GHCR, PyPI, code signing.
5. OPC UA follow-ups: client subscriptions; server X.509 user tokens, `_System` folder, array tags.
6. Other follow-ups: Rust serial rules (#256), outbox robustness (#142), scan modes (#111), derived tags (#55), Modbus TCP server (#52), Driver `browse()` (#173).

## Waiting on the owner
- Phoenix probe: `nc -zv PLC_IP 502`, `4840`, `44818`, and `uname -m` on the test machine.
- Result of the Phoenix PLC test; then the `v0.1.0` tag.
- Release decisions still open: GHCR visibility (default: public only if the repo is public), code signing (default: unsigned test builds), Windows service account (default: LocalService), and the three questions on #16.
- Approval for each later write phase (phase 2 and on).

## Parked for v0.2
DNP3, BACnet and IEC 60870-5-104 (issues #180 to #215). Same open-source-first rule.

## Housekeeping
- 71 issues open. Likely finished or mostly finished, to verify and close: #123 (both halves merged), #46, #48, #50 (core merged, follow-ups remain).
- Decision-log numbers: core uses D-100 to D-119, drivers D-120 to D-139. Check `docs/decisions.md` on `main` before adding one.

## Risks
- No run against a real PLC yet. Everything is simulator-tested.
- Every PR touches `docs/decisions.md`, so merges conflict one after another.
- Two workers running all day use a lot of the shared usage limit.
