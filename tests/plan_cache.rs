//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/plan_cache/effective_config.rs"]
mod effective_config;
#[path = "suites/plan_cache/ensure_indexes.rs"]
mod ensure_indexes;
#[path = "suites/plan_cache/index_hint.rs"]
mod index_hint;
#[path = "suites/plan_cache/open_exclusive.rs"]
mod open_exclusive;
#[path = "suites/plan_cache/p3_ergonomics.rs"]
mod p3_ergonomics;
#[path = "suites/plan_cache/plan_cache_array_filter.rs"]
mod plan_cache_array_filter;
#[path = "suites/plan_cache/plan_cache_binary_map.rs"]
mod plan_cache_binary_map;
#[path = "suites/plan_cache/plan_cache_offset.rs"]
mod plan_cache_offset;
#[path = "suites/plan_cache/plan_cache_projection_group.rs"]
mod plan_cache_projection_group;
#[path = "suites/plan_cache/plan_cache_rebind_range.rs"]
mod plan_cache_rebind_range;
#[path = "suites/plan_cache/plan_cache_section_key.rs"]
mod plan_cache_section_key;
#[path = "suites/plan_cache/quickwins_31_32_33_6.rs"]
mod quickwins_31_32_33_6;
#[path = "suites/plan_cache/read_only.rs"]
mod read_only;

