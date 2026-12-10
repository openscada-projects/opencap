# Modbus RTU

![Modbus RTU settings in the New Device wizard](../../assets/drivers/modbus-rtu.png)
*The Modbus RTU settings in the web UI: **New Channel** or **New Device**, Communications page. Each setting shows its default and a hint.*


Every `modbus_tcp` key above applies unchanged (`unit_id`, `zero_based`, word/byte order, `max_holding`, ...): same
parser, planner and decoder. Plus the serial keys above and:

| key | type | default | meaning |
|---|---|---|---|
| `transport` | `tcp` \| `serial` \| `unmapped` | `tcp` | `tcp` = RTU frames on a TCP socket (gateway in transparent mode); RFC 2217 is not supported |
| `inter_frame_ms` | number \| null | null | silence kept between frames on the line; null = 3.5 characters at `baudrate` (≥ 1.75 ms) |
| `local_echo` | bool | false | drop the echo of our own request (2-wire RS-485 adapters that echo) |
| `close_on_timeout` | bool \| null | null | close the line after a timeout: RTU has no transaction id, so a late reply could otherwise be read as the next one's. Unset: true when the device is alone on its line, false on a multi-drop line (one silent unit must not reopen the line under the others; pymodbus skips replies from another unit or function code). An explicit true or false always wins |

Devices on one line (same `transport`, host and port, or the same local port) must agree on `baudrate`, `bytesize`,
`parity`, `stopbits` and driver (`ab_df1`: also `error_check`); a mismatch between enabled devices is a config error
at load time.

**Limits.** The serial library cannot open a
port with mark/space parity or 1.5 stop bits (the connect error says so), and the `serial_ports` mapping is not applied yet: give RTU devices `transport: tcp` or `serial` directly.

The data types are those of [Modbus TCP](../modbus-tcp/index.md), `bcd16` and `bcd32` included; `int8`, `uint8` and `date`
are refused when the tags are planned.
