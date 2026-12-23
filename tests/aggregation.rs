//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/aggregation/aggregate_covering.rs"]
mod aggregate_covering;
#[path = "suites/aggregation/aggregate_minmax.rs"]
mod aggregate_minmax;
#[path = "suites/aggregation/count_distinct.rs"]
mod count_distinct;
#[path = "suites/aggregation/flat_nested_field.rs"]
mod flat_nested_field;
#[path = "suites/aggregation/aggregation_elem_match.rs"]
mod aggregation_elem_match;
#[path = "suites/aggregation/aggregation_numeric_string.rs"]
mod aggregation_numeric_string;
#[path = "suites/aggregation/aggregation_numeric_type.rs"]
mod aggregation_numeric_type;
#[path = "suites/aggregation/aggregation_range.rs"]
mod aggregation_range;
#[path = "suites/aggregation/map_parallel.rs"]
mod map_parallel;
#[path = "suites/aggregation/map_style.rs"]
mod map_style;

