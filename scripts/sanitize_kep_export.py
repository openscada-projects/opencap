#!/usr/bin/env python3
"""Reduce and anonymise a KEPServerEX JSON export into a small, safe test fixture.

    python3 scripts/sanitize_kep_export.py SOURCE.json OUT.json [--max-tags N] [--max-devices N]

The source never leaves your machine and is never committed. The output keeps the *structure* the importer
cares about (every driver type, serial DF1, ControlLogix symbolic and data-table, Micro800, OPC UA client
items, aliases, tag groups, log groups, the opaque `*_HASHED_LEGACY_BLOB` containers, the UTF-8 BOM, scan
modes, a disabled device, a host with trailing whitespace, a channel without devices ...) and replaces
everything that identifies a site:

* channel / device / tag / group / alias names, descriptions and symbolic addresses: every alphabetic word
  becomes a synthetic word (`QA`, `QB`, ... letters only, so the importer's same-address heuristics, which
  compare words, still see "same signal" / "different signal"); digits, punctuation, spaces and case style
  are kept; a non-ASCII word keeps one non-ASCII letter;
* IPv4 addresses become 10.77.x.y (stable per address); OPC UA endpoints become opc.tcp://10.78.x.y:4840/ua;
* passwords, hashes, user names, DSN, client ids, application keys, and file paths become `CANARY_*`
  strings: the importer tests assert that no output ever contains `CANARY`;
* the `*_HASHED_LEGACY_BLOB` and other byte blobs keep their length but get a synthetic pattern;
* unique ids are renumbered.

Afterwards the script checks the result against the source: no word of 4+ letters that appeared in a name,
address, host or secret of the source may appear in a value of the output. It exits 1 if one does.
"""
import argparse
import json
import re
import sys
from collections import Counter, OrderedDict

PASS_WORDS = {"TEST", "DEVICE", "TAG", "TAGS", "VALUES", "VALUE", "GROUP"}  # kept as they are (the importer keys on "test")
NAME_KEY = "common.ALLTYPES_NAME"
DESC_KEY = "common.ALLTYPES_DESCRIPTION"
ADDR_KEY = "servermain.TAG_ADDRESS"
DRIVER_KEY = "servermain.MULTIPLE_TYPES_DEVICE_DRIVER"
SECRET_SUFFIXES = ("PASSWORD", "USERNAME", "CLIENT_ID", "APPKEY", "_DSN", "DSN_USERNAME", "DSN_PASSWORD")
# address words that are protocol syntax, not site names
ADDR_KEEP = {"DB", "DBX", "DBB", "DBW", "DBD", "MW", "MD", "MB", "IW", "QW", "IB", "QB", "ID", "QD", "ST", "NS", "PROGRAM", "MAIN"}
IP = re.compile(r"\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}")


def b26(n):
    s = ""
    n += 1
    while n:
        n, r = divmod(n - 1, 26)
        s = chr(65 + r) + s
    return s


class Mapper:
    def __init__(self):
        self.words = {}
        self.ips = {}
        self.atoms = set()  # source words that must not survive
        self.next_id = 1000

    def word(self, w, protect=()):
        up = w.upper()
        if up in PASS_WORDS or up in protect:
            return w
        if len(w) >= 4:
            self.atoms.add(w.lower())
        if up not in self.words:
            self.words[up] = "Q" + b26(len(self.words))
        out = self.words[up]
        if not w.isascii():
            out += "\u00fc"
        if w.isupper():
            return out
        if w.islower():
            return out.lower()
        return out[0] + out[1:].lower()

    def text(self, s, protect=()):
        """Map every alphabetic word, keep digits and punctuation."""
        return re.sub(r"[^\W\d_]+", lambda m: self.word(m.group(0), protect), s)

    def ip(self, m):
        if m not in self.ips:
            n = len(self.ips)
            self.ips[m] = "10.77.%d.%d" % (n // 250, n % 250 + 1)
            self.atoms.add(m)
        return self.ips[m]

    def hostish(self, s):
        return IP.sub(lambda m: self.ip(m.group(0)), s)

    def uid(self):
        self.next_id += 1
        return self.next_id


def pattern_blob(blob):
    return [(i * 7 + 13) % 256 if v else 0 for i, v in enumerate(blob)] if blob and max(blob) > 1 else list(blob)


class Sanitizer:
    def __init__(self):
        self.m = Mapper()
        self.canary = Counter()

    def canary_for(self, key, v):
        if v in ("", None):
            return v
        self.m.atoms.add(str(v).lower())
        k = key.split(".")[-1].replace("DEVICE_", "").replace("CHANNEL_", "")
        self.canary[k] += 1
        return "CANARY_%s_%d" % (k, self.canary[k])

    def scalar(self, key, v, addr_symbolic=True):
        if isinstance(v, bool) or not isinstance(v, (str, list, int, float)) or v is None:
            return v
        if isinstance(v, list):
            return pattern_blob(v) if "BLOB" in key and all(isinstance(x, int) for x in v) else v
        if isinstance(v, (int, float)):
            if key.endswith(("UNIQUE_ID",)):
                return self.m.uid()
            return v
        if v == "":
            return v
        short = key.split(".")[-1]
        if short.endswith(SECRET_SUFFIXES) or short in ("CHANNEL_CLIENT_ID", "APPKEY"):
            return self.canary_for(key, v)
        if key == DRIVER_KEY:
            return v
        if short == "DEVICE_ID_STRING":
            return self.m.hostish(v)
        if "ENDPOINT_URL" in short:
            self.m.atoms.add(v.lower())
            host = re.sub(r"^[a-z.]+://", "", v).split("/")[0]
            self.m.atoms.update(w.lower() for w in re.findall(r"[A-Za-z]{4,}", host))
            return "opc.tcp://" + self.m.ip(host) .replace("10.77.", "10.78.") + ":4840/ua"
        if "HOST_ADDRESS" in short or short in ("HOSTNAME", "PROXY_HOST"):
            return v if v == "localhost" else self.m.hostish(self.m.text(v))
        if "\\" in v or short.endswith(("DIRECTORY", "DATA_FILE", "STORAGE_PATH")):
            return "C:\\canary\\data" if ("\\" in v or "/" in v) else v
        if short in ("DEVICE_TAG_IMPORT_FILE", "DEVICE_VARIABLE_IMPORT_FILE") or v in ("Default", "No", "Yes", "Untitled"):
            return v
        if short in ("SERVICE_NAME", "THING_NAME", "RESOURCE", "PROJECT_TITLE"):
            return v
        return self.m.text(v)

    def tag_value(self, key, v):
        if key == NAME_KEY:
            return self.m.text(v)
        if key == DESC_KEY:
            return self.m.text(v) if v else v
        if key == ADDR_KEY:
            return self.address(v)
        return self.scalar(key, v)

    def address(self, a):
        """PLC syntax (N7:0, DB1.DBD4, 400133) stays; symbolic words and OPC UA node ids are renamed."""
        if a.startswith("ns=") and ";s=" in a:
            head, rest = a.split(";s=", 1)
            return head + ";s=" + self.m.text(rest)
        return re.sub(
            r"[^\W\d_]+",
            lambda m: m.group(0) if (m.group(0).isascii() and (len(m.group(0)) <= 2 or m.group(0).upper() in ADDR_KEEP)) else self.m.word(m.group(0), ADDR_KEEP),
            a,
        )

    def tags(self, cont):
        out = {}
        for k, v in cont.items():
            if k == "tags":
                out[k] = [self.tag(t) for t in v]
            elif k == "tag_groups":
                out[k] = [self.group(g) for g in v]
            else:
                out[k] = v
        return out

    def tag(self, t):
        return OrderedDict((k, self.tag_value(k, v)) for k, v in t.items())

    def group(self, g):
        o = OrderedDict()
        for k, v in g.items():
            if k == "tags":
                o[k] = [self.tag(t) for t in v]
            elif k == "tag_groups":
                o[k] = [self.group(x) for x in v]
            else:
                o[k] = self.tag_value(k, v) if k in (NAME_KEY, DESC_KEY) else self.scalar(k, v)
        return o

    def plain(self, o, key=""):
        """Everything outside channels/devices/tags: copy, scrub each scalar."""
        if isinstance(o, dict):
            return OrderedDict((k, self.plain(v, k)) for k, v in o.items())
        if isinstance(o, list) and not all(isinstance(x, int) and not isinstance(x, bool) for x in o):
            return [self.plain(x, key) for x in o]
        if key == NAME_KEY:
            return o  # default names of the singleton containers (_DataLogger, Area1, ...)
        return self.scalar(key, o)

    def device(self, d, ch_name_map):
        o = OrderedDict()
        for k, v in d.items():
            if k in ("tags", "tag_groups"):
                continue
            if k == NAME_KEY:
                o[k] = self.m.text(v)
            elif isinstance(v, dict):
                o[k] = self.plain(v, k)
            else:
                o[k] = self.scalar(k, v)
        return o


# ------------------------------------------------------------------ selection


def tags_flat(cont, path=()):
    for t in cont.get("tags", []):
        yield path, t
    for g in cont.get("tag_groups", []):
        yield from tags_flat(g, path + (g[NAME_KEY],))


def device_signature(ch, d):
    tags = list(tags_flat(d))
    addrs = [t[ADDR_KEY] for _, t in tags]
    symbolic = any(re.search(r"[A-Za-z]{3,}", a) for a in addrs)
    return (
        ch[DRIVER_KEY],
        d.get("servermain.DEVICE_SCAN_MODE"),
        d.get("servermain.DEVICE_DATA_COLLECTION", True),
        any(p for p, _ in tags),
        symbolic,
        str(d.get("servermain.DEVICE_ID_STRING", "")).strip() != str(d.get("servermain.DEVICE_ID_STRING", "")),
        any("servermain.TAG_SCALING_RAW_LOW" in t for _, t in tags),
        any(t.get("common.ALLTYPES_DESCRIPTION") for _, t in tags),
        any(not t[NAME_KEY].isascii() for _, t in tags),
        not tags,
        "test" in ch[NAME_KEY].lower(),
        any(not c.isalnum() and c not in " _-" for c in d[NAME_KEY]),
    )


def pick_tags(d, limit):
    """Keep a covering sample: one tag per dtype/access/scaling/description/group shape, tags that share an address, then the first ones."""
    flat = list(tags_flat(d))
    by_addr = {}
    for i, (_, t) in enumerate(flat):
        by_addr.setdefault(t[ADDR_KEY], []).append(i)
    keep, seen = [], set()

    def add(i):
        if i not in keep:
            keep.append(i)

    for i, (p, t) in enumerate(flat):
        shape = (t["servermain.TAG_DATA_TYPE"], t["servermain.TAG_READ_WRITE_ACCESS"], "servermain.TAG_SCALING_RAW_LOW" in t, bool(t.get("common.ALLTYPES_DESCRIPTION")), bool(p), not t[NAME_KEY].isascii(), t["servermain.TAG_SCAN_RATE_MILLISECONDS"])
        if shape not in seen:
            seen.add(shape)
            add(i)
    suspect_groups = 0
    for a, idx in by_addr.items():
        if len(idx) > 1 and suspect_groups < 5:
            suspect_groups += 1
            for i in idx[:4]:
                add(i)
    for i in range(len(flat)):
        if len(keep) >= limit:
            break
        add(i)
    return sorted(keep)


def rebuild(d, keep_idx):
    """The device's tag tree restricted to the flat indices in keep_idx."""
    counter = [0]

    def walk(c):
        out = {k: v for k, v in c.items() if k not in ("tags", "tag_groups")}
        tags = []
        for t in c.get("tags", []):
            if counter[0] in keep_idx:
                tags.append(t)
            counter[0] += 1
        groups = []
        for g in c.get("tag_groups", []):
            sub = walk(g)
            if sub.get("tags") or sub.get("tag_groups"):
                groups.append(sub)
        if tags:
            out["tags"] = tags
        if groups:
            out["tag_groups"] = groups
        return out

    return walk(d)


def reduce_project(p, max_tags, max_devices):
    seen = Counter()
    alias_targets = [a.get("servermain.ALIAS_MAPPED_TO", "") for a in p.get("aliases", [])]
    out = []
    for ch in p["channels"]:
        devs = ch.get("devices", [])
        multi = len(devs) > 1
        must = any(t.startswith(ch[NAME_KEY] + ".") for t in alias_targets)
        chosen = []
        for d in devs:
            sig = device_signature(ch, d) + (multi,)
            if must or seen[sig] < 1 or (not devs and seen[sig] < 1):
                chosen.append((d, sig))
        if not devs:
            sig = (ch[DRIVER_KEY], "nodevices")
            if seen[sig] < 1:
                seen[sig] += 1
                out.append(dict(ch))
            continue
        if not chosen:
            continue
        chosen = chosen[:max_devices]
        for _, sig in chosen:
            seen[sig] += 1
        c = {k: v for k, v in ch.items() if k != "devices"}
        c["devices"] = []
        for d, _ in chosen:
            keep = set(pick_tags(d, max_tags))
            c["devices"].append(rebuild(d, keep))
        out.append(c)
    return out


# ------------------------------------------------------------------ main


def values(o):
    if isinstance(o, dict):
        for v in o.values():
            yield from values(v)
    elif isinstance(o, list):
        for v in o:
            yield from values(v)
    elif isinstance(o, str):
        yield o


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("source")
    ap.add_argument("out")
    ap.add_argument("--max-tags", type=int, default=14)
    ap.add_argument("--max-devices", type=int, default=3)
    a = ap.parse_args()
    with open(a.source, encoding="utf-8-sig") as f:
        src = json.load(f, object_pairs_hook=OrderedDict)
    p = src["project"]
    s = Sanitizer()
    new = OrderedDict()
    for k, v in p.items():
        if k == "channels":
            continue
        new[k] = v
    kept = reduce_project(p, a.max_tags, a.max_devices)
    channels = []
    ch_counter = 0
    for ch in kept:
        c = OrderedDict()
        ch_counter += 1
        for k, v in ch.items():
            if k == "devices":
                c[k] = []
                for d in v:
                    nd = s.device(d, None)
                    t = s.tags(d)
                    nd.update({k2: v2 for k2, v2 in t.items() if k2 in ("tags", "tag_groups")})
                    c[k].append(nd)
            elif k == NAME_KEY:
                c[k] = s.m.text(v)
            elif isinstance(v, (dict, list)) and k != "devices" and not (isinstance(v, list) and v and isinstance(v[0], int)):
                c[k] = s.plain(v, k)
            else:
                c[k] = s.scalar(k, v)
        channels.append(c)
    # aliases and the other top-level containers
    result = OrderedDict()
    for k, v in new.items():
        if k == "aliases":
            al = []
            for x in v:
                al.append(OrderedDict((kk, s.m.text(vv) if kk in (NAME_KEY, "servermain.ALIAS_MAPPED_TO") else vv) for kk, vv in x.items()))
            result[k] = al
        else:
            result[k] = s.plain(v, k)
    result["channels"] = channels
    # keep the source's key order: channels first among the project keys that came first
    order = list(p.keys())
    result = OrderedDict((k, result[k]) for k in order if k in result)
    doc = OrderedDict(project=result)
    text = json.dumps(doc, ensure_ascii=False, separators=(",", ":"))
    # leak check against the source
    atoms = {x for x in s.m.atoms if len(x) >= 4}
    # generic words of KEPServerEX's own container names (AutoResetGroup, Phonebook, _DataLogger, _CustomAlarms)
    atoms -= {w.lower() for w in PASS_WORDS} | {"localhost", "default", "alarm", "auto", "data", "phonebook", "reset", "group", "logger"}
    bad = set()
    for v in values(doc):
        low = v.lower()
        for t in atoms:
            if t in low:
                bad.add(t)
    # a word of the source may legitimately be a retained KEPServerEX word (a driver name, a default
    # container name); report each and decide
    allowed = {w.lower() for chn in channels for w in re.findall(r"[A-Za-z]{4,}", chn.get(DRIVER_KEY, ""))}
    for v in values(OrderedDict((k, x) for k, x in result.items() if k != "channels")):
        pass
    leaked = sorted(w for w in bad if w not in allowed)
    if leaked:
        print("LEAK CHECK FAILED: %d source words survive in the output (%d chars not shown)" % (len(leaked), sum(map(len, leaked))), file=sys.stderr)
        print("first words by length (kept out of the repo, shown here only):", file=sys.stderr)
        for w in leaked[:15]:
            print("  " + w, file=sys.stderr)
        sys.exit(1)
    with open(a.out, "w", encoding="utf-8", newline="\n") as f:
        f.write("\ufeff" + text)
    n_dev = sum(len(c.get("devices", [])) for c in channels)
    n_tag = sum(len(list(tags_flat(d))) for c in channels for d in c.get("devices", []))
    print("wrote %s: %d channels, %d devices, %d tags, %d bytes" % (a.out, len(channels), n_dev, n_tag, len(text.encode())))


if __name__ == "__main__":
    main()
