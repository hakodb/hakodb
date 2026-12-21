//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/cursor_pages/cursor_array_anchor.rs"]
mod cursor_array_anchor;
#[path = "suites/cursor_pages/cursor_fused_page.rs"]
mod cursor_fused_page;
#[path = "suites/cursor_pages/cursor_plan_rebind.rs"]
mod cursor_plan_rebind;
#[path = "suites/cursor_pages/cursor_range_bounds.rs"]
mod cursor_range_bounds;
#[path = "suites/cursor_pages/grouped_cursor_bounds.rs"]
mod grouped_cursor_bounds;
#[path = "suites/cursor_pages/scan_cursor_bounds.rs"]
mod scan_cursor_bounds;
#[path = "suites/cursor_pages/sortedkeys_offset_residual.rs"]
mod sortedkeys_offset_residual;

