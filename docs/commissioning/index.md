# Commissioning and troubleshooting

## Commissioning a new PLC

1. **Describe it.** Add the device in the [web UI](../web-ui.md) or in `devices.json`, with the driver's `params` from its
   [driver page](../drivers/index.md), and one or two tags whose value you know from the PLC.
2. **Check.** `opencap-engine check --config DIR -v` validates everything, prints the read plan and an estimated cycle time,
   and reports tags the driver cannot read (`bad_config`) before anything touches the network. Compare the estimate with
   `scan_ms`; `check.est_rtt_ms` sets the assumed round trip.
3. **Read once.** `opencap-engine read "<channel>/<device>" --config DIR` reads the device and prints every value with its
   quality. Compare with the PLC's own display. `opencap-engine identity "<channel>/<device>"` prints vendor, model and
   firmware if the PLC reports them.
4. **Run.** `opencap-engine run`, then watch `mosquitto_sub -t '#' -v`, the Event Log and `/health/ready`.
5. **Siemens S7 and Mitsubishi.** On the first real PLC, confirm rack and slot (S7) or `plc_type` (MELSEC), that the PLC
   allows PUT/GET or MC protocol access, and that data blocks are not optimized-access.

## Commands to start with

```bash
./opencap-engine check --config DIR -v          # config errors, driver not built in, read plan
./opencap-engine read "Plant/PLC1" --config DIR # does one read work?
./opencap-engine identity "Plant/PLC1" --config DIR
./opencap-engine info                           # support summary
./opencap-engine drivers                        # which drivers this build has
curl localhost:8080/health/ready                # 503 lists the devices still waiting
curl localhost:8080/health/live                 # the process is up
```

The engine logs JSON lines on stdout (`log_level: DEBUG` in `poller.yaml` logs every request).

## Common problems

| Symptom | Likely cause and fix |
|---|---|
| `check` says a driver is not built in | `opencap-engine drivers` shows what this build has; use a release that includes it |
| Quality `bad_comm` | the device does not answer: check IP and port, firewall, the PLC's allowed connections (Micro800 and S7 allow few), `timeout_ms`; a serial line: baud, parity, station or unit id |
| Quality `bad_config` | the address or data type is not valid for the driver; `check -v` names the tag |
| Quality `bad_decode` | the reply did not fit the data type; check `dtype` and word or byte order (`params`) |
| Quality `stale` | no good read for three scan periods |
| Device `demoted` | it failed `demote_after` cycles in a row and is now read every `demote_for_ms`; fix the cause and it recovers by itself |
| Modbus value is off by one register | `zero_based` (default true) decides whether `400001` is wire address 0 or 1; compare one `read` with the PLC |
| Modbus `uint32` is wrong | check word order in the driver's `params` |
| Nothing on MQTT | `/health` shows `mqtt_connected`; check host, port, TLS, user and the password variable. Messages queue in the outbox meanwhile |
| `/health/ready` returns 503 | some devices have not finished their first cycle; the body lists them |
| Engine refuses to start: non-loopback bind | set `OPENCAP_API_TOKEN` (or `api.tokens`) when `api.bind` is not loopback |
| The web UI is read-only | no admin token, or the config directory is not writable; see [web UI](../web-ui.md#tokens-and-roles) |
| Config write answers 412 | someone changed the config after you read it: reload the page and retry |
| Config written but nothing changed | apply it: Runtime > Reload, `POST /api/v1/reload` or SIGHUP |
| Stopping takes about ten seconds | normal: the engine closes connections before it exits |

## When you ask for help

Send the output of `check -v`, of `read`, the first 30 lines of `run`, and `curl localhost:8080/api/v1/support` (it hides
addresses). Read the output before you post it anywhere public.
