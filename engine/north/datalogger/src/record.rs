//! One firing of a log group as it waits in the outbox: self-contained (table, columns, rows), so a configuration
//! change never alters rows that are already queued.

use serde::{Deserialize, Serialize};

/// The type of a column; each sink maps it to its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColType {
    /// ISO-8601 UTC with microseconds and `Z`.
    Time,
    Text,
    /// A finite double.
    Float,
    /// `true` or `false`.
    Bool,
    /// A signed 64-bit integer.
    Int,
    /// An unsigned 64-bit integer.
    Numeric,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: ColType,
}

impl Column {
    pub fn new(name: impl Into<String>, kind: ColType) -> Self {
        Self { name: name.into(), kind }
    }
}

/// One cell, written as text; `None` is NULL.
pub type Cell = Option<String>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// The log group that made it.
    pub group: String,
    /// `table` or `schema.table`.
    pub table: String,
    /// Create the table when it is missing.
    pub create: bool,
    pub columns: Vec<Column>,
    /// Each as long as `columns`.
    pub rows: Vec<Vec<Cell>>,
}

impl Record {
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a record of strings serializes")
    }

    /// A record whose rows fit its columns.
    pub fn decode(bytes: &[u8]) -> Result<Record, String> {
        let r: Record = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if r.columns.is_empty() || r.rows.iter().any(|row| row.len() != r.columns.len()) {
            return Err("the rows do not fit the columns".into());
        }
        Ok(r)
    }
}
