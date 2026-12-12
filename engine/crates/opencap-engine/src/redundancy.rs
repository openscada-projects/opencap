//! Redundancy, phase R1 (RFC 0003): a pair of nodes, one **active** that polls and publishes, one **standby** that does
//! not. This phase knows no witness: the peer's heartbeat is the only evidence, so a cut between the nodes can make
//! both of them active until it heals (`witness.i_accept_split_brain`). A split heals by epoch: the node with the
//! higher epoch stays active, on a tie the primary.
//!
//! Three parts:
//! - [`Machine`]: the role of this node as a pure function of the peer's heartbeats and the time (a clock that is
//!   handed in, so every case of RFC 0003 §4 is a test that does not sleep);
//! - [`Wire`]: the heartbeat as it travels, signed with HMAC-SHA256 under the pair's secret;
//! - [`start`]: the UDP socket and the task that drive the machine, and the channel that tells the node its role.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use opencap_core::config::redundancy::{PairPriority, RedundancyCfg};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tracing::{info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Listening for the peer; not polling.
    Starting,
    Active,
    Standby,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Starting => "starting",
            Role::Active => "active",
            Role::Standby => "standby",
        }
    }
}

/// What the machine knows of the peer: its last heartbeat.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerSeen {
    pub at: Instant,
    pub node: String,
    pub role: Role,
    pub epoch: u64,
    pub priority: PairPriority,
    pub ready: bool,
}

/// A change of role and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub role: Role,
    pub epoch: u64,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub heartbeat: Duration,
    pub takeover: Duration,
}

pub struct Machine {
    node: String,
    priority: PairPriority,
    timing: Timing,
    role: Role,
    epoch: u64,
    peer: Option<PeerSeen>,
    started: Instant,
    /// When the role last changed (a standby that sees a standby waits a moment before the primary claims).
    since: Instant,
}

fn rank(p: PairPriority) -> u8 {
    match p {
        PairPriority::Primary => 1,
        PairPriority::Secondary => 0,
    }
}

impl Machine {
    pub fn new(node: &str, priority: PairPriority, timing: Timing, epoch: u64, now: Instant) -> Machine {
        Machine {
            node: node.to_string(),
            priority,
            timing,
            role: Role::Starting,
            epoch,
            peer: None,
            started: now,
            since: now,
        }
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn peer(&self) -> Option<&PeerSeen> {
        self.peer.as_ref()
    }

    fn become_role(&mut self, role: Role, epoch: u64, reason: &'static str, now: Instant) -> Option<Change> {
        self.role = role;
        self.epoch = epoch;
        self.since = now;
        Some(Change { role, epoch, reason })
    }

    /// A heartbeat of the peer arrived.
    pub fn on_peer(&mut self, now: Instant, peer: PeerSeen) -> Option<Change> {
        self.peer = Some(peer);
        self.evaluate(now)
    }

    /// Time passes.
    pub fn tick(&mut self, now: Instant) -> Option<Change> {
        self.evaluate(now)
    }

    /// Does the peer's claim beat ours? The higher epoch; on a tie the primary; then the node id (two nodes both
    /// configured primary still settle).
    fn peer_beats_me(&self, p: &PeerSeen) -> bool {
        (p.epoch, rank(p.priority), p.node.as_str()) > (self.epoch, rank(self.priority), self.node.as_str())
    }

    fn evaluate(&mut self, now: Instant) -> Option<Change> {
        let hello = self.timing.heartbeat * 2;
        let takeover = self.timing.takeover;
        let primary = self.priority == PairPriority::Primary;
        let peer = self.peer.clone();
        let silent = peer.as_ref().is_none_or(|p| now.duration_since(p.at) >= takeover);
        match self.role {
            Role::Starting => match peer.filter(|_| !silent) {
                Some(p) if p.role == Role::Active => self.become_role(Role::Standby, p.epoch, "peer_active", now),
                // the peer is up and not active: the primary goes first, the secondary leaves it to the primary
                Some(p) if primary => self.become_role(Role::Active, self.epoch.max(p.epoch) + 1, "primary_first", now),
                Some(p) => {
                    self.epoch = self.epoch.max(p.epoch);
                    self.become_role(Role::Standby, self.epoch, "peer_will_claim", now)
                }
                None => {
                    let wait = if primary { hello } else { takeover };
                    if now.duration_since(self.started) >= wait {
                        let epoch = self.epoch + 1;
                        self.become_role(Role::Active, epoch, "no_peer", now)
                    } else {
                        None
                    }
                }
            },
            Role::Standby => {
                let alive = peer.as_ref().filter(|_| !silent);
                match alive {
                    // the peer is gone: take over, with an epoch above everything seen
                    None => match &peer {
                        Some(p) => {
                            let epoch = self.epoch.max(p.epoch) + 1;
                            self.become_role(Role::Active, epoch, "peer_silent", now)
                        }
                        // a peer never heard: wait as long as a takeover takes
                        None if now.duration_since(self.started.max(self.since)) >= takeover => {
                            let epoch = self.epoch + 1;
                            self.become_role(Role::Active, epoch, "no_peer", now)
                        }
                        None => None,
                    },
                    Some(p) => {
                        if p.epoch > self.epoch {
                            self.epoch = p.epoch;
                        }
                        // both stand by (the active demoted, or both started together): the primary claims
                        if p.role != Role::Active && primary && now.duration_since(self.since) >= hello {
                            let epoch = self.epoch.max(p.epoch) + 1;
                            return self.become_role(Role::Active, epoch, "primary_first", now);
                        }
                        None
                    }
                }
            }
            Role::Active => {
                let alive = peer.filter(|_| !silent);
                match alive {
                    Some(p) if p.role == Role::Active && self.peer_beats_me(&p) => {
                        self.become_role(Role::Standby, p.epoch, "peer_has_higher_epoch", now)
                    }
                    _ => None,
                }
            }
        }
    }
}

// ----------------------------------------------------------------------------------------------------- the wire

type HmacSha256 = Hmac<Sha256>;

/// The heartbeat as it travels: one JSON line, a newline and the hex HMAC-SHA256 of the line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wire {
    pub v: u8,
    pub pair: String,
    pub node: String,
    /// A number made at start; with `seq` it drops a heartbeat that is replayed or reordered.
    pub boot: u64,
    pub seq: u64,
    pub role: Role,
    pub epoch: u64,
    pub priority: PairPriority,
    pub ready: bool,
    pub version: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WireError {
    Malformed,
    BadMac,
}

impl Wire {
    pub fn encode(&self, secret: &[u8]) -> Vec<u8> {
        let body = serde_json::to_vec(self).unwrap_or_default();
        let mut mac = HmacSha256::new_from_slice(secret).expect("hmac takes a key of any length");
        mac.update(&body);
        let tag = mac.finalize().into_bytes();
        let mut out = body;
        out.push(b'\n');
        out.extend(tag.iter().flat_map(|b| format!("{b:02x}").into_bytes()));
        out
    }

    pub fn decode(datagram: &[u8], secret: &[u8]) -> Result<Wire, WireError> {
        let cut = datagram.iter().rposition(|b| *b == b'\n').ok_or(WireError::Malformed)?;
        let (body, hex) = (&datagram[..cut], &datagram[cut + 1..]);
        let tag: Vec<u8> = hex
            .chunks(2)
            .map(|c| std::str::from_utf8(c).ok().and_then(|s| u8::from_str_radix(s, 16).ok()))
            .collect::<Option<_>>()
            .ok_or(WireError::Malformed)?;
        let mut mac = HmacSha256::new_from_slice(secret).expect("hmac takes a key of any length");
        mac.update(body);
        // constant time
        mac.verify_slice(&tag).map_err(|_| WireError::BadMac)?;
        serde_json::from_slice(body).map_err(|_| WireError::Malformed)
    }
}

// ----------------------------------------------------------------------------------------------------- the task

/// What the node shows of the pair (`GET /api/v1/redundancy`, `/health`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct Status {
    pub role: Option<Role>,
    pub epoch: u64,
    pub since_ms: u64,
    pub reason: String,
    pub peer_node: Option<String>,
    pub peer_role: Option<Role>,
    pub peer_epoch: Option<u64>,
    pub peer_silent_for_ms: Option<u64>,
    pub peer_up: bool,
    pub sent: u64,
    pub received: u64,
    pub rejected_bad_mac: u64,
    pub rejected_other_pair: u64,
    pub rejected_replayed: u64,
    pub takeovers: u64,
    pub demotions: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleInfo {
    pub role: Role,
    pub epoch: u64,
}

pub struct Handle {
    pub role: watch::Receiver<RoleInfo>,
    status: Arc<Mutex<Status>>,
    task: tokio::task::JoinHandle<()>,
}

impl Handle {
    pub fn status(&self) -> Status {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

fn epoch_file(dir: &Path, pair: &str) -> PathBuf {
    dir.join(format!("redundancy-{pair}.json"))
}

/// The highest epoch this node ever held, so a restart never reuses one.
fn read_epoch(path: &Path) -> u64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v["epoch"].as_u64())
        .unwrap_or(0)
}

fn write_epoch(path: &Path, epoch: u64) {
    let tmp = path.with_extension("tmp");
    let ok = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))
        .and_then(|()| std::fs::write(&tmp, format!("{{\"epoch\":{epoch}}}")))
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = ok {
        warn!(path = %path.display(), error = %e, "pair.epoch_not_saved");
    }
}

fn node_ready() -> bool {
    true
}

/// Bind the redundancy port and run the pair. `state_dir` keeps the epoch.
pub async fn start(cfg: &RedundancyCfg, node: &str, state_dir: &Path, version: &str) -> Result<Handle, String> {
    let secret = std::env::var(&cfg.secret_env)
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!("redundancy: the environment variable {} is not set (the pair's secret)", cfg.secret_env)
        })?
        .into_bytes();
    let socket =
        UdpSocket::bind(&cfg.listen).await.map_err(|e| format!("redundancy: cannot listen on {}: {e}", cfg.listen))?;
    let peer_addr = resolve(&cfg.peer).await?;
    let timing = Timing {
        heartbeat: Duration::from_millis(cfg.heartbeat_ms as u64),
        takeover: Duration::from_millis(cfg.takeover_ms as u64),
    };
    let file = epoch_file(state_dir, &cfg.pair);
    let epoch0 = read_epoch(&file);
    let now = Instant::now();
    let mut machine = Machine::new(node, cfg.priority, timing, epoch0, now);
    let status = Arc::new(Mutex::new(Status { epoch: epoch0, ..Default::default() }));
    let (tx, rx) = watch::channel(RoleInfo { role: Role::Starting, epoch: epoch0 });
    let (pair, node, version, peer_spec) = (cfg.pair.clone(), node.to_string(), version.to_string(), cfg.peer.clone());
    let priority = cfg.priority;
    let boot: u64 = rand::random();
    let st = status.clone();
    let task = tokio::spawn(async move {
        let mut seq = 0u64;
        let mut last_seen: Option<(u64, u64)> = None; // (boot, seq) of the peer
        let mut buf = vec![0u8; 2048];
        let mut peer_addr = peer_addr;
        let mut next_beat = Instant::now();
        let mut role_since = Instant::now();
        let step = (timing.heartbeat / 4).max(Duration::from_millis(25));
        loop {
            let mut change = None;
            let now = Instant::now();
            if now >= next_beat {
                seq += 1;
                let wire = Wire {
                    v: 1,
                    pair: pair.clone(),
                    node: node.clone(),
                    boot,
                    seq,
                    role: machine.role(),
                    epoch: machine.epoch(),
                    priority,
                    ready: node_ready(),
                    version: version.clone(),
                };
                match socket.send_to(&wire.encode(&secret), peer_addr).await {
                    Ok(_) => st.lock().unwrap_or_else(|e| e.into_inner()).sent += 1,
                    Err(e) => {
                        // a name that moved: look it up again next time
                        warn!(peer = %peer_spec, error = %e, "pair.send_failed");
                        if let Ok(a) = resolve(&peer_spec).await {
                            peer_addr = a;
                        }
                    }
                }
                next_beat = now + timing.heartbeat;
            }
            match tokio::time::timeout(step, socket.recv_from(&mut buf)).await {
                Ok(Ok((n, from))) => match Wire::decode(&buf[..n], &secret) {
                    Err(WireError::BadMac) => {
                        st.lock().unwrap_or_else(|e| e.into_inner()).rejected_bad_mac += 1;
                        warn!(from = %from, "pair.bad_mac");
                    }
                    Err(WireError::Malformed) => {
                        st.lock().unwrap_or_else(|e| e.into_inner()).rejected_bad_mac += 1;
                    }
                    Ok(w) if w.pair != pair || w.node == node => {
                        st.lock().unwrap_or_else(|e| e.into_inner()).rejected_other_pair += 1;
                    }
                    Ok(w) if w.v != 1 => {
                        warn!(version = w.v, "pair.version_mismatch");
                    }
                    Ok(w) => {
                        let replayed = last_seen.is_some_and(|(b, s)| b == w.boot && w.seq <= s);
                        if replayed {
                            st.lock().unwrap_or_else(|e| e.into_inner()).rejected_replayed += 1;
                        } else {
                            last_seen = Some((w.boot, w.seq));
                            st.lock().unwrap_or_else(|e| e.into_inner()).received += 1;
                            change = machine.on_peer(
                                Instant::now(),
                                PeerSeen {
                                    at: Instant::now(),
                                    node: w.node,
                                    role: w.role,
                                    epoch: w.epoch,
                                    priority: w.priority,
                                    ready: w.ready,
                                },
                            );
                        }
                    }
                },
                Ok(Err(e)) => {
                    warn!(error = %e, "pair.receive_failed");
                    tokio::time::sleep(step).await;
                }
                Err(_) => {}
            }
            if change.is_none() {
                change = machine.tick(Instant::now());
            }
            let now = Instant::now();
            if let Some(c) = &change {
                role_since = now;
                if c.role == Role::Active {
                    write_epoch(&file, c.epoch);
                }
                {
                    let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
                    match (c.role, c.reason) {
                        (Role::Active, _) => s.takeovers += 1,
                        (Role::Standby, "peer_has_higher_epoch") => s.demotions += 1,
                        _ => {}
                    }
                    s.reason = c.reason.to_string();
                }
                let event = match (c.role, c.reason) {
                    (Role::Active, _) => "pair.takeover",
                    (Role::Standby, "peer_has_higher_epoch") => "pair.demoted",
                    _ => "pair.standby",
                };
                info!(role = c.role.as_str(), epoch = c.epoch, reason = c.reason, event, "pair.role_changed");
                // tell the peer at once
                next_beat = now;
                let _ = tx.send(RoleInfo { role: c.role, epoch: c.epoch });
            }
            let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
            s.role = Some(machine.role());
            s.epoch = machine.epoch();
            s.since_ms = now.duration_since(role_since).as_millis() as u64;
            if let Some(p) = machine.peer() {
                let silent = now.duration_since(p.at);
                s.peer_node = Some(p.node.clone());
                s.peer_role = Some(p.role);
                s.peer_epoch = Some(p.epoch);
                s.peer_silent_for_ms = Some(silent.as_millis() as u64);
                s.peer_up = silent < timing.takeover;
            }
        }
    });
    info!(pair = %cfg.pair, priority = ?cfg.priority, listen = %cfg.listen, peer = %cfg.peer, "pair.started");
    if cfg.witness.i_accept_split_brain {
        warn!(pair = %cfg.pair, "pair.no_witness: a cut between the nodes can leave both of them polling until it heals");
    }
    Ok(Handle { role: rx, status, task })
}

async fn resolve(spec: &str) -> Result<SocketAddr, String> {
    tokio::net::lookup_host(spec)
        .await
        .map_err(|e| format!("redundancy: cannot resolve {spec}: {e}"))?
        .next()
        .ok_or_else(|| format!("redundancy: {spec} has no address"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing() -> Timing {
        Timing { heartbeat: Duration::from_secs(1), takeover: Duration::from_secs(6) }
    }

    struct Clock(Instant);
    impl Clock {
        fn at(&self, s: f64) -> Instant {
            self.0 + Duration::from_secs_f64(s)
        }
    }

    fn peer(c: &Clock, s: f64, node: &str, role: Role, epoch: u64, priority: PairPriority) -> PeerSeen {
        PeerSeen { at: c.at(s), node: node.into(), role, epoch, priority, ready: true }
    }

    fn primary(c: &Clock) -> Machine {
        Machine::new("a", PairPriority::Primary, timing(), 0, c.at(0.0))
    }
    fn secondary(c: &Clock) -> Machine {
        Machine::new("b", PairPriority::Secondary, timing(), 0, c.at(0.0))
    }

    #[test]
    fn alone_the_primary_goes_active_after_two_heartbeats_and_the_secondary_after_a_takeover_time() {
        let c = Clock(Instant::now());
        let mut a = primary(&c);
        assert_eq!(a.tick(c.at(1.9)), None);
        assert_eq!(a.tick(c.at(2.0)), Some(Change { role: Role::Active, epoch: 1, reason: "no_peer" }));
        let mut b = secondary(&c);
        assert_eq!(b.tick(c.at(5.9)), None);
        assert_eq!(b.tick(c.at(6.0)), Some(Change { role: Role::Active, epoch: 1, reason: "no_peer" }));
    }

    #[test]
    fn both_nodes_started_together_make_one_active_and_it_is_the_primary() {
        let c = Clock(Instant::now());
        let (mut a, mut b) = (primary(&c), secondary(&c));
        // each hears the other's first heartbeat, both still starting
        let to_a = peer(&c, 0.1, "b", Role::Starting, 0, PairPriority::Secondary);
        let to_b = peer(&c, 0.1, "a", Role::Starting, 0, PairPriority::Primary);
        assert_eq!(a.on_peer(c.at(0.1), to_a), Some(Change { role: Role::Active, epoch: 1, reason: "primary_first" }));
        assert_eq!(
            b.on_peer(c.at(0.1), to_b),
            Some(Change { role: Role::Standby, epoch: 0, reason: "peer_will_claim" })
        );
        // b then hears that a is active
        assert_eq!(b.on_peer(c.at(1.1), peer(&c, 1.1, "a", Role::Active, 1, PairPriority::Primary)), None);
        assert_eq!((a.role(), b.role()), (Role::Active, Role::Standby));
        assert_eq!(b.epoch(), 1, "the standby follows the active's epoch");
    }

    #[test]
    fn a_node_that_starts_beside_an_active_peer_stands_by_whatever_its_priority() {
        let c = Clock(Instant::now());
        let mut a = primary(&c);
        let ch = a.on_peer(c.at(0.2), peer(&c, 0.2, "b", Role::Active, 7, PairPriority::Secondary));
        assert_eq!(ch, Some(Change { role: Role::Standby, epoch: 7, reason: "peer_active" }), "no give-back by itself");
    }

    #[test]
    fn a_standby_takes_over_when_the_peer_has_been_silent_for_a_takeover_time_with_an_epoch_above_everything_seen() {
        let c = Clock(Instant::now());
        let mut b = secondary(&c);
        b.on_peer(c.at(0.1), peer(&c, 0.1, "a", Role::Active, 4, PairPriority::Primary));
        assert_eq!(b.role(), Role::Standby);
        for t in [1.0, 3.0, 6.0, 6.09] {
            assert_eq!(b.tick(c.at(t)), None, "t={t}: the peer's last heartbeat is only {} s old", t - 0.1);
        }
        assert_eq!(
            b.tick(c.at(6.1)),
            Some(Change { role: Role::Active, epoch: 5, reason: "peer_silent" }),
            "takeover_ms after the last heartbeat"
        );
    }

    #[test]
    fn a_heartbeat_resets_the_silence() {
        let c = Clock(Instant::now());
        let mut b = secondary(&c);
        b.on_peer(c.at(0.1), peer(&c, 0.1, "a", Role::Active, 1, PairPriority::Primary));
        for s in 1..=20 {
            let t = f64::from(s);
            b.on_peer(c.at(t), peer(&c, t, "a", Role::Active, 1, PairPriority::Primary));
            assert_eq!(b.tick(c.at(t + 5.0)), None);
        }
        assert_eq!(b.role(), Role::Standby);
    }

    #[test]
    fn a_split_heals_by_epoch_and_the_primary_wins_a_tie() {
        let c = Clock(Instant::now());
        // a (primary) was active at epoch 1; b took over during a cut at epoch 2; the cut heals
        let mut a = primary(&c);
        a.tick(c.at(2.0));
        assert_eq!((a.role(), a.epoch()), (Role::Active, 1));
        let ch = a.on_peer(c.at(20.0), peer(&c, 20.0, "b", Role::Active, 2, PairPriority::Secondary));
        assert_eq!(ch, Some(Change { role: Role::Standby, epoch: 2, reason: "peer_has_higher_epoch" }));
        // and the node with the higher epoch ignores the other's claim
        let mut b = secondary(&c);
        b.tick(c.at(6.0));
        b.on_peer(c.at(7.0), peer(&c, 7.0, "x", Role::Standby, 0, PairPriority::Primary));
        let mut b2 = Machine::new("b", PairPriority::Secondary, timing(), 5, c.at(0.0));
        b2.tick(c.at(6.0));
        assert_eq!(b2.epoch(), 6);
        assert_eq!(b2.on_peer(c.at(30.0), peer(&c, 30.0, "a", Role::Active, 1, PairPriority::Primary)), None);
        assert_eq!(b2.role(), Role::Active);
        // equal epochs: the primary stays, the secondary yields
        let mut p = Machine::new("a", PairPriority::Primary, timing(), 3, c.at(0.0));
        p.tick(c.at(2.0));
        assert_eq!(p.epoch(), 4);
        assert_eq!(p.on_peer(c.at(3.0), peer(&c, 3.0, "b", Role::Active, 4, PairPriority::Secondary)), None);
        let mut s = Machine::new("b", PairPriority::Secondary, timing(), 3, c.at(0.0));
        s.tick(c.at(6.0));
        assert_eq!(s.epoch(), 4);
        assert_eq!(
            s.on_peer(c.at(7.0), peer(&c, 7.0, "a", Role::Active, 4, PairPriority::Primary)),
            Some(Change { role: Role::Standby, epoch: 4, reason: "peer_has_higher_epoch" })
        );
    }

    #[test]
    fn two_nodes_both_configured_primary_still_settle_by_node_id() {
        let c = Clock(Instant::now());
        let mut a = Machine::new("a", PairPriority::Primary, timing(), 0, c.at(0.0));
        let mut b = Machine::new("b", PairPriority::Primary, timing(), 0, c.at(0.0));
        a.tick(c.at(2.0));
        b.tick(c.at(2.0));
        let to_a = a.on_peer(c.at(3.0), peer(&c, 3.0, "b", Role::Active, 1, PairPriority::Primary));
        let to_b = b.on_peer(c.at(3.0), peer(&c, 3.0, "a", Role::Active, 1, PairPriority::Primary));
        assert_eq!((to_a.map(|c| c.role), to_b.map(|c| c.role)), (Some(Role::Standby), None));
    }

    #[test]
    fn a_standby_that_sees_only_standbys_lets_the_primary_claim() {
        let c = Clock(Instant::now());
        let mut a = primary(&c);
        a.on_peer(c.at(0.1), peer(&c, 0.1, "b", Role::Active, 3, PairPriority::Secondary));
        assert_eq!(a.role(), Role::Standby);
        // b demoted itself (for example after a restart of its link): both stand by
        assert_eq!(
            a.on_peer(c.at(1.0), peer(&c, 1.0, "b", Role::Standby, 3, PairPriority::Secondary)),
            None,
            "not before two heartbeats"
        );
        assert_eq!(
            a.on_peer(c.at(2.2), peer(&c, 2.2, "b", Role::Standby, 3, PairPriority::Secondary)),
            Some(Change { role: Role::Active, epoch: 4, reason: "primary_first" })
        );
        // the secondary never claims against a living peer
        let mut b = secondary(&c);
        b.on_peer(c.at(0.1), peer(&c, 0.1, "a", Role::Standby, 0, PairPriority::Primary));
        for t in 1..30 {
            let t = f64::from(t);
            assert_eq!(b.on_peer(c.at(t), peer(&c, t, "a", Role::Standby, 0, PairPriority::Primary)), None, "t={t}");
        }
    }

    #[test]
    fn a_heartbeat_is_signed_and_a_forgery_a_wrong_key_and_garbage_are_refused() {
        let w = Wire {
            v: 1,
            pair: "plant-a".into(),
            node: "a".into(),
            boot: 9,
            seq: 3,
            role: Role::Active,
            epoch: 7,
            priority: PairPriority::Primary,
            ready: true,
            version: "1.0.1".into(),
        };
        let dg = w.encode(b"secret");
        assert_eq!(Wire::decode(&dg, b"secret"), Ok(w.clone()));
        assert_eq!(Wire::decode(&dg, b"other"), Err(WireError::BadMac));
        let mut forged = dg.clone();
        let at = forged.iter().position(|b| *b == b'7').unwrap();
        forged[at] = b'8';
        assert_eq!(Wire::decode(&forged, b"secret"), Err(WireError::BadMac), "a changed epoch");
        for garbage in [&b""[..], b"not json", b"{}\nzz", b"{}\n", b"\n"] {
            assert!(Wire::decode(garbage, b"secret").is_err(), "{garbage:?}");
        }
    }

    #[test]
    fn the_epoch_survives_a_restart_and_a_missing_file_is_zero() {
        let dir = std::env::temp_dir().join(format!("opencap-pair-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let f = epoch_file(&dir, "plant-a");
        assert_eq!(read_epoch(&f), 0);
        write_epoch(&f, 12);
        assert_eq!(read_epoch(&f), 12);
        std::fs::write(&f, "garbage").unwrap();
        assert_eq!(read_epoch(&f), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
