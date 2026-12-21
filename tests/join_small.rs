//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/join_small/join_hashed.rs"]
mod join_hashed;
#[path = "suites/join_small/join_reference.rs"]
mod join_reference;

