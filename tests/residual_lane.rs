//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/residual_lane/fused_matcher_engagement.rs"]
mod fused_matcher_engagement;
#[path = "suites/residual_lane/fused_matcher_shapes.rs"]
mod fused_matcher_shapes;
#[path = "suites/residual_lane/or_group_budget.rs"]
mod or_group_budget;
#[path = "suites/residual_lane/or_group_operator.rs"]
mod or_group_operator;
#[path = "suites/residual_lane/residual_mixed_filters.rs"]
mod residual_mixed_filters;
#[path = "suites/residual_lane/residual_offset_pushdown.rs"]
mod residual_offset_pushdown;
#[path = "suites/residual_lane/residual_options.rs"]
mod residual_options;
#[path = "suites/residual_lane/residual_parallel.rs"]
mod residual_parallel;
#[path = "suites/residual_lane/residual_raw_json.rs"]
mod residual_raw_json;
#[path = "suites/residual_lane/residual_scan_budget.rs"]
mod residual_scan_budget;
#[path = "suites/residual_lane/scan_path_parity.rs"]
mod scan_path_parity;
#[path = "suites/residual_lane/topn_parity.rs"]
mod topn_parity;

