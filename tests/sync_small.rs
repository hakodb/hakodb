//! Themed integration suite (#695): the small sync test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/sync_small/cloud_sync_rooms.rs"]
mod cloud_sync_rooms;
#[path = "suites/sync_small/socket_sync.rs"]
mod socket_sync;
