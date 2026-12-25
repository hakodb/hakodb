//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/index_lifecycle/field_stats.rs"]
mod field_stats;
#[path = "suites/index_lifecycle/fts_candidate_budget.rs"]
mod fts_candidate_budget;
#[path = "suites/index_lifecycle/fts_prefix.rs"]
mod fts_prefix;
#[path = "suites/index_lifecycle/index_batch.rs"]
mod index_batch;
#[path = "suites/index_lifecycle/index_delete_posting.rs"]
mod index_delete_posting;
#[path = "suites/index_lifecycle/index_drop.rs"]
mod index_drop;
#[path = "suites/index_lifecycle/index_patch_fts.rs"]
mod index_patch_fts;
#[path = "suites/index_lifecycle/index_ready.rs"]
mod index_ready;
#[path = "suites/index_lifecycle/index_routing.rs"]
mod index_routing;
#[path = "suites/index_lifecycle/index_schema_all.rs"]
mod index_schema_all;
#[path = "suites/index_lifecycle/planner_between.rs"]
mod planner_between;
#[path = "suites/index_lifecycle/secondary_index_order.rs"]
mod secondary_index_order;
#[path = "suites/index_lifecycle/secondary_missing_field.rs"]
mod secondary_missing_field;
#[path = "suites/index_lifecycle/selectivity.rs"]
mod selectivity;


#[path = "suites/index_lifecycle/incremental_update.rs"]
mod incremental_update;

#[path = "suites/index_lifecycle/doc_slot_handles.rs"]
mod doc_slot_handles;

#[path = "suites/index_lifecycle/doc_slot_wire.rs"]
mod doc_slot_wire;
