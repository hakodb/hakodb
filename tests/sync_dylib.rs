//! Themed integration suite (#695): the sync test that binds to the cdylib
//! via `extern "C"` (the exported-symbol style). It sits apart from
//! `sync_small` because the cdylib link cannot share a binary with the
//! rlib's `hk_*` symbols on Windows.
//! The module is the original file, moved verbatim.

#[path = "suites/sync_dylib/cloud_sync_ffi_park.rs"]
mod cloud_sync_ffi_park;
