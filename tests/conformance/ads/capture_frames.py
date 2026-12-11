#!/usr/bin/env python3
"""Capture ADS frames for tests/conformance/ads/frames.

The requests are what Beckhoff's own client library (AdsLib, the C++ library that pyads 3.6.0 builds and wraps) sends;
the replies are what the pyads test server (a Python ADS server written independently of both this repository and
AdsLib) answers. Both go over a real TCP connection on 127.0.0.1:48898 (AdsLib connects to that port only).

    python3 -m venv /tmp/v && /tmp/v/bin/pip install pyads==3.6.0
    /tmp/v/bin/python tests/conformance/ads/capture_frames.py tests/conformance/ads/frames

writes requests.json and replies.json. Nothing here is sent to a real PLC.
"""
import json
import struct
import sys
import time

import pyads
from pyads.testserver import AdsTestServer, AdvancedHandler, PLCVariable
from pyads.testserver.testserver import AdsClientConnection

raw_requests = []
raw_replies = []

orig_request = AdsClientConnection.construct_request
orig_response = AdsClientConnection.construct_response


def tap_request(request_bytes):
    raw_requests.append(bytes(request_bytes))
    return orig_request(request_bytes)


def tap_response(response_data, request):
    out = orig_response(response_data, request)
    raw_replies.append(bytes(out))
    return out


AdsClientConnection.construct_request = staticmethod(tap_request)
AdsClientConnection.construct_response = staticmethod(tap_response)

handler = AdvancedHandler()
handler.add_variable(PLCVariable("a", 1234, pyads.constants.ADST_UINT16, "UINT", index_group=0x4020, index_offset=16))
handler.add_variable(PLCVariable("b", struct.pack("<f", 1.5), pyads.constants.ADST_REAL32, "REAL", index_group=0x4020, index_offset=32))
handler.add_variable(PLCVariable("s", b"Hello\x00\x00\x00", pyads.constants.ADST_STRING, "STRING(7)", index_group=0x4040, index_offset=0))
server = AdsTestServer(handler=handler, port=48898, logging=False)
server.start()
time.sleep(0.3)
pyads.set_local_address("10.0.0.5.1.1")
pyads.open_port()
pyads.add_route("127.0.0.1.1.1", "127.0.0.1")
plc = pyads.Connection("127.0.0.1.1.1", 851, "127.0.0.1")
plc.open()
plc.read_device_info()
plc.read_state()
plc.read(0x4020, 16, pyads.PLCTYPE_UINT)
plc.read(0x4020, 32, pyads.PLCTYPE_REAL)
plc.read(0x4040, 0, pyads.PLCTYPE_STRING)
# AddDeviceNotification (on change) and DeleteDeviceNotification, as AdsLib builds them. The pyads server answers
# with a handle but never sends a DeviceNotification over the socket, so no stream frame is captured.
attr = pyads.NotificationAttrib(2, trans_mode=pyads.ADSTRANS_SERVERONCHA, max_delay=0, cycle_time=100)
handles = plc.add_device_notification((0x4020, 16), attr, lambda *a: None)
plc.add_device_notification((0x4020, 32), pyads.NotificationAttrib(4, trans_mode=pyads.ADSTRANS_SERVERONCHA, max_delay=250, cycle_time=1000), lambda *a: None)
plc.del_device_notification(*handles)
plc.close()
time.sleep(0.2)


def net(b):
    return ".".join(str(x) for x in b)


def request_vector(i, frame):
    body = frame[6:]
    target, tport = body[0:6], struct.unpack("<H", body[6:8])[0]
    source, sport = body[8:14], struct.unpack("<H", body[14:16])[0]
    command, flags = struct.unpack("<HH", body[16:20])
    invoke = struct.unpack("<I", body[28:32])[0]
    data = body[32:]
    request = {"command": command}
    if command == 2:
        group, offset, length = struct.unpack("<III", data)
        request.update({"group": group, "offset": offset, "length": length})
    if command == 6:
        group, offset, length, mode, delay, cycle = struct.unpack("<IIIIII", data[:24])
        assert mode == 4 and len(data) == 40 and data[24:] == bytes(16), (mode, len(data))
        request.update({"group": group, "offset": offset, "length": length, "max_delay_ms": delay // 10000, "cycle_ms": cycle // 10000})
        assert delay % 10000 == 0 and cycle % 10000 == 0
    if command == 7:
        (handle,) = struct.unpack("<I", data)
        request.update({"handle": handle})
    names = {1: "ReadDeviceInfo", 2: "Read", 4: "ReadState", 6: "AddDeviceNotification", 7: "DeleteDeviceNotification"}
    assert command in names and flags == 4, (command, flags)
    return {
        "id": "adslib-%d-%s" % (i, names[command].lower()),
        "description": "%s as Beckhoff's AdsLib sends it" % names[command],
        "input": {
            "target_net_id": net(target), "target_port": tport, "source_net_id": net(source), "source_port": sport,
            "invoke_id": invoke, "request": request,
        },
        "expected": {"hex": frame.hex()},
    }


def reply_vector(i, frame, request):
    names = {1: "ReadDeviceInfo", 2: "Read", 4: "ReadState", 6: "AddDeviceNotification", 7: "DeleteDeviceNotification"}
    command = struct.unpack("<H", frame[6 + 16:6 + 18])[0]
    data = frame[6 + 32:]
    assert struct.unpack("<I", data[:4])[0] == 0
    if command == 1:
        name = data[8:].split(b"\0")[0].decode()
        expected = {"device_info": {"major": data[4], "minor": data[5], "build": struct.unpack("<H", data[6:8])[0], "name": name}}
    elif command == 4:
        ads, device = struct.unpack("<HH", data[4:8])
        expected = {"state": {"ads": ads, "device": device}}
    elif command == 6:
        (handle,) = struct.unpack("<I", data[4:8])
        expected = {"handle": handle}
    elif command == 7:
        expected = {"deleted": True}
    else:
        (n,) = struct.unpack("<I", data[4:8])
        expected = {"data": data[8:8 + n].hex()}
    return {
        "id": "pyads-%d-%s" % (i, names[command].lower()),
        "description": "reply to %s from the pyads test server" % names[command],
        "input": {"frame": frame.hex(), "request": request["input"]["request"]},
        "expected": expected,
    }


requests = [request_vector(i, f) for i, f in enumerate(raw_requests)]
replies = [reply_vector(i, f, requests[i]) for i, f in enumerate(raw_replies)]
out = sys.argv[1]
for name, vectors, text in (
    ("requests", requests, "Requests as Beckhoff's AdsLib sends them: the driver's encoder must produce the same bytes."),
    ("replies", replies, "Replies of the pyads test server and what the driver reads from them."),
):
    doc = {
        "format": 1,
        "area": "ads/frames",
        "description": text,
        "generated_by": "tests/conformance/ads/capture_frames.py (pyads 3.6.0: AdsLib client, pyads.testserver server) over TCP on 127.0.0.1",
        "vectors": vectors,
    }
    with open("%s/%s.json" % (out, name), "w") as f:
        f.write(json.dumps(doc, indent=1))
    print(name, len(vectors))
