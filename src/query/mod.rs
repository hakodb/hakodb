pub mod composite_matcher;
pub mod composite_planner;
pub mod cursor;
// ponytail: the distinct de-dup is the engine's internals (the Query API
// is the surface) - a crate-private module keeps it out of the C header.
pub(crate) mod distinct;
pub mod executor;
pub mod field_stats;
pub mod filter;
pub mod join;
pub mod order;
pub mod plan;
pub mod match_key;
pub mod plan_cache;
pub mod planner;
#[allow(clippy::module_inception)]
pub mod query;
pub mod builder;
pub mod pipeline;
