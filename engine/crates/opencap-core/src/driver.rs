//! Driver interface (Python `opencap.drivers.base`).
//!
//! Every protocol lives behind [`Driver`]. The core only sees `plan()` and `read()`.
//! `plan()` is pure (no I/O) so `check` and unit tests can build block plans without a
//! socket. The engine is READ-ONLY: the trait has no write method at all, so a driver
//! cannot be asked to write to a PLC.
//!
//! Error classes are the Python ones:
//! - [`DriverError::Comm`] (Python `CommError`): one attempt failed (timeout, transient
//!   device error). The worker retries.
//! - [`DriverError::ConnectionLost`] (`ConnectionLost(CommError)`): the connection is gone.
//!   The worker closes the driver and reconnects with backoff.
//! - [`DriverError::BlockConfig`] (`BlockConfigError`): the device permanently rejects
//!   the block. Tags -> `bad_config`, block skipped until reload.
//! - [`DriverError::NotImplemented`]: the driver I/O does not exist (device not polled).
//! - [`DriverError::Other`]: anything else (counted as `error`, retried).

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Debug;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value as Json};

use crate::config::{Device, Tag};
use crate::value::TagValue;

/// One wire request. Drivers implement this for their own block types.
pub trait Block: Debug + Send + Sync + 'static {
    /// Names of the tags this block serves, sorted.
    fn tags(&self) -> &[String];
    /// Short human-readable form for `check`, e.g. `FC03 44..75 (32 regs)`.
    fn describe(&self) -> String;
    /// Estimated request/reply round trips this block costs.
    fn wire_requests(&self) -> usize {
        1
    }
    fn as_any(&self) -> &dyn Any;
}

pub type BlockRef = Arc<dyn Block>;

/// Result of `Driver::plan()`: blocks to read, plus tags that cannot be read
/// (`invalid`: tag name -> reason; they get `bad_config` and never go on the wire).
#[derive(Debug, Default, Clone)]
pub struct Plan {
    pub blocks: Vec<BlockRef>,
    pub invalid: BTreeMap<String, String>,
}

impl Plan {
    pub fn wire_requests(&self) -> usize {
        self.blocks.iter().map(|b| b.wire_requests()).sum()
    }
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DriverError {
    #[error("{0}")]
    Comm(String),
    #[error("{0}")]
    ConnectionLost(String),
    #[error("{0}")]
    BlockConfig(String),
    #[error("{0}")]
    NotImplemented(String),
    #[error("{0}")]
    Other(String),
}

impl DriverError {
    /// The Python exception class name, for `last_error` texts identical to Python's
    /// `f"{type(exc).__name__}: {exc}"`.
    pub fn class_name(&self) -> &'static str {
        match self {
            DriverError::Comm(_) => "CommError",
            DriverError::ConnectionLost(_) => "ConnectionLost",
            DriverError::BlockConfig(_) => "BlockConfigError",
            DriverError::NotImplemented(_) => "NotImplementedError",
            DriverError::Other(_) => "Exception",
        }
    }

    pub fn describe(&self) -> String {
        let text = self.to_string();
        if text.is_empty() {
            self.class_name().to_string()
        } else {
            format!("{}: {}", self.class_name(), text)
        }
    }

    pub fn is_comm(&self) -> bool {
        matches!(self, DriverError::Comm(_) | DriverError::ConnectionLost(_))
    }
}

/// What a node of a device's address space is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowseKind {
    /// Has children (a program, a structure, an array, an OPC UA object).
    Folder,
    /// Can become a tag (it has an `address`; `dtype` says whether opencap can read it).
    Tag,
}

/// One node of the address space a driver reports (`Driver::browse`). `id` is opaque to the caller: it is
/// what a later request names as `parent` to list the node's children.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BrowseNode {
    pub id: String,
    pub parent: Option<String>,
    pub name: String,
    pub kind: BrowseKind,
    /// The tag address that reads this node (a tag, and a folder that is itself readable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The opencap dtype the node reads as; `None` = a tag opencap cannot read (see `note`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dtype: Option<String>,
    /// The node has children to list.
    pub has_children: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Why a node is not selectable, or something to know about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl BrowseNode {
    pub fn folder(id: impl Into<String>, parent: Option<String>, name: impl Into<String>, has_children: bool) -> Self {
        Self {
            id: id.into(),
            parent,
            name: name.into(),
            kind: BrowseKind::Folder,
            address: None,
            dtype: None,
            has_children,
            description: None,
            note: None,
        }
    }

    pub fn tag(
        id: impl Into<String>,
        parent: Option<String>,
        name: impl Into<String>,
        address: impl Into<String>,
        dtype: Option<&str>,
    ) -> Self {
        Self {
            id: id.into(),
            parent,
            name: name.into(),
            kind: BrowseKind::Tag,
            address: Some(address.into()),
            dtype: dtype.map(str::to_string),
            has_children: false,
            description: None,
            note: None,
        }
    }

    /// Can this node become a tag now (an address and a dtype opencap reads)?
    pub fn selectable(&self) -> bool {
        self.kind == BrowseKind::Tag && self.address.is_some() && self.dtype.is_some()
    }
}

/// A browse request: the children of `parent` (`None` = the root of the address space), `depth` levels down.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowseRequest {
    pub parent: Option<String>,
    /// Levels to list (1 = the children only).
    pub depth: u32,
    /// Stop after this many nodes (the answer says it did).
    pub limit: usize,
}

impl Default for BrowseRequest {
    fn default() -> Self {
        Self { parent: None, depth: 1, limit: BROWSE_LIMIT }
    }
}

/// The most nodes one browse answers with unless the caller asks for fewer.
pub const BROWSE_LIMIT: usize = 5000;
/// The deepest tree one browse lists.
pub const BROWSE_MAX_DEPTH: u32 = 8;

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct BrowseResult {
    pub nodes: Vec<BrowseNode>,
    /// More nodes exist than `limit` allowed.
    pub truncated: bool,
    /// Things worth telling the operator (nodes left out and why).
    pub notes: Vec<String>,
}

/// Keeps a browse inside its `limit`.
#[derive(Debug)]
pub struct BrowseSink {
    limit: usize,
    pub result: BrowseResult,
}

impl BrowseSink {
    pub fn new(limit: usize) -> Self {
        Self { limit: limit.max(1), result: BrowseResult::default() }
    }

    /// `false` once the limit is reached (the node is not added and the result is marked truncated).
    pub fn push(&mut self, node: BrowseNode) -> bool {
        if self.result.nodes.len() >= self.limit {
            self.result.truncated = true;
            return false;
        }
        self.result.nodes.push(node);
        true
    }

    pub fn full(&self) -> bool {
        self.result.nodes.len() >= self.limit
    }

    pub fn note(&mut self, text: impl Into<String>) {
        let text = text.into();
        if !self.result.notes.contains(&text) {
            self.result.notes.push(text);
        }
    }
}

pub type ReadResult = Result<HashMap<String, TagValue>, DriverError>;

#[async_trait]
pub trait Driver: Send {
    fn name(&self) -> &'static str;

    /// Pure: parse addresses and merge tags into wire blocks.
    fn plan(&self, tags: &[&Tag]) -> Plan;

    /// True while the driver believes its connection is usable.
    fn connected(&self) -> bool {
        false
    }

    /// True if `connected()` is meaningful (Python: the class overrides `connected`). The
    /// worker then reopens a closed connection before the first attempt of a block.
    fn reports_connection(&self) -> bool {
        false
    }

    /// True when a tag's `source_ts` may be the device's own time of change (DNP3 events, an OPC UA server's
    /// SourceTimestamp), which says nothing about when the value was last read: the worker then counts "no good read
    /// within 3 x the rate" (ADR-0006) from the time of the read instead of from `source_ts`.
    fn stale_by_read_time(&self) -> bool {
        false
    }

    /// Outer time budget for `connect()`, or None for the core's per-call safety net.
    fn connect_timeout(&self) -> Option<Duration> {
        None
    }

    /// One connect attempt. `ConnectionLost` on failure.
    async fn connect(&mut self) -> Result<(), DriverError> {
        Err(DriverError::NotImplemented(format!("{}: connect() not implemented yet", self.name())))
    }

    /// Idempotent, never fails.
    async fn close(&mut self) {}

    /// One attempt to read one block: a `TagValue` for every name in `block.tags()`.
    async fn read(&mut self, block: &dyn Block) -> ReadResult;

    /// True when [`Driver::read_many`] packs several blocks into fewer wire requests than
    /// one `read` per block (S7 multi-item read var). The worker then reads a cycle's blocks
    /// with one `read_many` call first, and re-reads only the blocks that did not come back
    /// good through the single-block path, which keeps the retry, reconnect and
    /// error-classification rules in one place.
    fn supports_batch(&self) -> bool {
        false
    }

    /// Read several blocks of this device, one result per block, in order. The default is one
    /// `read` per block. Read-only like `read`: the trait has no write method (ADR-0008; RFC 0002 §10 puts
    /// writes in a separate `Writer` capability behind the `writes` feature, never in this trait).
    async fn read_many(&mut self, blocks: &[&dyn Block]) -> Vec<ReadResult> {
        let mut out = Vec::with_capacity(blocks.len());
        for b in blocks {
            out.push(self.read(*b).await);
        }
        out
    }

    /// The write capability of this driver (RFC 0002 §10), only in a build with the `writes` feature. `None` = the
    /// driver cannot write. Nothing here can send a frame: a write needs a `Writer` and a `WriteFrame`, and a frame
    /// is built only by the pipeline.
    #[cfg(feature = "writes")]
    fn as_writer(&mut self) -> Option<&mut dyn crate::writes::Writer> {
        None
    }

    /// List the device's address space (a PLC's tag list, an OPC UA server's nodes) so tags can be generated
    /// from it. Read and list services only (ADR-0008); it needs a connected driver and sends nothing that
    /// changes the device. The default says the protocol has no browse service: a driver that has one
    /// overrides this, and one that does not overrides it with the reason.
    async fn browse(&mut self, _request: &BrowseRequest) -> Result<BrowseResult, DriverError> {
        Err(DriverError::NotImplemented(format!("{}: this driver has no browse service", self.name())))
    }

    /// Vendor/model/firmware if the device reports it; empty otherwise. Never fails.
    async fn identity(&mut self) -> Map<String, Json> {
        Map::new()
    }
}

/// Builds the driver for a device (no I/O). `Err` = the device cannot be planned or read
/// (unknown driver, driver not implemented, bad params).
pub type DriverFactory = Arc<dyn Fn(&Device) -> Result<Box<dyn Driver>, String> + Send + Sync>;
