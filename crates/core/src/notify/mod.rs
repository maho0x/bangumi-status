//! Chat notifications, without IO: the message texts and the per-channel
//! state machine that turns engine events into messages. The aggregator's
//! outbox delivers what this produces.

pub mod alerts;
pub mod format;

pub use alerts::{AlertState, Op, Out};
pub use format::Style;
