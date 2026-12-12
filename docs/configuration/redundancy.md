# Redundancy (active and standby)

Two nodes of one project can run as a **pair**: the **active** node polls the PLCs and publishes north, the **standby** does
neither and takes over when the active stops. Design and failure analysis: [RFC 0003](../rfc/0003-redundancy.md).

> **Status: phase R1 (beta, no witness).** The pair decides on the heartbeat of its peer alone, so a cut *between* the
> two nodes can make both of them poll until it heals (the node with the higher epoch then stays active and the other
> stands by). The witness that prevents this (the MQTT broker or a small host) is phase R2; until then use the pair only
> where two pollers do no harm, or where the nodes are joined by a direct cable.

## Set it up

Both nodes run the same `project.json` (copy it; it is not synchronised yet, see below) and each has its own `node.yaml`:

```yaml
# node A (the primary)
redundancy:
  enabled: true
  pair: plant-a                      # the same on both nodes
  priority: primary                  # primary | secondary
  peer: 192.0.2.12:4850              # the other node's redundancy port
  listen: 0.0.0.0:4850               # UDP
  secret_env: OPENCAP_PAIR_SECRET    # the NAME of the variable that holds the shared secret
  heartbeat_ms: 1000
  takeover_ms: 6000                  # at least 3 x heartbeat_ms; takeover takes about this long plus one scan
  witness: {kind: none, i_accept_split_brain: true}
```

Node B is the same with `priority: secondary` and the addresses the other way round. Set `OPENCAP_PAIR_SECRET` to the same
long random text on both nodes (for the systemd unit: in `opencap.env`). Every heartbeat carries an HMAC-SHA256 under that
secret; a datagram that is not signed with it, or is replayed, is dropped and counted. Open UDP `4850` between the nodes
and nowhere else. `opencap-engine check` and the start refuse a pair that is not consistent (the reasons are plain
sentences).

## What each role does

| | active | standby |
|---|---|---|
| polling the PLCs | yes | **no**: it sends no request, so a PLC with few connection slots is not asked twice |
| MQTT data, Sparkplug B, OPC UA server | yes | not running (the status topic of the node itself stays) |
| alarms, data logger, streams, derived tags | yes | not running |
| writes | accepted | refused (`write.standby`) |
| web UI, API, `/health` | yes | yes (`/health/ready` is 200 and says `role: standby`) |

A standby that becomes active starts all of this from its own copy of the project; its tag values are stale for one
scan. A configuration reload on a standby keeps the new project and polls nothing until the node is active.

## Roles and takeover

- Both nodes start as *starting* and listen. The primary goes active two heartbeats after start when it hears nobody; the
  secondary waits a full `takeover_ms`. Started together, the primary goes first. A node that starts beside an active
  peer stands by, whatever its priority: **a node that comes back does not take the duty back** (no give-back by itself;
  a manual switchover and `give_back: auto` come with phase R2).
- A standby takes over when the peer's heartbeat has been missing for `takeover_ms`. It raises the **epoch** (a number
  stored in `<saf.dir>/redundancy-<pair>.json` that never goes back, so a restart does not reuse one).
- When two actives meet (a split that heals, a frozen node that wakes up) the one with the higher epoch stays active, the
  primary on a tie; the other stands by within a heartbeat and sends no further request.
- A standby takes over even if it is itself unhealthy (a broken project, a full disk): data from a degraded node is
  better than none, and `/health` says `degraded`.

## What to read

- `GET /api/v1/redundancy` (viewer): `{enabled, pair, priority, status: {role, epoch, since_ms, reason, peer_node, peer_role,
  peer_epoch, peer_silent_for_ms, peer_up, sent, received, rejected_bad_mac, rejected_other_pair, rejected_replayed,
  takeovers, demotions}}`.
- `/health` gains `role` (`active`, `standby`, `starting`), `epoch` and `pair_ok`; its `status` is `degraded` while the peer
  is silent.
- The log: `pair.started`, `pair.role_changed` (with the reason), `pair.bad_mac`, `pair.no_witness`; `node_active` and
  `node_standby` when the node starts or stops its work.

## Not yet built (RFC 0003 phases)

R2: the witness (broker or host) that makes a cut between the nodes harmless, `isolated` state, manual switchover and
`give_back: auto`. R3: the project is copied from the active to the standby (today you copy it yourself, and a UI edit on
a standby is not refused). R4: OPC UA `ServiceLevel` and a standby endpoint, MQTT and Sparkplug role behaviour, a UI
banner. R5: alarm state is replicated (until then an unacknowledged alarm is raised again after a takeover).
