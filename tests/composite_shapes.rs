//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/composite_shapes/composite_candidate_budget.rs"]
mod composite_candidate_budget;
#[path = "suites/composite_shapes/composite_cursor_bounds.rs"]
mod composite_cursor_bounds;
#[path = "suites/composite_shapes/composite_eq_anchor.rs"]
mod composite_eq_anchor;
#[path = "suites/composite_shapes/composite_filtered_row_set.rs"]
mod composite_filtered_row_set;
#[path = "suites/composite_shapes/composite_index_order.rs"]
mod composite_index_order;
#[path = "suites/composite_shapes/composite_missing_field.rs"]
mod composite_missing_field;
#[path = "suites/composite_shapes/composite_persist_restart.rs"]
mod composite_persist_restart;

