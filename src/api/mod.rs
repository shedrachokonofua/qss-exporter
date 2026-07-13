//! API client abstraction

pub mod client;
pub mod endpoints;
#[cfg(any(test, feature = "fixtures"))]
pub mod fixtures;
pub mod session;
