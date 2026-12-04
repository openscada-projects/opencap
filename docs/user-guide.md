# How to use opencap

This page takes you from an unpacked download to live PLC data on an MQTT broker. It is written for a first-time user.

## 1. What opencap is

opencap is an open-source industrial data collector. It polls PLCs (programmable logic controllers) over their industrial protocols, publishes the values as JSON to an MQTT broker, and keeps them in a local SQLite outbox while the broker is unreachable, so nothing is lost in a short outage. opencap reads from PLCs; it never writes a value to one.

**Status: early release.** This is version 0.1.0. Try it on a test bench first: some drivers have not yet been checked against real equipment, and secure OPC UA is untested.

## 2. Quick start with no PLC (simulator)

The simulator produces computed values, so you can check the whole chain before you touch a PLC.

**You need:** a Linux x86_64 machine and an MQTT broker. On Debian or Ubuntu, install mosquitto on the same machine:

```bash
sudo apt install mosquitto mosquitto-clients
```

Mosquitto listens on port 1883, which is the broker address in the quickstart `poller.yaml` files.

**Unpack the release.** Download `opencap-engine-X.Y.Z-linux-x86_64.tar.gz` from the release page ([install options](install.md)):

```bash
tar xzf opencap-engine-*-linux-x86_64.tar.gz
cd opencap-engine-*-linux-x86_64
```

The folder holds the `opencap-engine` binary and ready-made config folders such as `config-sim`, `config-modbus` and `config-opcua` (or `example-config`). Run every command below from inside this folder, because the output path `data/saf.sqlite` is relative to the current directory.

**Check the build:**

```bash
./opencap-engine check --config config-sim -v
```

This prints the read plan and a cycle-time estimate for each device.

**Run it:**

```bash
OPENCAP_API_TOKEN=change-me ./opencap-engine run --config config-sim
```

`OPENCAP_API_TOKEN` is the admin token for the web UI and API; without it they are limited to localhost and cannot change the configuration. Pick your own secret.

**In a second terminal, watch the data and check the health endpoint:**

```bash
mosquitto_sub -h 127.0.0.1 -t '#' -v
curl localhost:8080/health/ready
```

You should see messages on topics such as `opencap/water_plant/tank1/data` (the topic layout is explained in [section 4](#4-what-gets-published-to-mqtt)). `/health/ready` returns 200 once every polled device has finished one cycle, and 503 with the devices still waiting until then.

**Open the web UI** at <http://localhost:8080/ui/> and log in with the token. The [web UI guide](web-ui.md) walks through the screens.

The web UI is laid out like an industrial configuration tool: a project tree on the left, a table for the selected node on the right, an event log at the bottom. [Web UI guide](web-ui.md) has the details and screenshots.

Stop `run` with Ctrl-C. It shuts down cleanly.

## 3. Connect your first real PLC

### Choose the driver

Each device in `devices.json` has a `driver` name, and each tag has an `address` in the syntax of that driver.

| Protocol | `driver` value | Example address | Notes |
|---|---|---|---|
| Modbus TCP | `modbus_tcp` | `400001` (holding register) | Any Modbus TCP server or gateway. Data types: uint16, int16, uint32, float32 and others. |
| Modbus RTU | `modbus_rtu` | `400001` | Serial line, or RTU frames over a serial-to-TCP gateway. Needs `transport` and serial settings. |
| Allen-Bradley ControlLogix, CompactLogix, Micro800 | `ab_logix` | a symbolic tag name from your PLC project | EtherNet/IP. |
| Allen-Bradley SLC 500, MicroLogix (EtherNet/IP) | `ab_pccc` | `N7:0`, `T4:0.ACC` | PCCC data-table addresses. |
| Allen-Bradley SLC 500, MicroLogix (serial) | `ab_df1` | `N7:0` | DF1 full duplex over a serial line or gateway. |
| Siemens S7-300, 400, 1200, 1500 | `s7` | `MW10` | Rack and slot are set in `params`. |
| Mitsubishi MELSEC Q, L, iQ-R | `melsec_mc` | `D100` | MC protocol 3E frame, TCP or UDP. |
| Omron CS1, CJ1, CJ2 | `omron_fins` | `D100` | FINS over UDP or TCP. |
| BACnet/IP | `bacnet_ip` | `AI:1`, `AV:3.PV` | Building controllers. Browse lists the device's objects. |
| SNMP agent | `snmp` | `sysUpTime.0`, `1.3.6.1.2.1.2.2.1.10.2` | Read-only SNMP v1, v2c, v3; community and passwords come from environment variables. Browse walks the agent. |
| Beckhoff TwinCAT | `ads` | `MAIN.nCounter`, `0x4020:100`, `%MW50` | Read-only ADS over TCP 48898; the PLC needs a route for opencap's AMS NetId. Browse lists the PLC's symbols. |
| RTUs, substations (IEC 104) | `iec104` | `47.1001`, `47.1001.M_ME_NC_1`, `47.1003.SP` | Read-only controlling station over TCP 2404: the common address and the object address; browse lists what the station reports. Never sends a command. |
| OPC UA server | `opcua_client` | `ns=2;s=Name` or `i=2259` | Polled reads of NodeIds. Security policy `None` is the tested path. |
| Simulator | `simulator` | `SINE(60000, 20, 95)` | No network. Used for the quick start. |

Run `./opencap-engine drivers` to list the drivers this build implements. The per-driver parameters and address syntax are on the [driver pages](drivers/index.md).

### Config folder layout

A config folder holds these files (the engine also reads an `overrides.yaml` if you add one; skip it for a first setup):

```text
config-modbus/
  poller.yaml        global settings: MQTT broker, outbox, admin API
  devices.json       channels, devices and the tags to read
  devices_map.yaml   the SubDeviceId (and optional topic) for each device
```

### A minimal Modbus TCP example

Copy the quickstart Modbus folder, so the original stays intact, and edit the copy:

```bash
cp -r config-modbus my-plc
```

`my-plc/devices.json` is the file you change. Replace `PLC_IP_HERE` with your PLC's IP address, and set the tags to the registers you want. This is the content of the quickstart file:

```json
{
 "version": 1,
 "channels": [
  {
   "name": "Plant",
   "enabled": true,
   "devices": [
    {
     "id": "Plant/PLC1",
     "channel": "Plant",
     "name": "PLC1",
     "driver": "modbus_tcp",
     "host": "PLC_IP_HERE",
     "port": 502,
     "params": {},
     "scan_ms": 1000,
     "min_scan_ms": 500,
     "timeout_ms": 3000,
     "retries": 2,
     "demote_after": 3,
     "demote_for_ms": 30000,
     "enabled": true,
     "publish": {"mode": "interval", "interval_ms": 2000, "heartbeat_ms": 300000, "deadband": 0.0, "env": "test", "format": "subdevice_json"},
     "tags": [
      {"name": "Reg1", "address": "400001", "dtype": "uint16"},
      {"name": "Reg2", "address": "400002", "dtype": "int16"}
     ]
    }
   ]
  }
 ]
}
```

`my-plc/devices_map.yaml` sets the SubDeviceId that appears in the MQTT payload. Use your own name:

```yaml
defaults:
  env: test
devices:
  Plant/PLC1:
    sub_device_id: PHOENIX_PLC_1
```

`my-plc/poller.yaml` points at the local broker and the outbox. Leave it as it is for a first test:

```yaml
instance: opencap-quickstart
log_level: INFO
mqtt:
  host: 127.0.0.1
  port: 1883
  client_id: opencap-quickstart
saf:
  path: data/saf.sqlite
api:
  bind: 127.0.0.1
  port: 8080
```

**Register numbering.** The quickstart describes `400001` as holding register 1. The `zero_based` parameter of `modbus_tcp` (default `true`, see the [Modbus TCP page](drivers/modbus-tcp/index.md)) decides how these numbers map to the registers your device uses. Compare one read with a value you know from the PLC before you trust the numbers.

### Check, read, run

Run these from the unpacked folder:

```bash
./opencap-engine check --config my-plc -v                      # read plan, no values
./opencap-engine read "Plant/PLC1" --config my-plc             # one read, printed, no MQTT
./opencap-engine run  --config my-plc                          # poll and publish
```

In another terminal, `mosquitto_sub -h 127.0.0.1 -t '#' -v` shows the data as it is published. Device ids are `<channel>/<device>`, so `Plant/PLC1` is the device named `PLC1` in the channel `Plant`.

If your broker needs a login, set `mqtt.username` in `poller.yaml` and put the password in the environment variable `OPENCAP_MQTT_PASSWORD`. Secrets are never written into the config files.

### OPC UA and serial examples

- **OPC UA:** copy `config-opcua` in the same way. Set `PLC_IP_HERE` and the port (4840 is common), and use real NodeIds as tag addresses. The sample tag `i=2259` is the server's own State node and works on any OPC UA server, so it is a good first test.
- **Serial PLCs** (`modbus_rtu`, `ab_df1`) need `transport` and serial settings in `params`. Read the [driver pages](drivers/index.md) for your protocol before you start, and see the limits in section 7.

## 4. What gets published to MQTT

opencap publishes on these topics. `opencap` is the default topic prefix (`mqtt.topic_prefix`). Channel, device and instance names are lowercased, and any character outside `a-z 0-9 . _ -` becomes `_`, so `Plant A` becomes `plant_a`.

| Topic | Retained | Content |
|---|---|---|
| `opencap/<channel>/<device>/data` (or the device's own topic) | no | The values, as SubDevice JSON |
| `opencap/<channel>/<device>/status` | yes | `state` (`ok`, `offline` or `demoted`), `last_good` time, `errors` count |
| `opencap/poller/<instance>/status` | yes | `online` after each connect, `offline` on a clean stop and as the last-will message |

A data message carries only tags with good quality in `Data`. If a tag is not good, `DataValid` is false and the tag is listed in `BadTags`. `DateTime` is the time of the newest good read. A device with no good read since start publishes only status messages. Delivery is QoS 1, so after a reconnect a message can arrive twice.

For the complete topic and quality rules, see the [payload spec](northbound/payload-iotgw-json.md).

### Derived tags

A derived tag is computed from other tags: a sum, an average, a bit of a status word, a scaled value, a totalizer. In the
Configuration window it is the **Derived Tags** branch of the project tree; **New derived tag** opens a dialog with the
inputs (pick a device and a tag, give the input a name), an editor for the expression, and a live preview that shows the
result on the real input values and which engine runs it. A derived tag lives on a virtual device (for example
`Derived/Calc`) and is published like any other tag, to MQTT, to the OPC UA server and to the API. It is read-only and never
reaches a PLC. If an input is bad the derived tag is bad. The full rules are in the [spec](spec/derived-tags.md); saving
changes the project file and the change applies at the next reload.

## 5. Test store-and-forward (broker outage)

This test shows that data survives a broker outage. Run it with a device that is publishing.

1. Start `run` with your config, and keep `mosquitto_sub -h 127.0.0.1 -t '#' -v` running.
2. Stop the broker: `sudo systemctl stop mosquitto`. Wait 30 seconds. While the broker is down, opencap keeps the messages in its outbox, `data/saf.sqlite`.
3. Start the broker again: `sudo systemctl start mosquitto`.
4. The messages from the gap arrive at the subscriber after the reconnect. Duplicates are possible with QoS 1.

To see the queue while the broker is down, open the **Data Logger** page, **Status** tab: the **Store and forward** table shows the messages waiting, their size and the age of the oldest. An admin can pause, resume or purge an outbox there. If the outbox cannot be written (a bad directory, a full disk), opencap keeps running, `/health` says `degraded`, and the table says why; see [Northbound: store-and-forward](northbound/index.md#store-and-forward). `./opencap-engine check` warns when the outbox is too small for a 24 hour outage.

## 6. Troubleshooting

Start with these commands, and run them from the folder that holds your config:

```bash
./opencap-engine check --config my-plc -v        # config errors, driver not compiled in, read plan
./opencap-engine read "Plant/PLC1" --config my-plc   # does one read work, and what does it return?
./opencap-engine identity "Plant/PLC1" --config my-plc   # vendor and model, if the PLC reports them
./opencap-engine info                            # support summary
curl localhost:8080/health/ready                 # 503 lists the devices still waiting
curl localhost:8080/health/live                  # the process is up
```

The engine writes logs as JSON lines on stdout.

**When you ask for help,** send:

- the terminal output of `check -v`, of `read`, and the first 30 lines of `run`;
- the output of `curl localhost:8080/api/v1/support`. It hides addresses, so it is safe to paste.

Read the output before you post it anywhere public.

## 7. Limits of this version

- **Early release (0.1.0).** Some drivers have not yet been tried against real equipment: S7, MELSEC, FINS and OPC UA are the first to check on a bench.
- **opencap reads, it does not write.** There is no way to write a value to a PLC. When writes arrive they will be off by default and every write will be recorded in an audit log.
- **OPC UA client:** polled reads only, no subscriptions. Security policy `None` is the tested path; secure policies are untested against a real PLC.
- **OPC UA server** (for SCADA clients) is off by default and read-only; see [OPC UA server](northbound/opcua-server/index.md).
- **Serial lines:** give `modbus_rtu` and `ab_df1` devices `transport: tcp` (a serial-over-TCP gateway) or `transport: serial` (a local port) in their `params`. See [Serial lines](drivers/serial/index.md).
- **Web UI:** you can add, edit and delete channels, devices and tags. The device map and overrides are not editable in the UI yet; edit those files and reload (see [Configuration](configuration/index.md)).
- **KEPServerEX import** is not available in this engine yet; see [Import from KEPServerEX](import/index.md).
- **Open endpoints:** `/health`, `/health/ready`, `/health/live`, `/metrics`, `/api/v1/about` and `/api/v1/support` need no token. With no token configured, the rest of the API is read-only and answers only requests from localhost.
