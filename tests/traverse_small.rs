//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/traverse_small/traverse_blob_parity.rs"]
mod traverse_blob_parity;
#[path = "suites/traverse_small/traverse_cursor_bounds.rs"]
mod traverse_cursor_bounds;
#[path = "suites/traverse_small/traverse_encrypted.rs"]
mod traverse_encrypted;
#[path = "suites/traverse_small/traverse_order_by.rs"]
mod traverse_order_by;
#[path = "suites/traverse_small/traverse_order_by_dotted.rs"]
mod traverse_order_by_dotted;
#[path = "suites/traverse_small/traverse_query.rs"]
mod traverse_query;
#[path = "suites/traverse_small/traverse_residual_dotted.rs"]
mod traverse_residual_dotted;
#[path = "suites/traverse_small/traverse_residual_filter.rs"]
mod traverse_residual_filter;

