use crate::server::{Handler, Server};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

/// A message a client published to the broker.
#[derive(Debug, Clone)]
pub struct Message {
    pub topic: String,
    pub payload: Vec<u8>,
    pub qos: u8,
    pub retain: bool,
    /// The MQTT client id of the publisher.
    pub client_id: String,
}

impl Message {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.payload).into_owned()
    }

    /// The payload as JSON (`null` when it is not JSON).
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.payload).unwrap_or(Value::Null)
    }
}

struct Will {
    topic: String,
    payload: Vec<u8>,
    qos: u8,
    retain: bool,
}

/// A connected client: its id and the channel of frames to write to it.
type Conn = (String, mpsc::UnboundedSender<Vec<u8>>);

#[derive(Default)]
struct Shared {
    messages: Mutex<Vec<Message>>,
    retained: Mutex<HashMap<String, Message>>,
    wills_fired: Mutex<Vec<Message>>,
    /// connection id -> (client id, outgoing frames)
    conns: Mutex<HashMap<u64, Conn>>,
    /// connection id -> topic filters
    subs: Mutex<HashMap<u64, Vec<String>>>,
    next_id: AtomicU64,
    connects: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A small MQTT 3.1.1 broker for tests: it records what clients publish (QoS 0, 1 and 2 are
/// acknowledged), routes messages to subscribers (delivered at QoS 0), keeps retained messages, and
/// fires a client's will when its connection drops without a DISCONNECT.
///
/// It can be stopped and restarted on the same port ([`stop`](Self::stop), [`restart`](Self::restart):
/// a broker outage, state kept) and can drop every connection while it keeps listening
/// ([`kill_connections`](Self::kill_connections)).
pub struct Broker {
    server: Server,
    shared: Arc<Shared>,
}

impl Broker {
    /// On a fresh stable port.
    pub async fn start() -> Self {
        Self::start_on(0).await
    }

    pub async fn start_on(port: u16) -> Self {
        let shared = Arc::new(Shared::default());
        let s2 = shared.clone();
        let handler: Handler = Arc::new(move |sock| {
            let s = s2.clone();
            Box::pin(async move { connection(sock, s).await })
        });
        Self { server: Server::start(port, handler).await.expect("start the broker"), shared }
    }

    pub fn port(&self) -> u16 {
        self.server.port()
    }

    pub fn is_up(&self) -> bool {
        self.server.is_up()
    }

    /// Everything clients published, in arrival order (a will that fired is in [`wills_fired`](Self::wills_fired)).
    pub fn messages(&self) -> Vec<Message> {
        lock(&self.shared.messages).clone()
    }

    pub fn messages_on(&self, topic: &str) -> Vec<Message> {
        self.messages().into_iter().filter(|m| m.topic == topic).collect()
    }

    pub fn clear(&self) {
        lock(&self.shared.messages).clear();
    }

    pub fn retained(&self, topic: &str) -> Option<Message> {
        lock(&self.shared.retained).get(topic).cloned()
    }

    /// Wills that fired because a client vanished.
    pub fn wills_fired(&self) -> Vec<Message> {
        lock(&self.shared.wills_fired).clone()
    }

    /// How many CONNECT packets the broker has accepted since it started.
    pub fn connects(&self) -> u64 {
        self.shared.connects.load(Ordering::SeqCst)
    }

    /// Client ids connected now.
    pub fn clients(&self) -> Vec<String> {
        lock(&self.shared.conns).values().map(|(c, _)| c.clone()).collect()
    }

    /// Publish from the broker itself to the subscribers (a command from the other side).
    pub fn publish(&self, topic: &str, payload: &[u8], retain: bool) {
        let msg =
            Message { topic: topic.into(), payload: payload.to_vec(), qos: 0, retain, client_id: "<broker>".into() };
        if retain {
            lock(&self.shared.retained).insert(topic.into(), msg.clone());
        }
        route(&self.shared, &msg);
    }

    /// Wait until `pred` is true for the recorded messages.
    pub async fn wait_for(
        &self,
        what: &str,
        timeout: Duration,
        mut pred: impl FnMut(&[Message]) -> bool,
    ) -> Result<(), String> {
        let end = Instant::now() + timeout;
        loop {
            if pred(&lock(&self.shared.messages)) {
                return Ok(());
            }
            if Instant::now() >= end {
                return Err(format!(
                    "timed out after {timeout:?} waiting for {what}; got {} messages on {:?}",
                    self.messages().len(),
                    self.messages().iter().map(|m| m.topic.clone()).collect::<std::collections::BTreeSet<_>>()
                ));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Drop every connection; keep listening (the link fell, the broker did not).
    pub fn kill_connections(&self) {
        self.server.kill_connections();
    }

    /// A broker outage: stop listening and drop every connection. Messages and retained state are kept.
    pub async fn stop(&self) {
        self.server.stop().await;
    }

    /// Listen again on the same port.
    pub async fn restart(&self) {
        self.server.restart().await.expect("restart the broker");
    }
}

/// `+` and `#` wildcards, as MQTT defines them.
fn topic_matches(filter: &str, topic: &str) -> bool {
    let mut f = filter.split('/');
    let mut t = topic.split('/');
    loop {
        match (f.next(), t.next()) {
            (Some("#"), _) => return true,
            (Some("+"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

fn varint(mut n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            return out;
        }
    }
}

fn publish_frame(topic: &str, payload: &[u8], retain: bool) -> Vec<u8> {
    let mut body = Vec::with_capacity(2 + topic.len() + payload.len());
    body.extend_from_slice(&(topic.len() as u16).to_be_bytes());
    body.extend_from_slice(topic.as_bytes());
    body.extend_from_slice(payload);
    let mut out = vec![0x30 | u8::from(retain)];
    out.extend(varint(body.len()));
    out.extend(body);
    out
}

fn route(shared: &Shared, msg: &Message) {
    let subs = lock(&shared.subs);
    let conns = lock(&shared.conns);
    for (id, filters) in subs.iter() {
        if filters.iter().any(|f| topic_matches(f, &msg.topic)) {
            if let Some((_, tx)) = conns.get(id) {
                let _ = tx.send(publish_frame(&msg.topic, &msg.payload, false));
            }
        }
    }
}

/// Runs when a connection ends, however it ends (including being dropped by `stop`).
struct Guard {
    shared: Arc<Shared>,
    id: u64,
    client_id: String,
    will: Option<Will>,
    clean: bool,
}

impl Drop for Guard {
    fn drop(&mut self) {
        lock(&self.shared.conns).remove(&self.id);
        lock(&self.shared.subs).remove(&self.id);
        if self.clean {
            return;
        }
        if let Some(w) = self.will.take() {
            let msg = Message {
                topic: w.topic,
                payload: w.payload,
                qos: w.qos,
                retain: w.retain,
                client_id: self.client_id.clone(),
            };
            if msg.retain {
                lock(&self.shared.retained).insert(msg.topic.clone(), msg.clone());
            }
            route(&self.shared, &msg);
            lock(&self.shared.wills_fired).push(msg);
        }
    }
}

async fn read_packet(sock: &mut tokio::net::tcp::OwnedReadHalf) -> std::io::Result<(u8, Vec<u8>)> {
    let first = sock.read_u8().await?;
    let mut len = 0usize;
    let mut shift = 0;
    loop {
        let b = sock.read_u8().await?;
        len |= usize::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 21 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "bad remaining length"));
        }
    }
    let mut body = vec![0u8; len];
    sock.read_exact(&mut body).await?;
    Ok((first, body))
}

fn take_str(b: &[u8], pos: &mut usize) -> Option<Vec<u8>> {
    let n = usize::from(u16::from_be_bytes([*b.get(*pos)?, *b.get(*pos + 1)?]));
    let out = b.get(*pos + 2..*pos + 2 + n)?.to_vec();
    *pos += 2 + n;
    Some(out)
}

async fn connection(sock: TcpStream, shared: Arc<Shared>) {
    let (mut rd, mut wr) = sock.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if wr.write_all(&frame).await.is_err() {
                break;
            }
        }
    });

    // CONNECT
    let Ok((first, body)) = read_packet(&mut rd).await else { return };
    if first >> 4 != 1 {
        return;
    }
    let mut pos = 0;
    let (Some(proto), Some(&level)) = (take_str(&body, &mut pos), body.get(2 + 4)) else { return };
    if proto != b"MQTT" || level != 4 {
        let _ = tx.send(vec![0x20, 0x02, 0x00, 0x01]); // unacceptable protocol version
        return;
    }
    let flags = body[7];
    pos = 10; // protocol name (6), level (1), flags (1), keep alive (2)
    let Some(cid) = take_str(&body, &mut pos) else { return };
    let mut client_id = String::from_utf8_lossy(&cid).into_owned();
    let id = shared.next_id.fetch_add(1, Ordering::SeqCst);
    if client_id.is_empty() {
        client_id = format!("anon-{id}");
    }
    let will = if flags & 0x04 != 0 {
        let (Some(t), Some(p)) = (take_str(&body, &mut pos), take_str(&body, &mut pos)) else { return };
        Some(Will {
            topic: String::from_utf8_lossy(&t).into_owned(),
            payload: p,
            qos: (flags >> 3) & 3,
            retain: flags & 0x20 != 0,
        })
    } else {
        None
    };
    let mut guard = Guard { shared: shared.clone(), id, client_id: client_id.clone(), will, clean: false };
    lock(&shared.conns).insert(id, (client_id.clone(), tx.clone()));
    shared.connects.fetch_add(1, Ordering::SeqCst);
    let _ = tx.send(vec![0x20, 0x02, 0x00, 0x00]);

    loop {
        let Ok((first, body)) = read_packet(&mut rd).await else { return };
        match first >> 4 {
            3 => {
                let qos = (first >> 1) & 3;
                let retain = first & 1 != 0;
                let mut pos = 0;
                let Some(topic) = take_str(&body, &mut pos) else { return };
                let packet_id = if qos > 0 {
                    let Some(b) = body.get(pos..pos + 2) else { return };
                    pos += 2;
                    Some([b[0], b[1]])
                } else {
                    None
                };
                let msg = Message {
                    topic: String::from_utf8_lossy(&topic).into_owned(),
                    payload: body[pos..].to_vec(),
                    qos,
                    retain,
                    client_id: client_id.clone(),
                };
                if retain {
                    if msg.payload.is_empty() {
                        lock(&shared.retained).remove(&msg.topic);
                    } else {
                        lock(&shared.retained).insert(msg.topic.clone(), msg.clone());
                    }
                }
                lock(&shared.messages).push(msg.clone());
                route(&shared, &msg);
                match (qos, packet_id) {
                    (1, Some(p)) => {
                        let _ = tx.send(vec![0x40, 0x02, p[0], p[1]]);
                    }
                    (2, Some(p)) => {
                        let _ = tx.send(vec![0x50, 0x02, p[0], p[1]]);
                    }
                    _ => {}
                }
            }
            6 => {
                // PUBREL -> PUBCOMP
                if let Some(b) = body.get(..2) {
                    let _ = tx.send(vec![0x70, 0x02, b[0], b[1]]);
                }
            }
            8 => {
                let Some(pid) = body.get(..2) else { return };
                let mut pos = 2;
                let mut granted = Vec::new();
                let mut filters = Vec::new();
                while let Some(f) = take_str(&body, &mut pos) {
                    let q = body.get(pos).copied().unwrap_or(0).min(1);
                    pos += 1;
                    granted.push(q);
                    filters.push(String::from_utf8_lossy(&f).into_owned());
                }
                let mut ack = vec![0x90];
                ack.extend(varint(2 + granted.len()));
                ack.extend_from_slice(pid);
                ack.extend(granted);
                lock(&shared.subs).entry(id).or_default().extend(filters.iter().cloned());
                let _ = tx.send(ack);
                for m in lock(&shared.retained).values() {
                    if filters.iter().any(|f| topic_matches(f, &m.topic)) {
                        let _ = tx.send(publish_frame(&m.topic, &m.payload, true));
                    }
                }
            }
            10 => {
                let Some(pid) = body.get(..2) else { return };
                let mut pos = 2;
                let mut gone = Vec::new();
                while let Some(f) = take_str(&body, &mut pos) {
                    gone.push(String::from_utf8_lossy(&f).into_owned());
                }
                if let Some(list) = lock(&shared.subs).get_mut(&id) {
                    list.retain(|f| !gone.contains(f));
                }
                let _ = tx.send(vec![0xB0, 0x02, pid[0], pid[1]]);
            }
            12 => {
                let _ = tx.send(vec![0xD0, 0x00]);
            }
            14 => {
                guard.clean = true;
                return;
            }
            _ => {} // PUBACK and the rest need no answer
        }
    }
}
