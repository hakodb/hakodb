//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/ffi_small/ffi_cancel.rs"]
mod ffi_cancel;
#[path = "suites/ffi_small/ffi_distinct.rs"]
mod ffi_distinct;
#[path = "suites/ffi_small/ffi_execute_json_parity.rs"]
mod ffi_execute_json_parity;
#[path = "suites/ffi_small/ffi_index_hint.rs"]
mod ffi_index_hint;
#[path = "suites/ffi_small/ffi_json_views.rs"]
mod ffi_json_views;
#[path = "suites/ffi_small/ffi_vector.rs"]
mod ffi_vector;
#[path = "suites/ffi_small/ffi_wave217.rs"]
mod ffi_wave217;
#[path = "suites/ffi_small/issue71_ffi_surface.rs"]
mod issue71_ffi_surface;
#[path = "suites/ffi_small/issue71g_schema_ffi.rs"]
mod issue71g_schema_ffi;
