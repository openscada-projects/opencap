use crate::server::{Handler, Server};
use std::sync::Arc;
use tokio::net::TcpStream;

/// A TCP proxy you can unplug: it models an outage between a client and a server that both keep
/// running. Clients connect to [`port`](Self::port).
///
/// `cut()` drops every connection and refuses new ones; `restore()` accepts again on the SAME port.
pub struct NetCut {
    server: Server,
    cuts: std::sync::atomic::AtomicU32,
}

impl NetCut {
    pub async fn start(target_port: u16) -> Self {
        let handler: Handler = Arc::new(move |mut client: TcpStream| {
            Box::pin(async move {
                let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", target_port)).await else { return };
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            })
        });
        Self { server: Server::start(0, handler).await.expect("start the proxy"), cuts: 0.into() }
    }

    pub fn port(&self) -> u16 {
        self.server.port()
    }

    pub fn is_up(&self) -> bool {
        self.server.is_up()
    }

    /// How many times it has been cut.
    pub fn cuts(&self) -> u32 {
        self.cuts.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub async fn cut(&self) {
        self.cuts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.server.stop().await;
    }

    pub async fn restore(&self) {
        self.server.restart().await.expect("restore the proxy");
    }
}
