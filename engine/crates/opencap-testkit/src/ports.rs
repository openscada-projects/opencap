use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};

/// A free TCP port OUTSIDE the kernel's ephemeral range.
///
/// A test server that restarts on the same port must not use an ephemeral port: a client
/// reconnecting in a tight loop can be given that number as its own source port and connect to
/// itself (TCP self-connect), which leaves the port busy.
pub fn stable_port() -> u16 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let lo: u16 = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|t| t.split_whitespace().next().and_then(|n| n.parse().ok()))
        .unwrap_or(32768);
    let base = lo.saturating_sub(12000).max(1024);
    let span = u64::from(lo - base).max(1);
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
        ^ (u64::from(std::process::id()) << 20)
        ^ COUNTER.fetch_add(0x9E37_79B9, Ordering::Relaxed);
    for i in 0..2000u64 {
        let offset = seed.wrapping_add(i.wrapping_mul(2_654_435_761)) % span;
        let port = base + offset as u16;
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port below the ephemeral range");
}
