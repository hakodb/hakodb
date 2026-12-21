//! Themed integration suite (#695): the small FFI tests that bind to the
//! cdylib via `extern "C"` (the exported-symbol style). They live apart
//! from `ffi_small` because linking the rlib's `hk_*` symbols together with
//! the cdylib export table duplicates them on Windows.
//! Each module is the original file, moved verbatim.

#[path = "suites/ffi_dylib/ffi_nested_family.rs"]
mod ffi_nested_family;
#[path = "suites/ffi_dylib/ffi_upsert.rs"]
mod ffi_upsert;
