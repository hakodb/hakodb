#[allow(clippy::module_inception)]
pub mod executor;
pub mod result_stream;
pub mod scheduler;
pub mod task;
pub mod worker;

/// How many queries the covering read has answered (hakodb#388).
pub use executor::covering_read_runs;
