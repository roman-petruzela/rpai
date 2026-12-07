//! Long-term memory scheduling. The knowledge itself lives in [`crate::graph`].

mod filter;
mod worker;

pub use worker::MemoryQueue;
