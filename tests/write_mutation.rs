//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/write_mutation/blob_index_parity.rs"]
mod blob_index_parity;
#[path = "suites/write_mutation/cancel.rs"]
mod cancel;
#[path = "suites/write_mutation/cancel_maintenance.rs"]
mod cancel_maintenance;
#[path = "suites/write_mutation/codec_integrity.rs"]
mod codec_integrity;
#[path = "suites/write_mutation/codec_paths.rs"]
mod codec_paths;
#[path = "suites/write_mutation/delete_in_ids.rs"]
mod delete_in_ids;
#[path = "suites/write_mutation/elem_match_empty_refused.rs"]
mod elem_match_empty_refused;
#[path = "suites/write_mutation/issue80_clock_blackhole.rs"]
mod issue80_clock_blackhole;
#[path = "suites/write_mutation/oplog_fuzz.rs"]
mod oplog_fuzz;
#[path = "suites/write_mutation/patch_in_ids.rs"]
mod patch_in_ids;
#[path = "suites/write_mutation/tier_compact_race.rs"]
mod tier_compact_race;
#[path = "suites/write_mutation/transaction_patch_readset.rs"]
mod transaction_patch_readset;
#[path = "suites/write_mutation/unindexed_eq_mutation.rs"]
mod unindexed_eq_mutation;
#[path = "suites/write_mutation/write_path.rs"]
mod write_path;
#[path = "suites/write_mutation/write_choke.rs"]
mod write_choke;


#[path = "suites/write_mutation/concurrent_put_read.rs"]
mod concurrent_put_read;

