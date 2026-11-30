use crate::server::{Handler, Server};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

/// A TCP proxy you can unplug: it models an outage between a client and a server that both keep
/// running. Clients connect to [`port`](Self::port).
///
/// `cut()` drops every connection and refuses new ones; `restore()` accepts again on the SAME port.
/// `corrupt_next(n)` flips the last byte of each of the next `n` chunks coming back from the server
/// (a noisy serial line: the CRC of an RTU reply no longer matches).
pub struct NetCut {
    server: Server,
    cuts: AtomicU32,
    corrupt: Arc<AtomicU32>,
    corrupted: Arc<AtomicU32>,
}

/// Use one unit of the budget, if any is left (a loop on compare_exchange: `fetch_update` is being renamed).
fn take_one(budget: &AtomicU32) -> bool {
    let mut cur = budget.load(Ordering::SeqCst);
    while cur > 0 {
        match budget.compare_exchange(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(now) => cur = now,
        }
    }
    false
}

/// Copy `from` to `to`; with `noise`, flip the last byte of the next chunks while the budget lasts.
async fn pipe(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    noise: Option<(Arc<AtomicU32>, Arc<AtomicU32>)>,
) {
    let mut buf = [0u8; 4096];
    loop {
        let Ok(n) = from.read(&mut buf).await else { return };
        if n == 0 {
            return;
        }
        if let Some((budget, done)) = &noise {
            if take_one(budget) {
                buf[n - 1] ^= 0xFF;
                done.fetch_add(1, Ordering::SeqCst);
            }
        }
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

impl NetCut {
    pub async fn start(target_port: u16) -> Self {
        let corrupt = Arc::new(AtomicU32::new(0));
        let corrupted = Arc::new(AtomicU32::new(0));
        let (c, d) = (corrupt.clone(), corrupted.clone());
        let handler: Handler = Arc::new(move |client: TcpStream| {
            let noise = (c.clone(), d.clone());
            Box::pin(async move {
                let Ok(upstream) = TcpStream::connect(("127.0.0.1", target_port)).await else { return };
                let (cr, cw) = client.into_split();
                let (ur, uw) = upstream.into_split();
                tokio::select! {
                    () = pipe(cr, uw, None) => {}
                    () = pipe(ur, cw, Some(noise)) => {}
                }
            })
        });
        Self { server: Server::start(0, handler).await.expect("start the proxy"), cuts: 0.into(), corrupt, corrupted }
    }

    pub fn port(&self) -> u16 {
        self.server.port()
    }

    pub fn is_up(&self) -> bool {
        self.server.is_up()
    }

    /// How many times it has been cut.
    pub fn cuts(&self) -> u32 {
        self.cuts.load(Ordering::SeqCst)
    }

    pub async fn cut(&self) {
        self.cuts.fetch_add(1, Ordering::SeqCst);
        self.server.stop().await;
    }

    pub async fn restore(&self) {
        self.server.restart().await.expect("restore the proxy");
    }

    /// Corrupt the last byte of each of the next `n` chunks sent back by the server (0 stops it).
    pub fn corrupt_next(&self, n: u32) {
        self.corrupt.store(n, Ordering::SeqCst);
    }

    /// How many chunks have been corrupted so far.
    pub fn corrupted(&self) -> u32 {
        self.corrupted.load(Ordering::SeqCst)
    }
}
