//! Test harness for the engine (docs/plan/python-removal.md, step 1): everything the Python
//! suites got from `tests/helpers/` to drive the Rust binary, in Rust.
//!
//! - [`ConfigBuilder`] writes a complete config directory (devices, map, poller.yaml) in a temp dir.
//! - [`Engine`] runs the `opencap-engine` binary on it, waits for the API, and reads the admin API,
//!   the structured log and the publish tap (`OPENCAP_PUBLISH_TAP`); it stops it with SIGTERM.
//! - [`ModbusSlave`] is a Modbus TCP slave that counts write attempts (RFC 0002 section 12: the
//!   engine must never send one) and can be slowed, silenced, failed, stopped and restarted.
//! - [`NetCut`] is a TCP proxy you can unplug and plug back on the same port.
//! - [`Broker`] is a small MQTT 3.1.1 broker that records what clients publish, can be stopped and
//!   restarted on the same port, and can drop every connection (a broker outage).
//!
//! Nothing here ships in the engine; it is a dev-dependency of the crates that test it.

mod broker;
mod config;
mod engine;
mod http;
mod modbus;
mod netcut;
mod ports;
mod server;
mod tempdir;

pub use broker::{Broker, Message};
pub use config::{ConfigBuilder, ConfigDir, DeviceSpec};
pub use engine::{Engine, StartOptions, TapMessage};
pub use http::{request, Response};
pub use modbus::{Framing, ModbusRequest, ModbusSlave};
pub use netcut::NetCut;
pub use ports::stable_port;
pub use tempdir::TempDir;

use std::future::Future;
use std::time::{Duration, Instant};

/// Poll `pred` every 25 ms until it is true; `Err` with `what` after `timeout`. Timeouts are bounds
/// for a slow runner, never assertions of speed.
pub async fn wait_until(what: &str, timeout: Duration, mut pred: impl FnMut() -> bool) -> Result<(), String> {
    let end = Instant::now() + timeout;
    loop {
        if pred() {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err(format!("timed out after {timeout:?} waiting for {what}"));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Like [`wait_until`] for a condition that needs an `await` (an API call).
pub async fn wait_until_async<F, Fut>(what: &str, timeout: Duration, mut pred: F) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let end = Instant::now() + timeout;
    loop {
        if pred().await {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err(format!("timed out after {timeout:?} waiting for {what}"));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
