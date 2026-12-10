# Allen-Bradley PCCC (SLC 500, MicroLogix, PLC-5)

![Allen-Bradley PCCC settings in the New Device wizard](../../assets/drivers/ab-pccc.png)
*The Allen-Bradley PCCC settings in the web UI: **New Channel** or **New Device**, Communications page. Each setting shows its default and a hint.*


| key | type | default | Notes (KEPServerEX source) |
|---|---|---|---|
| `path` | str \| null | null | CIP route after the IP, if any |
| `max_elements` | int | 100 | — (elements per file-block read) |
| `max_gap` | int | 4 | — (unused elements allowed between merged tags) |
| `request_size` | int | 232 | `controllogix_ethernet.DEVICE_REQUEST_SIZE` (max data bytes per read; clamped to 255, the PCCC 1-byte limit) |
| `file_check` | bool | true | — (read the PLC's file directory once and reject blocks for missing/short files before sending) |

BCD (D-470): `bcd16` reads a word of an N, B or other 16-bit file and `bcd32` a long of an L file as binary-coded
decimal; a digit above 9 is `bad_decode`. `int8`, `uint8` and `date` are refused when the tags are planned: a data file
has no 8-bit element and no date.
