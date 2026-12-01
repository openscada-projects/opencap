//! A TCP proxy that parses the client-to-server direction as Modbus TCP frames and counts them by function code.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// Function codes that only read (Modbus read coils, discrete inputs, holding, input registers, device identification).
pub const READ_FCS: [u8; 5] = [1, 2, 3, 4, 43];

pub struct CountingProxy {
    addr: SocketAddr,
    frames: Arc<Mutex<Vec<u8>>>,
    task: JoinHandle<()>,
}

impl CountingProxy {
    /// Listen on a free loopback port and forward every connection to `upstream`.
    pub async fn start(upstream: SocketAddr) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let frames = Arc::new(Mutex::new(Vec::new()));
        let seen = frames.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((client, _)) = listener.accept().await else { break };
                let seen = seen.clone();
                tokio::spawn(async move {
                    let Ok(server) = TcpStream::connect(upstream).await else { return };
                    let (mut cr, mut cw) = client.into_split();
                    let (mut sr, mut sw) = server.into_split();
                    let up = async move {
                        let mut pending: Vec<u8> = Vec::new();
                        let mut buf = [0u8; 4096];
                        while let Ok(n) = cr.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            // count only whole frames; the bytes are forwarded as they came
                            pending.extend_from_slice(&buf[..n]);
                            while pending.len() >= 8 {
                                let len = usize::from(u16::from_be_bytes([pending[4], pending[5]]));
                                if pending.len() < 6 + len {
                                    break;
                                }
                                let fc = pending[7];
                                seen.lock().unwrap_or_else(|e| e.into_inner()).push(fc);
                                pending.drain(..6 + len);
                            }
                            if sw.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    };
                    let down = async move {
                        let mut buf = [0u8; 4096];
                        while let Ok(n) = sr.read(&mut buf).await {
                            if n == 0 || cw.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    };
                    tokio::select! { _ = up => {}, _ = down => {} }
                });
            }
        });
        Ok(Self { addr, frames, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Every request seen, by function code, in order.
    pub fn frames(&self) -> Vec<u8> {
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn count(&self, fc: u8) -> usize {
        self.frames().iter().filter(|f| **f == fc).count()
    }

    /// Requests that are not a read: any function code outside [`READ_FCS`].
    pub fn non_read_frames(&self) -> Vec<u8> {
        self.frames().into_iter().filter(|f| !READ_FCS.contains(f)).collect()
    }

    pub fn reads(&self) -> usize {
        self.frames().iter().filter(|f| READ_FCS.contains(f)).count()
    }
}

impl Drop for CountingProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}
