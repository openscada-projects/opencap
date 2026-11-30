# Deleting Python: what needs a Rust replacement first

Status: **inventory only, nothing is deleted** (lead's request, 2026-11-29). It extends step 8 of
[the v0.1 plan](v0.1-rust.md). Everything below was read from the repository on `main` at the time of
writing; items marked *check* were not verified one by one.

The rule from the plan stays: one PR per step, CI green on each, `tests/conformance/` data kept.

## 1. What is there

| Area | Size | Used by |
|---|---|---|
| `src/opencap/` (engine, API, drivers, north, plugin host) | 68 files | the Python engine; the Python driver host (#49); the CI reference jobs below |
| `tests/` | 161 files; `tests/helpers/` is 8.4k lines of simulators and harness | `pytest` jobs in `ci.yml`, `rust-engine.yml`, `scada-l1.yml`, `bench.yml` |
| `scripts/*.py` | generators for the conformance vectors, OpenAPI, licence check, docs hooks | CI, release, docs |
| `bench/` | `run.py`, `test_bench.py` | `bench.yml` |
| `pyproject.toml` | extras `dev`, `all`, drivers | every pip install in CI |

## 2. What the Rust CI still needs Python for

`rust-engine.yml` has three steps that install the Python package:

1. **`build-test`: golden payloads, CLI parity, outbox, API and reload** run `pytest` on
   `test_payload_golden`, `test_rust_engine_{cli,outbox,api,rtu,ab_logix,melsec,s7,fins}`,
   `test_engine_harness`, `test_sparkplug_conformance`, `test_sparkplug_node`. They start the Rust binary
   and drive it with Python simulators and a Python MQTT broker.
2. **`build-test`: config conformance** (`tests/conformance/config/compare.py`) compares the Rust models
   with the Python models. It disappears with the Python models; the committed `valid/` and `invalid/`
   cases stay and are already read by the Rust `config_conformance` test.
3. **`acceptance-rust`: `pytest -m acceptance`** with `OPENCAP_ENGINE=rust` (12 files: phase 1 to 3,
   `s7_melsec`, `serial`, `opcua`, `opcua_scale`, `live_load`, `mosquitto_restart`, `ui_browser`, the Rust
   FINS and RTU suites), and the **Python driver host** tests (`test_plugin_host`, `test_rust_engine_plugin`).

Other workflows: `scada-l1.yml` (Python harness with asyncua, open62541 and Milo clients), `bench.yml`
(Python bench against both engines), `licenses.yml` (Python licence gate), `docs.yml` (mkdocs; this stays,
it needs only `docs/requirements.txt`, not the package).

## 3. Simulators and harness in `tests/helpers/`

Rust replacement status, with the Rust evidence where there is some.

| Helper | Lines | Serves | Rust replacement today | Needed before deletion |
|---|---|---|---|---|
| `modbus_sim.py` | 639 | Modbus TCP and RTU suites | `fake_modbus` inside `runtime.rs` tests; `modbus_rtu/tests/rtu_slave.rs` | one reusable Modbus slave test crate (TCP, RTU over a pty or socket pair), with write-attempt counting (RFC 0002 §12) |
| `s7_sim.py` | 459 | S7 suites | `s7/tests/client.rs`, `batch.rs` (in-test servers) | move the server to a shared crate; add the acceptance flow (kill, restart, bad address) |
| `mc_sim.py` | 679 | MELSEC | `melsec_mc/tests/client.rs` | same |
| `fins_sim.py` | 934 | FINS | none (only `address_vectors`, `plan_decode`) | a Rust FINS server (UDP and TCP), or an OSS one (*check*) |
| `cip_sim.py` | 1219 | Logix, browse | `opencap-ab-server` (libplctag `ab_server`, ControlLogix and Micro800) | check it covers browse (#173) and the Logix error cases the Python tests use |
| `pccc_sim.py` | 675 | PCCC | `opencap-ab-server` (PLC/5, SLC 500) and `crates/opencap-ab-server/tests/pccc_eip.rs` | same check |
| `df1_sim.py`, `pty_bridge.py` | 370, 211 | DF1 serial | `ab_df1/tests/driver.rs`, `opencap-serial` | a pty bridge for the engine-level serial acceptance |
| `opcua_sim.py` | 328 | OPC UA client driver | `opcua_client/tests/against_server.rs` (our own Rust server) | none beyond the acceptance flow |
| `broker.py`, `mosquitto.py` | 504, 311 | MQTT link, outage, restart | none; Mosquitto in Docker is already used for the restart test | a small Rust broker for tests (or `rumqttd`, *check* its licence) and the Mosquitto restart test in Rust |
| `sparkplug_ref.py` | 616 | Sparkplug reference decoder | `north/sparkplug/tests/vectors.rs` (vectors) | a Rust reference decoder in the test crate, or vectors only |
| `payload_golden.py` | 182 | golden MQTT payloads | the golden files themselves are data | a Rust test that compares the publisher output with the files |
| `engine.py`, `fake_poller.py`, `fake_driver.py`, `configdir.py` | 387, 150, 343, 54 | start and drive the engine | none | a Rust test harness (`opencap-engine` as a library plus a process helper) |
| `netcut.py` | 120 | cut a TCP link in a test | none | a small Rust TCP proxy that can drop and delay |
| `plugin_host.py` | 88 | Python driver host | `opencap-plugin` tests with `fake_plugin.rs` | see 5 |
| `ws_load_client.py`, `opcua_scale_client.py` | 80, 57 | load tests | `north/opcua/tests/bench.rs` covers OPC UA load | a WebSocket load client |

## 4. Suites that have no Rust equivalent yet

Group by what they prove, not by file:

- **Acceptance (phase 1 to 3, serial, S7/MELSEC, live load, OPC UA, UI browser):** need the harness and
  simulators above, then one Rust test crate (`engine/tests-e2e` or similar) that starts the release binary.
  The UI browser test already has a Node script (`tests/ui/browser_smoke.js`); it needs a runner that is
  not `pytest`.
- **Unit suites of Python-only code** (`test_config_store`, `test_config_api*`, `test_import_wizard`,
  `test_kep_*`, `test_api*`, `test_audit`, `test_loader`, `test_models`, `test_ui`, `test_windows_compat`):
  they test code that is deleted. What they check must exist in Rust first, or be dropped on purpose:
  - config writes and the audit log: in progress (D-118, D-119, D-160); the **import** paths
    (`project/import`, staged import, KEP CSV and JSON import, DF1 and FINS import) are **not ported**;
  - the driver catalogue (`test_driver_catalogue`) and the OpenAPI contract test (`test_openapi_contract`)
    need Rust equivalents (see 6).
- **Conformance runners** (`test_conformance_*`, `test_conformance_vectors`): the Rust crate
  `opencap-conformance` and the north crates already read the vector directories `ab_df1`, `ab_logix`,
  `ab_pccc`, `config`, `melsec_mc`, `payload`, `reasons`, `s7`, `scaling`, `system_tags` and `timezones`.
  A search of the Rust sources finds no runner for `tests/conformance/modbus`, and only data-type or
  address code (no vector test) for `omron_fins`, `quality`, `simulator` and `sparkplug`: confirm each has a
  Rust test that reads its vectors, and add the missing ones before the Python runners go.
- **SCADA L1 matrix** (`tests/scada`, `scada-l1.yml`): clients are Python (asyncua) plus open62541 and
  Milo binaries. Decide: keep a Python-only test job with a pinned `requirements-test.txt` (no package),
  or port the asyncua client to the Rust OPC UA client crate.
- **Bench** (`bench/`): `--engine rust` already exists; needs a Rust or shell driver for the load and the
  JSONL output.

## 5. Decisions for the owner or lead

1. **The Python driver host (#49).** `plugin: python` devices run drivers in a Python process. If it ships
   in v0.1, Python stays a runtime dependency of that feature and `src/opencap/plugin/` and
   `plugin_host.py` cannot be deleted. If it does not, delete it with `opencap-plugin`'s Python tests.
   Everything else in step 8 waits on this answer.
2. **Generated artefacts.** `api/openapi.json` (from `scripts/gen_openapi.py`), `schema/*.json` (from the
   pydantic models) and the conformance vector generators (`scripts/gen_conformance*.py`) all need Python.
   Either freeze them (committed, edited by hand, with a Rust drift test) or generate them from Rust
   (`schemars` for the schemas, a route table for OpenAPI). Freezing is the smaller change.
3. **Licence gate.** `licenses.yml` has a Python job; it goes with `pyproject.toml`. `deny.toml` covers Rust.
4. **Docs toolchain** keeps its own `docs/requirements.txt` and Python (mkdocs); that is not the engine.

## 6. Proposed order (each its own PR, CI green)

1. Rust test harness crate: start the engine binary, temp config dir, wait for ready, read the API and the
   log; plus the Modbus slave, the TCP cut proxy and a test MQTT broker. No Python removed.
2. Port the Python-driven Rust-engine suites one family at a time (Modbus, S7, MELSEC, FINS, AB, serial,
   OPC UA, Sparkplug, outbox, CLI), deleting each pytest file when its Rust test runs in CI.
3. Port or drop the payload goldens and the config compare (replace by committed fixtures).
4. Freeze or generate `api/openapi.json` and `schema/*.json`; replace the drift tests.
5. Decide the driver host (5.1). Remove the Python acceptance job from `rust-engine.yml`.
6. Delete `src/opencap/`, `tests/` (except `tests/conformance/` data and `tests/fixtures/`), `bench/*.py`,
   `scripts/*.py` that are not needed, `pyproject.toml`, the Python jobs of `ci.yml`, `bench.yml`,
   `scada-l1.yml`, `licenses.yml`, and the Python-only docs.

Not part of this list: anything that makes a new Python file. Python tests and scripts are not added to
reach any of these steps.

## 7. Progress

| Step | State |
|---|---|
| 1. Rust test harness | **done** (D-154): `engine/crates/opencap-testkit` (config builder, engine process, Modbus slave with write-attempt counting, TCP cut proxy, MQTT test broker) and `opencap-engine/tests/harness_smoke.rs`. The per-family PLC servers (S7, MELSEC, FINS, AB, DF1 and a pty bridge) come with their suites in step 2. |
| 2. Port the Python-driven suites | **started**: Modbus RTU over TCP done (D-155: fault switches, shared line, power cut). Next in the Modbus family: committed goldens for `check`/`read` text, the tty leg (pty bridge, `nix`), then `test_rust_engine_rtu.py` is deleted. |
| 3. Payload goldens, config compare | not started |
| 4. Freeze `api/openapi.json` and `schema/*.json` | not started |
