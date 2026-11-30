//! A TCP server the tests can stop, restart on the same port and drop every connection of.
//! The Modbus slave, the proxy and the MQTT broker are each a handler on one.

use crate::ports::stable_port;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub(crate) type Handler = Arc<dyn Fn(TcpStream) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub(crate) struct Server {
    port: u16,
    kill: watch::Sender<u64>,
    handler: Handler,
    accept: Mutex<Option<JoinHandle<()>>>,
}

impl Server {
    /// Listen on `port` (0: a fresh stable port) and serve each connection with `handler`.
    pub(crate) async fn start(port: u16, handler: Handler) -> io::Result<Self> {
        let s = Self {
            port: if port == 0 { stable_port() } else { port },
            kill: watch::channel(0).0,
            handler,
            accept: Mutex::new(None),
        };
        s.listen().await?;
        Ok(s)
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn is_up(&self) -> bool {
        self.accept.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|h| !h.is_finished())
    }

    async fn listen(&self) -> io::Result<()> {
        let mut tries = 0;
        let listener = loop {
            match TcpListener::bind(("127.0.0.1", self.port)).await {
                Ok(l) => break l,
                Err(e) if e.kind() == io::ErrorKind::AddrInUse && tries < 60 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e),
            }
        };
        let handler = self.handler.clone();
        let kill = self.kill.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else { continue };
                let _ = sock.set_nodelay(true);
                let handler = handler.clone();
                let mut rx = kill.subscribe();
                tokio::spawn(async move {
                    // a kill drops the handler's future, and with it the socket
                    tokio::select! {
                        () = handler(sock) => {}
                        _ = rx.changed() => {}
                    }
                });
            }
        });
        *self.accept.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
        Ok(())
    }

    /// Drop every open connection; keep listening.
    pub(crate) fn kill_connections(&self) {
        self.kill.send_modify(|n| *n += 1);
    }

    /// Stop listening (the port is closed when this returns) and drop every connection.
    pub(crate) async fn stop(&self) {
        let task = self.accept.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(t) = task {
            t.abort();
            let _ = t.await;
        }
        self.kill_connections();
    }

    /// Listen again on the same port.
    pub(crate) async fn restart(&self) -> io::Result<()> {
        self.stop().await;
        self.listen().await
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(t) = self.accept.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.abort();
        }
        self.kill_connections();
    }
}
