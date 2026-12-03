//! Alarms (`docs/spec/alarms.md`), the KEPServerEX Alarms & Events equivalent.
//!
//! - [`machine`]: one condition's state machine: the four states, the delays, acknowledgement. Pure.
//! - [`monitor`]: one definition: turns tag readings into set / reset / hold for each of its conditions. Pure.
//!
//! Read-only toward PLCs (ADR-0008): the crate sees tag values only; an acknowledgement never leaves opencap's own
//! files, broker and API.

pub mod machine;
pub mod monitor;

pub use machine::{AckError, AlarmState, Condition, Delays, Event, Raw};
pub use monitor::{Monitor, Transition};
