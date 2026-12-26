//! Search service abstractions.

mod provider;
pub mod ranking;
pub use provider::{SearchProvider, SearchResult, SqliteSearchProvider};
