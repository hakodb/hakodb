//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/projection_lane/byte_lane_families.rs"]
mod byte_lane_families;
#[path = "suites/projection_lane/columnar_sidecar.rs"]
mod columnar_sidecar;
#[path = "suites/projection_lane/projected_limit_zero.rs"]
mod projected_limit_zero;
#[path = "suites/projection_lane/projected_order.rs"]
mod projected_order;
#[path = "suites/projection_lane/projected_order_sort.rs"]
mod projected_order_sort;
#[path = "suites/projection_lane/projected_order_time.rs"]
mod projected_order_time;
#[path = "suites/projection_lane/projected_point_read.rs"]
mod projected_point_read;
#[path = "suites/projection_lane/projected_residual.rs"]
mod projected_residual;
#[path = "suites/projection_lane/projected_residual_offset.rs"]
mod projected_residual_offset;
#[path = "suites/projection_lane/projected_residual_parallel.rs"]
mod projected_residual_parallel;
#[path = "suites/projection_lane/projection_contract.rs"]
mod projection_contract;

