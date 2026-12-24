//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/filters/access_path.rs"]
mod access_path;
#[path = "suites/filters/access_path_range.rs"]
mod access_path_range;
#[path = "suites/filters/bool_bound_range.rs"]
mod bool_bound_range;
#[path = "suites/filters/cross_type_ordering.rs"]
mod cross_type_ordering;
#[path = "suites/filters/eq_bool_bridge.rs"]
mod eq_bool_bridge;
#[path = "suites/filters/eq_crosstype.rs"]
mod eq_crosstype;
#[path = "suites/filters/eq_gate_claims.rs"]
mod eq_gate_claims;
#[path = "suites/filters/id_numeric_pattern.rs"]
mod id_numeric_pattern;
#[path = "suites/filters/float_total_order.rs"]
mod float_total_order;
#[path = "suites/filters/in_bucket_parity.rs"]
mod in_bucket_parity;
#[path = "suites/filters/id_numeric_semantics.rs"]
mod id_numeric_semantics;
#[path = "suites/filters/int_float_range_order.rs"]
mod int_float_range_order;
#[path = "suites/filters/null_exists_ops.rs"]
mod null_exists_ops;
#[path = "suites/filters/order_by_blob.rs"]
mod order_by_blob;
#[path = "suites/filters/null_ordering.rs"]
mod null_ordering;
#[path = "suites/filters/string_bound_range.rs"]
mod string_bound_range;

