# opencap

**opencap** is an open-source industrial connectivity server. It polls PLCs over their native protocols, publishes one JSON
message per device to an MQTT broker, and can serve the same values to SCADA clients over OPC UA. A local outbox keeps
messages while the broker is unreachable, so an outage loses no data. It is one program with a built-in web UI, and it is
designed as an open alternative to KEPServerEX.

**Documentation: <https://openscada-projects.github.io/opencap/>**

> **Status: early release (0.1.0).** Try it on a test bench first. No driver has been validated on field equipment yet; see the
> table below.

## Features

- **One program, no runtime:** a single `opencap-engine` binary for Linux and Windows, a container image and a desktop app.
- **Many protocols:** Modbus, Allen-Bradley, Siemens S7, Mitsubishi, Omron FINS, BACnet/IP and OPC UA (table below).
- **MQTT with store-and-forward:** QoS 1 through a local SQLite outbox; messages are deleted only after the broker acknowledges
  them. Retained status topics and a last-will message. Sparkplug B and an IoT Gateway JSON format as options. Each
  outbox has a disk reserve, degraded mode, a size estimate in `opencap check`, and pause, resume and purge for an admin.
- **OPC UA server** for SCADA and HMI clients, with KEPServerEX-style NodeIds (off by default, read-only), session, subscription and item limits, a trusted-clients list and an OPC UA Server settings page.
- **Checked before it runs:** `opencap-engine check` validates the configuration and prints each device's read plan and
  estimated cycle time before anything goes on the wire.
- **Web UI and API:** a Configuration window (project tree, properties, live values, Quick Client, diagnostics, event log), with
  add, edit and delete of channels, devices and tags, an audit log, health endpoints and Prometheus metrics.
- **Reads only:** opencap never writes a value to a PLC.

## Drivers

| `driver` | Protocol | Devices | Status |
|---|---|---|---|
| `modbus_tcp` | Modbus TCP | any Modbus TCP server or gateway | tested against simulators |
| `modbus_rtu` | Modbus RTU, serial or over TCP | RTU devices, serial gateways | tested against simulators |
| `ab_logix` | EtherNet/IP, CIP symbolic tags | ControlLogix, CompactLogix, Micro800 | tested against simulators |
| `ab_pccc` | EtherNet/IP, PCCC | SLC 500, MicroLogix, PLC-5 | tested against simulators |
| `ab_df1` | DF1 full duplex, serial | SLC 500, MicroLogix | tested against simulators |
| `s7` | S7comm (ISO-on-TCP) | S7-300, 400, 1200, 1500 | simulator only, **field-untested** |
| `melsec_mc` | MC protocol, 3E frame | MELSEC Q, L, iQ-R | simulator only, **field-untested** |
| `omron_fins` | FINS over UDP or TCP | CS1, CJ1, CJ2 | simulator only, **field-untested** |
| `dnp3` | DNP3 master over TCP, read-only | RTUs, IEDs, relays, meters | simulator and opendnp3 only, **field-untested** |
| `bacnet_ip` | BACnet/IP (reads, COV) | building controllers, gateways, routers | simulator and a second BACnet stack only, **field-untested** |
| `snmp` | SNMP v1, v2c, v3 (GET, GETNEXT, walk; read-only) | switches, UPSs, meters, any SNMP agent | simulator and net-snmp `snmpd` only, **field-untested** |
| `iec104` | IEC 60870-5-104 controlling station over TCP (interrogation, spontaneous values, quality and time tags; read-only) | RTUs, substation gateways, protection relays | simulator and lib60870-C only, **field-untested**; no redundancy groups or TLS |
| `ads` | Beckhoff ADS / TwinCAT (reads by symbol or index group; read-only) | TwinCAT 2 and 3 PLCs, CX controllers | simulator, pyads test server and ads-rs only, **field-untested**; symbol upload not checked against an independent server |
| `opcua_client` | OPC UA, polled reads | any OPC UA server | simulator only, **field-untested**; no subscriptions yet, secure policies untested |
| `simulator` | none (computed values) | demos and testing | built in |

Parameters and address syntax for each driver are in the [driver pages](https://openscada-projects.github.io/opencap/drivers/).

## Install and quick start

Download the Linux archive from the [releases page](https://github.com/openscada-projects/opencap/releases) (a Windows MSI that installs the service, a Windows zip,
desktop installers and the container image `ghcr.io/openscada-projects/opencap` are there too), and install an MQTT broker
(for a test: `sudo apt install mosquitto mosquitto-clients`).

```bash
tar xzf opencap-engine-*-linux-x86_64.tar.gz && cd opencap-engine-*-linux-x86_64
./opencap-engine check --config example-config -v        # validate; prints the read plan
OPENCAP_API_TOKEN=<secret> ./opencap-engine run --config example-config
```

No PLC is needed: the example config uses two simulated devices. In another terminal:

```bash
mosquitto_sub -h 127.0.0.1 -t '#' -v        # the data
curl localhost:8080/health/ready            # 200 once every device has finished a cycle
```

Open <http://127.0.0.1:8080/ui/> and log in with the token. To connect a real PLC, copy `example-config`, edit `devices.json`,
and try it with `./opencap-engine read "<channel>/<device>" --config <dir>` before `run`. The
[user guide](https://openscada-projects.github.io/opencap/user-guide/) walks through it; running as a service (systemd,
Windows service, Docker) is in [Install and run](https://openscada-projects.github.io/opencap/install/).

## Guides

From the team behind [OpenEMST](https://openemst.com/open-source/):

- [opencap as a KEPServerEX alternative](https://openemst.com/kepserverex-alternative/): what it does and what it doesn't
- [Migrating a KEPServerEX project to MQTT](https://openemst.com/blogs/migrate-kepserverex-to-mqtt/)
- [Modbus to MQTT: publish meter and PLC data](https://openemst.com/blogs/modbus-to-mqtt/)

## Roadmap

Planned, in no fixed order:

- **Configuration:** edit the device map and overrides in the web UI; import a KEPServerEX project (again, as a three-way merge into an existing project v2: your edits stay, conflicts are listed).
- **Drivers:** generic EtherNet/IP; OPC UA client subscriptions.
- **Servers for SCADA:** Modbus TCP, DNP3 and IEC 104 servers; an OPC DA bridge on Windows.
- **Data features:** derived tags, alarms, a data logger (SQL, CSV).
- **Operations:** redundancy (active and warm standby); deb and rpm packages.
- **Writes:** off by default, with an audit record of every write, once designed and reviewed. They do not exist today.

## Contributing, security, license

- [CONTRIBUTING.md](CONTRIBUTING.md) explains how to build and contribute.
- [SECURITY.md](SECURITY.md) explains how to report a vulnerability privately.
- opencap is licensed under the [Apache License 2.0](LICENSE). Copyright the opencap contributors.
