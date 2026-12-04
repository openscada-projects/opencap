# Serial lines

![Modbus RTU settings in the web UI](../../assets/drivers/modbus-rtu.png)
*The serial settings of `modbus_rtu` in the New Device wizard.*


A serial PLC is reached through `params.transport`:

| `transport` | reached at | notes |
|---|---|---|
| `tcp` (default) | `host:port` | raw TCP to a serial-over-TCP gateway / virtual COM server (TCP server mode): the socket carries the serial bytes, the gateway owns baud and parity |
| `serial` | `host` = device path (`/dev/ttyUSB0`, `COM3`), `port` 0 | local serial port, opened exclusively with `baudrate`/`bytesize`/`parity`/`stopbits` |
| `rfc2217` | `host:port` | Telnet COM-port-control server (RFC 2217); the line settings are negotiated. **ab_df1 only** |

Common serial params: `baudrate` (19200), `bytesize` (8), `parity` (`N`/`E`/`O`/`M`/`S`, or none/even/odd), `stopbits`
(1, 1.5, 2).

## Choosing the transport

Set `transport` and the line settings in the device's `params` (in `devices.json`, or in `overrides.yaml` under the device):

```json
{"id": "Plant/PLC1", "driver": "modbus_rtu", "host": "192.0.2.50", "port": 4001,
 "params": {"transport": "tcp", "unit_id": 1, "baudrate": 19200, "parity": "E"}}
```

- A **serial-to-TCP gateway** (transparent / raw TCP server mode): `transport: tcp`, `host` and `port` of the gateway.
- A **local serial port**: `transport: serial`, `host` the device path (`/dev/ttyUSB0` or `COM3`), `port` 0. The user
  running opencap needs access to the port (on Linux, the `dialout` group).
- An **RFC 2217** server (`ab_df1` only): `transport: rfc2217`, `host` and `port`.

Several devices on one line (same `transport`, host and port, or the same local port) share one connection and must
agree on `baudrate`, `bytesize`, `parity`, `stopbits` and driver; a mismatch is a configuration error at load time.
A project that came from KEPServerEX names a COM port (`com_port`) and starts at `transport: unmapped`: map each COM
port in `overrides.yaml` and the device takes the transport, host and port from it:

```yaml
serial_ports:
  COM112: 192.0.2.50:4001            # raw TCP gateway (same as tcp://192.0.2.50:4001)
  COM7: rfc2217://192.0.2.51:4002    # RFC 2217 COM-port server (ab_df1 only)
  COM3: /dev/ttyUSB0                 # local serial port on the opencap host
```

Keys are case-insensitive, and one entry serves every device on that COM port. A device's own override (`host`, `port`,
`params.transport`) wins. A device whose COM port has no entry is disabled with a warning; an entry no device uses is a
warning; a value that cannot be parsed makes the configuration invalid. This applies to a v1 project (`devices.json`);
a project v2 holds the transport, host and port in `project.json` itself.

Check with `opencap-engine check --config DIR` and `opencap-engine read "Plant/PLC1" --config DIR`; on failure `read`
prints why.
