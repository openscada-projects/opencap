//! The TCP connection to an ADS router (port 48898): one request at a time, each answered before the next is sent.
//! This is the only module that touches the socket, and the only bytes it sends are what [`codec::encode_request`] makes,
//! which can only be ReadDeviceInfo, Read and ReadState (`tests/read_only.rs`).
//!
//! A reply is matched by its invoke id; anything else that arrives (a reply to a request that timed out, a device
//! notification, an AMS/TCP command of a router) is read and dropped. A request without an answer in time closes the
//! connection: the worker reconnects, which also finds a half-open connection (a pulled cable) that TCP alone would not.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::codec::{self, AmsAddr, Answer, NetId, Refusal, Request, TCP_HEADER};

#[derive(Debug)]
pub enum ConnError {
    /// No answer within the timeout; the connection is no longer usable.
    Timeout,
    /// The socket failed or the peer closed it.
    Lost(String),
    /// The reply is not an ADS reply to this request.
    Bad(String),
    /// The router or the device said no.
    Refused(Refusal),
}

pub struct Conn {
    stream: TcpStream,
    target: AmsAddr,
    source: AmsAddr,
    invoke: u32,
    timeout: Duration,
    frame_limit: usize,
}

impl std::fmt::Debug for Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Conn({} -> {})", self.source.net_id, self.target.net_id)
    }
}

impl Conn {
    /// Connect to the router at `host:port`. `source_net_id` `None` = the local IPv4 address and `.1.1`.
    pub async fn open(
        host: &str,
        port: u16,
        target: AmsAddr,
        source_net_id: Option<NetId>,
        source_port: u16,
        timeout: Duration,
        frame_limit: usize,
    ) -> Result<Conn, ConnError> {
        let stream = match tokio::time::timeout(timeout, TcpStream::connect((host, port))).await {
            Err(_) => return Err(ConnError::Timeout),
            Ok(Err(e)) => return Err(ConnError::Lost(format!("connect: {e}"))),
            Ok(Ok(s)) => s,
        };
        let _ = stream.set_nodelay(true);
        let net_id = match source_net_id {
            Some(n) => n,
            None => match stream.local_addr().map(|a| a.ip()) {
                Ok(std::net::IpAddr::V4(ip)) => NetId::from_ipv4(ip.octets()),
                _ => {
                    return Err(ConnError::Bad(
                        "the local address is not IPv4, so the client's AMS NetId cannot be derived from it: set params.source_net_id"
                            .into(),
                    ))
                }
            },
        };
        Ok(Conn { stream, target, source: AmsAddr { net_id, port: source_port }, invoke: 0, timeout, frame_limit })
    }

    pub fn source(&self) -> AmsAddr {
        self.source
    }

    async fn read_frame(&mut self) -> Result<codec::Frame, ConnError> {
        loop {
            let mut header = [0u8; TCP_HEADER];
            self.stream.read_exact(&mut header).await.map_err(|e| ConnError::Lost(format!("read: {e}")))?;
            let (reserved, length) = codec::tcp_header(&header, self.frame_limit).map_err(|e| ConnError::Lost(e.0))?;
            let mut body = vec![0u8; length];
            self.stream.read_exact(&mut body).await.map_err(|e| ConnError::Lost(format!("read: {e}")))?;
            if reserved != 0 {
                // an AMS/TCP command of the router, not an ADS frame
                continue;
            }
            return codec::decode_frame(&body).map_err(|e| ConnError::Bad(e.0));
        }
    }

    async fn exchange(&mut self, request: &Request) -> Result<Answer, ConnError> {
        self.invoke = self.invoke.wrapping_add(1);
        let invoke = self.invoke;
        let frame = codec::encode_request(self.target, self.source, invoke, request);
        // the one place anything is written to the socket
        self.stream.write_all(&frame).await.map_err(|e| ConnError::Lost(format!("write: {e}")))?;
        loop {
            let reply = self.read_frame().await?;
            if !reply.is_response() || reply.invoke_id != invoke {
                continue;
            }
            if reply.command != request.command_id() && reply.error == 0 {
                return Err(ConnError::Bad(format!(
                    "the reply to {} is for command {}",
                    request.describe(),
                    reply.command
                )));
            }
            return codec::parse_answer(request, &reply).map_err(|r| match r {
                Refusal::Malformed(m) => ConnError::Bad(m),
                other => ConnError::Refused(other),
            });
        }
    }

    pub async fn request(&mut self, request: &Request) -> Result<Answer, ConnError> {
        match tokio::time::timeout(self.timeout, self.exchange(request)).await {
            Ok(r) => r,
            Err(_) => Err(ConnError::Timeout),
        }
    }
}
