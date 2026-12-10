#!/usr/bin/env python3
"""What pyads (3.6.0) says about the IEC date and time types, for tests/dates.rs.

    peer_types.py

reads one JSON object on stdin ({"PLCTYPE_DT": [0, 1794824100, 4294967295], ...}) and prints one JSON object: for each of
the PLCTYPE constants pyads has for these types, the width in bytes, whether it is signed, and the bytes pyads' own ctypes
encoder produces for each sample value. pyads has no epoch or unit of its own for them (a DT is a DWORD to it), so what is
independent here is the width, the signedness and the byte order. No server is started.
"""
import ctypes
import json
import sys

import pyads

samples = json.load(sys.stdin)
out = {}
for name, values in samples.items():
    ctype = getattr(pyads.constants, name)
    signed = ctype(-1).value < 0
    out[name] = {
        "size": ctypes.sizeof(ctype),
        "signed": signed,
        "bytes": {str(v): bytes(ctype(v)).hex() for v in values},
    }
json.dump(out, sys.stdout)
