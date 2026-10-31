//! Web search: decision heuristics and the DuckDuckGo client.

mod decision;
mod duckduckgo;

pub use decision::{decide, SearchDecision};
pub use duckduckgo::{search, SearchResult};
