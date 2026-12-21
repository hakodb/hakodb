//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/collections_admin/list_collections_names.rs"]
mod list_collections_names;
#[path = "suites/collections_admin/list_collections_pending.rs"]
mod list_collections_pending;
#[path = "suites/collections_admin/nested_collection_family.rs"]
mod nested_collection_family;
#[path = "suites/collections_admin/rename_collection.rs"]
mod rename_collection;
#[path = "suites/collections_admin/reset_delete_semantics.rs"]
mod reset_delete_semantics;
#[path = "suites/collections_admin/restore_backup.rs"]
mod restore_backup;
#[path = "suites/collections_admin/soft_delete.rs"]
mod soft_delete;
#[path = "suites/collections_admin/subcollection_derivation.rs"]
mod subcollection_derivation;
#[path = "suites/collections_admin/sync_collections_nested.rs"]
mod sync_collections_nested;

