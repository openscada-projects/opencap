//! A DNP3 outstation over TCP for tests: points with flags and variations, class 1..3 event buffers, multi-fragment
//! responses that wait for CONFIRM, unsolicited responses, link requests and fault switches.
//!
//! It frames and encodes with its own code (a bit-by-bit CRC, its own object layouts) and shares nothing with
//! `opencap-dnp3`, so that a mistake in the codec cannot cancel itself out. It counts every application function
//! code it receives; **anything that writes or operates is refused and counted** ([`Seen::forbidden`]).
//! Loopback only.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

pub const ONLINE: u8 = 0x01;
pub const RESTART: u8 = 0x02;
pub const COMM_LOST: u8 = 0x04;
pub const REMOTE_FORCED: u8 = 0x08;
pub const OVER_RANGE: u8 = 0x20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Type {
    Binary,
    DoubleBit,
    BinaryOutput,
    Counter,
    FrozenCounter,
    Analog,
    AnalogOutput,
}

impl Type {
    const ALL: [Type; 7] = [
        Type::Binary,
        Type::DoubleBit,
        Type::BinaryOutput,
        Type::Counter,
        Type::FrozenCounter,
        Type::Analog,
        Type::AnalogOutput,
    ];

    fn static_group(self) -> u8 {
        match self {
            Type::Binary => 1,
            Type::DoubleBit => 3,
            Type::BinaryOutput => 10,
            Type::Counter => 20,
            Type::FrozenCounter => 21,
            Type::Analog => 30,
            Type::AnalogOutput => 40,
        }
    }

    fn event_group(self) -> u8 {
        match self {
            Type::Binary => 2,
            Type::DoubleBit => 4,
            Type::BinaryOutput => 11,
            Type::Counter => 22,
            Type::FrozenCounter => 23,
            Type::Analog => 32,
            Type::AnalogOutput => 42,
        }
    }

    /// (static variation, event variation) a new point reports in: flags, and events with absolute time.
    fn defaults(self) -> (u8, u8) {
        match self {
            Type::Binary | Type::DoubleBit | Type::BinaryOutput => (2, 2),
            Type::Counter => (1, 5),
            Type::FrozenCounter => (1, 5),
            Type::Analog => (1, 7),
            Type::AnalogOutput => (1, 7),
        }
    }
}

#[derive(Debug, Clone)]
struct Point {
    value: f64,
    flags: u8,
    static_var: u8,
    event_var: u8,
    class: u8,
}

#[derive(Debug, Clone)]
struct Event {
    id: u64,
    class: u8,
    kind: Type,
    index: u16,
    value: f64,
    flags: u8,
    time_ms: u64,
    variation: u8,
}

/// What the outstation does wrong, or differently.
#[derive(Debug, Clone, Default)]
pub struct Behaviour {
    /// Read requests and say nothing.
    pub mute: bool,
    /// Close the connection when the next request arrives.
    pub hang_up: bool,
    /// Spoil the CRC of the last data block of every reply.
    pub corrupt_crc: bool,
    /// Send every reply one byte per TCP write.
    pub split: bool,
    pub delay: Duration,
    /// Largest application fragment; a larger reply is cut and every part but the last waits for a CONFIRM.
    pub fragment: usize,
    /// IIN1.4: the clock is not set.
    pub need_time: bool,
    /// Refuse g30 reads of this variation with IIN2.1.
    pub refuse_analog_variation: Option<u8>,
    /// Answer ENABLE_UNSOLICITED with IIN2.0.
    pub refuse_unsolicited: bool,
    /// Add an object header no master knows to every READ reply.
    pub unknown_object: bool,
    /// Send user data as CONFIRMED_USER_DATA after a RESET_LINK_STATES.
    pub confirmed_link: bool,
    /// Time relative events (g2v3, g4v3) against an unsynchronised common time (g51v2).
    pub unsynchronised_cto: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Seen {
    /// Application requests by function code, CONFIRMs included.
    pub functions: BTreeMap<u8, u64>,
    /// Anything but CONFIRM, READ, ENABLE_UNSOLICITED and DISABLE_UNSOLICITED: writes, controls, freezes, restarts.
    pub forbidden: Vec<u8>,
    /// The object headers `(group, variation)` of every READ, in order.
    pub reads: Vec<Vec<(u8, u8)>>,
    pub connections: u64,
    pub link_acks: u64,
    pub link_status_replies: u64,
    /// Unsolicited responses the master confirmed.
    pub unsolicited_confirms: u64,
}

struct State {
    address: u16,
    master: u16,
    points: BTreeMap<(Type, u16), Point>,
    events: VecDeque<Event>,
    event_limit: usize,
    next_event: u64,
    overflow: bool,
    restarted: bool,
    behaviour: Behaviour,
    seen: Seen,
    /// To the connection that is up.
    outbox: Option<mpsc::UnboundedSender<Push>>,
}

enum Push {
    Unsolicited,
    LinkStatusRequest,
    Close,
}

pub struct Dnp3Outstation {
    port: u16,
    state: Arc<Mutex<State>>,
    accept: JoinHandle<()>,
}

impl Drop for Dnp3Outstation {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

impl Dnp3Outstation {
    /// An outstation with link address `address` serving the master `master`, on a free loopback port.
    pub async fn start(address: u16, master: u16) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let state = Arc::new(Mutex::new(State {
            address,
            master,
            points: BTreeMap::new(),
            events: VecDeque::new(),
            event_limit: 100,
            next_event: 0,
            overflow: false,
            restarted: true,
            behaviour: Behaviour { fragment: 2048, ..Behaviour::default() },
            seen: Seen::default(),
            outbox: None,
        }));
        let shared = state.clone();
        let accept = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                lock(&shared).seen.connections += 1;
                connections.spawn(serve(stream, shared.clone()));
            }
        });
        Ok(Self { port, state, accept })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Change the behaviour.
    pub fn set_behaviour(&self, change: impl FnOnce(&mut Behaviour)) {
        change(&mut lock(&self.state).behaviour);
    }

    pub fn seen(&self) -> Seen {
        lock(&self.state).seen.clone()
    }

    /// Events not yet confirmed.
    pub fn pending_events(&self) -> usize {
        lock(&self.state).events.len()
    }

    pub fn set_event_limit(&self, limit: usize) {
        lock(&self.state).event_limit = limit;
    }

    /// Add or change a point without an event.
    pub fn set(&self, kind: Type, index: u16, value: f64, flags: u8) {
        let mut st = lock(&self.state);
        let (static_var, event_var) = kind.defaults();
        let point = st.points.entry((kind, index)).or_insert(Point { value, flags, static_var, event_var, class: 1 });
        point.value = value;
        point.flags = flags;
    }

    /// The variations and the event class (1..3; 0: no events) of a point that exists.
    pub fn configure(&self, kind: Type, index: u16, static_var: u8, event_var: u8, class: u8) {
        if let Some(p) = lock(&self.state).points.get_mut(&(kind, index)) {
            (p.static_var, p.event_var, p.class) = (static_var, event_var, class);
        }
    }

    pub fn remove(&self, kind: Type, index: u16) {
        lock(&self.state).points.remove(&(kind, index));
    }

    /// Change a point and queue its event with the outstation time `time_ms`.
    pub fn change(&self, kind: Type, index: u16, value: f64, flags: u8, time_ms: u64) {
        self.set(kind, index, value, flags);
        let mut st = lock(&self.state);
        let (class, variation) = st.points.get(&(kind, index)).map_or((1, 1), |p| (p.class, p.event_var));
        if class == 0 {
            return;
        }
        let id = st.next_event;
        st.next_event += 1;
        st.events.push_back(Event { id, class, kind, index, value, flags, time_ms, variation });
        while st.events.len() > st.event_limit {
            st.events.pop_front();
            st.overflow = true;
        }
    }

    /// Send the queued events now as an unsolicited response.
    pub fn send_unsolicited(&self) {
        self.push(Push::Unsolicited);
    }

    pub fn request_link_status(&self) {
        self.push(Push::LinkStatusRequest);
    }

    /// A restart: the connection drops, the restart indication comes back and queued events are gone.
    pub fn restart(&self) {
        {
            let mut st = lock(&self.state);
            st.restarted = true;
            st.overflow = false;
            st.events.clear();
        }
        self.push(Push::Close);
    }

    /// Raise the restart indication without dropping the connection (cleared first by `clear_restart`).
    pub fn set_restart_indication(&self, on: bool) {
        lock(&self.state).restarted = on;
    }

    /// Drop the connection that is up.
    pub fn hang_up_now(&self) {
        self.push(Push::Close);
    }

    fn push(&self, push: Push) {
        if let Some(tx) = lock(&self.state).outbox.as_ref() {
            let _ = tx.send(push);
        }
    }
}

// --- link and transport ----------------------------------------------------------------

fn crc(data: &[u8]) -> [u8; 2] {
    let mut c: u16 = 0;
    for &byte in data {
        for bit in 0..8 {
            let mix = (c ^ u16::from(byte >> bit)) & 1;
            c >>= 1;
            if mix != 0 {
                c ^= 0xA6BC;
            }
        }
    }
    (!c).to_le_bytes()
}

fn link_frame(control: u8, dest: u16, src: u16, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x05, 0x64, 5 + data.len() as u8, control];
    out.extend(dest.to_le_bytes());
    out.extend(src.to_le_bytes());
    let header = crc(&out);
    out.extend(header);
    for block in data.chunks(16) {
        out.extend_from_slice(block);
        out.extend(crc(block));
    }
    out
}

/// One frame from the front of `buf`: (control, destination, source, user data).
fn take_frame(buf: &mut Vec<u8>) -> Option<(u8, u16, u16, Vec<u8>)> {
    while buf.len() >= 10 {
        if buf[0] != 0x05 || buf[1] != 0x64 || buf[2] < 5 || crc(&buf[..8]) != [buf[8], buf[9]] {
            buf.remove(0);
            continue;
        }
        let user = usize::from(buf[2] - 5);
        let total = 10 + user + 2 * user.div_ceil(16);
        if buf.len() < total {
            return None;
        }
        let raw: Vec<u8> = buf.drain(..total).collect();
        let mut data = Vec::new();
        for block in raw[10..].chunks(18) {
            let (bytes, check) = block.split_at(block.len() - 2);
            if crc(bytes) != [check[0], check[1]] {
                return None;
            }
            data.extend_from_slice(bytes);
        }
        return Some((raw[3], u16::from_le_bytes([raw[4], raw[5]]), u16::from_le_bytes([raw[6], raw[7]]), data));
    }
    None
}

struct Connection {
    write: OwnedWriteHalf,
    state: Arc<Mutex<State>>,
    transport_seq: u8,
    fcb: bool,
    link_reset: bool,
    request: Vec<u8>,
    /// Fragments still to send, and the events of the one that waits for a CONFIRM.
    queue: VecDeque<(Vec<u8>, Vec<u64>)>,
    awaiting: Option<(u8, Vec<u64>)>,
    unsolicited_seq: u8,
    unsolicited_awaiting: Option<(u8, Vec<u64>)>,
}

impl Connection {
    async fn put(&mut self, mut bytes: Vec<u8>) -> std::io::Result<()> {
        let b = lock(&self.state).behaviour.clone();
        if b.corrupt_crc {
            let n = bytes.len() - 1;
            bytes[n] ^= 0xA5;
        }
        if b.split {
            for byte in bytes {
                self.write.write_all(&[byte]).await?;
                self.write.flush().await?;
                tokio::task::yield_now().await;
            }
            Ok(())
        } else {
            self.write.write_all(&bytes).await
        }
    }

    fn addresses(&self) -> (u16, u16) {
        let st = lock(&self.state);
        (st.master, st.address)
    }

    async fn send_fragment(&mut self, fragment: &[u8]) -> std::io::Result<()> {
        let (master, address) = self.addresses();
        let confirmed = lock(&self.state).behaviour.confirmed_link;
        if confirmed && !self.link_reset {
            self.put(link_frame(0x40, master, address, &[])).await?; // RESET_LINK_STATES
            self.link_reset = true;
            self.fcb = true;
        }
        let chunks: Vec<&[u8]> = fragment.chunks(249).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let mut header = self.transport_seq & 0x3F;
            self.transport_seq = self.transport_seq.wrapping_add(1);
            if i == 0 {
                header |= 0x40;
            }
            if i + 1 == chunks.len() {
                header |= 0x80;
            }
            let mut data = vec![header];
            data.extend_from_slice(chunk);
            let control = if confirmed {
                // CONFIRMED_USER_DATA with FCV and the alternating FCB
                let c = 0x40 | 0x10 | 3 | if self.fcb { 0x20 } else { 0 };
                self.fcb = !self.fcb;
                c
            } else {
                0x44
            };
            self.put(link_frame(control, master, address, &data)).await?;
        }
        Ok(())
    }

    async fn send_next(&mut self) -> std::io::Result<()> {
        if let Some((fragment, events)) = self.queue.pop_front() {
            let control = fragment[0];
            self.awaiting = (control & 0x20 != 0).then_some((control & 0x0F, events));
            self.send_fragment(&fragment).await?;
        }
        Ok(())
    }

    fn drop_events(&self, ids: &[u64]) {
        let mut st = lock(&self.state);
        st.events.retain(|e| !ids.contains(&e.id));
        if st.events.len() < st.event_limit {
            st.overflow = false;
        }
    }

    async fn unsolicited(&mut self) -> std::io::Result<()> {
        let (blocks, ids) = {
            let st = lock(&self.state);
            let events: Vec<Event> = st.events.iter().cloned().collect();
            (event_blocks(&events, &st.behaviour), events.iter().map(|e| e.id).collect::<Vec<u64>>())
        };
        let seq = self.unsolicited_seq & 0x0F;
        self.unsolicited_seq = self.unsolicited_seq.wrapping_add(1);
        let iin = iin_bytes(&lock(&self.state), &ids, 0);
        let mut fragment = vec![0xF0 | seq, 0x82, iin[0], iin[1]];
        blocks.into_iter().for_each(|b| fragment.extend(b.bytes));
        self.unsolicited_awaiting = Some((seq, ids));
        self.send_fragment(&fragment).await
    }

    /// One application request. `false`: close the connection.
    async fn application(&mut self, apdu: &[u8]) -> std::io::Result<bool> {
        if apdu.len() < 2 {
            return Ok(true);
        }
        let (control, function) = (apdu[0], apdu[1]);
        let seq = control & 0x0F;
        let behaviour = {
            let mut st = lock(&self.state);
            *st.seen.functions.entry(function).or_default() += 1;
            if !matches!(function, 0x00 | 0x01 | 0x14 | 0x15) {
                st.seen.forbidden.push(function);
            }
            st.behaviour.clone()
        };
        if function == 0x00 {
            if control & 0x10 != 0 {
                if self.unsolicited_awaiting.as_ref().is_some_and(|(s, _)| *s == seq) {
                    let (_, ids) = self.unsolicited_awaiting.take().expect("checked");
                    lock(&self.state).seen.unsolicited_confirms += 1;
                    self.drop_events(&ids);
                }
            } else if self.awaiting.as_ref().is_some_and(|(s, _)| *s == seq) {
                let (_, ids) = self.awaiting.take().expect("checked");
                self.drop_events(&ids);
                self.send_next().await?;
            }
            return Ok(true);
        }
        if behaviour.hang_up {
            lock(&self.state).behaviour.hang_up = false;
            return Ok(false);
        }
        if behaviour.mute {
            return Ok(true);
        }
        tokio::time::sleep(behaviour.delay).await;
        self.queue.clear();
        self.awaiting = None;
        match function {
            0x01 => {
                let items = read_items(&apdu[2..]);
                lock(&self.state).seen.reads.push(items.iter().map(|i| (i.0, i.1)).collect());
                self.queue = fragments(&lock(&self.state), &items, seq);
                self.send_next().await?;
            }
            0x14 | 0x15 => {
                let second = if behaviour.refuse_unsolicited { 0x01 } else { 0 };
                let iin = iin_bytes(&lock(&self.state), &[], second);
                self.send_fragment(&[0xC0 | seq, 0x81, iin[0], iin[1]]).await?;
            }
            _ => {
                // writes, controls, freezes, restarts: no such function here
                let iin = iin_bytes(&lock(&self.state), &[], 0x01);
                self.send_fragment(&[0xC0 | seq, 0x81, iin[0], iin[1]]).await?;
            }
        }
        Ok(true)
    }
}

async fn serve(stream: TcpStream, state: Arc<Mutex<State>>) {
    let _ = stream.set_nodelay(true);
    let (mut read, write) = stream.into_split();
    let (tx, mut pushes) = mpsc::unbounded_channel();
    lock(&state).outbox = Some(tx);
    let mut c = Connection {
        write,
        state,
        transport_seq: 0,
        fcb: true,
        link_reset: false,
        request: Vec::new(),
        queue: VecDeque::new(),
        awaiting: None,
        unsolicited_seq: 0,
        unsolicited_awaiting: None,
    };
    let mut wire = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        tokio::select! {
            push = pushes.recv() => {
                let sent = match push {
                    Some(Push::Unsolicited) => c.unsolicited().await,
                    Some(Push::LinkStatusRequest) => {
                        let (master, address) = c.addresses();
                        c.put(link_frame(0x49, master, address, &[])).await
                    }
                    Some(Push::Close) | None => return,
                };
                if sent.is_err() {
                    return;
                }
            }
            got = read.read(&mut buf) => {
                let Ok(n @ 1..) = got else { return };
                wire.extend_from_slice(&buf[..n]);
                while let Some((control, dest, src, data)) = take_frame(&mut wire) {
                    let (master, address) = c.addresses();
                    if dest != address || src != master || control & 0x80 == 0 {
                        continue; // not for us: say nothing
                    }
                    if control & 0x40 == 0 {
                        let mut st = lock(&c.state);
                        match control & 0x0F {
                            0 => st.seen.link_acks += 1,
                            11 => st.seen.link_status_replies += 1,
                            _ => {}
                        }
                        continue;
                    }
                    if control & 0x0F != 4 || data.is_empty() {
                        continue;
                    }
                    let header = data[0];
                    if header & 0x40 != 0 {
                        c.request.clear();
                    }
                    c.request.extend_from_slice(&data[1..]);
                    if header & 0x80 != 0 {
                        let apdu = std::mem::take(&mut c.request);
                        match c.application(&apdu).await {
                            Ok(true) => {}
                            _ => return,
                        }
                    }
                }
            }
        }
    }
}

// --- application -----------------------------------------------------------------------

/// One object header of a READ: group, variation and, for a range qualifier, start and stop.
type Item = (u8, u8, Option<(u16, u16)>);

/// Every header of a READ.
fn read_items(mut data: &[u8]) -> Vec<Item> {
    let mut out = Vec::new();
    while data.len() >= 3 {
        let (g, v, q) = (data[0], data[1], data[2]);
        data = &data[3..];
        let range = match q {
            0x00 if data.len() >= 2 => {
                let r = (u16::from(data[0]), u16::from(data[1]));
                data = &data[2..];
                Some(r)
            }
            0x01 if data.len() >= 4 => {
                let r = (u16::from_le_bytes([data[0], data[1]]), u16::from_le_bytes([data[2], data[3]]));
                data = &data[4..];
                Some(r)
            }
            _ => None,
        };
        out.push((g, v, range));
    }
    out
}

fn iin_bytes(st: &State, sending: &[u64], second: u8) -> [u8; 2] {
    let mut first = 0u8;
    for e in st.events.iter().filter(|e| !sending.contains(&e.id)) {
        first |= 1 << e.class;
    }
    if st.behaviour.need_time {
        first |= 0x10;
    }
    if st.restarted {
        first |= 0x80;
    }
    [first, second | if st.overflow { 0x08 } else { 0 }]
}

struct Block {
    bytes: Vec<u8>,
    events: Vec<u64>,
}

fn encode_value(out: &mut Vec<u8>, group: u8, variation: u8, value: f64, flags: u8, time_ms: u64, cto: u64) {
    let state = value as u8;
    match (group, variation) {
        (1 | 10, 2) | (2, 1) | (11, 1) => out.push(flags | (state << 7)),
        (2, 2) | (11, 2) => {
            out.push(flags | (state << 7));
            out.extend(&time_ms.to_le_bytes()[..6]);
        }
        (3, 2) | (4, 1) => out.push(flags | (state << 6)),
        (4, 2) => {
            out.push(flags | (state << 6));
            out.extend(&time_ms.to_le_bytes()[..6]);
        }
        (2 | 4, 3) => {
            out.push(flags | if group == 2 { state << 7 } else { state << 6 });
            out.extend(((time_ms - cto) as u16).to_le_bytes());
        }
        (20..=23, v) => {
            if !matches!((group, v), (20, 5 | 6) | (21, 9 | 10)) {
                out.push(flags);
            }
            if matches!(v, 2 | 6 | 10) {
                out.extend((value as u16).to_le_bytes());
            } else {
                out.extend((value as u32).to_le_bytes());
            }
            if (group == 21 && matches!(v, 5 | 6)) || (group >= 22 && matches!(v, 5 | 6)) {
                out.extend(&time_ms.to_le_bytes()[..6]);
            }
        }
        (30, 1) | (40, 1) => {
            out.push(flags);
            out.extend((value as i32).to_le_bytes());
        }
        (30, 2) | (40, 2) => {
            out.push(flags);
            out.extend((value as i16).to_le_bytes());
        }
        (30, 3) => out.extend((value as i32).to_le_bytes()),
        (30, 4) => out.extend((value as i16).to_le_bytes()),
        (30, 5) | (40, 3) => {
            out.push(flags);
            out.extend((value as f32).to_le_bytes());
        }
        (30, 6) | (40, 4) => {
            out.push(flags);
            out.extend(value.to_le_bytes());
        }
        (32 | 42, v) => {
            out.push(flags);
            match v {
                1 | 3 => out.extend((value as i32).to_le_bytes()),
                2 | 4 => out.extend((value as i16).to_le_bytes()),
                5 | 7 => out.extend((value as f32).to_le_bytes()),
                _ => out.extend(value.to_le_bytes()),
            }
            if matches!(v, 3 | 4 | 7 | 8) {
                out.extend(&time_ms.to_le_bytes()[..6]);
            }
        }
        _ => panic!("the test outstation cannot encode g{group}v{variation}"),
    }
}

/// Events in order, one header per run of the same object, with 16-bit index prefixes (qualifier 28).
fn event_blocks(events: &[Event], behaviour: &Behaviour) -> Vec<Block> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < events.len() {
        let (group, variation) = (events[at].kind.event_group(), events[at].variation);
        let run = events[at..]
            .iter()
            .take(20)
            .take_while(|e| e.kind.event_group() == group && e.variation == variation)
            .count();
        let slice = &events[at..at + run];
        let mut bytes = Vec::new();
        let relative = matches!(group, 2 | 4) && variation == 3;
        let cto = slice[0].time_ms;
        if relative {
            bytes.extend([51, if behaviour.unsynchronised_cto { 2 } else { 1 }, 0x07, 1]);
            bytes.extend(&cto.to_le_bytes()[..6]);
        }
        bytes.extend([group, variation, 0x28]);
        bytes.extend((run as u16).to_le_bytes());
        for e in slice {
            bytes.extend(e.index.to_le_bytes());
            encode_value(&mut bytes, group, variation, e.value, e.flags, e.time_ms, cto);
        }
        out.push(Block { bytes, events: slice.iter().map(|e| e.id).collect() });
        at += run;
    }
    out
}

/// Static data of one type: one header per run of consecutive indexes of the same variation (qualifier 00 or 01).
fn static_blocks(st: &State, kind: Type, variation: Option<u8>, range: Option<(u16, u16)>) -> Vec<Block> {
    let points: Vec<(u16, &Point)> = st
        .points
        .iter()
        .filter(|((k, i), _)| *k == kind && range.is_none_or(|(a, b)| (a..=b).contains(i)))
        .map(|((_, i), p)| (*i, p))
        .collect();
    let group = kind.static_group();
    let mut out = Vec::new();
    let mut at = 0;
    while at < points.len() {
        let var = variation.unwrap_or(points[at].1.static_var);
        let mut run = 1;
        while at + run < points.len()
            && run < 20
            && points[at + run].0 == points[at].0 + run as u16
            && variation.unwrap_or(points[at + run].1.static_var) == var
        {
            run += 1;
        }
        let (start, stop) = (points[at].0, points[at + run - 1].0);
        let mut bytes = vec![group, var];
        if stop < 256 {
            bytes.extend([0x00, start as u8, stop as u8]);
        } else {
            bytes.push(0x01);
            bytes.extend(start.to_le_bytes());
            bytes.extend(stop.to_le_bytes());
        }
        if matches!((group, var), (1 | 10, 1) | (3, 1)) {
            let width = if group == 3 { 2 } else { 1 };
            let mut packed = vec![0u8; (run * width).div_ceil(8)];
            for (n, (_, p)) in points[at..at + run].iter().enumerate() {
                packed[n * width / 8] |= (p.value as u8) << (n * width % 8);
            }
            bytes.extend(packed);
        } else {
            for (_, p) in &points[at..at + run] {
                // a frozen counter with time reports a fixed one
                encode_value(&mut bytes, group, var, p.value, p.flags, 1_000, 0);
            }
        }
        out.push(Block { bytes, events: Vec::new() });
        at += run;
    }
    out
}

/// A fragment to send and the events it carries.
type Fragment = (Vec<u8>, Vec<u64>);

fn fragments(st: &State, items: &[Item], seq: u8) -> VecDeque<Fragment> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut second = 0u8;
    for &(group, variation, range) in items {
        match (group, variation) {
            (60, 1) => Type::ALL.into_iter().for_each(|k| blocks.extend(static_blocks(st, k, None, None))),
            (60, 2..=4) => {
                let class = variation - 1;
                let events: Vec<Event> = st.events.iter().filter(|e| e.class == class).cloned().collect();
                blocks.extend(event_blocks(&events, &st.behaviour));
            }
            (g, v) => match Type::ALL.into_iter().find(|k| k.static_group() == g) {
                Some(Type::Analog) if st.behaviour.refuse_analog_variation == Some(v) => second |= 0x02,
                Some(kind) => blocks.extend(static_blocks(st, kind, (v != 0).then_some(v), range)),
                None => second |= 0x02,
            },
        }
    }
    if st.behaviour.unknown_object {
        blocks.push(Block { bytes: vec![70, 5, 0x07, 1, 0, 0], events: Vec::new() });
    }
    // pack the blocks into fragments
    let limit = st.behaviour.fragment.max(64);
    let mut packed: Vec<(Vec<u8>, Vec<u64>)> = vec![(Vec::new(), Vec::new())];
    for b in blocks {
        let last = packed.last_mut().expect("one fragment");
        if !last.0.is_empty() && 4 + last.0.len() + b.bytes.len() > limit {
            packed.push((b.bytes, b.events));
        } else {
            last.0.extend(b.bytes);
            last.1.extend(b.events);
        }
    }
    let count = packed.len();
    let sending: Vec<u64> = packed.iter().flat_map(|p| p.1.clone()).collect();
    let iin = iin_bytes(st, &sending, second);
    packed
        .into_iter()
        .enumerate()
        .map(|(i, (objects, events))| {
            let mut control = (seq + i as u8) & 0x0F;
            if i == 0 {
                control |= 0x80;
            }
            if i + 1 == count {
                control |= 0x40;
            }
            if !events.is_empty() || i + 1 < count {
                control |= 0x20;
            }
            let mut fragment = vec![control, 0x81, iin[0], iin[1]];
            fragment.extend(objects);
            (fragment, events)
        })
        .collect()
}
