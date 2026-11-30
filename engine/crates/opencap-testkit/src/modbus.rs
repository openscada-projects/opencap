use crate::server::{Handler, Server};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// One request the slave received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModbusRequest {
    pub unit: u8,
    pub function: u8,
    pub address: u16,
    pub quantity: u16,
}

#[derive(Default)]
struct Regs {
    holding: HashMap<(u8, u16), u16>,
    input: HashMap<(u8, u16), u16>,
    coils: HashMap<(u8, u16), bool>,
    discrete: HashMap<(u8, u16), bool>,
}

/// How requests and answers are framed on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// Modbus TCP: an MBAP header, any unit id is answered.
    Tcp,
    /// Modbus RTU (a serial-over-TCP gateway): unit, PDU and CRC-16. Only the units the test has set
    /// values for (or added) answer; a request for any other unit gets silence, as on a serial line.
    Rtu,
}

struct Shared {
    framing: Framing,
    units: Mutex<HashSet<u8>>,
    exception: AtomicU32,
    regs: Mutex<Regs>,
    log: Mutex<Vec<ModbusRequest>>,
    write_attempts: AtomicU64,
    delay_ms: AtomicU64,
    fail_next: AtomicU32,
    silent: AtomicBool,
    strict: AtomicBool,
}

impl Shared {
    fn new(framing: Framing) -> Self {
        Self {
            framing,
            units: Mutex::default(),
            exception: AtomicU32::new(0),
            regs: Mutex::default(),
            log: Mutex::default(),
            write_attempts: AtomicU64::new(0),
            delay_ms: AtomicU64::new(0),
            fail_next: AtomicU32::new(0),
            silent: AtomicBool::new(false),
            strict: AtomicBool::new(false),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A Modbus TCP slave for tests.
///
/// It answers reads (functions 1 to 4) from the values set with `set_*` (unset addresses read as 0,
/// or answer "illegal data address" after [`set_strict`](Self::set_strict)). **It never writes**: a
/// write function (5, 6, 15, 16, 22, 23) is counted in [`write_attempts`](Self::write_attempts) and
/// refused with "illegal function", so a test can assert the engine sent none (RFC 0002 section 12).
pub struct ModbusSlave {
    server: Server,
    shared: Arc<Shared>,
}

impl ModbusSlave {
    /// On a fresh stable port.
    pub async fn start() -> Self {
        Self::start_on(0).await
    }

    pub async fn start_on(port: u16) -> Self {
        Self::start_with(port, Framing::Tcp).await
    }

    /// An RTU-framed slave (a serial-over-TCP gateway) on a fresh stable port.
    pub async fn start_rtu() -> Self {
        Self::start_with(0, Framing::Rtu).await
    }

    pub async fn start_with(port: u16, framing: Framing) -> Self {
        let shared = Arc::new(Shared::new(framing));
        let s2 = shared.clone();
        let handler: Handler = Arc::new(move |sock| {
            let s = s2.clone();
            Box::pin(async move { serve(sock, s).await })
        });
        Self { server: Server::start(port, handler).await.expect("start the Modbus slave"), shared }
    }

    pub fn port(&self) -> u16 {
        self.server.port()
    }

    pub fn set_holding(&self, unit: u8, address: u16, values: &[u16]) {
        lock(&self.shared.units).insert(unit);
        let mut r = lock(&self.shared.regs);
        for (i, v) in values.iter().enumerate() {
            r.holding.insert((unit, address.wrapping_add(i as u16)), *v);
        }
    }

    pub fn set_input(&self, unit: u8, address: u16, values: &[u16]) {
        lock(&self.shared.units).insert(unit);
        let mut r = lock(&self.shared.regs);
        for (i, v) in values.iter().enumerate() {
            r.input.insert((unit, address.wrapping_add(i as u16)), *v);
        }
    }

    pub fn set_coils(&self, unit: u8, address: u16, values: &[bool]) {
        lock(&self.shared.units).insert(unit);
        let mut r = lock(&self.shared.regs);
        for (i, v) in values.iter().enumerate() {
            r.coils.insert((unit, address.wrapping_add(i as u16)), *v);
        }
    }

    pub fn set_discrete(&self, unit: u8, address: u16, values: &[bool]) {
        lock(&self.shared.units).insert(unit);
        let mut r = lock(&self.shared.regs);
        for (i, v) in values.iter().enumerate() {
            r.discrete.insert((unit, address.wrapping_add(i as u16)), *v);
        }
    }

    /// Make `unit` answer (RTU) without setting a value.
    pub fn add_unit(&self, unit: u8) {
        lock(&self.shared.units).insert(unit);
    }

    /// Answer every read with this exception code (2 illegal address, 6 busy, ...); `None` to stop.
    pub fn set_exception(&self, code: Option<u8>) {
        self.shared.exception.store(u32::from(code.unwrap_or(0)), Ordering::SeqCst);
    }

    /// Answer "illegal data address" for a read that touches an address nothing was set at.
    pub fn set_strict(&self, strict: bool) {
        self.shared.strict.store(strict, Ordering::SeqCst);
    }

    /// Wait this long before each answer (a slow PLC).
    pub fn set_delay(&self, d: Duration) {
        self.shared.delay_ms.store(d.as_millis() as u64, Ordering::SeqCst);
    }

    /// Answer the next `n` requests with "slave device failure".
    pub fn fail_next(&self, n: u32) {
        self.shared.fail_next.store(n, Ordering::SeqCst);
    }

    /// Read requests but never answer (a PLC that hangs).
    pub fn set_silent(&self, silent: bool) {
        self.shared.silent.store(silent, Ordering::SeqCst);
    }

    /// Every request received, in order.
    pub fn requests(&self) -> Vec<ModbusRequest> {
        lock(&self.shared.log).clone()
    }

    /// Requests with a read function (1 to 4).
    pub fn reads(&self) -> usize {
        lock(&self.shared.log).iter().filter(|r| (1..=4).contains(&r.function)).count()
    }

    /// Requests with a write function: the engine must have sent none.
    pub fn write_attempts(&self) -> u64 {
        self.shared.write_attempts.load(Ordering::SeqCst)
    }

    pub fn clear_requests(&self) {
        lock(&self.shared.log).clear();
    }

    /// Drop every open connection; keep listening (a PLC that reset the link).
    pub fn kill_connections(&self) {
        self.server.kill_connections();
    }

    /// Stop listening and drop every connection (a PLC that was switched off).
    pub async fn stop(&self) {
        self.server.stop().await;
    }

    /// Listen again on the same port.
    pub async fn restart(&self) {
        self.server.restart().await.expect("restart the Modbus slave");
    }

    pub fn is_up(&self) -> bool {
        self.server.is_up()
    }
}

/// Log a request, apply the delay and the silence switch, and compute the answer PDU (`None`: no answer).
async fn handle(s: &Shared, unit: u8, pdu: &[u8]) -> Option<Vec<u8>> {
    let function = pdu[0];
    let word = |i: usize| pdu.get(i..i + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]));
    let (address, quantity) = (word(1), word(3));
    lock(&s.log).push(ModbusRequest { unit, function, address, quantity });
    let delay = s.delay_ms.load(Ordering::SeqCst);
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    if s.silent.load(Ordering::SeqCst) {
        return None;
    }
    if s.framing == Framing::Rtu && !lock(&s.units).contains(&unit) {
        return None;
    }
    Some(answer(s, unit, function, address, quantity))
}

async fn serve(sock: TcpStream, s: Arc<Shared>) {
    match s.framing {
        Framing::Tcp => serve_tcp(sock, s).await,
        Framing::Rtu => serve_rtu(sock, s).await,
    }
}

async fn serve_tcp(mut sock: TcpStream, s: Arc<Shared>) {
    loop {
        let mut mbap = [0u8; 7];
        if sock.read_exact(&mut mbap).await.is_err() {
            return;
        }
        let len = usize::from(u16::from_be_bytes([mbap[4], mbap[5]]));
        if !(2..=260).contains(&len) {
            return;
        }
        let mut pdu = vec![0u8; len - 1];
        if sock.read_exact(&mut pdu).await.is_err() {
            return;
        }
        let unit = mbap[6];
        let Some(reply) = handle(&s, unit, &pdu).await else { continue };
        let mut out = Vec::with_capacity(7 + reply.len());
        out.extend_from_slice(&mbap[..4]);
        out.extend_from_slice(&((reply.len() + 1) as u16).to_be_bytes());
        out.push(unit);
        out.extend_from_slice(&reply);
        if sock.write_all(&out).await.is_err() {
            return;
        }
    }
}

/// CRC-16/MODBUS (poly 0xA001, init 0xFFFF), low byte first on the wire.
pub(crate) fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for b in data {
        crc ^= u16::from(*b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc
}

/// One RTU request: (unit, PDU), or `None` for a frame whose CRC is wrong (a real slave ignores it).
/// The length follows from the function code; an unknown function ends the connection.
async fn read_rtu_request(sock: &mut TcpStream) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 2];
    sock.read_exact(&mut head).await?;
    let (unit, function) = (head[0], head[1]);
    let mut frame = head.to_vec();
    let take = |n: usize, frame: &mut Vec<u8>| {
        let start = frame.len();
        frame.resize(start + n, 0);
        start
    };
    match function {
        1..=6 => {
            let at = take(4, &mut frame);
            sock.read_exact(&mut frame[at..]).await?;
        }
        15 | 16 => {
            let at = take(5, &mut frame);
            sock.read_exact(&mut frame[at..]).await?;
            let more = usize::from(frame[at + 4]);
            let at = take(more, &mut frame);
            sock.read_exact(&mut frame[at..]).await?;
        }
        22 => {
            let at = take(6, &mut frame);
            sock.read_exact(&mut frame[at..]).await?;
        }
        7 | 11 | 12 | 17 => {}
        _ => return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "unknown RTU function")),
    }
    let mut crc = [0u8; 2];
    sock.read_exact(&mut crc).await?;
    if crc16(&frame).to_le_bytes() != crc {
        return Ok(None);
    }
    Ok(Some((unit, frame[1..].to_vec())))
}

async fn serve_rtu(mut sock: TcpStream, s: Arc<Shared>) {
    loop {
        let Ok(request) = read_rtu_request(&mut sock).await else { return };
        let Some((unit, pdu)) = request else { continue };
        let Some(reply) = handle(&s, unit, &pdu).await else { continue };
        let mut out = vec![unit];
        out.extend_from_slice(&reply);
        let crc = crc16(&out).to_le_bytes();
        out.extend_from_slice(&crc);
        if sock.write_all(&out).await.is_err() {
            return;
        }
    }
}

fn exception(function: u8, code: u8) -> Vec<u8> {
    vec![function | 0x80, code]
}

fn answer(s: &Shared, unit: u8, function: u8, address: u16, quantity: u16) -> Vec<u8> {
    if matches!(function, 5 | 6 | 15 | 16 | 22 | 23) {
        s.write_attempts.fetch_add(1, Ordering::SeqCst);
        return exception(function, 0x01);
    }
    let code = s.exception.load(Ordering::SeqCst);
    if code != 0 {
        return exception(function, code as u8);
    }
    if s.fail_next.load(Ordering::SeqCst) > 0 {
        s.fail_next.fetch_sub(1, Ordering::SeqCst);
        return exception(function, 0x04);
    }
    let strict = s.strict.load(Ordering::SeqCst);
    let regs = lock(&s.regs);
    match function {
        1 | 2 => {
            if quantity == 0 || quantity > 2000 {
                return exception(function, 0x03);
            }
            let table = if function == 1 { &regs.coils } else { &regs.discrete };
            let mut bytes = vec![0u8; usize::from(quantity).div_ceil(8)];
            for i in 0..quantity {
                match table.get(&(unit, address.wrapping_add(i))) {
                    Some(true) => bytes[usize::from(i) / 8] |= 1 << (i % 8),
                    Some(false) => {}
                    None if strict => return exception(function, 0x02),
                    None => {}
                }
            }
            let mut out = vec![function, bytes.len() as u8];
            out.extend(bytes);
            out
        }
        3 | 4 => {
            if quantity == 0 || quantity > 125 {
                return exception(function, 0x03);
            }
            let table = if function == 3 { &regs.holding } else { &regs.input };
            let mut out = vec![function, (quantity * 2) as u8];
            for i in 0..quantity {
                match table.get(&(unit, address.wrapping_add(i))) {
                    Some(v) => out.extend_from_slice(&v.to_be_bytes()),
                    None if strict => return exception(function, 0x02),
                    None => out.extend_from_slice(&[0, 0]),
                }
            }
            out
        }
        _ => exception(function, 0x01),
    }
}
