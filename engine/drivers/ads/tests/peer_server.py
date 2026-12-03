#!/usr/bin/env python3
"""The pyads test server as an independent ADS peer for tests/peer.rs (ADR-0020).

    peer_server.py <port> <log file>

serves a few variables on 127.0.0.1:<port> and appends the AMS command id of every request it receives to the log file,
one per line, so the test can check that only ReadDeviceInfo (1), Read (2) and ReadState (4) arrived. It prints `ready` once
it listens.
"""
import struct
import sys
import time

import pyads
from pyads.testserver import AdsTestServer, AdvancedHandler, PLCVariable
from pyads.testserver.testserver import AdsClientConnection

port, log = int(sys.argv[1]), sys.argv[2]
orig = AdsClientConnection.construct_request


def tap(request_bytes):
    body = bytes(request_bytes)[6:]
    with open(log, "a") as f:
        f.write(f"{struct.unpack('<H', body[16:18])[0]}\n")
    return orig(request_bytes)


AdsClientConnection.construct_request = staticmethod(tap)

handler = AdvancedHandler()
handler.add_variable(PLCVariable("a", 1234, pyads.constants.ADST_UINT16, "UINT", index_group=0x4020, index_offset=16))
handler.add_variable(PLCVariable("b", struct.pack("<f", 1.5), pyads.constants.ADST_REAL32, "REAL", index_group=0x4020, index_offset=32))
handler.add_variable(PLCVariable("c", struct.pack("<i", -70000), pyads.constants.ADST_INT32, "DINT", index_group=0x4020, index_offset=40))
handler.add_variable(PLCVariable("s", b"Hello\x00\x00\x00", pyads.constants.ADST_STRING, "STRING(7)", index_group=0x4040, index_offset=0))
server = AdsTestServer(handler=handler, port=port, logging=False)
server.start()
print("ready", flush=True)
while True:
    time.sleep(1)
